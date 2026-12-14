//! Pure Android app-private settings path resolution.
//!
//! The Android framework supplies `Context.getFilesDir()` to the caller. This
//! module intentionally accepts that path as a value so it has no framework
//! dependency and can be tested on a desktop host.

use std::{
    fmt,
    path::{Component, Path, PathBuf},
};

const APPLICATION_DIRECTORY: &str = "oot-universal";
const SETTINGS_FILE: &str = "settings.json";

/// An invalid Android `Context.getFilesDir()` path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsPathError {
    EmptyRoot,
    RelativeRoot,
    FilesystemRoot,
    UnsupportedPrefix,
    Traversal,
    NulByte,
}

impl fmt::Display for SettingsPathError {
    // Formats a plain-language diagnostic for an invalid Android files root.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyRoot => f.write_str("Android files directory is empty"),
            Self::RelativeRoot => f.write_str("Android files directory must be absolute"),
            Self::FilesystemRoot => f.write_str(
                "Android files directory must name a directory below the filesystem root",
            ),
            Self::UnsupportedPrefix => {
                f.write_str("Android files directory uses an unsupported path prefix")
            }
            Self::Traversal => f.write_str("Android files directory contains traversal"),
            Self::NulByte => f.write_str("Android files directory contains a NUL byte"),
        }
    }
}

impl std::error::Error for SettingsPathError {}

/// Resolves the fixed settings file beneath Android's private files directory.
pub fn resolve_files_dir(files_dir: &Path) -> Result<PathBuf, SettingsPathError> {
    if files_dir.as_os_str().is_empty() {
        return Err(SettingsPathError::EmptyRoot);
    }
    // Check raw encoded bytes for embedded NULs before any OS path handling.
    if files_dir.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(SettingsPathError::NulByte);
    }
    if !files_dir.is_absolute() {
        return Err(SettingsPathError::RelativeRoot);
    }
    if files_dir
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(SettingsPathError::Traversal);
    }
    // When running tests on Windows, allow only drive-letter disk prefixes (reject UNC/device).
    if let Some(Component::Prefix(prefix)) = files_dir.components().next() {
        if !matches!(prefix.kind(), std::path::Prefix::Disk(_)) {
            return Err(SettingsPathError::UnsupportedPrefix);
        }
    }
    if files_dir.file_name().is_none() {
        return Err(SettingsPathError::FilesystemRoot);
    }
    Ok(files_dir.join(APPLICATION_DIRECTORY).join(SETTINGS_FILE))
}

#[cfg(test)]
mod tests {
    use super::{resolve_files_dir, SettingsPathError};
    use std::path::Path;

    #[test]
    fn appends_fixed_settings_path() {
        let root = if cfg!(windows) {
            Path::new("C:/data/user/0/example.app/files")
        } else {
            Path::new("/data/user/0/example.app/files")
        };
        assert_eq!(
            resolve_files_dir(root).unwrap(),
            root.join("oot-universal/settings.json")
        );
    }

    #[test]
    fn rejects_invalid_roots() {
        assert_eq!(
            resolve_files_dir(Path::new("")),
            Err(SettingsPathError::EmptyRoot)
        );
        assert_eq!(
            resolve_files_dir(Path::new("data/app/files")),
            Err(SettingsPathError::RelativeRoot)
        );
        let root = if cfg!(windows) { "C:/" } else { "/" };
        assert_eq!(
            resolve_files_dir(&Path::new(root).join("data/../shared")),
            Err(SettingsPathError::Traversal)
        );
        assert_eq!(
            resolve_files_dir(Path::new(root)),
            Err(SettingsPathError::FilesystemRoot)
        );
        assert_eq!(
            resolve_files_dir(&Path::new(root).join("files\0")),
            Err(SettingsPathError::NulByte)
        );
    }

    #[cfg(unix)]
    #[test]
    fn preserves_non_utf8_root() {
        use std::os::unix::ffi::OsStrExt;
        let root = Path::new(std::ffi::OsStr::from_bytes(b"/data/app\xff/files"));
        assert_eq!(
            resolve_files_dir(root).unwrap().as_os_str().as_bytes(),
            b"/data/app\xff/files/oot-universal/settings.json"
        );
    }
}
