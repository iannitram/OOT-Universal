// SPDX-License-Identifier: GPL-3.0-only
//! Canonical cross-platform app directories, section-safe `settings.ini` bridge,
//! and `R14`/`M19` staged save backup + fleet drift guard backed by
//! `oot-platform-support` (`Wave 28.1` / `#479`).
//!
//! All `oot_platform_support::*` usage is gated to the four active 1.0 platforms
//! (`linux`, `macos`, `android`, `windows`) with clean fallback stubs elsewhere
//! so Apple cross-check targets (`aarch64-apple-ios`, `aarch64-apple-ios-sim`)
//! compile with zero warnings.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fmt;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use oot_contracts::{
    FrameCap, FramePacingMode, Resolution, Settings, Upscaler, UpscalerMode, UpscalerQuality,
    UpscalingConfig, MAX_UPSCALER_SHARPNESS, SETTINGS_SCHEMA_VERSION,
};

/// Canonical application slug passed to `app_dirs::AppIds::new`.
pub const APP_SLUG: &str = "oot-universal";

/// Canonical macOS Application Support folder name.
pub const MAC_APP_FOLDER: &str = "OOT-Universal";

/// Environment variable overriding the platform data directory.
pub const ENV_OOT_DATA_DIR: &str = "OOT_DATA_DIR";

/// Environment variable enforcing offline/no-update-check mode (`R11`).
pub const ENV_RELINK_NO_UPDATE_CHECK: &str = "RELINK_NO_UPDATE_CHECK";

/// Required value for [`ENV_RELINK_NO_UPDATE_CHECK`] (`R11`).
pub const RELINK_NO_UPDATE_CHECK_VALUE: &str = "1";

/// INI key for `Settings::resolution`.
pub const INI_KEY_RESOLUTION: &str = "display.resolution";

/// INI key for `Settings::frame_cap`.
pub const INI_KEY_FRAME_CAP: &str = "display.frame_cap";

/// INI key for `UpscalingConfig::frame_pacing`.
pub const INI_KEY_FRAME_PACING: &str = "display.frame_pacing";

/// INI key for `UpscalingConfig::mode`.
pub const INI_KEY_UPSCALER_MODE: &str = "upscaler.mode";

/// INI key for `UpscalingConfig::quality`.
pub const INI_KEY_UPSCALER_QUALITY: &str = "upscaler.quality";

/// INI key for `UpscalingConfig::sharpness`.
pub const INI_KEY_UPSCALER_SHARPNESS: &str = "upscaler.sharpness";

/// Environment variable mapped to `display.frame_pacing`.
pub const ENV_RX_VK_FRAME_PACING: &str = "RX_VK_FRAME_PACING";

/// Environment variable mapped to `upscaler.mode`.
pub const ENV_RX_VK_UPSCALE: &str = "RX_VK_UPSCALE";

/// Environment variable mapped to `upscaler.quality`.
pub const ENV_RX_VK_FSR_QUALITY: &str = "RX_VK_FSR_QUALITY";

/// Environment variable mapped to `upscaler.sharpness`.
pub const ENV_RX_VK_FSR_SHARPNESS: &str = "RX_VK_FSR_SHARPNESS";

/// Path-free error returned by canonical app-dir, INI settings, and backup helpers (`M10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppDirsSettingsError {
    /// Current target OS is outside the four 1.0 runtime platforms.
    UnsupportedHost,
    /// `app_dirs` resolution failed.
    AppDirs(String),
    /// `settings.ini` validation, load, or atomic write failed.
    Settings(String),
    /// Staged backup, verification, prune, or restore failed.
    Backup(String),
    /// Fleet device ledger update failed.
    Fleet(String),
}

impl fmt::Display for AppDirsSettingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedHost => f.write_str(
                "canonical app dirs are only enabled on Linux, macOS, Android, and Windows",
            ),
            Self::AppDirs(detail) => write!(f, "app directory resolution failed: {detail}"),
            Self::Settings(detail) => write!(f, "INI settings error: {detail}"),
            Self::Backup(detail) => write!(f, "staged save backup error: {detail}"),
            Self::Fleet(detail) => write!(f, "fleet ledger error: {detail}"),
        }
    }
}

