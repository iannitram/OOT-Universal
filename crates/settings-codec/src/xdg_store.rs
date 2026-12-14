//! Linux XDG settings persistence using the bounded shared file store.

use crate::{file, xdg_path};
use file::FileError;
use oot_contracts::Settings;
use std::{ffi::OsStr, fmt, fs::DirBuilder, os::unix::fs::DirBuilderExt, path::Path};

/// Failure while resolving or accessing the Linux settings store.
#[derive(Debug)]
pub enum StoreError {
    Path(xdg_path::SettingsPathError),
    File(FileError),
}

impl fmt::Display for StoreError {
    // Delegates display formatting to the XDG path or file error variant.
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

impl From<xdg_path::SettingsPathError> for StoreError {
    // Converts an XDG path error into `StoreError::Path`.
    fn from(error: xdg_path::SettingsPathError) -> Self {
        Self::Path(error)
    }
}

impl From<FileError> for StoreError {
    // Converts a file codec/I/O error into `StoreError::File`.
    fn from(error: FileError) -> Self {
        Self::File(error)
    }
}

/// Loads settings using an explicit XDG_CONFIG_HOME/HOME snapshot.
pub fn load_from_config_home(
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<Settings, StoreError> {
    Ok(file::load_from_store(&xdg_path::resolve_config_home(
        xdg_config_home,
        home,
    )?)?)
}

/// Saves settings using an explicit XDG_CONFIG_HOME/HOME snapshot.
pub fn save_to_config_home(
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
    settings: &Settings,
) -> Result<(), StoreError> {
    save_at(
        &xdg_path::resolve_config_home(xdg_config_home, home)?,
        settings,
    )
}

/// Loads settings using the current process XDG_CONFIG_HOME and HOME values.
pub fn load_current_user() -> Result<Settings, StoreError> {
    Ok(file::load_from_store(&xdg_path::resolve_current_user()?)?)
}

/// Saves settings for the current process user.
pub fn save_current_user(settings: &Settings) -> Result<(), StoreError> {
    save_at(&xdg_path::resolve_current_user()?, settings)
}

/// Ensures the config directory exists with mode `0o700` and atomically writes `settings` at `path`.
fn save_at(path: &Path, settings: &Settings) -> Result<(), StoreError> {
    let parent = path.parent().expect("resolved settings path has a parent");
    // Create missing parent directories with private `0o700` permissions; existing dirs keep their mode.
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(FileError::Io)?;
    Ok(file::write_atomic(path, settings)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{file::FileError, CodecError};
    use oot_contracts::{FrameCap, Resolution, Upscaler};
    use std::{
        fs, io,
        num::NonZeroU32,
        path::{Path, PathBuf},
        sync::atomic::{AtomicUsize, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };

    static TEST_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "oot-xdg-settings-{}-{}-{sequence}",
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

    fn input(root: &Path) -> (&OsStr, Option<&OsStr>) {
        (root.as_os_str(), None)
    }

    #[test]
    fn absent_settings_returns_defaults_without_creating_config() {
        let root = TestDir::new();
        let (xdg, home) = input(&root.0);
        assert_eq!(
            load_from_config_home(Some(xdg), home).unwrap(),
            Settings::default()
        );
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
    }

    #[test]
    fn explicit_save_round_trips_at_fixed_path() {
        let root = TestDir::new();
        let (xdg, home) = input(&root.0);
        let value = explicit();
        save_to_config_home(Some(xdg), home, &value).unwrap();
        assert_eq!(load_from_config_home(Some(xdg), home).unwrap(), value);
        assert_eq!(
            fs::read(root.0.join("oot-universal/settings.json")).unwrap(),
            crate::encode(&value).unwrap()
        );
    }

    #[test]
    fn malformed_data_is_preserved_and_reported_as_codec_error() {
        let root = TestDir::new();
        let path = root.0.join("oot-universal/settings.json");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{broken").unwrap();
        let (xdg, home) = input(&root.0);
        assert!(matches!(
            load_from_config_home(Some(xdg), home),
            Err(StoreError::File(FileError::Codec(CodecError::Json(_))))
        ));
        assert_eq!(fs::read(path).unwrap(), b"{broken");
    }

    #[test]
    fn save_creates_private_directory_and_preserves_existing_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let root = TestDir::new();
        let directory = root.0.join("oot-universal");
        let xdg = Some(root.0.as_os_str());
        save_to_config_home(xdg, None, &Settings::default()).unwrap();
        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o077,
            0
        );

        fs::set_permissions(&directory, fs::Permissions::from_mode(0o750)).unwrap();
        save_to_config_home(xdg, None, &explicit()).unwrap();
        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o750
        );
    }

    #[test]
    fn non_directory_parent_is_a_typed_io_error() {
        let root = TestDir::new();
        fs::write(root.0.join("oot-universal"), b"file").unwrap();
        let (xdg, home) = input(&root.0);
        assert!(
            matches!(load_from_config_home(Some(xdg), home), Err(StoreError::File(FileError::Io(error))) if error.kind() == io::ErrorKind::NotADirectory)
        );
    }
}
