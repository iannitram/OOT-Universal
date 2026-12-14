//! Pure, controller-first view models for launcher pages and top-level
//! page navigation.
//!
//! These models own no UI toolkit, filesystem, network, or runtime state.
//! Adapters feed domain snapshots and controller actions in, and execute the
//! returned typed effects.

use std::fmt;

use crate::launcher_focus::{
    hos_fps_cap, Action as FocusAction, Effect as FocusEffect, LauncherFocus, MAX_RESOLUTION_SCALE,
    MAX_UPSCALING_FILTER,
};
use crate::setup_progress::{CopyRefusalReason, SetupFailure, SetupStage, SetupState};
use crate::{CopyIdentity, Settings, TargetProfile};

/// Top-level pages exposed by the launcher shell.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum LauncherPage {
    Continue,
    Setup,
    Settings,
    Saves,
    About,
}

impl LauncherPage {
    /// Fixed tab/navigation order for top-level launcher pages.
    pub const ALL: [Self; 5] = [
        Self::Continue,
        Self::Setup,
        Self::Settings,
        Self::Saves,
        Self::About,
    ];

    /// Stable, toolkit-agnostic page label.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Continue => "Continue",
            Self::Setup => "Setup",
            Self::Settings => "Settings",
            Self::Saves => "Saves",
            Self::About => "About",
        }
    }

    /// Advances to the next top-level page, wrapping around at the end.
    pub const fn next(self) -> Self {
        match self {
            Self::Continue => Self::Setup,
            Self::Setup => Self::Settings,
            Self::Settings => Self::Saves,
            Self::Saves => Self::About,
            Self::About => Self::Continue,
        }
    }

    /// Moves to the previous top-level page, wrapping around at the start.
    pub const fn previous(self) -> Self {
        match self {
            Self::Continue => Self::About,
            Self::Setup => Self::Continue,
            Self::Settings => Self::Setup,
            Self::Saves => Self::Settings,
            Self::About => Self::Saves,
        }
    }
}

/// Controller actions for top-level page switching.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageNavAction {
    NextPage,
    PreviousPage,
    Select(LauncherPage),
    Back,
}

/// Launch route for the launcher shell (SPEC M14).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum LaunchMode {
    /// Standard desktop/handheld launch: starts on Setup until verified, then Continue.
    #[default]
    Standard,
    /// Steam Game Mode (`--game-mode` or `SteamDeck=1`): opens directly on Continue.
    GameMode,
}

/// Pure, controller-facing Steam shortcut registration state (provisional R18, SPEC M14).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SteamShortcutState {
    #[default]
    Unknown,
    Unsupported,
    Absent,
    Registered,
    Outdated,
    RestartRequired,
}

/// Pure controller-facing Steam shortcut actions (provisional R18, SPEC M14).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SteamAction {
    AddToSteam,
    RemoveFromSteam,
    RefreshStatus,
}

/// Pure controller state for top-level launcher page navigation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PageSwitcher {
    current: LauncherPage,
}

impl PageSwitcher {
    /// Creates a switcher starting on the given page.
    pub const fn new(initial: LauncherPage) -> Self {
        Self { current: initial }
    }

    /// Selects the initial top-level page for the given verification state and launch mode.
    ///
    /// Game Mode (`LaunchMode::GameMode`) opens directly on [`LauncherPage::Continue`]
    /// per SPEC M14; standard mode opens `Continue` when verified and `Setup` otherwise.
    pub const fn initial_for(generation_verified: bool, launch_mode: LaunchMode) -> LauncherPage {
        match launch_mode {
            LaunchMode::GameMode => LauncherPage::Continue,
            LaunchMode::Standard => {
                if generation_verified {
                    LauncherPage::Continue
                } else {
                    LauncherPage::Setup
                }
            }
        }
    }

    /// Creates a switcher starting on the page dictated by verification state and launch mode.
    pub const fn for_launch(generation_verified: bool, launch_mode: LaunchMode) -> Self {
        Self::new(Self::initial_for(generation_verified, launch_mode))
    }

    /// Returns the active top-level page.
    pub const fn current(self) -> LauncherPage {
        self.current
    }

    /// Selects a specific page directly, returning whether the active page changed.
    pub fn select(&mut self, page: LauncherPage) -> bool {
        if self.current == page {
            return false;
        }
        self.current = page;
        true
    }

    /// Applies one page-navigation action, returning `Some(new_page)` when the
    /// active page changed.
    ///
    /// `Back` returns to `Continue` from any other page, and is a no-op on
    /// `Continue`.
    pub fn handle(&mut self, action: PageNavAction) -> Option<LauncherPage> {
        let next = match action {
            PageNavAction::NextPage => self.current.next(),
            PageNavAction::PreviousPage => self.current.previous(),
            PageNavAction::Select(page) => page,
            PageNavAction::Back => LauncherPage::Continue,
        };
        if self.select(next) {
            Some(self.current)
        } else {
            None
        }
    }
}

impl Default for PageSwitcher {
    // Starts on `LauncherPage::Continue`.
    fn default() -> Self {
        Self::new(LauncherPage::Continue)
    }
}

/// Summary of one save slot displayed on the Saves page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SaveSlotSummary {
    pub slot_id: String,
    pub display_name: String,
    pub progress_summary: String,
    pub last_device: String,
    pub updated_at_utc: String,
    pub has_backup: bool,
}

/// Summary of one local save backup available for restore.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SaveBackupSummary {
    pub backup_id: String,
    pub slot_id: String,
    pub created_at_utc: String,
    pub verified: bool,
}

/// Typed failure reason for save-relay sync status.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SaveSyncFailure {
    Offline,
    RelayUnavailable,
    VerificationFailed,
    StorageError,
}

/// Externally observable save-relay sync status on the Saves page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SaveSyncStatus {
    Synced,
    Syncing,
    PendingPush,
    OfflineDeferred,
    /// Another device has the save open. The user can wait and retry, or pull anyway.
    HeldElsewhere,
    /// The two sides diverged. Nothing changes until the user explicitly keeps one side.
    Conflict,
    Failed(SaveSyncFailure),
}

impl SaveSyncStatus {
    /// Returns whether an explicit Retry action is meaningful in this state.
    pub const fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::OfflineDeferred | Self::HeldElsewhere | Self::Conflict | Self::Failed(_)
        )
    }
}

/// Focus targets on the Saves page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SavesFocus {
    Slot(usize),
    Backup,
    Restore,
    Retry,
    Back,
}

/// Controller actions understood by [`SavesViewModel`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SavesAction {
    Next,
    Previous,
    Confirm,
    Back,
}

/// Effects emitted by [`SavesViewModel`] for adapter execution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SavesEffect {
    BackupSlot { slot_index: usize },
    RestoreBackup { backup_index: usize },
    RetrySync,
    ExitToContinue,
}

/// Pure, controller-first view model for the Saves page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavesViewModel {
    slots: Vec<SaveSlotSummary>,
    backups: Vec<SaveBackupSummary>,
    selected_slot: usize,
    selected_backup: usize,
    sync_status: SaveSyncStatus,
    focus: SavesFocus,
    pending_restore_confirm: Option<usize>,
}

