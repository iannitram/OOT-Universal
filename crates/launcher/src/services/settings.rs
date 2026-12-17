//! Settings persistence and runtime invocation service (E3).
//!
//! Loads settings on start, atomically persists updates on Apply via
//! `oot-settings-codec`, and regenerates [`RuntimeInvocation`] with
//! `RELINK_NO_UPDATE_CHECK=1` (provisional R11).

#[cfg(any(target_os = "linux", windows))]
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use oot_contracts::relink_invocation::{InvocationError, RuntimeInvocation};
use oot_contracts::{
    LaunchConfigError, RuntimeLaunchConfig, Settings, SettingsError, TargetProfile,
};
use oot_settings_codec::android_store;
use oot_settings_codec::file::{self, FileError};
use oot_settings_codec::macos_store;
#[cfg(windows)]
use oot_settings_codec::windows_store;
#[cfg(target_os = "linux")]
use oot_settings_codec::xdg_store;

use crate::AppEffect;

/// Storage target for [`SettingsService`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SettingsStore {
    /// Explicit `settings.json` path persisted via `oot_settings_codec::file`.
    File(PathBuf),
    /// Android `Context.getFilesDir()` root persisted via `oot_settings_codec::android_store`.
    AndroidFilesDir(PathBuf),
    /// macOS `HOME` root persisted at `<home>/Library/Application Support/OOT-Universal/settings.json`
    /// via `oot_settings_codec::macos_store`.
    MacosAppSupport(PathBuf),
    /// Linux XDG config directory persisted via `oot_settings_codec::xdg_store`.
    #[cfg(target_os = "linux")]
    XdgConfig {
        xdg_config_home: Option<OsString>,
        home: Option<OsString>,
    },
    /// Current user's Linux XDG config store.
    #[cfg(target_os = "linux")]
    LinuxCurrentUser,
    /// Explicit Windows Local AppData store.
    #[cfg(windows)]
    WindowsLocalAppData(Option<OsString>),
    /// Current user's Windows Local AppData store.
    #[cfg(windows)]
    WindowsCurrentUser,
}

impl SettingsStore {
    /// Returns the default host [`SettingsStore`] when the platform environment is configured.
    ///
    /// On macOS, defaults to [`SettingsStore::MacosAppSupport`] when `HOME` is set.
    /// On Android, defaults to [`SettingsStore::AndroidFilesDir`] when `OOT_ANDROID_FILES_DIR` is set.
    pub fn default_for_host() -> Option<Self> {
        #[cfg(target_os = "macos")]
        {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|home| Self::MacosAppSupport(PathBuf::from(home)))
        }
        #[cfg(target_os = "android")]
        {
            std::env::var_os("OOT_ANDROID_FILES_DIR")
                .filter(|v| !v.is_empty())
                .map(|dir| Self::AndroidFilesDir(PathBuf::from(dir)))
        }
        #[cfg(target_os = "linux")]
        {
            Some(Self::LinuxCurrentUser)
        }
        #[cfg(windows)]
        {
            Some(Self::WindowsCurrentUser)
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "android",
            windows
        )))]
        {
            // TODO(remaining: M17 / U02 / U11): Add `SettingsStore::IosAppContainer(PathBuf)`
            // backed by `oot_settings_codec::ios_store` and return it on `target_os = "ios"`
            // pointing to `<AppContainer>/Library/Application Support/OOT-Universal/settings.json`.
            // Contract: validate symlink-free ancestors, use atomic write-and-rename, redact
            // host paths (`M10`) on errors, and keep `#[cfg(...)]` arms warning-free on Linux.
            None
        }
    }
}

/// Errors returned by [`SettingsService`].
#[derive(Debug)]
pub enum SettingsServiceError {
    File(FileError),
    Android(android_store::StoreError),
    Macos(macos_store::StoreError),
    #[cfg(target_os = "linux")]
    Xdg(xdg_store::StoreError),
    #[cfg(windows)]
    Windows(windows_store::StoreError),
    Settings(SettingsError),
    LaunchConfig(LaunchConfigError),
    Invocation(InvocationError),
    Io(io::Error),
}

impl fmt::Display for SettingsServiceError {
    /// Delegates formatting to the underlying settings store, launch config, or I/O error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(error) => error.fmt(f),
            Self::Android(error) => error.fmt(f),
            Self::Macos(error) => error.fmt(f),
            #[cfg(target_os = "linux")]
            Self::Xdg(error) => error.fmt(f),
            #[cfg(windows)]
            Self::Windows(error) => error.fmt(f),
            Self::Settings(error) => error.fmt(f),
            Self::LaunchConfig(error) => error.fmt(f),
            Self::Invocation(error) => error.fmt(f),
            Self::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SettingsServiceError {
    /// Returns the underlying error source for error-chain inspection.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::File(error) => Some(error),
            Self::Android(error) => Some(error),
            Self::Macos(error) => Some(error),
            #[cfg(target_os = "linux")]
            Self::Xdg(error) => Some(error),
            #[cfg(windows)]
            Self::Windows(error) => Some(error),
            Self::Settings(error) => Some(error),
            Self::LaunchConfig(error) => Some(error),
            Self::Invocation(error) => Some(error),
            Self::Io(error) => Some(error),
        }
    }
}

