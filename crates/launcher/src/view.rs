//! Plain-data view of the app for any front end to draw.

use oot_contracts::continue_session::State as SessionState;
use oot_contracts::launcher_focus::Focus;
use oot_contracts::setup_progress::{AttemptId, SetupState};
use oot_contracts::{AboutFocus, LauncherPage, SaveSyncStatus, SavesFocus, Settings};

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
    pub saves: SavesSnapshot,
    pub about: AboutSnapshot,
}