impl std::error::Error for AppDirsSettingsError {}

/// Resolved canonical directories for `OOT-Universal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalAppDirs {
    /// Per-application configuration directory.
    pub config: PathBuf,
    /// Per-application data directory.
    pub data: PathBuf,
}

impl CanonicalAppDirs {
    /// Returns the settings directory (`<config>`).
    pub fn settings(&self) -> &Path {
        &self.config
    }

    /// Returns the canonical `settings.ini` path (`<config>/settings.ini`).
    pub fn settings_ini(&self) -> PathBuf {
        self.config.join("settings.ini")
    }

    /// Returns the canonical per-run logs directory (`<data>/logs`).
    pub fn logs(&self) -> PathBuf {
        self.data.join("logs")
    }

    /// Returns the canonical staged save backups directory (`<data>/save-backups`).
    pub fn backups(&self) -> PathBuf {
        self.data.join("save-backups")
    }
}

/// Formats [`Resolution`] for INI storage.
fn format_resolution(res: Resolution) -> String {
    match res {
        Resolution::Native => "native".to_owned(),
        Resolution::Explicit { width, height } => format!("{width}x{height}"),
    }
}

/// Parses [`Resolution`] from an INI value string.
fn parse_resolution(raw: &str) -> Result<Resolution, AppDirsSettingsError> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("native") {
        return Ok(Resolution::Native);
    }
    let Some((w_str, h_str)) = trimmed.split_once('x').or_else(|| trimmed.split_once('X')) else {
        return Err(AppDirsSettingsError::Settings(
            "invalid resolution value".to_owned(),
        ));
    };
    let width = w_str
        .trim()
        .parse::<u32>()
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or_else(|| AppDirsSettingsError::Settings("invalid resolution width".to_owned()))?;
    let height = h_str
        .trim()
        .parse::<u32>()
        .ok()
        .and_then(NonZeroU32::new)
        .ok_or_else(|| AppDirsSettingsError::Settings("invalid resolution height".to_owned()))?;
    Ok(Resolution::Explicit { width, height })
}

/// Formats [`FrameCap`] for INI storage.
const fn format_frame_cap(cap: FrameCap) -> &'static str {
    match cap {
        FrameCap::Fps30 => "30",
        FrameCap::Fps60 => "60",
    }
}

/// Parses [`FrameCap`] from an INI value string.
fn parse_frame_cap(raw: &str) -> Result<FrameCap, AppDirsSettingsError> {
    match raw.trim() {
        "30" => Ok(FrameCap::Fps30),
        "60" => Ok(FrameCap::Fps60),
        _ => Err(AppDirsSettingsError::Settings(
            "invalid frame_cap value".to_owned(),
        )),
    }
}

/// Formats [`FramePacingMode`] for INI storage.
const fn format_frame_pacing(mode: FramePacingMode) -> &'static str {
    mode.as_env_str()
}

/// Parses [`FramePacingMode`] from an INI value string.
fn parse_frame_pacing(raw: &str) -> Result<FramePacingMode, AppDirsSettingsError> {
    match raw.trim() {
        "auto" => Ok(FramePacingMode::Auto),
        "low_latency" => Ok(FramePacingMode::LowLatency),
        "smooth" => Ok(FramePacingMode::Smooth),
        _ => Err(AppDirsSettingsError::Settings(
            "invalid frame_pacing value".to_owned(),
        )),
    }
}

/// Formats [`UpscalerMode`] for INI storage.
const fn format_upscaler_mode(mode: UpscalerMode) -> &'static str {
    match mode {
        UpscalerMode::Auto => "auto",
        UpscalerMode::FsrVulkan => "fsr_vulkan",
        UpscalerMode::MetalFxSpatial => "metalfx_spatial",
        UpscalerMode::MetalFxTemporal => "metalfx_temporal",
    }
}