impl SavesViewModel {
    /// Creates a Saves view model from slot/backup summaries and sync status.
    pub fn new(
        slots: Vec<SaveSlotSummary>,
        backups: Vec<SaveBackupSummary>,
        sync_status: SaveSyncStatus,
    ) -> Self {
        let focus = if !slots.is_empty() {
            SavesFocus::Slot(0)
        } else if !backups.is_empty() {
            SavesFocus::Restore
        } else if sync_status.is_retryable() {
            SavesFocus::Retry
        } else {
            SavesFocus::Back
        };

        Self {
            slots,
            backups,
            selected_slot: 0,
            selected_backup: 0,
            sync_status,
            focus,
            pending_restore_confirm: None,
        }
    }

    /// Returns the slice of save slot summaries shown on the Saves page.
    pub fn slots(&self) -> &[SaveSlotSummary] {
        &self.slots
    }

    /// Returns the slice of local save backups available for restore.
    pub fn backups(&self) -> &[SaveBackupSummary] {
        &self.backups
    }

    /// Returns the currently selected slot index, or `None` when no slots exist.
    pub const fn selected_slot(&self) -> Option<usize> {
        if self.slots.is_empty() {
            None
        } else {
            Some(self.selected_slot)
        }
    }

    /// Returns the currently selected backup index, or `None` when no backups exist.
    pub const fn selected_backup(&self) -> Option<usize> {
        if self.backups.is_empty() {
            None
        } else {
            Some(self.selected_backup)
        }
    }

    /// Returns the current save-relay sync status.
    pub const fn sync_status(&self) -> SaveSyncStatus {
        self.sync_status
    }

    /// Returns the currently focused control on the Saves page.
    pub const fn focus(&self) -> SavesFocus {
        self.focus
    }

    /// Returns the backup index armed for a second confirmation, if any.
    pub const fn pending_restore_confirm(&self) -> Option<usize> {
        self.pending_restore_confirm
    }

    /// Updates sync status and keeps focus on an enabled control.
    pub fn set_sync_status(&mut self, status: SaveSyncStatus) {
        self.sync_status = status;
        self.ensure_valid_focus();
    }

    /// Replaces the local backup list and keeps selection and focus valid.
    pub fn set_backups(&mut self, backups: Vec<SaveBackupSummary>) {
        self.backups = backups;
        if self.selected_backup >= self.backups.len() {
            self.selected_backup = 0;
        }
        self.pending_restore_confirm = None;
        self.ensure_valid_focus();
    }

    /// Replaces both local save slots and backup summaries while keeping selection and focus valid.
    pub fn set_slots_and_backups(
        &mut self,
        slots: Vec<SaveSlotSummary>,
        backups: Vec<SaveBackupSummary>,
    ) {
        self.slots = slots;
        if self.selected_slot >= self.slots.len() {
            self.selected_slot = 0;
        }
        self.backups = backups;
        if self.selected_backup >= self.backups.len() {
            self.selected_backup = 0;
        }
        self.pending_restore_confirm = None;
        self.ensure_valid_focus();
    }

    /// Selects a backup index if within bounds. Returns whether it was valid.
    pub fn select_backup(&mut self, index: usize) -> bool {
        if index >= self.backups.len() {
            return false;
        }
        self.selected_backup = index;
        self.pending_restore_confirm = None;
        true
    }

    /// Ordered list of currently reachable focus targets.
    pub fn focus_order(&self) -> Vec<SavesFocus> {
        let mut order = Vec::with_capacity(self.slots.len() + 4);
        for index in 0..self.slots.len() {
            order.push(SavesFocus::Slot(index));
        }
        if !self.slots.is_empty() {
            order.push(SavesFocus::Backup);
        }
        if !self.backups.is_empty() {
            order.push(SavesFocus::Restore);
        }
        if self.sync_status.is_retryable() {
            order.push(SavesFocus::Retry);
        }
        order.push(SavesFocus::Back);
        order
    }

    /// Applies one controller action and returns any emitted effect.
    ///
    /// Restoring a backup requires two confirmations: the first `Confirm` on
    /// `Restore` arms `pending_restore_confirm`; the second `Confirm` emits
    /// `SavesEffect::RestoreBackup`. `Back` cancels a pending restore
    /// confirmation before exiting the page.
    pub fn handle(&mut self, action: SavesAction) -> Option<SavesEffect> {
        match action {
            SavesAction::Next => {
                self.pending_restore_confirm = None;
                self.move_focus(1);
                None
            }
            SavesAction::Previous => {
                self.pending_restore_confirm = None;
                self.move_focus(-1);
                None
            }
            SavesAction::Back => {
                if self.pending_restore_confirm.take().is_some() {
                    None
                } else {
                    Some(SavesEffect::ExitToContinue)
                }
            }
            SavesAction::Confirm => self.handle_confirm(),
        }
    }

    /// Executes `Confirm` on the currently focused Saves control, enforcing
    /// two-step confirmation before emitting `SavesEffect::RestoreBackup`.
    fn handle_confirm(&mut self) -> Option<SavesEffect> {
        match self.focus {
            SavesFocus::Slot(index) => {
                if index < self.slots.len() {
                    self.selected_slot = index;
                    self.pending_restore_confirm = None;
                    self.focus = SavesFocus::Backup;
                }
                None
            }
            SavesFocus::Backup => {
                self.pending_restore_confirm = None;
                if self.slots.is_empty() {
                    None
                } else {
                    Some(SavesEffect::BackupSlot {
                        slot_index: self.selected_slot,
                    })
                }
            }
            SavesFocus::Restore => {
                if self.backups.is_empty() {
                    return None;
                }
                // First Confirm arms the restore; only a second Confirm emits RestoreBackup.
                if let Some(armed) = self.pending_restore_confirm.take() {
                    Some(SavesEffect::RestoreBackup {
                        backup_index: armed,
                    })
                } else {
                    self.pending_restore_confirm = Some(self.selected_backup);
                    None
                }
            }
            SavesFocus::Retry => {
                self.pending_restore_confirm = None;
                if self.sync_status.is_retryable() {
                    Some(SavesEffect::RetrySync)
                } else {
                    None
                }
            }
            SavesFocus::Back => {
                self.pending_restore_confirm = None;
                Some(SavesEffect::ExitToContinue)
            }
        }
    }

    /// Moves focus by `delta` steps through currently reachable Saves controls.
    fn move_focus(&mut self, delta: isize) {
        let order = self.focus_order();
        if order.is_empty() {
            self.focus = SavesFocus::Back;
            return;
        }
        self.focus = cycle_focus(&order, self.focus, delta);
    }

    /// Re-anchors focus onto the first reachable control if the active target
    /// is no longer valid (for example after `Retry` disappears).
    fn ensure_valid_focus(&mut self) {
        let order = self.focus_order();
        if !order.contains(&self.focus) {
            self.focus = order.first().copied().unwrap_or(SavesFocus::Back);
        }
    }
}

/// Attribution entry for third-party or project components on the About page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AttributionEntry {
    pub component: &'static str,
    pub license: &'static str,
    pub note: &'static str,
}

