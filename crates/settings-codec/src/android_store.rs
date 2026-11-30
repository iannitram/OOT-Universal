//! Android app-private settings persistence built on the bounded file codec.

use crate::{android_path, file};
use android_path::SettingsPathError;
use file::FileError;
use oot_contracts::Settings;
use std::{fmt, fs, io, path::Path};

/// Failure while resolving or accessing the Android settings store.
#[derive(Debug)]
pub enum StoreError {
    Path(SettingsPathError),
    File(FileError),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(error) => error.fmt(f),
            Self::File(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for StoreError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Path(error) => Some(error),
            Self::File(error) => Some(error),
        }
    }
}

impl From<SettingsPathError> for StoreError {
    fn from(error: SettingsPathError) -> Self {
        Self::Path(error)
    }
}

impl From<FileError> for StoreError {
    fn from(error: FileError) -> Self {
        Self::File(error)
    }
}

/// Loads settings from the supplied `Context.getFilesDir()` path.
///
/// Defaults are returned only when the fixed settings file is absent. Missing
/// parent directories are also treated as absent; malformed data and other
/// I/O failures are returned unchanged.
pub fn load_from_files_dir(files_dir: &Path) -> Result<Settings, StoreError> {
    load_path(&android_path::resolve_files_dir(files_dir)?)
}

/// Saves settings beneath the supplied `Context.getFilesDir()` path.
pub fn save_to_files_dir(files_dir: &Path, settings: &Settings) -> Result<(), StoreError> {
    let path = android_path::resolve_files_dir(files_dir)?;
    let parent = path.parent().expect("resolved settings path has a parent");
    fs::create_dir_all(parent).map_err(FileError::Io)?;
    file::write_atomic(path, settings).map_err(StoreError::File)
}

fn load_path(path: &Path) -> Result<Settings, StoreError> {
    match file::read(path) {
        Ok(settings) => Ok(settings),
        Err(FileError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            // A missing intermediate component is absent only when its first
            // existing ancestor is a directory. Preserve a file-in-the-way
            // as a typed I/O failure.
            match fs::symlink_metadata(path) {
                Ok(_) => return file::read(path).map_err(StoreError::File),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(StoreError::File(FileError::Io(error))),
            }
            for parent in path.ancestors().skip(1) {
                match fs::symlink_metadata(parent) {
                    Ok(_) => {
                        if fs::metadata(parent).map_err(FileError::Io)?.is_dir() {
                            return Ok(Settings::default());
                        }
                        return Err(StoreError::File(FileError::Io(io::Error::new(
                            io::ErrorKind::NotADirectory,
                            "settings parent is not a directory",
                        ))));
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(StoreError::File(FileError::Io(error))),
                }
            }
            Ok(Settings::default())
        }
        Err(error) => Err(StoreError::File(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oot_contracts::{FrameCap, Resolution, Upscaler};
    use std::{
        fs,
        num::NonZeroU32,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };

    static TEST_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "oot-android-settings-{}-{}-{sequence}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn explicit() -> Settings {
        Settings::new(
            1,
            Resolution::Explicit {
                width: NonZeroU32::new(1280).unwrap(),
                height: NonZeroU32::new(720).unwrap(),
            },
            FrameCap::Fps30,
            Upscaler::PlatformDefault,
            true,
        )
        .unwrap()
    }

    #[test]
    fn absent_file_returns_defaults_without_mutation() {
        let root = TestDir::new();
        assert_eq!(load_from_files_dir(&root.0).unwrap(), Settings::default());
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
    }

    #[test]
    fn save_round_trips_and_replaces_atomically() {
        let root = TestDir::new();
        let value = explicit();
        save_to_files_dir(&root.0, &value).unwrap();
        assert_eq!(load_from_files_dir(&root.0).unwrap(), value);
        assert_eq!(
            fs::read(root.0.join("oot-universal/settings.json")).unwrap(),
            crate::encode(&value).unwrap()
        );
    }

    #[test]
    fn malformed_data_is_preserved() {
        let root = TestDir::new();
        let path = root.0.join("oot-universal/settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{broken").unwrap();
        assert!(matches!(
            load_from_files_dir(&root.0),
            Err(StoreError::File(FileError::Codec(crate::CodecError::Json(
                _
            ))))
        ));
        assert_eq!(fs::read(path).unwrap(), b"{broken");
    }

    #[test]
    fn file_in_place_of_parent_is_typed_io_error() {
        let root = TestDir::new();
        fs::write(root.0.join("oot-universal"), b"not a directory").unwrap();
        assert!(
            matches!(load_from_files_dir(&root.0), Err(StoreError::File(FileError::Io(error))) if error.kind() == io::ErrorKind::NotADirectory)
        );
    }
}