/// Parses [`UpscalerMode`] from an INI value string.
fn parse_upscaler_mode(raw: &str) -> Result<UpscalerMode, AppDirsSettingsError> {
    match raw.trim() {
        "auto" => Ok(UpscalerMode::Auto),
        "fsr_vulkan" => Ok(UpscalerMode::FsrVulkan),
        "metalfx_spatial" => Ok(UpscalerMode::MetalFxSpatial),
        "metalfx_temporal" => Ok(UpscalerMode::MetalFxTemporal),
        _ => Err(AppDirsSettingsError::Settings(
            "invalid upscaler_mode value".to_owned(),
        )),
    }
}

/// Formats [`UpscalerQuality`] for INI storage.
const fn format_upscaler_quality(quality: UpscalerQuality) -> &'static str {
    quality.as_env_str()
}

/// Parses [`UpscalerQuality`] from an INI value string.
fn parse_upscaler_quality(raw: &str) -> Result<UpscalerQuality, AppDirsSettingsError> {
    match raw.trim() {
        "ultra_quality" => Ok(UpscalerQuality::UltraQuality),
        "quality" => Ok(UpscalerQuality::Quality),
        "balanced" => Ok(UpscalerQuality::Balanced),
        "performance" => Ok(UpscalerQuality::Performance),
        _ => Err(AppDirsSettingsError::Settings(
            "invalid upscaler_quality value".to_owned(),
        )),
    }
}

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
mod imp {
    use super::*;
    use oot_platform_support::app_dirs::{AppDirs, AppIds, AppOs, Vars};
    use oot_platform_support::atomic_io::{
        atomic_write, drift_for, upsert_file, warning, ActiveOs, DeviceRecord, Drift,
    };
    use oot_platform_support::settings_store::{
        Loaded, Mapping, SaveOutcome, SettingsStore as IniSettingsStore,
    };
    use oot_platform_support::staged_backup::{
        backup_before_replacing, backup_saves_pruned, list, prune, restore, same_contents, KEEP,
    };

    /// Builds canonical [`AppIds`] for `OOT-Universal` (`AppIds::new("oot")` derives `"oot-universal"`).
    fn canonical_app_ids() -> Result<AppIds, AppDirsSettingsError> {
        AppIds::new("oot")
            .and_then(|ids| ids.with_mac_folder(MAC_APP_FOLDER))
            .map(|ids| ids.with_data_dir_var(ENV_OOT_DATA_DIR))
            .map_err(|e| AppDirsSettingsError::AppDirs(e.to_string()))
    }