/// GPL-3.0 license and attribution metadata displayed on the About page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LicenseInfo {
    pub spdx_id: &'static str,
    pub summary: &'static str,
    pub attributions: &'static [AttributionEntry],
}

const DEFAULT_ATTRIBUTIONS: [AttributionEntry; 1] = [AttributionEntry {
    component: "OOT Universal Launcher",
    license: "GPL-3.0-only",
    note: "Controller-first launcher and save-relay contracts",
}];

impl LicenseInfo {
    /// Returns the default GPL-3.0-only license and attribution metadata.
    pub const fn gpl_v3_default() -> Self {
        Self {
            spdx_id: "GPL-3.0-only",
            summary: "Licensed under the GNU General Public License v3.0 only.",
            attributions: &DEFAULT_ATTRIBUTIONS,
        }
    }
}

impl Default for LicenseInfo {
    // Uses the default GPL-3.0-only license and attribution metadata.
    fn default() -> Self {
        Self::gpl_v3_default()
    }
}

/// Validation error when constructing [`AboutSummary`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AboutError {
    EmptyAppVersion,
    PrivatePathNotAllowed,
}

impl fmt::Display for AboutError {
    // Formats a plain-language validation error for invalid About metadata.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyAppVersion => f.write_str("app version must not be empty"),
            Self::PrivatePathNotAllowed => {
                f.write_str("about metadata must not contain filesystem paths")
            }
        }
    }
}

impl std::error::Error for AboutError {}

/// Redacted About-page summary containing no private filesystem paths.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AboutSummary {
    app_version: String,
    supported_copy: CopyIdentity,
    target_profile: TargetProfile,
    license: LicenseInfo,
}

impl AboutSummary {
    /// Validates and constructs an [`AboutSummary`], rejecting empty versions
    /// or strings containing path separators.
    pub fn new(
        app_version: impl Into<String>,
        supported_copy: CopyIdentity,
        target_profile: TargetProfile,
        license: LicenseInfo,
    ) -> Result<Self, AboutError> {
        let app_version = app_version.into();
        let trimmed = app_version.trim();
        if trimmed.is_empty() {
            return Err(AboutError::EmptyAppVersion);
        }
        if contains_path_syntax(trimmed) {
            return Err(AboutError::PrivatePathNotAllowed);
        }
        Ok(Self {
            app_version: trimmed.to_owned(),
            supported_copy,
            target_profile,
            license,
        })
    }

    /// Returns the trimmed application version string.
    pub fn app_version(&self) -> &str {
        &self.app_version
    }

    /// Returns the normalized supported copy identity.
    pub const fn supported_copy(&self) -> CopyIdentity {
        self.supported_copy
    }

    /// Returns the target architecture/platform profile.
    pub const fn target_profile(&self) -> TargetProfile {
        self.target_profile
    }

    /// Returns the GPL-3.0 license and attribution metadata.
    pub const fn license(&self) -> LicenseInfo {
        self.license
    }

    /// Formats the supported copy tuple without any local paths.
    pub fn copy_tuple_display(&self) -> String {
        format!(
            "{} / {} / {}",
            self.supported_copy.program_id_hex(),
            self.supported_copy.version_tag(),
            self.supported_copy.build_id_hex()
        )
    }

    /// Formats the target platform summary without any host or home paths.
    pub fn platform_summary(&self) -> String {
        format!(
            "{:?} ({:?}, {:?})",
            self.target_profile.platform(),
            self.target_profile.architecture(),
            self.target_profile.family()
        )
    }
}

/// Returns `true` if `value` contains path separators or home-tilde syntax
/// that could leak private filesystem paths into UI text.
fn contains_path_syntax(value: &str) -> bool {
    value.contains('/') || value.contains('\\') || value.contains('~')
}

/// Focus targets on the About page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AboutFocus {
    LicenseDetails,
    Back,
}

/// Controller actions understood by [`AboutViewModel`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AboutAction {
    Next,
    Previous,
    Confirm,
    Back,
}

/// Effects emitted by [`AboutViewModel`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AboutEffect {
    ToggleLicenseDetails,
    ExitToContinue,
}

/// Pure, controller-first view model for the About page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AboutViewModel {
    summary: AboutSummary,
    focus: AboutFocus,
    license_expanded: bool,
}

impl AboutViewModel {
    /// Creates an About view model focused on `LicenseDetails` with details collapsed.
    pub const fn new(summary: AboutSummary) -> Self {
        Self {
            summary,
            focus: AboutFocus::LicenseDetails,
            license_expanded: false,
        }
    }

    /// Returns the redacted About summary metadata.
    pub const fn summary(&self) -> &AboutSummary {
        &self.summary
    }

    /// Returns the currently focused control on the About page.
    pub const fn focus(&self) -> AboutFocus {
        self.focus
    }

    /// Returns whether the license/attribution drawer is expanded.
    pub const fn license_expanded(&self) -> bool {
        self.license_expanded
    }

    /// Applies one controller action and returns any emitted effect.
    pub fn handle(&mut self, action: AboutAction) -> Option<AboutEffect> {
        match action {
            AboutAction::Next | AboutAction::Previous => {
                self.focus = match self.focus {
                    AboutFocus::LicenseDetails => AboutFocus::Back,
                    AboutFocus::Back => AboutFocus::LicenseDetails,
                };
                None
            }
            AboutAction::Confirm => match self.focus {
                AboutFocus::LicenseDetails => {
                    self.license_expanded = !self.license_expanded;
                    Some(AboutEffect::ToggleLicenseDetails)
                }
                AboutFocus::Back => Some(AboutEffect::ExitToContinue),
            },
            AboutAction::Back => {
                if self.license_expanded {
                    self.license_expanded = false;
                    Some(AboutEffect::ToggleLicenseDetails)
                } else {
                    Some(AboutEffect::ExitToContinue)
                }
            }
        }
    }
}

/// Cycles through `order` by `delta` modulo `order.len()` with Euclidean
/// wrap-around. `order` must be non-empty; when `current` is absent, stepping
/// starts from index `0`.
fn cycle_focus<T: Copy + PartialEq>(order: &[T], current: T, delta: isize) -> T {
    let current_pos = order.iter().position(|&item| item == current).unwrap_or(0);
    let len = order.len() as isize;
    // Use `rem_euclid` so negative deltas wrap cleanly to the tail of `order`.
    let next_pos = (current_pos as isize + delta).rem_euclid(len) as usize;
    order[next_pos]
}

/// Trims whitespace and converts empty strings into `None`.
fn non_empty_trimmed(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_owned())
    }
}

/// Provisional (R15): plain-data metadata displayed on the Continue card.
///
/// Save progress, device, and timestamp come strictly from save-relay metadata
/// and filesystem mtime; the launcher never parses binary save file contents.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContinueCardSummary {
    pub save_name: Option<String>,
    pub progress_summary: Option<String>,
    pub last_device: Option<String>,
    pub updated_at_utc: Option<String>,
    pub file_mtime_unix_secs: Option<u64>,
    pub sync_status: SaveSyncStatus,
}

