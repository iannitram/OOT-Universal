// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! macOS Application Support settings persistence using the bounded shared file store.

use crate::{file, macos_path, CodecError};
use file::FileError;
use oot_contracts::Settings;
use std::{
    env, fmt,
    fs::DirBuilder,
    path::{Path, PathBuf},
};

/// Failure while resolving or accessing the macOS settings store.
#[derive(Debug)]
pub enum StoreError {
    Path(CodecError),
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
    // Exposes the inner `CodecError` or `FileError`.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Path(error) => Some(error),
            Self::File(error) => Some(error),
        }
    }
}

impl From<CodecError> for StoreError {
    // Converts a macOS settings path error into `StoreError::Path`.
    fn from(error: CodecError) -> Self {
        Self::Path(error)
    }
}

impl From<FileError> for StoreError {
    // Converts a file codec/I/O error into `StoreError::File`.
    fn from(error: FileError) -> Self {
        Self::File(error)
    }
}

/// Bounded, atomic macOS settings store backed by
/// `<home>/Library/Application Support/OOT-Universal/settings.json`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MacosSettingsStore {
    home: PathBuf,
}

impl MacosSettingsStore {
    /// Creates a store rooted at an explicit home directory.
    pub fn from_home(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    /// Creates a store rooted at the current process `HOME` directory.
    pub fn from_current_user() -> Result<Self, StoreError> {
        let home = env::var_os("HOME").ok_or(CodecError::InvalidPath("HOME is not set"))?;
        let home = PathBuf::from(home);
        // Validate eagerly so invalid HOME values fail immediately.
        let _ = macos_path::macos_settings_path(&home)?;
        Ok(Self { home })
    }

    /// Resolves and validates the `settings.json` path beneath `home`.
    pub fn path(&self) -> Result<PathBuf, StoreError> {
        Ok(macos_path::macos_settings_path(&self.home)?)
    }

    /// Loads persisted settings (bounded by `MAX_SETTINGS_BYTES`), or returns
    /// `Settings::default()` when absent.
    pub fn load(&self) -> Result<Settings, StoreError> {
        load_from_home(&self.home)
    }

    /// Atomically persists `settings`, creating missing parent directories with
    /// private permissions on Unix.
    pub fn save(&self, settings: &Settings) -> Result<(), StoreError> {
        save_to_home(&self.home, settings)
    }
}

/// Loads settings from `<home>/Library/Application Support/OOT-Universal/settings.json`,
/// returning `Settings::default()` when absent without creating directories.
pub fn load_from_home(home: &Path) -> Result<Settings, StoreError> {
    let path = macos_path::macos_settings_path(home)?;
    Ok(file::load_from_store(&path)?)
}

/// Atomically saves settings to `<home>/Library/Application Support/OOT-Universal/settings.json`.
pub fn save_to_home(home: &Path, settings: &Settings) -> Result<(), StoreError> {
    let path = macos_path::macos_settings_path(home)?;
    save_at(&path, settings)
}

/// Loads settings for the current process `HOME`.
pub fn load_current_user() -> Result<Settings, StoreError> {
    let path = macos_path::resolve_current_user()?;
    Ok(file::load_from_store(&path)?)
}

/// Saves settings for the current process `HOME`.
pub fn save_current_user(settings: &Settings) -> Result<(), StoreError> {
    let path = macos_path::resolve_current_user()?;
    save_at(&path, settings)
}

/// Ensures the parent directory exists (with mode `0o700` on Unix) and atomically writes `settings`.
fn save_at(path: &Path, settings: &Settings) -> Result<(), StoreError> {
    let parent = path.parent().expect("resolved settings path has a parent");
    let mut builder = DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(parent).map_err(FileError::Io)?;
    Ok(file::write_atomic(path, settings)?)
}