    /// Resolves canonical [`CanonicalAppDirs`] for `os` from an injectable environment lookup closure.
    pub fn resolve_canonical_app_dirs_with<F>(
        os: AppOs,
        lookup: F,
    ) -> Result<CanonicalAppDirs, AppDirsSettingsError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let ids = canonical_app_ids()?;
        let vars = Vars::from_lookup(os, ids.data_dir_var(), lookup)
            .map_err(|e| AppDirsSettingsError::AppDirs(e.to_string()))?;
        let dirs = AppDirs::for_os(os, &ids, &vars);
        Ok(CanonicalAppDirs {
            config: dirs.config,
            data: dirs.data,
        })
    }

    /// Resolves canonical [`CanonicalAppDirs`] for the current active 1.0 host environment.
    pub fn resolve_canonical_app_dirs() -> Result<CanonicalAppDirs, AppDirsSettingsError> {
        let os = AppOs::current().ok_or(AppDirsSettingsError::UnsupportedHost)?;
        resolve_canonical_app_dirs_with(os, |name| std::env::var(name).ok())
    }

    /// Default key-to-environment mappings for `settings.ini`.
    fn default_mappings() -> Vec<Mapping> {
        vec![
            Mapping::new(INI_KEY_RESOLUTION, "OOT_RESOLUTION", true),
            Mapping::new(INI_KEY_FRAME_CAP, "OOT_FRAME_CAP", true),
            Mapping::new(INI_KEY_FRAME_PACING, ENV_RX_VK_FRAME_PACING, false),
            Mapping::new(INI_KEY_UPSCALER_MODE, ENV_RX_VK_UPSCALE, false),
            Mapping::new(INI_KEY_UPSCALER_QUALITY, ENV_RX_VK_FSR_QUALITY, false),
            Mapping::new(INI_KEY_UPSCALER_SHARPNESS, ENV_RX_VK_FSR_SHARPNESS, false),
        ]
    }

    /// Section-safe INI settings bridge wrapping [`IniSettingsStore`] and `atomic_io::atomic_write`.
    #[derive(Debug, Clone)]
    pub struct IniSettingsBridge {
        store: IniSettingsStore,
    }

    impl IniSettingsBridge {
        /// Creates a new bridge targeting `ini_path` with canonical `OOT-Universal` mappings.
        pub fn new(ini_path: PathBuf) -> Self {
            let store = IniSettingsStore::new(ini_path).with_mappings(default_mappings());
            Self { store }
        }

        /// Returns the backing `settings.ini` path.
        pub fn path(&self) -> &Path {
            self.store.path()
        }

        /// Loads the backing `settings.ini` file into memory.
        pub fn load(&mut self) -> Loaded {
            self.store.load()
        }

        /// Applies validated [`Settings`] fields into the in-memory INI store.
        pub fn apply_settings(&mut self, settings: &Settings) -> Result<(), AppDirsSettingsError> {
            let up = settings.upscaling_config();
            let entries = [
                (INI_KEY_RESOLUTION, format_resolution(settings.resolution())),
                (
                    INI_KEY_FRAME_CAP,
                    format_frame_cap(settings.frame_cap()).to_owned(),
                ),
                (
                    INI_KEY_FRAME_PACING,
                    format_frame_pacing(up.frame_pacing()).to_owned(),
                ),
                (
                    INI_KEY_UPSCALER_MODE,
                    format_upscaler_mode(up.mode()).to_owned(),
                ),
                (
                    INI_KEY_UPSCALER_QUALITY,
                    format_upscaler_quality(up.quality()).to_owned(),
                ),
                (INI_KEY_UPSCALER_SHARPNESS, up.sharpness().to_string()),
            ];
            for (key, value) in entries {
                self.store
                    .try_set(key, &value)
                    .map_err(|e| AppDirsSettingsError::Settings(e.to_string()))?;
            }
            Ok(())
        }

        /// Extracts [`Settings`] from the current in-memory INI entries.
        pub fn to_settings(&self) -> Result<Settings, AppDirsSettingsError> {
            let resolution = match self.store.get(INI_KEY_RESOLUTION) {
                Some(raw) => parse_resolution(raw)?,
                None => Resolution::Native,
            };
            let frame_cap = match self.store.get(INI_KEY_FRAME_CAP) {
                Some(raw) => parse_frame_cap(raw)?,
                None => FrameCap::Fps60,
            };
            let frame_pacing = match self.store.get(INI_KEY_FRAME_PACING) {
                Some(raw) => parse_frame_pacing(raw)?,
                None => FramePacingMode::default(),
            };
            let upscaler_mode = match self.store.get(INI_KEY_UPSCALER_MODE) {
                Some(raw) => parse_upscaler_mode(raw)?,
                None => UpscalerMode::default(),
            };
            let upscaler_quality = match self.store.get(INI_KEY_UPSCALER_QUALITY) {
                Some(raw) => parse_upscaler_quality(raw)?,
                None => UpscalerQuality::default(),
            };
            let upscaler_sharpness = match self.store.get(INI_KEY_UPSCALER_SHARPNESS) {
                Some(raw) => {
                    let parsed = raw.trim().parse::<u8>().map_err(|_| {
                        AppDirsSettingsError::Settings("invalid upscaler_sharpness".to_owned())
                    })?;
                    if parsed > MAX_UPSCALER_SHARPNESS {
                        return Err(AppDirsSettingsError::Settings(
                            "upscaler_sharpness out of range".to_owned(),
                        ));
                    }
                    parsed
                }
                None => UpscalingConfig::default().sharpness(),
            };
            let upscaling = UpscalingConfig::new(
                upscaler_mode,
                upscaler_quality,
                upscaler_sharpness,
                frame_pacing,
            )
            .map_err(|e| AppDirsSettingsError::Settings(e.to_string()))?;
            let settings = Settings::new(
                SETTINGS_SCHEMA_VERSION,
                resolution,
                frame_cap,
                Upscaler::PlatformDefault,
                false,
            )
            .map_err(|e| AppDirsSettingsError::Settings(e.to_string()))?
            .with_upscaling_config(upscaling);
            Ok(settings)
        }

        /// Returns `true` when any restart-sensitive key differs from the loaded file.
        pub fn needs_restart(&self) -> bool {
            self.store.needs_restart()
        }

        /// Saves changes atomically via `IniSettingsStore::save`.
        pub fn save(&mut self) -> Result<SaveOutcome, AppDirsSettingsError> {
            self.store
                .save()
                .map_err(|e| AppDirsSettingsError::Settings(e.to_string()))
        }

        /// Atomically writes raw pre-rendered INI bytes using `atomic_io::atomic_write`.
        pub fn write_atomic_raw(&self, bytes: &[u8]) -> Result<(), AppDirsSettingsError> {
            atomic_write(self.store.path(), bytes)
                .map_err(|e| AppDirsSettingsError::Settings(format!("I/O error ({})", e.kind())))
        }

        /// Builds a planned environment overlay enforcing `RELINK_NO_UPDATE_CHECK=1` (`R11`).
        pub fn env_plan_pairs<F>(&self, lookup: F) -> Vec<(String, String)>
        where
            F: Fn(&str) -> Option<String>,
        {
            let plan = self.store.env_plan(lookup);
            let mut pairs = Vec::new();
            let mut has_no_update = false;
            for step in plan.into_steps() {
                if let oot_platform_support::settings_store::EnvStep::SetDefault { name, value } =
                    step
                {
                    if name == ENV_RELINK_NO_UPDATE_CHECK {
                        has_no_update = true;
                        pairs.push((name, RELINK_NO_UPDATE_CHECK_VALUE.to_owned()));
                    } else {
                        pairs.push((name, value));
                    }
                }
            }
            if !has_no_update {
                pairs.push((
                    ENV_RELINK_NO_UPDATE_CHECK.to_owned(),
                    RELINK_NO_UPDATE_CHECK_VALUE.to_owned(),
                ));
            }
            pairs
        }
    }

    /// Guard enforcing `R14` (`KEEP = 5`) and `M19` byte-verified pre-mutation save backups
    /// with automatic restore-on-failure and fleet device drift tracking.
    #[derive(Debug, Clone)]
    pub struct StagedSaveBackupGuard {
        save_root: PathBuf,
        backup_root: PathBuf,
        ledger_path: Option<PathBuf>,
    }

    impl StagedSaveBackupGuard {
        /// Default retention limit (`R14`, `5` snapshots).
        pub const RETENTION_KEEP: usize = KEEP;

        /// Creates a new guard for `save_root` storing snapshots in `backup_root`.
        pub fn new(save_root: PathBuf, backup_root: PathBuf) -> Self {
            Self {
                save_root,
                backup_root,
                ledger_path: None,
            }
        }

        /// Attaches an optional fleet ledger file path for device drift checks.
        pub fn with_ledger_path(mut self, ledger_path: PathBuf) -> Self {
            self.ledger_path = Some(ledger_path);
            self
        }

        /// Creates a byte-verified backup snapshot pruned to [`Self::RETENTION_KEEP`] (`5`).
        pub fn backup_pruned(
            &self,
            unix_secs: u64,
        ) -> Result<Option<PathBuf>, AppDirsSettingsError> {
            backup_saves_pruned(&self.save_root, &self.backup_root, unix_secs)
                .map_err(|e| AppDirsSettingsError::Backup(format!("I/O error ({})", e.kind())))
        }

        /// Lists available backup snapshots ordered oldest-first.
        pub fn list_backups(&self) -> Result<Vec<PathBuf>, AppDirsSettingsError> {
            list(&self.backup_root)
                .map_err(|e| AppDirsSettingsError::Backup(format!("I/O error ({})", e.kind())))
        }

        /// Prunes older snapshots beyond [`Self::RETENTION_KEEP`] (`5`).
        pub fn prune_default(&self) -> Result<usize, AppDirsSettingsError> {
            prune(&self.backup_root, KEEP)
                .map_err(|e| AppDirsSettingsError::Backup(format!("I/O error ({})", e.kind())))
        }

        /// Verifies byte-for-byte equality between two files.
        pub fn verify_same_contents(a: &Path, b: &Path) -> Result<bool, AppDirsSettingsError> {
            same_contents(a, b)
                .map_err(|e| AppDirsSettingsError::Backup(format!("I/O error ({})", e.kind())))
        }

        /// Runs `mutate` inside an `M19` safety backup guard, automatically restoring the
        /// pre-mutation snapshot if `mutate` returns `Err`.
        pub fn run_with_backup<T, E, F>(
            &self,
            unix_secs: u64,
            mutate: F,
        ) -> Result<T, AppDirsSettingsError>
        where
            F: FnOnce(&Path) -> Result<T, E>,
            E: fmt::Display,
        {
            let snapshot = backup_before_replacing(&self.save_root, &self.backup_root, unix_secs)
                .map_err(|e| {
                AppDirsSettingsError::Backup(format!("pre-backup failed ({})", e.kind()))
            })?;
            match mutate(&self.save_root) {
                Ok(val) => Ok(val),
                Err(err) => {
                    if let Some(snap_path) = snapshot {
                        if let Some(stamp_name) = snap_path.file_name().and_then(|n| n.to_str()) {
                            let _ = restore(
                                &self.backup_root,
                                stamp_name,
                                &self.save_root,
                                unix_secs.saturating_add(1),
                            );
                        }
                    }
                    Err(AppDirsSettingsError::Backup(format!(
                        "mutation failed and rolled back: {err}"
                    )))
                }
            }
        }

        /// Restores the specified snapshot stamp into `save_root`.
        pub fn restore_snapshot(
            &self,
            stamp_name: &str,
            unix_secs: u64,
        ) -> Result<PathBuf, AppDirsSettingsError> {
            restore(&self.backup_root, stamp_name, &self.save_root, unix_secs)
                .map_err(|e| AppDirsSettingsError::Backup(format!("restore failed ({})", e.kind())))
        }

        /// Records `local` in the fleet ledger (when configured) and returns drift warnings
        /// against any peer records in the ledger.
        pub fn record_device_and_check_drift(
            &self,
            local: DeviceRecord,
        ) -> Result<Vec<(String, Drift, String)>, AppDirsSettingsError> {
            let Some(ledger) = self.ledger_path.as_deref() else {
                return Ok(Vec::new());
            };
            let records = upsert_file(ledger, local.clone())
                .map_err(|e| AppDirsSettingsError::Fleet(e.to_string()))?;
            let mut warnings = Vec::new();
            for peer in &records {
                if peer.device == local.device {
                    continue;
                }
                let drift = drift_for(&local, peer);
                if let Some(msg) = warning(&local, peer) {
                    warnings.push((peer.device.clone(), drift, msg));
                }
            }
            Ok(warnings)
        }

        /// Returns the active 1.0 [`ActiveOs`] for the current host, if supported.
        pub fn current_active_os() -> Option<ActiveOs> {
            ActiveOs::current()
        }
    }
}

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub use imp::{
    resolve_canonical_app_dirs, resolve_canonical_app_dirs_with, IniSettingsBridge,
    StagedSaveBackupGuard,
};

#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
)))]
/// Fallback stub for non-1.0 targets (for example, `aarch64-apple-ios`).
pub fn resolve_canonical_app_dirs() -> Result<CanonicalAppDirs, AppDirsSettingsError> {
    Err(AppDirsSettingsError::UnsupportedHost)
}