impl ContinueCardSummary {
    /// Provisional (R15): builds the Continue card strictly from relay metadata
    /// and save-file mtime without reading or parsing save file bytes.
    pub fn from_relay_and_mtime(
        slot: Option<&SaveSlotSummary>,
        file_mtime_unix_secs: Option<u64>,
        sync_status: SaveSyncStatus,
    ) -> Self {
        match slot {
            Some(slot) => Self {
                save_name: non_empty_trimmed(&slot.display_name)
                    .or_else(|| non_empty_trimmed(&slot.slot_id)),
                progress_summary: non_empty_trimmed(&slot.progress_summary),
                last_device: non_empty_trimmed(&slot.last_device),
                updated_at_utc: non_empty_trimmed(&slot.updated_at_utc),
                file_mtime_unix_secs,
                sync_status,
            },
            None => Self {
                save_name: None,
                progress_summary: None,
                last_device: None,
                updated_at_utc: None,
                file_mtime_unix_secs,
                sync_status,
            },
        }
    }
}

/// Pure, controller-first view model for the Continue card (provisional R15).
///
/// Progress comes strictly from relay metadata and filesystem mtime; save
/// formats are never parsed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ContinueViewModel {
    card: ContinueCardSummary,
    generation_verified: bool,
}

impl ContinueViewModel {
    /// Creates a Continue view model from relay metadata, mtime, and setup readiness.
    pub fn new(card: ContinueCardSummary, generation_verified: bool) -> Self {
        Self {
            card,
            generation_verified,
        }
    }

    /// Returns the Continue card summary metadata.
    pub const fn card(&self) -> &ContinueCardSummary {
        &self.card
    }

    /// Returns whether a verified generated runtime is ready to launch.
    pub const fn generation_verified(&self) -> bool {
        self.generation_verified
    }

    /// Returns whether the primary Continue action can launch the game.
    pub const fn can_continue(&self) -> bool {
        self.generation_verified
    }

    /// Returns the primary button label (`"Continue"` when verified, `"Setup Required"` otherwise).
    pub const fn primary_action_label(&self) -> &'static str {
        if self.generation_verified {
            "Continue"
        } else {
            "Setup Required"
        }
    }

    /// Updates the displayed save-relay sync status.
    pub fn set_sync_status(&mut self, status: SaveSyncStatus) {
        self.card.sync_status = status;
    }

    /// Updates the observed save-file modification timestamp (Unix seconds).
    pub fn set_file_mtime(&mut self, file_mtime_unix_secs: Option<u64>) {
        self.card.file_mtime_unix_secs = file_mtime_unix_secs;
    }

    /// Updates whether a verified generated runtime exists.
    pub fn set_generation_verified(&mut self, verified: bool) {
        self.generation_verified = verified;
    }

    /// Updates relay-derived fields without parsing save bytes (provisional R15).
    pub fn set_relay_slot(&mut self, slot: Option<&SaveSlotSummary>) {
        let mtime = self.card.file_mtime_unix_secs;
        let sync = self.card.sync_status;
        self.card = ContinueCardSummary::from_relay_and_mtime(slot, mtime, sync);
    }
}

/// Explicit user consent state for running a local build toolchain during Setup.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ToolchainConsent {
    NotRequired,
    Pending,
    Granted,
    Declined,
}

impl ToolchainConsent {
    /// Returns `true` when local build stages may run (`NotRequired` or `Granted`).
    pub const fn allows_build(self) -> bool {
        matches!(self, Self::NotRequired | Self::Granted)
    }
}

/// Focus targets on the Setup page.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupFocus {
    SelectCopy,
    ToolchainConsent,
    PrimaryAction,
    Back,
}

/// Controller actions understood by [`SetupViewModel`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupAction {
    Next,
    Previous,
    Confirm,
    Back,
}

/// Effects emitted by [`SetupViewModel`] for adapter execution.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupEffect {
    BrowseCopy,
    ToggleToolchainConsent,
    StartOrRetrySetup,
    ExitToContinue,
}

/// Plain-language refusal reason for a rejected game copy.
pub const fn copy_refusal_message(reason: CopyRefusalReason) -> &'static str {
    match reason {
        CopyRefusalReason::WrongGame => {
            "Selected copy is not the supported game (program ID mismatch)."
        }
        CopyRefusalReason::WrongUpdate => {
            "Selected copy does not match the required update version."
        }
        CopyRefusalReason::WrongBuild => "Selected copy does not match the supported build ID.",
        CopyRefusalReason::Damaged => "Selected copy failed integrity or decompression checks.",
        CopyRefusalReason::Incomplete => {
            "Selected copy is missing required executable or RomFS files."
        }
        CopyRefusalReason::FileChanged => {
            "Selected copy changed or was not a regular file during verification."
        }
    }
}

/// Pure, controller-first view model for the Setup page.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SetupViewModel {
    state: SetupState,
    generation_verified: bool,
    progress_per_mille: u16,
    status_message: String,
    toolchain_consent: ToolchainConsent,
    focus: SetupFocus,
}

impl SetupViewModel {
    /// Creates a Setup view model matching the initial setup state.
    pub fn new(state: SetupState, generation_verified: bool) -> Self {
        let mut vm = Self {
            state,
            generation_verified,
            progress_per_mille: 0,
            status_message: String::new(),
            toolchain_consent: ToolchainConsent::NotRequired,
            focus: SetupFocus::PrimaryAction,
        };
        vm.apply_default_progress();
        vm.ensure_valid_focus();
        vm
    }

    /// Returns the current underlying setup state.
    pub const fn state(&self) -> SetupState {
        self.state
    }

    /// Returns whether a previously verified runtime generation already exists.
    pub const fn generation_verified(&self) -> bool {
        self.generation_verified
    }

    /// Progress in per-mille (`0..=1000`).
    pub const fn progress_per_mille(&self) -> u16 {
        self.progress_per_mille
    }

    /// Returns the current redacted status line for display.
    pub fn status_message(&self) -> &str {
        &self.status_message
    }

    /// Returns the user's toolchain provisioning consent state.
    pub const fn toolchain_consent(&self) -> ToolchainConsent {
        self.toolchain_consent
    }

    /// Returns the currently focused control on the Setup page.
    pub const fn focus(&self) -> SetupFocus {
        self.focus
    }

    /// Returns the active or terminal setup stage, or `None` when `Ready`.
    pub const fn stage(&self) -> Option<SetupStage> {
        match self.state {
            SetupState::InProgress { stage, .. }
            | SetupState::Failed { stage, .. }
            | SetupState::Cancelled { stage, .. } => Some(stage),
            SetupState::Ready { .. } => None,
        }
    }

