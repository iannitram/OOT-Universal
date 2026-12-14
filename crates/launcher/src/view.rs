//! Plain-data view of the app for any front end to draw.

use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use oot_contracts::continue_session::State as SessionState;
use oot_contracts::launcher_focus::Focus;
use oot_contracts::setup_progress::{AttemptId, CopyRefusalReason, SetupState};
use oot_contracts::{
    AboutFocus, LauncherPage, SaveSyncStatus, SavesFocus, Settings, SettingsFocus, SetupFocus,
    ToolchainConsent,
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

/// Settings page editor state (provisional R10).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettingsSnapshot {
    pub focus: SettingsFocus,
    pub resolution_scale: u8,
    pub upscaling_filter: u8,
    pub hos_fps_cap: u32,
    pub extras_enabled: bool,
    pub dirty: bool,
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

/// Everything a front end needs to draw one frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Snapshot {
    pub page: LauncherPage,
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
}

/// Provisional (R15): inspects a save directory's entries via filesystem
/// metadata `mtime` only, without ever opening or parsing save file contents.
///
/// Reads at most 256 direct directory entries and ignores symlinks.
pub fn read_latest_save_mtime_unix_secs(save_dir: &Path) -> Option<u64> {
    let entries = fs::read_dir(save_dir).ok()?;
    let mut latest: Option<u64> = None;
    for entry in entries.take(256) {
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        let Ok(duration) = modified.duration_since(UNIX_EPOCH) else {
            continue;
        };
        let secs = duration.as_secs();
        latest = Some(latest.map_or(secs, |prev| prev.max(secs)));
    }
    latest
}