impl From<FileError> for SettingsServiceError {
    /// Wraps a file-codec error into [`SettingsServiceError::File`].
    fn from(error: FileError) -> Self {
        Self::File(error)
    }
}

impl From<android_store::StoreError> for SettingsServiceError {
    /// Wraps an Android settings-store error into [`SettingsServiceError::Android`].
    fn from(error: android_store::StoreError) -> Self {
        Self::Android(error)
    }
}

impl From<macos_store::StoreError> for SettingsServiceError {
    /// Wraps a macOS Application Support settings-store error into [`SettingsServiceError::Macos`].
    fn from(error: macos_store::StoreError) -> Self {
        Self::Macos(error)
    }
}

#[cfg(target_os = "linux")]
impl From<xdg_store::StoreError> for SettingsServiceError {
    /// Wraps a Linux XDG settings-store error into [`SettingsServiceError::Xdg`].
    fn from(error: xdg_store::StoreError) -> Self {
        Self::Xdg(error)
    }
}

#[cfg(windows)]
impl From<windows_store::StoreError> for SettingsServiceError {
    /// Wraps a Windows Local AppData settings-store error into [`SettingsServiceError::Windows`].
    fn from(error: windows_store::StoreError) -> Self {
        Self::Windows(error)
    }
}

impl From<SettingsError> for SettingsServiceError {
    /// Wraps a settings contract validation error into [`SettingsServiceError::Settings`].
    fn from(error: SettingsError) -> Self {
        Self::Settings(error)
    }
}

impl From<LaunchConfigError> for SettingsServiceError {
    /// Wraps a launch-config validation error into [`SettingsServiceError::LaunchConfig`].
    fn from(error: LaunchConfigError) -> Self {
        Self::LaunchConfig(error)
    }
}

impl From<InvocationError> for SettingsServiceError {
    /// Wraps a runtime invocation build error into [`SettingsServiceError::Invocation`].
    fn from(error: InvocationError) -> Self {
        Self::Invocation(error)
    }
}

