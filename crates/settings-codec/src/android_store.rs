//! Android app-private settings persistence built on the bounded file codec.

use crate::{android_path, file};
use android_path::SettingsPathError;
use file::FileError;
use oot_contracts::Settings;
use std::{fmt, path::Path};

/// Failure while resolving or accessing the Android settings store.
#[derive(Debug)]
pub enum StoreError {
    Path(SettingsPathError),
    File(FileError),
}

impl fmt::Display for StoreError {
    // Delegates display formatting to the path or file error variant.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(error) => error.fmt(f),
            Self::File(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for StoreError {
    // Exposes the inner `SettingsPathError` or `FileError`.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Path(error) => Some(error),
            Self::File(error) => Some(error),
        }
    }
}

impl From<SettingsPathError> for StoreError {
    // Converts an Android settings path failure into `StoreError::Path`.
    fn from(error: SettingsPathError) -> Self {
        Self::Path(error)
    }
}

impl From<FileError> for StoreError {
    // Converts a file codec/I/O failure into `StoreError::File`.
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
    Ok(file::load_from_store(&android_path::resolve_files_dir(
        files_dir,
    )?)?)
}

/// Saves settings beneath the supplied `Context.getFilesDir()` path.
pub fn save_to_files_dir(files_dir: &Path, settings: &Settings) -> Result<(), StoreError> {
    Ok(file::save_in_store(
        &android_path::resolve_files_dir(files_dir)?,
        settings,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oot_contracts::{FrameCap, Resolution, Upscaler};
    use std::{
        fs, io,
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
        save_to_files_dir(&root.0, &Settings::default()).unwrap();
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