    /// Returns a human-readable label for the current setup stage or terminal outcome.
    pub const fn stage_label(&self) -> &'static str {
        match self.state {
            SetupState::InProgress {
                stage: SetupStage::CopyVerification,
                ..
            } => "Copy verification",
            SetupState::InProgress {
                stage: SetupStage::SyntheticBuild,
                ..
            } => "Build",
            SetupState::Ready { .. } => "Ready",
            SetupState::Failed { .. } => "Failed",
            SetupState::Cancelled { .. } => "Cancelled",
        }
    }

    /// Returns the typed copy-rejection reason when setup failed at copy verification.
    pub const fn refusal_reason(&self) -> Option<CopyRefusalReason> {
        match self.state {
            SetupState::Failed {
                failure: SetupFailure::CopyRejected { reason },
                ..
            } => Some(reason),
            _ => None,
        }
    }

    /// Returns a plain-language copy refusal message when setup failed at copy verification.
    pub const fn refusal_message(&self) -> Option<&'static str> {
        match self.refusal_reason() {
            Some(reason) => Some(copy_refusal_message(reason)),
            None => None,
        }
    }

    /// Returns a plain-language failure message for any failed setup state.
    pub const fn failure_message(&self) -> Option<&'static str> {
        match self.state {
            SetupState::Failed {
                failure: SetupFailure::CopyRejected { reason },
                ..
            } => Some(copy_refusal_message(reason)),
            SetupState::Failed {
                failure: SetupFailure::BuildFailed,
                ..
            } => Some("Local build failed. Verify toolchain availability and retry."),
            _ => None,
        }
    }

    /// Synchronizes the view model with a new [`SetupState`] and verification flag.
    pub fn sync_state(&mut self, state: SetupState, generation_verified: bool) {
        self.state = state;
        self.generation_verified = generation_verified;
        self.apply_default_progress();
        self.ensure_valid_focus();
    }

    /// Updates progress (`0..=1000`) and status text, redacting any path syntax.
    pub fn set_progress(&mut self, progress_per_mille: u16, status_message: impl Into<String>) {
        self.progress_per_mille = progress_per_mille.min(1000);
        let msg = status_message.into();
        // Scrub strings containing path separators or `~` so local paths never reach UI state.
        self.status_message = if contains_path_syntax(&msg) {
            "<redacted>".to_owned()
        } else {
            msg
        };
    }

    /// Sets the toolchain consent state and keeps focus valid.
    pub fn set_toolchain_consent(&mut self, consent: ToolchainConsent) {
        self.toolchain_consent = consent;
        self.ensure_valid_focus();
    }

    /// Ordered list of currently reachable focus targets.
    pub fn focus_order(&self) -> Vec<SetupFocus> {
        let mut order = Vec::with_capacity(4);
        if !matches!(self.state, SetupState::Ready { .. }) {
            order.push(SetupFocus::SelectCopy);
            if self.toolchain_consent != ToolchainConsent::NotRequired {
                order.push(SetupFocus::ToolchainConsent);
            }
            order.push(SetupFocus::PrimaryAction);
        }
        if self.generation_verified {
            order.push(SetupFocus::Back);
        }
        order
    }

    /// Applies one controller action and returns any emitted effect.
    pub fn handle(&mut self, action: SetupAction) -> Option<SetupEffect> {
        let order = self.focus_order();
        if order.is_empty() {
            return None;
        }
        match action {
            SetupAction::Next => {
                self.focus = cycle_focus(&order, self.focus, 1);
                None
            }
            SetupAction::Previous => {
                self.focus = cycle_focus(&order, self.focus, -1);
                None
            }
            SetupAction::Back => self
                .generation_verified
                .then_some(SetupEffect::ExitToContinue),
            SetupAction::Confirm => match self.focus {
                SetupFocus::SelectCopy => Some(SetupEffect::BrowseCopy),
                SetupFocus::ToolchainConsent => {
                    self.toolchain_consent = match self.toolchain_consent {
                        ToolchainConsent::Granted => ToolchainConsent::Declined,
                        ToolchainConsent::Pending | ToolchainConsent::Declined => {
                            ToolchainConsent::Granted
                        }
                        ToolchainConsent::NotRequired => ToolchainConsent::NotRequired,
                    };
                    Some(SetupEffect::ToggleToolchainConsent)
                }
                SetupFocus::PrimaryAction => {
                    // Gate starting/retrying a local build until toolchain consent is granted.
                    if !self.toolchain_consent.allows_build() {
                        self.status_message =
                            "Toolchain consent is required before building.".to_owned();
                        self.focus = SetupFocus::ToolchainConsent;
                        return None;
                    }
                    Some(SetupEffect::StartOrRetrySetup)
                }
                SetupFocus::Back => self
                    .generation_verified
                    .then_some(SetupEffect::ExitToContinue),
            },
        }
    }

    /// Sets default progress per-mille and status text matching `self.state`.
    ///
    /// `Failed` and `Cancelled` update only `self.status_message` and preserve
    /// `self.progress_per_mille`.
    fn apply_default_progress(&mut self) {
        match self.state {
            SetupState::InProgress {
                stage: SetupStage::CopyVerification,
                ..
            } => {
                self.progress_per_mille = 0;
                self.status_message = "Verifying game copy...".to_owned();
            }
            SetupState::InProgress {
                stage: SetupStage::SyntheticBuild,
                ..
            } => {
                self.progress_per_mille = 500;
                self.status_message = "Building verified runtime...".to_owned();
            }
            SetupState::Ready { .. } => {
                self.progress_per_mille = 1000;
                self.status_message = "Setup complete.".to_owned();
            }
            SetupState::Failed { .. } => {
                self.status_message = self.failure_message().unwrap_or("Setup failed.").to_owned();
            }
            SetupState::Cancelled { .. } => {
                self.status_message = "Setup cancelled.".to_owned();
            }
        }
    }

    /// Keeps Setup focus on a valid control, prioritizing `PrimaryAction`
    /// after failure or cancellation so retry is immediately reachable.
    fn ensure_valid_focus(&mut self) {
        let order = self.focus_order();
        if order.is_empty() {
            return;
        }
        if matches!(
            self.state,
            SetupState::Failed { .. } | SetupState::Cancelled { .. }
        ) && order.contains(&SetupFocus::PrimaryAction)
        {
            self.focus = SetupFocus::PrimaryAction;
        } else if !order.contains(&self.focus) {
            self.focus = order[0];
        }
    }
}

/// Focus targets on the Settings page (provisional R10).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsFocus {
    ResolutionScale,
    UpscalingFilter,
    FrameCap,
    Extras,
    Apply,
    Back,
}

/// Controller actions understood by [`SettingsViewModel`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsAction {
    NextField,
    PreviousField,
    Increment,
    Decrement,
    Confirm,
    Back,
}

/// Effects emitted by [`SettingsViewModel`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsEffect {
    Apply(Settings),
    Discard,
}

/// Pure, controller-first per-field editor for the Settings page.
///
/// Field mapping (resolution scale `0..=4`, upscaling filter `0..=2`,
/// `HOS_FPS_CAP`, extras off by default) is provisional (R10).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SettingsViewModel {
    launcher_focus: LauncherFocus,
    focus: SettingsFocus,
}

impl SettingsViewModel {
    const FOCUS_ORDER: [SettingsFocus; 6] = [
        SettingsFocus::ResolutionScale,
        SettingsFocus::UpscalingFilter,
        SettingsFocus::FrameCap,
        SettingsFocus::Extras,
        SettingsFocus::Apply,
        SettingsFocus::Back,
    ];