impl From<io::Error> for SettingsServiceError {
    /// Wraps an I/O error into [`SettingsServiceError::Io`].
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Loads settings on start, persists on Apply, and regenerates [`RuntimeInvocation`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettingsService {
    store: SettingsStore,
    executable: PathBuf,
    user_dir: PathBuf,
    current: Settings,
    invocation: RuntimeInvocation,
}

impl SettingsService {
    /// Loads settings from `store` and builds the initial [`RuntimeInvocation`]
    /// with `RELINK_NO_UPDATE_CHECK=1` (provisional R11).
    pub fn start(
        store: SettingsStore,
        executable: PathBuf,
        user_dir: PathBuf,
    ) -> Result<Self, SettingsServiceError> {
        let current = load_from_store(&store)?;
        let invocation = build_invocation(&current, &executable, &user_dir)?;
        Ok(Self {
            store,
            executable,
            user_dir,
            current,
            invocation,
        })
    }

    /// Returns the most recently persisted [`Settings`] value.
    pub const fn current(&self) -> Settings {
        self.current
    }

    /// Returns the [`RuntimeInvocation`] derived from [`Self::current`].
    pub const fn invocation(&self) -> &RuntimeInvocation {
        &self.invocation
    }

    /// Returns the backing [`SettingsStore`] configured for this service.
    pub const fn store(&self) -> &SettingsStore {
        &self.store
    }

    /// Reloads settings from the store and updates the cached invocation.
    pub fn reload(&mut self) -> Result<Settings, SettingsServiceError> {
        let loaded = load_from_store(&self.store)?;
        let invocation = build_invocation(&loaded, &self.executable, &self.user_dir)?;
        self.current = loaded;
        self.invocation = invocation;
        Ok(self.current)
    }

    /// Returns the typed [`RuntimeLaunchConfig`] derived from [`Self::current`].
    pub fn launch_config(&self) -> Result<RuntimeLaunchConfig, SettingsServiceError> {
        Ok(RuntimeLaunchConfig::from_settings(&self.current)?)
    }

    /// Atomically persists `settings` via `oot-settings-codec` and regenerates
    /// [`RuntimeInvocation`] with `RELINK_NO_UPDATE_CHECK=1` (provisional R11)
    /// and U13 upscaling / frame-pacing environment bindings.
    pub fn apply(&mut self, settings: Settings) -> Result<RuntimeInvocation, SettingsServiceError> {
        // Validate invocation before mutating persistence or in-memory state.
        let invocation = build_invocation(&settings, &self.executable, &self.user_dir)?;
        save_to_store(&self.store, &settings)?;
        self.current = settings;
        self.invocation = invocation.clone();
        Ok(invocation)
    }

    /// Validates `settings` against `target` (rejecting incompatible platform upscalers),
    /// then atomically persists and regenerates [`RuntimeInvocation`].
    pub fn apply_for_target(
        &mut self,
        settings: Settings,
        target: TargetProfile,
    ) -> Result<RuntimeInvocation, SettingsServiceError> {
        settings.validate_for_target(target)?;
        self.apply(settings)
    }

    /// Executes [`AppEffect::ApplySettings`] when emitted by [`crate::App`].
    pub fn handle_effect(
        &mut self,
        effect: AppEffect,
    ) -> Result<Option<RuntimeInvocation>, SettingsServiceError> {
        match effect {
            AppEffect::ApplySettings(settings) => self.apply(settings).map(Some),
            _ => Ok(None),
        }
    }
}

/// Builds a validated [`RuntimeInvocation`] from `settings`, `executable`, and `user_dir`.
fn build_invocation(
    settings: &Settings,
    executable: &Path,
    user_dir: &Path,
) -> Result<RuntimeInvocation, SettingsServiceError> {
    // Propagates base R10 settings plus U13 FSR-Vulkan / MetalFX and frame-pacing bindings
    // while keeping `RELINK_NO_UPDATE_CHECK=1` (`R11`) and `M10` path validation intact.
    let config = RuntimeLaunchConfig::from_settings(settings)?;
    Ok(RuntimeInvocation::new(&config, executable, user_dir)?)
}

/// Loads [`Settings`] from the configured backend, defaulting when no settings file exists yet.
fn load_from_store(store: &SettingsStore) -> Result<Settings, SettingsServiceError> {
    match store {
        SettingsStore::File(path) => load_file_or_default(path),
        SettingsStore::AndroidFilesDir(dir) => Ok(android_store::load_from_files_dir(dir)?),
        SettingsStore::MacosAppSupport(home) => Ok(macos_store::load_from_home(home)?),
        #[cfg(target_os = "linux")]
        SettingsStore::XdgConfig {
            xdg_config_home,
            home,
        } => Ok(xdg_store::load_from_config_home(
            xdg_config_home.as_deref(),
            home.as_deref(),
        )?),
        #[cfg(target_os = "linux")]
        SettingsStore::LinuxCurrentUser => Ok(xdg_store::load_current_user()?),
        #[cfg(windows)]
        SettingsStore::WindowsLocalAppData(local_app_data) => Ok(
            windows_store::load_from_local_app_data(local_app_data.as_deref())?,
        ),
        #[cfg(windows)]
        SettingsStore::WindowsCurrentUser => Ok(windows_store::load_current_user()?),
    }
}

/// Persists [`Settings`] atomically to the configured backend after verifying file paths are symlink-free.
fn save_to_store(store: &SettingsStore, settings: &Settings) -> Result<(), SettingsServiceError> {
    match store {
        SettingsStore::File(path) => {
            ensure_no_symlink_in_path_or_ancestors(path)?;
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                fs::create_dir_all(parent)?;
            }
            Ok(file::write_atomic(path, settings)?)
        }
        SettingsStore::AndroidFilesDir(dir) => Ok(android_store::save_to_files_dir(dir, settings)?),
        SettingsStore::MacosAppSupport(home) => Ok(macos_store::save_to_home(home, settings)?),
        #[cfg(target_os = "linux")]
        SettingsStore::XdgConfig {
            xdg_config_home,
            home,
        } => Ok(xdg_store::save_to_config_home(
            xdg_config_home.as_deref(),
            home.as_deref(),
            settings,
        )?),
        #[cfg(target_os = "linux")]
        SettingsStore::LinuxCurrentUser => Ok(xdg_store::save_current_user(settings)?),
        #[cfg(windows)]
        SettingsStore::WindowsLocalAppData(local_app_data) => Ok(
            windows_store::save_to_local_app_data(local_app_data.as_deref(), settings)?,
        ),
        #[cfg(windows)]
        SettingsStore::WindowsCurrentUser => Ok(windows_store::save_current_user(settings)?),
    }
}

/// Reads `path` via `oot-settings-codec` after rejecting symlinks, or returns `Settings::default()` if absent.
fn load_file_or_default(path: &Path) -> Result<Settings, SettingsServiceError> {
    ensure_no_symlink_in_path_or_ancestors(path)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(SettingsServiceError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "settings file path must not be a symlink",
            )));
        }
        Ok(_) => return Ok(file::read(path)?),
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(SettingsServiceError::Io(err)),
    }
    Ok(Settings::default())
}

/// Refuses any symlink at `path` or along its existing ancestor directories and ensures ancestors are directories.
fn ensure_no_symlink_in_path_or_ancestors(path: &Path) -> Result<(), SettingsServiceError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(SettingsServiceError::Io(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "settings file path must not be a symlink",
            )));
        }
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(SettingsServiceError::Io(err)),
    }
    for ancestor in path.ancestors().skip(1) {
        if ancestor.as_os_str().is_empty() {
            break;
        }
        match fs::symlink_metadata(ancestor) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(SettingsServiceError::Io(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "settings parent ancestor must not be a symlink",
                )));
            }
            Ok(meta) if meta.is_dir() => continue,
            Ok(_) => {
                return Err(SettingsServiceError::Io(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    "settings parent is not a directory",
                )));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(SettingsServiceError::Io(err)),
        }
    }
    Ok(())
}
