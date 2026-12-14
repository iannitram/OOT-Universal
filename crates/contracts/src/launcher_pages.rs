//! Pure, controller-first view models for launcher pages and top-level
//! page navigation.
//!
//! These models own no UI toolkit, filesystem, network, or runtime state.
//! Adapters feed domain snapshots and controller actions in, and execute the
//! returned typed effects.

use std::fmt;

use crate::{CopyIdentity, TargetProfile};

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

    pub fn slots(&self) -> &[SaveSlotSummary] {
        &self.slots
    }

    pub fn backups(&self) -> &[SaveBackupSummary] {
        &self.backups
    }

    pub const fn selected_slot(&self) -> Option<usize> {
        if self.slots.is_empty() {
            None
        } else {
            Some(self.selected_slot)
        }
    }

    pub const fn selected_backup(&self) -> Option<usize> {
        if self.backups.is_empty() {
            None
        } else {
            Some(self.selected_backup)
        }
    }

    pub const fn sync_status(&self) -> SaveSyncStatus {
        self.sync_status
    }

    pub const fn focus(&self) -> SavesFocus {
        self.focus
    }

    pub const fn pending_restore_confirm(&self) -> Option<usize> {
        self.pending_restore_confirm
    }

    /// Updates sync status and keeps focus on an enabled control.
    pub fn set_sync_status(&mut self, status: SaveSyncStatus) {
        self.sync_status = status;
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

    fn move_focus(&mut self, delta: isize) {
        let order = self.focus_order();
        if order.is_empty() {
            self.focus = SavesFocus::Back;
            return;
        }
        let current_pos = order
            .iter()
            .position(|&item| item == self.focus)
            .unwrap_or(0);
        let len = order.len() as isize;
        let next_pos = (current_pos as isize + delta).rem_euclid(len) as usize;
        self.focus = order[next_pos];
    }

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

    pub fn app_version(&self) -> &str {
        &self.app_version
    }

    pub const fn supported_copy(&self) -> CopyIdentity {
        self.supported_copy
    }

    pub const fn target_profile(&self) -> TargetProfile {
        self.target_profile
    }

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
    pub const fn new(summary: AboutSummary) -> Self {
        Self {
            summary,
            focus: AboutFocus::LicenseDetails,
            license_expanded: false,
        }
    }

    pub const fn summary(&self) -> &AboutSummary {
        &self.summary
    }

    pub const fn focus(&self) -> AboutFocus {
        self.focus
    }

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
}
