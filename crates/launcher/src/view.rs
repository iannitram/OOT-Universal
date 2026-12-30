//! Plain-data view of the app for any front end to draw.

use std::fs;
use std::io;
use std::path::Path;
use std::time::UNIX_EPOCH;

use oot_contracts::continue_session::State as SessionState;
use oot_contracts::launcher_focus::Focus;
use oot_contracts::setup_progress::{AttemptId, CopyRefusalReason, SetupState};
use oot_contracts::{
    AboutFocus, ButtonPromptsMode, FramePacingMode, GraphicsBackend, LaunchMode, LauncherPage,
    SaveSyncStatus, SavesFocus, Settings, SettingsFocus, SetupFocus, SteamShortcutState,
    StereoMode, TargetProfile, ToolchainConsent, UpscalerMode, UpscalerQuality,
};

/// Provisional (R15): Continue card metadata derived strictly from relay
/// metadata and save-file mtime. Save formats are never parsed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContinueSnapshot {
    pub has_save: bool,
    pub save_name: Option<String>,
    pub progress_summary: Option<String>,
    pub last_device: Option<String>,
    pub updated_at_utc: Option<String>,
    pub file_mtime_unix_secs: Option<u64>,
    pub sync_status: SaveSyncStatus,
    pub can_continue: bool,
    pub primary_label: &'static str,
}

/// Setup page state: stage, progress, refusal reasons, and toolchain consent.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SetupSnapshot {
    pub stage_label: &'static str,
    pub progress_per_mille: u16,
    pub status_message: String,
    pub refusal_reason: Option<CopyRefusalReason>,
    pub refusal_message: Option<&'static str>,
    pub toolchain_consent: ToolchainConsent,
    pub focus: SetupFocus,
}

/// Platform-aware U13 upscaling and frame-pacing summary for front ends.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UpscalingSnapshot {
    pub graphics_backend: Option<GraphicsBackend>,
    pub mode: UpscalerMode,
    pub quality: UpscalerQuality,
    pub sharpness: u8,
    pub frame_pacing: FramePacingMode,
    pub mode_label: &'static str,
    pub quality_label: &'static str,
    pub frame_pacing_label: &'static str,
    pub compatible_with_target: bool,
}

/// Settings page editor state (provisional R10 + U13 upscaling projection).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettingsSnapshot {
    pub focus: SettingsFocus,
    pub resolution_scale: u8,
    pub upscaling_filter: u8,
    pub hos_fps_cap: u32,
    pub extras_enabled: bool,
    pub button_prompts: ButtonPromptsMode,
    pub button_prompts_label: &'static str,
    pub stereo_mode: StereoMode,
    pub stereo_mode_label: &'static str,
    pub sbs_video_swap: bool,
    pub dirty: bool,
}

impl SettingsSnapshot {
    /// Projects U13 upscaling and frame-pacing details from `settings` for `target`.
    pub fn upscaling_snapshot(
        &self,
        settings: &Settings,
        target: Option<TargetProfile>,
    ) -> UpscalingSnapshot {
        let cfg = settings.upscaling_config();
        let mode_label = match cfg.mode() {
            UpscalerMode::Auto => match self.upscaling_filter {
                0 => "Off",
                1 => "Platform Default",
                _ => "High",
            },
            UpscalerMode::FsrVulkan => "FSR (Vulkan)",
            UpscalerMode::MetalFxSpatial => "MetalFX Spatial",
            UpscalerMode::MetalFxTemporal => "MetalFX Temporal",
        };
        let quality_label = match cfg.quality() {
            UpscalerQuality::UltraQuality => "Ultra Quality",
            UpscalerQuality::Quality => "Quality",
            UpscalerQuality::Balanced => "Balanced",
            UpscalerQuality::Performance => "Performance",
        };
        let frame_pacing_label = match cfg.frame_pacing() {
            FramePacingMode::Auto => "Auto",
            FramePacingMode::LowLatency => "Low Latency",
            FramePacingMode::Smooth => "Smooth",
        };
        let compatible_with_target = target.is_none_or(|t| settings.validate_for_target(t).is_ok());
        UpscalingSnapshot {
            graphics_backend: target.map(|t| t.graphics_backend()),
            mode: cfg.mode(),
            quality: cfg.quality(),
            sharpness: cfg.sharpness(),
            frame_pacing: cfg.frame_pacing(),
            mode_label,
            quality_label,
            frame_pacing_label,
            compatible_with_target,
        }
    }
}

/// Saves page state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavesSnapshot {
    pub focus: SavesFocus,
    pub slot_count: usize,
    pub backup_count: usize,
    pub selected_slot: Option<usize>,
    pub selected_backup: Option<usize>,
    pub sync_status: SaveSyncStatus,
    pub pending_restore_confirm: Option<usize>,
}

