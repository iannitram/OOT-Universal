//! Pure Windows per-user settings path resolution.
//!
//! Resolution does not create directories or access the filesystem. Callers
//! choose when to pass the returned path to the explicit file codec.

use std::{env, ffi::OsStr, fmt, path::PathBuf};

const APPLICATION_DIRECTORY: &str = "OOT-Universal";
const SETTINGS_FILE: &str = "settings.json";

/// An invalid or unavailable Windows per-user settings base path.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsPathError {
    MissingLocalAppData,
    EmptyLocalAppData,
    InvalidLocalAppData,
}

impl fmt::Display for SettingsPathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingLocalAppData => f.write_str("LOCALAPPDATA is not set"),
            Self::EmptyLocalAppData => f.write_str("LOCALAPPDATA is empty"),
            Self::InvalidLocalAppData => {
                f.write_str("LOCALAPPDATA must be an absolute non-device Windows path")
            }
        }
    }
}

impl std::error::Error for SettingsPathError {}

/// Resolves the current user's settings path using `LOCALAPPDATA`.
///
/// This function only reads the environment and returns a path. It never
/// creates the application directory or writes settings.
pub fn resolve_current_user() -> Result<PathBuf, SettingsPathError> {
    resolve_local_app_data(env::var_os("LOCALAPPDATA").as_deref())
}

/// Resolves a settings path from an explicit `LOCALAPPDATA` value.
///
/// This input based form keeps validation deterministic in tests and callers
/// that already read configuration. Native Windows path and `OsStr` semantics
/// are preserved, including Unicode and spaces.
pub fn resolve_local_app_data(
    local_app_data: Option<&OsStr>,
) -> Result<PathBuf, SettingsPathError> {
    let value = local_app_data.ok_or(SettingsPathError::MissingLocalAppData)?;
    if value.is_empty() {
        return Err(SettingsPathError::EmptyLocalAppData);
    }

    let base = PathBuf::from(value);
    let mut components = base.components();
    let prefix = components.next();
    let root = components.next();
    let accepted_prefix = matches!(
        prefix,
        Some(std::path::Component::Prefix(prefix))
            if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::UNC(_, _))
    );
    if !accepted_prefix || !matches!(root, Some(std::path::Component::RootDir)) {
        return Err(SettingsPathError::InvalidLocalAppData);
    }

    Ok(base.join(APPLICATION_DIRECTORY).join(SETTINGS_FILE))
}