    /// Creates a Settings view model wrapping [`LauncherFocus`].
    pub const fn new(settings: Settings) -> Self {
        Self {
            launcher_focus: LauncherFocus::new(settings),
            focus: SettingsFocus::Apply,
        }
    }

    /// Returns an immutable reference to the underlying [`LauncherFocus`].
    pub const fn launcher_focus(&self) -> &LauncherFocus {
        &self.launcher_focus
    }

    /// Returns a mutable reference to the underlying [`LauncherFocus`].
    pub fn launcher_focus_mut(&mut self) -> &mut LauncherFocus {
        &mut self.launcher_focus
    }

    /// Returns the currently focused per-field control on the Settings page.
    pub const fn focus(&self) -> SettingsFocus {
        self.focus
    }

    /// Returns whether the Settings draft editor is currently open.
    pub const fn is_open(&self) -> bool {
        self.launcher_focus.draft_settings().is_some()
    }

    /// Returns the currently committed settings.
    pub const fn committed(&self) -> Settings {
        self.launcher_focus.settings()
    }

    /// Returns the uncommitted draft settings while open, or `None` when closed.
    pub const fn draft(&self) -> Option<Settings> {
        self.launcher_focus.draft_settings()
    }

    /// Active resolution scale (`0..=4`, provisional R10).
    pub const fn resolution_scale(&self) -> u8 {
        match self.launcher_focus.draft_resolution_scale() {
            Some(scale) => scale,
            None => self.launcher_focus.resolution_scale(),
        }
    }

    /// Active upscaling filter (`0..=2`, provisional R10).
    pub const fn upscaling_filter(&self) -> u8 {
        match self.launcher_focus.draft_upscaling_filter() {
            Some(filter) => filter,
            None => self.launcher_focus.upscaling_filter(),
        }
    }

    /// Active `HOS_FPS_CAP` value (`0` for 60 FPS, `30` for 30 FPS, provisional R10).
    pub const fn hos_fps_cap(&self) -> u32 {
        let active = match self.launcher_focus.draft_settings() {
            Some(draft) => draft,
            None => self.launcher_focus.settings(),
        };
        hos_fps_cap(active.frame_cap())
    }

    /// Whether optional base extras are enabled (off by default, provisional R10).
    pub const fn extras_enabled(&self) -> bool {
        match self.launcher_focus.draft_settings() {
            Some(draft) => draft.extras_enabled(),
            None => self.launcher_focus.settings().extras_enabled(),
        }
    }

    /// Returns whether the open draft differs from the committed settings or cached scales.
    pub fn is_dirty(&self) -> bool {
        match self.launcher_focus.draft_settings() {
            Some(draft) => {
                draft != self.launcher_focus.settings()
                    || self.resolution_scale() != self.launcher_focus.resolution_scale()
                    || self.upscaling_filter() != self.launcher_focus.upscaling_filter()
            }
            None => false,
        }
    }

    /// Opens the Settings draft from the committed settings, focusing `Apply`.
    pub fn open(&mut self) {
        if !self.is_open() {
            if self.launcher_focus.focus() == crate::launcher_focus::Focus::Continue {
                self.launcher_focus.handle(FocusAction::Next);
            }
            self.launcher_focus.handle(FocusAction::Confirm);
        }
        self.focus = SettingsFocus::Apply;
        self.sync_control_focus();
    }

    /// Closes the Settings draft, discarding uncommitted changes.
    pub fn close(&mut self) {
        if self.is_open() {
            self.launcher_focus.handle(FocusAction::Back);
        }
        self.focus = SettingsFocus::Apply;
    }

    /// Replaces the open draft with `settings`, returning `false` if Settings is closed.
    pub fn set_draft_settings(&mut self, settings: Settings) -> bool {
        self.launcher_focus.set_draft_settings(settings)
    }

    /// Applies one per-field Settings action and returns any commit/discard effect.
    pub fn handle(&mut self, action: SettingsAction) -> Option<SettingsEffect> {
        if !self.is_open() {
            return None;
        }
        match action {
            SettingsAction::NextField => {
                self.focus = cycle_focus(&Self::FOCUS_ORDER, self.focus, 1);
                self.sync_control_focus();
                None
            }
            SettingsAction::PreviousField => {
                self.focus = cycle_focus(&Self::FOCUS_ORDER, self.focus, -1);
                self.sync_control_focus();
                None
            }
            SettingsAction::Increment => {
                self.adjust_focused(1);
                None
            }
            SettingsAction::Decrement => {
                self.adjust_focused(-1);
                None
            }
            SettingsAction::Back => {
                self.close();
                Some(SettingsEffect::Discard)
            }
            SettingsAction::Confirm => self.confirm_focused(),
        }
    }

    /// Adjusts the currently focused setting by `delta`, or swaps `Apply`/`Back` focus.
    fn adjust_focused(&mut self, delta: i8) {
        match self.focus {
            SettingsFocus::ResolutionScale => {
                self.launcher_focus.step_resolution_scale(delta);
            }
            SettingsFocus::UpscalingFilter => {
                self.launcher_focus.step_upscaling_filter(delta);
            }
            SettingsFocus::FrameCap => {
                self.launcher_focus.toggle_frame_cap();
            }
            SettingsFocus::Extras => {
                self.launcher_focus.toggle_extras();
            }
            SettingsFocus::Apply | SettingsFocus::Back => {
                self.focus = if self.focus == SettingsFocus::Apply {
                    SettingsFocus::Back
                } else {
                    SettingsFocus::Apply
                };
                self.sync_control_focus();
            }
        }
    }

    /// Confirms the focused Settings item: cycles scalar/toggle fields or
    /// commits/discards on `Apply`/`Back`.
    fn confirm_focused(&mut self) -> Option<SettingsEffect> {
        match self.focus {
            SettingsFocus::ResolutionScale => {
                let next = (self.resolution_scale() + 1) % (MAX_RESOLUTION_SCALE + 1);
                let delta = next as i8 - self.resolution_scale() as i8;
                self.launcher_focus.step_resolution_scale(delta);
                None
            }
            SettingsFocus::UpscalingFilter => {
                let next = (self.upscaling_filter() + 1) % (MAX_UPSCALING_FILTER + 1);
                let delta = next as i8 - self.upscaling_filter() as i8;
                self.launcher_focus.step_upscaling_filter(delta);
                None
            }
            SettingsFocus::FrameCap => {
                self.launcher_focus.toggle_frame_cap();
                None
            }
            SettingsFocus::Extras => {
                self.launcher_focus.toggle_extras();
                None
            }
            SettingsFocus::Apply => {
                self.launcher_focus.set_settings_control_focus(true);
                match self.launcher_focus.handle(FocusAction::Confirm) {
                    Some(FocusEffect::ApplySettings(settings)) => {
                        self.focus = SettingsFocus::Apply;
                        Some(SettingsEffect::Apply(settings))
                    }
                    _ => None,
                }
            }
            SettingsFocus::Back => {
                self.close();
                Some(SettingsEffect::Discard)
            }
        }
    }

