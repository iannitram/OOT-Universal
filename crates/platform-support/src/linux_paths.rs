// SPDX-License-Identifier: MIT
//! Linux and SteamOS XDG private save-root path resolution.
//!
//! Resolves the launcher-owned private save directory under
//! `$XDG_DATA_HOME/oot-universal/saves` or, when `XDG_DATA_HOME` is unset or
//! empty, `$HOME/.local/share/oot-universal/saves`.
//!
//! Both inputs are strictly validated: non-UTF-8 values, NUL bytes, relative
//! paths, filesystem roots, and `..` traversal components are rejected.

use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf};

/// Errors returned while resolving the Linux/SteamOS private save root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxSavePathError {
    /// Neither `XDG_DATA_HOME` nor `HOME` was set.
    MissingHome,
    /// `HOME` was set to an empty string.
    EmptyRoot,
    /// The supplied base directory is not UTF-8.
    NonUtf8,
    /// The supplied base directory contains a NUL byte.
    NulByte,
    /// The supplied base directory is relative rather than absolute.
    RelativeRoot,
    /// The supplied base directory is the filesystem root (`/`).
    FilesystemRoot,
    /// The supplied base directory contains a `..` traversal component.
    Traversal,
}

impl std::fmt::Display for LinuxSavePathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingHome => {
                f.write_str("neither XDG_DATA_HOME nor HOME is set for Linux save root resolution")
            }
            Self::EmptyRoot => f.write_str("Linux save base directory is empty"),
            Self::NonUtf8 => f.write_str("Linux save base directory is not valid UTF-8"),
            Self::NulByte => f.write_str("Linux save base directory contains a NUL byte"),
            Self::RelativeRoot => f.write_str("Linux save base directory must be absolute"),
            Self::FilesystemRoot => f.write_str(
                "Linux save base directory must name a directory below the filesystem root",
            ),
            Self::Traversal => f.write_str("Linux save base directory contains `..` traversal"),
        }
    }
}

impl std::error::Error for LinuxSavePathError {}

/// Resolve the Linux/SteamOS private save root from the current process
/// environment (`XDG_DATA_HOME` and `HOME`).
pub fn resolve_linux_save_root_from_env() -> Result<PathBuf, LinuxSavePathError> {
    let xdg = std::env::var_os("XDG_DATA_HOME");
    let home = std::env::var_os("HOME");
    resolve_linux_save_root(xdg.as_deref(), home.as_deref())
}

