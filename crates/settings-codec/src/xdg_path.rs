//! Linux XDG config path resolution without filesystem side effects.

use std::{
    env,
    ffi::OsStr,
    fmt,
    path::{Path, PathBuf},
};

const APPLICATION_DIRECTORY: &str = "oot-universal";
const SETTINGS_FILE: &str = "settings.json";

/// Invalid or unavailable inputs for resolving the user's XDG config root.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsPathError {
    MissingHome,
    InvalidHome,
    InvalidConfigHome,
}

impl fmt::Display for SettingsPathError {
    // Formats a plain-language diagnostic for invalid XDG config or home variables.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingHome => f.write_str("HOME is not set for XDG config fallback"),
            Self::InvalidHome => f.write_str("HOME must be a nonempty absolute path"),
            Self::InvalidConfigHome => f.write_str("XDG config home must be a valid absolute path"),
        }
    }
}

impl std::error::Error for SettingsPathError {}

/// Resolves the current user's settings path from XDG_CONFIG_HOME and HOME.
///
/// An absent, empty, or relative XDG_CONFIG_HOME selects `$HOME/.config`.
pub fn resolve_current_user() -> Result<PathBuf, SettingsPathError> {
    resolve_config_home(
        env::var_os("XDG_CONFIG_HOME").as_deref(),
        env::var_os("HOME").as_deref(),
    )
}

/// Resolves an explicit environment snapshot, without reading or mutating it.
/// Native `OsStr` path semantics are preserved.
pub fn resolve_config_home(
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<PathBuf, SettingsPathError> {
    let xdg_path = xdg_config_home.map(Path::new);
    // Reject embedded NUL bytes in whichever base directory (XDG_CONFIG_HOME or HOME) is used.
    let base = match xdg_path {
        Some(path) if path.is_absolute() => {
            if path.as_os_str().as_encoded_bytes().contains(&0) {
                return Err(SettingsPathError::InvalidConfigHome);
            }
            path.to_path_buf()
        }
        _ => {
            let home = Path::new(home.ok_or(SettingsPathError::MissingHome)?);
            if !home.is_absolute() || home.as_os_str().as_encoded_bytes().contains(&0) {
                return Err(SettingsPathError::InvalidHome);
            }
            home.join(".config")
        }
    };
    Ok(base.join(APPLICATION_DIRECTORY).join(SETTINGS_FILE))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn uses_absolute_xdg_config_home() {
        assert_eq!(
            resolve_config_home(Some(OsStr::new("/tmp/config")), None).unwrap(),
            Path::new("/tmp/config/oot-universal/settings.json")
        );
    }

    #[test]
    fn falls_back_to_home_config_for_missing_empty_and_relative_xdg_values() {
        for value in [None, Some(OsStr::new("")), Some(OsStr::new("relative"))] {
            assert_eq!(
                resolve_config_home(value, Some(OsStr::new("/home/example"))).unwrap(),
                Path::new("/home/example/.config/oot-universal/settings.json")
            );
        }
    }

    #[test]
    fn preserves_absolute_paths_with_parent_components() {
        assert_eq!(
            resolve_config_home(Some(OsStr::new("/tmp/../config")), None).unwrap(),
            Path::new("/tmp/../config/oot-universal/settings.json")
        );
    }

    #[test]
    fn reports_invalid_absolute_roots_and_missing_or_invalid_home() {
        assert_eq!(
            resolve_config_home(Some(OsStr::new("/tmp/invalid\0config")), None),
            Err(SettingsPathError::InvalidConfigHome)
        );
        assert_eq!(
            resolve_config_home(None, None),
            Err(SettingsPathError::MissingHome)
        );
        assert_eq!(
            resolve_config_home(None, Some(OsStr::new("relative"))),
            Err(SettingsPathError::InvalidHome)
        );
    }
}