    /// Mirrors `Back` vs non-`Back` focus into the underlying [`LauncherFocus`].
    fn sync_control_focus(&mut self) {
        if self.focus == SettingsFocus::Back {
            self.launcher_focus.set_settings_control_focus(false);
        } else {
            self.launcher_focus.set_settings_control_focus(true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Architecture, TargetPlatform};

    fn sample_slot(id: &str) -> SaveSlotSummary {
        SaveSlotSummary {
            slot_id: id.to_owned(),
            display_name: "Link".to_owned(),
            progress_summary: "Forest Temple".to_owned(),
            last_device: "Steam Deck".to_owned(),
            updated_at_utc: "2026-12-03T21:00:00Z".to_owned(),
            has_backup: true,
        }
    }

    fn sample_backup(id: &str, slot_id: &str) -> SaveBackupSummary {
        SaveBackupSummary {
            backup_id: id.to_owned(),
            slot_id: slot_id.to_owned(),
            created_at_utc: "2026-12-03T20:00:00Z".to_owned(),
            verified: true,
        }
    }

    #[test]
    fn page_switcher_cycles_all_five_pages_and_back_returns_to_continue() {
        let mut switcher = PageSwitcher::default();
        assert_eq!(switcher.current(), LauncherPage::Continue);

        let mut visited = vec![switcher.current()];
        for _ in 0..4 {
            let next = switcher.handle(PageNavAction::NextPage).unwrap();
            visited.push(next);
        }
        assert_eq!(visited, LauncherPage::ALL);
        assert_eq!(
            switcher.handle(PageNavAction::NextPage),
            Some(LauncherPage::Continue)
        );
        assert_eq!(
            switcher.handle(PageNavAction::PreviousPage),
            Some(LauncherPage::About)
        );
        assert_eq!(
            switcher.handle(PageNavAction::Select(LauncherPage::About)),
            None
        );
        assert_eq!(
            switcher.handle(PageNavAction::Back),
            Some(LauncherPage::Continue)
        );
        assert_eq!(switcher.handle(PageNavAction::Back), None);
    }

    #[test]
    fn saves_view_model_supports_backup_two_step_restore_and_retry() {
        let mut vm = SavesViewModel::new(
            vec![sample_slot("slot-1")],
            vec![sample_backup("bak-1", "slot-1")],
            SaveSyncStatus::Failed(SaveSyncFailure::Offline),
        );
        assert_eq!(vm.focus(), SavesFocus::Slot(0));
        assert_eq!(
            vm.focus_order(),
            vec![
                SavesFocus::Slot(0),
                SavesFocus::Backup,
                SavesFocus::Restore,
                SavesFocus::Retry,
                SavesFocus::Back,
            ]
        );

        // Confirming slot advances focus to Backup; confirming Backup emits BackupSlot.
        assert_eq!(vm.handle(SavesAction::Confirm), None);
        assert_eq!(vm.focus(), SavesFocus::Backup);
        assert_eq!(
            vm.handle(SavesAction::Confirm),
            Some(SavesEffect::BackupSlot { slot_index: 0 })
        );

        // Move to Restore: first Confirm arms, Back cancels, two Confirms emit RestoreBackup.
        assert_eq!(vm.handle(SavesAction::Next), None);
        assert_eq!(vm.focus(), SavesFocus::Restore);
        assert_eq!(vm.handle(SavesAction::Confirm), None);
        assert_eq!(vm.pending_restore_confirm(), Some(0));
        assert_eq!(vm.handle(SavesAction::Back), None);
        assert_eq!(vm.pending_restore_confirm(), None);

        assert_eq!(vm.handle(SavesAction::Confirm), None);
        assert_eq!(
            vm.handle(SavesAction::Confirm),
            Some(SavesEffect::RestoreBackup { backup_index: 0 })
        );

        // Move to Retry and confirm.
        assert_eq!(vm.handle(SavesAction::Next), None);
        assert_eq!(vm.focus(), SavesFocus::Retry);
        assert_eq!(
            vm.handle(SavesAction::Confirm),
            Some(SavesEffect::RetrySync)
        );

        // When sync recovers, Retry leaves the focus order.
        vm.set_sync_status(SaveSyncStatus::Synced);
        assert!(!vm.focus_order().contains(&SavesFocus::Retry));
        assert_ne!(vm.focus(), SavesFocus::Retry);
    }

    #[test]
    fn held_elsewhere_is_retryable_so_the_user_can_wait_and_check_again() {
        assert!(SaveSyncStatus::HeldElsewhere.is_retryable());
        let vm = SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::HeldElsewhere);
        assert_eq!(vm.focus(), SavesFocus::Retry);
        assert!(!SaveSyncStatus::Synced.is_retryable());
    }

    #[test]
    fn saves_view_model_empty_state_focuses_back_and_exits() {
        let mut vm = SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::Synced);
        assert_eq!(vm.focus(), SavesFocus::Back);
        assert_eq!(vm.selected_slot(), None);
        assert_eq!(vm.selected_backup(), None);
        assert_eq!(
            vm.handle(SavesAction::Back),
            Some(SavesEffect::ExitToContinue)
        );
    }

    #[test]
    fn about_summary_rejects_empty_or_path_like_version_and_formats_metadata() {
        let copy = CopyIdentity::new("0400486024DEC000", "v131072", "E0F3CCFA").unwrap();
        let target = TargetProfile::new(Architecture::X86_64, TargetPlatform::Linux).unwrap();

        assert_eq!(
            AboutSummary::new("   ", copy, target, LicenseInfo::gpl_v3_default()),
            Err(AboutError::EmptyAppVersion)
        );
        assert_eq!(
            AboutSummary::new(
                "/var/tmp/build",
                copy,
                target,
                LicenseInfo::gpl_v3_default()
            ),
            Err(AboutError::PrivatePathNotAllowed)
        );
        assert_eq!(
            AboutSummary::new(
                "~/oot-universal",
                copy,
                target,
                LicenseInfo::gpl_v3_default()
            ),
            Err(AboutError::PrivatePathNotAllowed)
        );

        let summary =
            AboutSummary::new("0.1.0", copy, target, LicenseInfo::gpl_v3_default()).unwrap();
        assert_eq!(summary.app_version(), "0.1.0");
        assert_eq!(
            summary.copy_tuple_display(),
            "0400486024DEC000 / v131072 / e0f3ccfa"
        );
        assert_eq!(summary.platform_summary(), "Linux (X86_64, Desktop)");
        assert_eq!(summary.license().spdx_id, "GPL-3.0-only");
    }

    #[test]
    fn about_view_model_toggles_license_details_and_handles_back() {
        let copy = CopyIdentity::new("0400486024DEC000", "v131072", "E0F3CCFA").unwrap();
        let target = TargetProfile::new(Architecture::Aarch64, TargetPlatform::MacOS).unwrap();
        let summary =
            AboutSummary::new("0.1.0", copy, target, LicenseInfo::gpl_v3_default()).unwrap();

        let mut vm = AboutViewModel::new(summary);
        assert_eq!(vm.focus(), AboutFocus::LicenseDetails);
        assert!(!vm.license_expanded());

        assert_eq!(
            vm.handle(AboutAction::Confirm),
            Some(AboutEffect::ToggleLicenseDetails)
        );
        assert!(vm.license_expanded());

        // Back collapses expanded license details before exiting.
        assert_eq!(
            vm.handle(AboutAction::Back),
            Some(AboutEffect::ToggleLicenseDetails)
        );
        assert!(!vm.license_expanded());

        // Next moves to Back, Confirm exits.
        assert_eq!(vm.handle(AboutAction::Next), None);
        assert_eq!(vm.focus(), AboutFocus::Back);
        assert_eq!(
            vm.handle(AboutAction::Confirm),
            Some(AboutEffect::ExitToContinue)
        );
    }

