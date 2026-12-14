//! Pure Windows per-user settings path resolution.
//!
//! Resolution does not create directories or access the filesystem. Callers
//! choose when to pass the returned path to the explicit file codec.

use std::{
    env,
    ffi::OsStr,
    fmt,
    os::windows::ffi::OsStrExt,
    path::{Component, PathBuf, Prefix},
};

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
    // Formats a plain-language diagnostic for an unusable `LOCALAPPDATA` value.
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
    // Check UTF-16 code units for embedded NULs before parsing Windows path components.
    if value.encode_wide().any(|unit| unit == 0) {
        return Err(SettingsPathError::InvalidLocalAppData);
    }

    let base = PathBuf::from(value);
    let mut components = base.components();
    // Accept only drive-letter or non-empty UNC shares, rejecting verbatim/device prefixes.
    let accepted_prefix = match components.next() {
        Some(Component::Prefix(prefix)) => match prefix.kind() {
            Prefix::Disk(_) => true,
            Prefix::UNC(server, share) => !server.is_empty() && !share.is_empty(),
            _ => false,
        },
        _ => false,
    };
    if !accepted_prefix || !matches!(components.next(), Some(Component::RootDir)) {
        return Err(SettingsPathError::InvalidLocalAppData);
    }
    for component in components {
        let Component::Normal(name) = component else {
            return Err(SettingsPathError::InvalidLocalAppData);
        };
        if !valid_directory_name(name) {
            return Err(SettingsPathError::InvalidLocalAppData);
        }
    }

    Ok(base.join(APPLICATION_DIRECTORY).join(SETTINGS_FILE))
}

/// Validates a single Windows path component against illegal characters,
/// trailing dots/spaces, and reserved DOS device names.
fn valid_directory_name(name: &OsStr) -> bool {
    let name = name.to_string_lossy();
    if name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|ch| ch <= '\u{1f}' || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return false;
    }

    // Win32 also recognizes DOS devices when a file extension is present.
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ');
    let stem = stem.to_ascii_uppercase();
    if matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return false;
    }
    !stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}