/// About page state. Holds no local paths.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AboutSnapshot {
    pub focus: AboutFocus,
    pub license_expanded: bool,
    pub app_version: String,
    pub copy_tuple: String,
    pub platform: String,
}

/// Steam shortcut registration state surfaced to front ends (provisional R18, SPEC M14).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SteamSnapshot {
    pub state: SteamShortcutState,
    pub artwork_complete: bool,
    pub restart_required: bool,
}

/// Everything a front end needs to draw one frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Snapshot {
    pub page: LauncherPage,
    pub launch_mode: LaunchMode,
    pub generation_verified: bool,
    pub continue_focus: Focus,
    pub settings: Settings,
    pub draft_settings: Option<Settings>,
    pub session: SessionState,
    pub setup: SetupState,
    pub setup_attempt: AttemptId,
    pub continue_card: ContinueSnapshot,
    pub setup_view: SetupSnapshot,
    pub settings_view: SettingsSnapshot,
    pub saves: SavesSnapshot,
    pub about: AboutSnapshot,
    pub steam: SteamSnapshot,
}

impl Snapshot {
    /// Returns the active draft [`Settings`] when editing, or the persisted [`Settings`].
    pub const fn effective_settings(&self) -> Settings {
        match self.draft_settings {
            Some(draft) => draft,
            None => self.settings,
        }
    }

    /// Projects the U13 upscaling and frame-pacing summary for the effective settings and `target`.
    pub fn upscaling_snapshot(&self, target: Option<TargetProfile>) -> UpscalingSnapshot {
        let effective = self.effective_settings();
        self.settings_view.upscaling_snapshot(&effective, target)
    }
}

/// Provisional (R15): inspects a save directory tree via filesystem
/// metadata `mtime` only, without ever opening or parsing save file contents.
///
/// Traverses up to 16 directory levels and at most 1,024 total entries without
/// following symlinks, refuses a symlinked `save_dir` root or non-directory path,
/// and ignores symlinked entries inside `save_dir`.
pub fn read_latest_save_mtime_unix_secs(save_dir: &Path) -> io::Result<Option<u64>> {
    const MAX_SAVE_SCAN_DEPTH: usize = 16;
    const MAX_SAVE_SCAN_ENTRIES: usize = 1024;

    match fs::symlink_metadata(save_dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "save directory must not be a symlink",
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "save path is not a directory",
            ));
        }
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    }

    let mut latest: Option<u64> = None;
    let mut visited: usize = 0;
    let mut stack = vec![(save_dir.to_path_buf(), 0usize)];

    while let Some((dir, depth)) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(it) => it,
            Err(_) if depth > 0 => continue,
            Err(err) => return Err(err),
        };
        for entry in entries {
            if visited >= MAX_SAVE_SCAN_ENTRIES {
                return Ok(latest);
            }
            visited += 1;
            let Ok(entry) = entry else {
                continue;
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                if depth < MAX_SAVE_SCAN_DEPTH {
                    stack.push((entry.path(), depth + 1));
                }
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                continue;
            }
            let Ok(modified) = meta.modified() else {
                continue;
            };
            let Ok(duration) = modified.duration_since(UNIX_EPOCH) else {
                continue;
            };
            let secs = duration.as_secs();
            latest = Some(latest.map_or(secs, |prev| prev.max(secs)));
        }
    }
    Ok(latest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::SystemTime;

    static NEXT: AtomicUsize = AtomicUsize::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "oot-view-{prefix}-{}-{}-{seq}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn missing_save_dir_returns_none_and_regular_file_returns_mtime() {
        let dir = TempDir::new("mtime");
        assert_eq!(
            read_latest_save_mtime_unix_secs(&dir.0.join("absent")).unwrap(),
            None
        );
        assert_eq!(read_latest_save_mtime_unix_secs(&dir.0).unwrap(), None);
        fs::write(dir.0.join("slot.sav"), b"data").unwrap();
        assert!(read_latest_save_mtime_unix_secs(&dir.0).unwrap().is_some());
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_save_dir_is_refused() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new("mtime-symlink");
        let target = dir.0.join("real");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("slot.sav"), b"data").unwrap();
        let link = dir.0.join("link");
        symlink(&target, &link).unwrap();

        let err = read_latest_save_mtime_unix_secs(&link).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);

        // Symlinked file inside a real save_dir is ignored.
        let real_with_link = dir.0.join("real-only-link");
        fs::create_dir_all(&real_with_link).unwrap();
        symlink(target.join("slot.sav"), real_with_link.join("slot.sav")).unwrap();
        assert_eq!(
            read_latest_save_mtime_unix_secs(&real_with_link).unwrap(),
            None
        );
    }
}