    #[test]
    fn continue_card_uses_only_relay_metadata_and_mtime() {
        let slot = sample_slot("slot-1");
        let card = ContinueCardSummary::from_relay_and_mtime(
            Some(&slot),
            Some(1_733_260_800),
            SaveSyncStatus::Synced,
        );
        assert_eq!(card.save_name.as_deref(), Some("Link"));
        assert_eq!(card.progress_summary.as_deref(), Some("Forest Temple"));
        assert_eq!(card.last_device.as_deref(), Some("Steam Deck"));
        assert_eq!(card.updated_at_utc.as_deref(), Some("2026-12-03T21:00:00Z"));
        assert_eq!(card.file_mtime_unix_secs, Some(1_733_260_800));

        let mut vm = ContinueViewModel::new(card, false);
        assert!(!vm.can_continue());
        assert_eq!(vm.primary_action_label(), "Setup Required");
        vm.set_generation_verified(true);
        assert!(vm.can_continue());
        assert_eq!(vm.primary_action_label(), "Continue");
        vm.set_relay_slot(None);
        assert_eq!(vm.card().save_name, None);
        assert_eq!(vm.card().progress_summary, None);
        assert_eq!(vm.card().file_mtime_unix_secs, Some(1_733_260_800));
    }

    #[test]
    fn setup_view_model_tracks_progress_refusals_and_toolchain_consent() {
        let failed = SetupState::Failed {
            attempt: crate::setup_progress::SetupProgress::new().attempt(),
            stage: SetupStage::CopyVerification,
            failure: SetupFailure::CopyRejected {
                reason: CopyRefusalReason::WrongBuild,
            },
        };
        let mut vm = SetupViewModel::new(failed, false);
        assert_eq!(vm.stage(), Some(SetupStage::CopyVerification));
        assert_eq!(vm.stage_label(), "Failed");
        assert_eq!(vm.refusal_reason(), Some(CopyRefusalReason::WrongBuild));
        assert!(vm.refusal_message().is_some());
        assert_eq!(vm.focus(), SetupFocus::PrimaryAction);

        vm.set_toolchain_consent(ToolchainConsent::Pending);
        assert_eq!(
            vm.handle(SetupAction::Confirm),
            None,
            "build/retry is refused until toolchain consent is granted"
        );
        assert_eq!(vm.focus(), SetupFocus::ToolchainConsent);
        assert_eq!(
            vm.handle(SetupAction::Confirm),
            Some(SetupEffect::ToggleToolchainConsent)
        );
        assert_eq!(vm.toolchain_consent(), ToolchainConsent::Granted);
        assert_eq!(vm.handle(SetupAction::Next), None);
        assert_eq!(vm.focus(), SetupFocus::PrimaryAction);
        assert_eq!(
            vm.handle(SetupAction::Confirm),
            Some(SetupEffect::StartOrRetrySetup)
        );

        vm.set_progress(750, "Compiling /secret/path/file.c");
        assert_eq!(vm.progress_per_mille(), 750);
        assert_eq!(vm.status_message(), "<redacted>");
    }

    #[test]
    fn settings_view_model_edits_all_provisional_r10_fields() {
        let mut vm = SettingsViewModel::new(Settings::default());
        assert!(!vm.is_open());
        assert_eq!(vm.resolution_scale(), 1);
        assert_eq!(vm.upscaling_filter(), 0);
        assert_eq!(vm.hos_fps_cap(), 0);
        assert!(!vm.extras_enabled());

        vm.open();
        assert!(vm.is_open());
        assert_eq!(vm.focus(), SettingsFocus::Apply);

        // Move through Back -> ResolutionScale -> UpscalingFilter -> FrameCap -> Extras.
        assert_eq!(vm.handle(SettingsAction::NextField), None);
        assert_eq!(vm.focus(), SettingsFocus::Back);
        assert_eq!(vm.handle(SettingsAction::NextField), None);
        assert_eq!(vm.focus(), SettingsFocus::ResolutionScale);
        vm.handle(SettingsAction::Increment);
        vm.handle(SettingsAction::Increment);
        assert_eq!(vm.resolution_scale(), 3);

        vm.handle(SettingsAction::NextField);
        assert_eq!(vm.focus(), SettingsFocus::UpscalingFilter);
        vm.handle(SettingsAction::Increment);
        vm.handle(SettingsAction::Increment);
        vm.handle(SettingsAction::Increment); // clamps at 2
        assert_eq!(vm.upscaling_filter(), 2);

        vm.handle(SettingsAction::NextField);
        assert_eq!(vm.focus(), SettingsFocus::FrameCap);
        vm.handle(SettingsAction::Confirm);
        assert_eq!(vm.hos_fps_cap(), 30);

        vm.handle(SettingsAction::NextField);
        assert_eq!(vm.focus(), SettingsFocus::Extras);
        assert!(!vm.extras_enabled());
        vm.handle(SettingsAction::Confirm);
        assert!(vm.extras_enabled());
        assert!(vm.is_dirty());

        // Apply commits all edits.
        vm.handle(SettingsAction::NextField);
        assert_eq!(vm.focus(), SettingsFocus::Apply);
        let Some(SettingsEffect::Apply(applied)) = vm.handle(SettingsAction::Confirm) else {
            panic!("expected Apply");
        };
        assert!(!vm.is_open());
        assert_eq!(applied.frame_cap(), crate::FrameCap::Fps30);
        assert!(applied.extras_enabled());
        assert_eq!(vm.hos_fps_cap(), 30);
        assert_eq!(vm.resolution_scale(), 3);
        assert_eq!(vm.upscaling_filter(), 2);
    }

    #[test]
    fn page_switcher_for_launch_routes_game_mode_directly_to_continue() {
        assert_eq!(
            PageSwitcher::initial_for(false, LaunchMode::Standard),
            LauncherPage::Setup
        );
        assert_eq!(
            PageSwitcher::initial_for(true, LaunchMode::Standard),
            LauncherPage::Continue
        );
        assert_eq!(
            PageSwitcher::initial_for(false, LaunchMode::GameMode),
            LauncherPage::Continue
        );
        assert_eq!(
            PageSwitcher::initial_for(true, LaunchMode::GameMode),
            LauncherPage::Continue
        );
        assert_eq!(
            PageSwitcher::for_launch(false, LaunchMode::GameMode).current(),
            LauncherPage::Continue
        );
        assert_eq!(LaunchMode::default(), LaunchMode::Standard);
        assert_eq!(SteamShortcutState::default(), SteamShortcutState::Unknown);
    }
}