/// Resolve the Linux/SteamOS private save root from explicit `XDG_DATA_HOME`
/// and `HOME` values.
///
/// Follows the XDG Base Directory Specification: if `xdg_data_home` is `Some`
/// and non-empty, it is validated and `<xdg_data_home>/oot-universal/saves` is
/// returned. If `xdg_data_home` is `None` or empty, `home` is validated and
/// `<home>/.local/share/oot-universal/saves` is returned.
///
/// An invalid non-empty `xdg_data_home` (e.g., relative, non-UTF-8, or
/// containing `..`) returns an error immediately rather than falling back to
/// `home`.
pub fn resolve_linux_save_root(
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<PathBuf, LinuxSavePathError> {
    Ok(resolve_linux_data_home(xdg_data_home, home)?
        .join("oot-universal")
        .join("saves"))
}

/// Resolve the validated XDG data home (`XDG_DATA_HOME`, else
/// `$HOME/.local/share`) from explicit values, with the same rules as
/// [`resolve_linux_save_root`].
pub fn resolve_linux_data_home(
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<PathBuf, LinuxSavePathError> {
    if let Some(xdg) = xdg_data_home {
        if !xdg.is_empty() {
            return validate_linux_base_dir(xdg);
        }
    }

    let home = home.ok_or(LinuxSavePathError::MissingHome)?;
    let base = validate_linux_base_dir(home)?;
    Ok(base.join(".local").join("share"))
}

fn validate_linux_base_dir(raw: &OsStr) -> Result<PathBuf, LinuxSavePathError> {
    if raw.is_empty() {
        return Err(LinuxSavePathError::EmptyRoot);
    }
    if raw.as_encoded_bytes().contains(&0) {
        return Err(LinuxSavePathError::NulByte);
    }
    let text = raw.to_str().ok_or(LinuxSavePathError::NonUtf8)?;
    if !text.starts_with('/') {
        return Err(LinuxSavePathError::RelativeRoot);
    }
    let path = Path::new(text);
    if path
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return Err(LinuxSavePathError::Traversal);
    }
    if path.file_name().is_none() {
        return Err(LinuxSavePathError::FilesystemRoot);
    }
    Ok(path.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_xdg_data_home_when_set() {
        let resolved = resolve_linux_save_root(
            Some(OsStr::new("/home/example/.var/app/org.oot/data")),
            Some(OsStr::new("/home/example")),
        )
        .unwrap();
        assert_eq!(
            resolved,
            PathBuf::from("/home/example/.var/app/org.oot/data/oot-universal/saves")
        );
    }

    #[test]
    fn falls_back_to_home_local_share_when_xdg_unset_or_empty() {
        let unset = resolve_linux_save_root(None, Some(OsStr::new("/home/example"))).unwrap();
        assert_eq!(
            unset,
            PathBuf::from("/home/example/.local/share/oot-universal/saves")
        );

        let empty_xdg =
            resolve_linux_save_root(Some(OsStr::new("")), Some(OsStr::new("/home/example")))
                .unwrap();
        assert_eq!(
            empty_xdg,
            PathBuf::from("/home/example/.local/share/oot-universal/saves")
        );
    }

    #[test]
    fn normalizes_trailing_slashes() {
        let resolved =
            resolve_linux_save_root(Some(OsStr::new("/home/example/data/")), None).unwrap();
        assert_eq!(
            resolved,
            PathBuf::from("/home/example/data/oot-universal/saves")
        );
    }

    #[test]
    fn rejects_missing_or_empty_home_when_xdg_unset() {
        assert_eq!(
            resolve_linux_save_root(None, None),
            Err(LinuxSavePathError::MissingHome)
        );
        assert_eq!(
            resolve_linux_save_root(Some(OsStr::new("")), None),
            Err(LinuxSavePathError::MissingHome)
        );
        assert_eq!(
            resolve_linux_save_root(None, Some(OsStr::new(""))),
            Err(LinuxSavePathError::EmptyRoot)
        );
    }

    #[test]
    fn rejects_relative_paths_without_falling_back_to_home() {
        for rel in ["local/share", "./data", "../data", "."] {
            assert_eq!(
                resolve_linux_save_root(Some(OsStr::new(rel)), Some(OsStr::new("/home/example"))),
                Err(LinuxSavePathError::RelativeRoot),
                "expected RelativeRoot for {rel}"
            );
            assert_eq!(
                resolve_linux_save_root(None, Some(OsStr::new(rel))),
                Err(LinuxSavePathError::RelativeRoot),
                "expected RelativeRoot for home={rel}"
            );
        }
    }

    #[test]
    fn rejects_traversal_in_xdg_or_home() {
        for bad in ["/home/example/../other", "/home/example/..", "/.."] {
            assert_eq!(
                resolve_linux_save_root(Some(OsStr::new(bad)), Some(OsStr::new("/home/example"))),
                Err(LinuxSavePathError::Traversal),
                "expected Traversal for {bad}"
            );
            assert_eq!(
                resolve_linux_save_root(None, Some(OsStr::new(bad))),
                Err(LinuxSavePathError::Traversal),
                "expected Traversal for home={bad}"
            );
        }
    }

    #[test]
    fn rejects_filesystem_root() {
        for root in ["/", "//"] {
            assert_eq!(
                resolve_linux_save_root(Some(OsStr::new(root)), Some(OsStr::new("/home/example"))),
                Err(LinuxSavePathError::FilesystemRoot)
            );
            assert_eq!(
                resolve_linux_save_root(None, Some(OsStr::new(root))),
                Err(LinuxSavePathError::FilesystemRoot)
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_non_utf8_and_nul_bytes() {
        use std::os::unix::ffi::OsStrExt;

        let non_utf8 = OsStr::from_bytes(b"/home/example\xff/data");
        assert_eq!(
            resolve_linux_save_root(Some(non_utf8), Some(OsStr::new("/home/example"))),
            Err(LinuxSavePathError::NonUtf8)
        );
        assert_eq!(
            resolve_linux_save_root(None, Some(non_utf8)),
            Err(LinuxSavePathError::NonUtf8)
        );

        let with_nul = OsStr::from_bytes(b"/home/example\0/data");
        assert_eq!(
            resolve_linux_save_root(Some(with_nul), Some(OsStr::new("/home/example"))),
            Err(LinuxSavePathError::NulByte)
        );
        assert_eq!(
            resolve_linux_save_root(None, Some(with_nul)),
            Err(LinuxSavePathError::NulByte)
        );
    }
}
