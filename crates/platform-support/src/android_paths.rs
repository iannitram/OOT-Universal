// SPDX-License-Identifier: MIT
//! Fixed app-private storage for the synthetic Android build probe.
//!
//! The platform adapter supplies `Context.getNoBackupFilesDir()` as the root.
//! This module stays independent of Android framework bindings so callers and
//! tests can use an ordinary path value. The returned build root is shared by
//! staging directories and published generations, which remain siblings for
//! same-filesystem rename publication.

use std::path::{Component, Path, PathBuf};

/// Errors in a platform-supplied Android app-private root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidBuildPathError {
    EmptyRoot,
    RelativeRoot,
    Traversal,
    NulByte,
}

impl std::fmt::Display for AndroidBuildPathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EmptyRoot => f.write_str("Android private storage root is empty"),
            Self::RelativeRoot => f.write_str("Android private storage root must be absolute"),
            Self::Traversal => f.write_str("Android private storage root contains traversal"),
            Self::NulByte => f.write_str("Android private storage root contains a NUL byte"),
        }
    }
}

impl std::error::Error for AndroidBuildPathError {}

/// Resolve the fixed private root used as the synthetic build's `output_root`.
///
/// `no_backup_files_dir` must be the absolute path returned by Android's
/// `Context.getNoBackupFilesDir()`. No package name, URI, or caller-selected
/// directory is interpreted. The resulting path is suitable as the output
/// root passed to the existing staging-and-generation publisher.
pub fn resolve_android_build_root(
    no_backup_files_dir: &Path,
) -> Result<PathBuf, AndroidBuildPathError> {
    if no_backup_files_dir.as_os_str().is_empty() {
        return Err(AndroidBuildPathError::EmptyRoot);
    }
    if no_backup_files_dir
        .as_os_str()
        .to_string_lossy()
        .contains('\0')
    {
        return Err(AndroidBuildPathError::NulByte);
    }
    if !no_backup_files_dir.is_absolute() {
        return Err(AndroidBuildPathError::RelativeRoot);
    }
    if no_backup_files_dir
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(AndroidBuildPathError::Traversal);
    }

    Ok(no_backup_files_dir
        .join("oot-universal")
        .join("synthetic-build"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn appends_one_fixed_root_without_changing_the_platform_prefix() {
        let root = Path::new("/data/user/0/example.app/no_backup");
        let build = resolve_android_build_root(root).unwrap();
        assert_eq!(build, root.join("oot-universal").join("synthetic-build"));
        let staging = build.join("staging-123");
        let generation = build.join("generation-123");
        assert_eq!(staging.parent(), generation.parent());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_empty_relative_and_traversing_roots() {
        assert_eq!(
            resolve_android_build_root(Path::new("")),
            Err(AndroidBuildPathError::EmptyRoot)
        );
        assert_eq!(
            resolve_android_build_root(Path::new("data/user/0/app/no_backup")),
            Err(AndroidBuildPathError::RelativeRoot)
        );
        assert_eq!(
            resolve_android_build_root(Path::new("/data/user/0/../shared")),
            Err(AndroidBuildPathError::Traversal)
        );
    }

    #[cfg(windows)]
    #[test]
    fn rejects_empty_relative_and_traversing_roots_on_windows() {
        assert_eq!(
            resolve_android_build_root(Path::new("")),
            Err(AndroidBuildPathError::EmptyRoot)
        );
        assert_eq!(
            resolve_android_build_root(Path::new(r"data\user\0\app\no_backup")),
            Err(AndroidBuildPathError::RelativeRoot)
        );
        assert_eq!(
            resolve_android_build_root(Path::new(r"C:\data\user\0\..\shared")),
            Err(AndroidBuildPathError::Traversal)
        );
    }

    #[cfg(windows)]
    #[test]
    fn windows_host_paths_keep_their_os_native_prefix() {
        let root = Path::new(r"C:\Users\Example\AppData\Local\NoBackup");
        let result = resolve_android_build_root(root).unwrap();
        assert_eq!(result, root.join("oot-universal").join("synthetic-build"));
        assert_eq!(result.components().next(), root.components().next());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_nul_in_unix_os_string() {
        use std::os::unix::ffi::OsStrExt;
        let root = Path::new(std::ffi::OsStr::from_bytes(b"/data/app\0tail"));
        assert_eq!(
            resolve_android_build_root(root),
            Err(AndroidBuildPathError::NulByte)
        );
    }
}
