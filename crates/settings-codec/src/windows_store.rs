//! Windows per-user settings store built on the native path resolver and file codec.

use crate::{file, windows_path};
use file::FileError;
use oot_contracts::Settings;
use std::{ffi::OsStr, fmt};
use windows_path::SettingsPathError;

/// Failure while resolving or accessing the Windows settings store.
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
    // Converts a Windows settings path error into `StoreError::Path`.
    fn from(error: SettingsPathError) -> Self {
        Self::Path(error)
    }
}

impl From<FileError> for StoreError {
    // Converts a file codec/I/O error into `StoreError::File`.
    fn from(error: FileError) -> Self {
        Self::File(error)
    }
}

/// Returns the current user's persisted settings, or defaults if the file is absent.
///
/// A missing file is not created or otherwise changed. Invalid content and all
/// errors other than `NotFound` are returned to the caller.
pub fn load_current_user() -> Result<Settings, StoreError> {
    Ok(file::load_from_store(
        &windows_path::resolve_current_user()?
    )?)
}

/// Loads settings beneath an explicit Local AppData directory.
///
/// This entrypoint supports deterministic callers and tests without changing the
/// process environment.
pub fn load_from_local_app_data(local_app_data: Option<&OsStr>) -> Result<Settings, StoreError> {
    let path = windows_path::resolve_local_app_data(local_app_data)?;
    Ok(file::load_from_store(&path)?)
}

/// Saves settings beneath the current user's Local AppData directory.
pub fn save_current_user(settings: &Settings) -> Result<(), StoreError> {
    Ok(file::save_in_store(
        &windows_path::resolve_current_user()?,
        settings,
    )?)
}

/// Saves settings beneath an explicit Local AppData directory.
///
/// The application directory is created only for this explicit save operation;
/// the bounded file codec then stages and atomically replaces the settings file.
pub fn save_to_local_app_data(
    local_app_data: Option<&OsStr>,
    settings: &Settings,
) -> Result<(), StoreError> {
    Ok(file::save_in_store(
        &windows_path::resolve_local_app_data(local_app_data)?,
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
                "oot-store-路径 with spaces-{}-{}-{sequence}",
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

    fn local_data(root: &TestDir) -> &OsStr {
        root.0.as_os_str()
    }

    fn explicit_settings() -> Settings {
        Settings::new(
            1,
            Resolution::Explicit {
                width: NonZeroU32::new(2560).unwrap(),
                height: NonZeroU32::new(1440).unwrap(),
            },
            FrameCap::Fps30,
            Upscaler::PlatformDefault,
            true,
        )
        .unwrap()
    }

    #[test]
    fn missing_settings_returns_defaults_without_creating_files_or_directories() {
        let root = TestDir::new();
        assert_eq!(
            load_from_local_app_data(Some(local_data(&root))).unwrap(),
            Settings::default()
        );
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
    }

    #[test]
    fn non_not_found_io_error_is_preserved() {
        let root = TestDir::new();
        let app_dir = root.0.join("OOT-Universal");
        fs::create_dir(&app_dir).unwrap();
        fs::create_dir(app_dir.join("settings.json")).unwrap();
        assert!(matches!(
            load_from_local_app_data(Some(local_data(&root))),
            Err(StoreError::File(FileError::Io(error)))
                if error.kind() == io::ErrorKind::InvalidInput
        ));
        let destination = app_dir.join("settings.json");
        let keep = destination.join("keep");
        fs::write(&keep, b"prior data").unwrap();
        assert!(matches!(
            save_to_local_app_data(Some(local_data(&root)), &explicit_settings()),
            Err(StoreError::File(FileError::Io(_)))
        ));
        assert_eq!(fs::read(&keep).unwrap(), b"prior data");
        assert_eq!(fs::read_dir(app_dir).unwrap().count(), 1);
    }

    #[test]
    fn explicit_save_creates_application_directory() {
        let root = TestDir::new();
        let settings = explicit_settings();
        save_to_local_app_data(Some(local_data(&root)), &settings).unwrap();
        assert_eq!(
            load_from_local_app_data(Some(local_data(&root))).unwrap(),
            settings
        );
    }

    #[test]
    fn a_file_in_place_of_the_application_directory_is_an_io_error() {
        let root = TestDir::new();
        let path = windows_path::resolve_local_app_data(Some(local_data(&root))).unwrap();
        let app_dir = path.parent().unwrap();
        fs::write(app_dir, b"prior data").unwrap();
        assert!(matches!(
            load_from_local_app_data(Some(local_data(&root))),
            Err(StoreError::File(FileError::Io(_)))
        ));
        assert_eq!(fs::read(app_dir).unwrap(), b"prior data");
    }

    #[test]
    fn resolution_errors_are_preserved() {
        assert!(matches!(
            load_from_local_app_data(None),
            Err(StoreError::Path(SettingsPathError::MissingLocalAppData))
        ));
        assert!(matches!(
            save_to_local_app_data(Some(OsStr::new(r"C:relative")), &explicit_settings()),
            Err(StoreError::Path(SettingsPathError::InvalidLocalAppData))
        ));
    }

    #[test]
    fn malformed_file_is_retained_until_explicit_unicode_atomic_save() {
        let root = TestDir::new();
        let path = windows_path::resolve_local_app_data(Some(local_data(&root))).unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let malformed = b"{broken settings";
        fs::write(&path, malformed).unwrap();
        assert!(matches!(
            load_from_local_app_data(Some(local_data(&root))),
            Err(StoreError::File(FileError::Codec(crate::CodecError::Json(
                _
            ))))
        ));
        assert_eq!(fs::read(&path).unwrap(), malformed);

        let settings = explicit_settings();
        save_to_local_app_data(Some(local_data(&root)), &settings).unwrap();
        assert_eq!(
            load_from_local_app_data(Some(local_data(&root))).unwrap(),
            settings
        );
        assert_eq!(fs::read(&path).unwrap(), crate::encode(&settings).unwrap());
    }
}
