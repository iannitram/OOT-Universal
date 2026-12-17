// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! iOS / iPadOS app-sandbox settings persistence using the bounded shared file store.
//!
//! Mirrors [`crate::macos_store`] with atomic write-and-rename, symlink refusal, bounded
//! reads (`MAX_SETTINGS_BYTES`), seamless v1 -> v2 `UpscalingConfig` migration via
//! [`crate::file`], and path-free `M10` diagnostics.

use crate::{file, ios_path, CodecError};
use file::FileError;
use oot_contracts::Settings;
use std::{
    env, fmt,
    fs::DirBuilder,
    path::{Path, PathBuf},
};

/// Failure while resolving or accessing the iOS settings store.
#[derive(Debug)]
pub enum StoreError {
    /// Path validation failed (path-free `M10` diagnostic).
    Path(CodecError),
    /// Bounded file codec or I/O failure.
    File(FileError),
}

impl fmt::Display for StoreError {
    /// Delegates display formatting to the path or file error variant.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(error) => error.fmt(f),
            Self::File(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for StoreError {
    /// Exposes the inner [`CodecError`] or [`FileError`].
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Path(error) => Some(error),
            Self::File(error) => Some(error),
        }
    }
}

impl From<CodecError> for StoreError {
    /// Converts an iOS settings path error into [`StoreError::Path`].
    fn from(error: CodecError) -> Self {
        Self::Path(error)
    }
}

impl From<FileError> for StoreError {
    /// Converts a file codec/I/O error into [`StoreError::File`].
    fn from(error: FileError) -> Self {
        Self::File(error)
    }
}

/// Bounded, atomic iOS settings store backed by
/// `<container_root>/Library/Application Support/OOT-Universal/settings.json`
/// (or a direct `IosContainerLayout::settings_dir`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IosSettingsStore {
    container_root: PathBuf,
}

impl IosSettingsStore {
    /// Creates a store rooted at an explicit iOS app-sandbox container directory.
    pub fn from_container_root(container_root: impl Into<PathBuf>) -> Self {
        Self {
            container_root: container_root.into(),
        }
    }

    /// Creates a store rooted at `OOT_IOS_CONTAINER_ROOT` (or `HOME` on iOS).
    pub fn from_current_container() -> Result<Self, StoreError> {
        let root = env::var_os(ios_path::IOS_CONTAINER_ROOT_ENV)
            .or_else(|| env::var_os("HOME"))
            .ok_or(CodecError::InvalidPath(
                "iOS container root environment variable is not set",
            ))?;
        let container_root = PathBuf::from(root);
        let _ = ios_path::ios_settings_path(&container_root)?;
        Ok(Self { container_root })
    }

    /// Resolves and validates the `settings.json` path beneath `container_root`.
    pub fn path(&self) -> Result<PathBuf, StoreError> {
        Ok(ios_path::ios_settings_path(&self.container_root)?)
    }

    /// Loads persisted settings (bounded by `MAX_SETTINGS_BYTES`, migrating v1 -> v2),
    /// or returns `Settings::default()` when absent.
    pub fn load(&self) -> Result<Settings, StoreError> {
        load_from_container(&self.container_root)
    }

    /// Atomically persists `settings`, creating missing parent directories with
    /// private permissions on Unix.
    pub fn save(&self, settings: &Settings) -> Result<(), StoreError> {
        save_to_container(&self.container_root, settings)
    }
}

/// Loads settings from `<container_root>/Library/Application Support/OOT-Universal/settings.json`,
/// returning `Settings::default()` when absent without creating directories.
pub fn load_from_container(container_root: &Path) -> Result<Settings, StoreError> {
    let path = ios_path::ios_settings_path(container_root)?;
    Ok(file::load_from_store(&path)?)
}

/// Atomically saves settings to `<container_root>/Library/Application Support/OOT-Universal/settings.json`.
pub fn save_to_container(container_root: &Path, settings: &Settings) -> Result<(), StoreError> {
    let path = ios_path::ios_settings_path(container_root)?;
    save_at(&path, settings)
}

/// Loads settings directly from a resolved `IosContainerLayout::settings_dir`.
pub fn load_from_settings_dir(settings_dir: &Path) -> Result<Settings, StoreError> {
    let path = ios_path::ios_settings_path_in_settings_dir(settings_dir)?;
    Ok(file::load_from_store(&path)?)
}

/// Atomically saves settings directly into a resolved `IosContainerLayout::settings_dir`.
pub fn save_to_settings_dir(settings_dir: &Path, settings: &Settings) -> Result<(), StoreError> {
    let path = ios_path::ios_settings_path_in_settings_dir(settings_dir)?;
    save_at(&path, settings)
}

/// Loads settings for the current iOS app container environment.
pub fn load_current_container() -> Result<Settings, StoreError> {
    let path = ios_path::resolve_current_container()?;
    Ok(file::load_from_store(&path)?)
}

/// Saves settings for the current iOS app container environment.
pub fn save_current_container(settings: &Settings) -> Result<(), StoreError> {
    let path = ios_path::resolve_current_container()?;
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
