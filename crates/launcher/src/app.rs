//! The launcher application: page models composed behind one input.

use std::cell::Cell;

use oot_contracts::continue_session::{
    ContinueSession, Effect as SessionEffect, Event as SessionEvent, State as SessionState,
};
use oot_contracts::launcher_focus::Effect as FocusEffect;
use oot_contracts::setup_progress::{AttemptId, SetupEvent, SetupProgress, SetupStage, SetupState};
use oot_contracts::{
    AboutEffect, AboutSummary, AboutViewModel, ContinueCardSummary, ContinueViewModel, LaunchMode,
    LauncherPage, PageNavAction, PageSwitcher, SaveBackupSummary, SaveSyncStatus, SavesEffect,
    SavesViewModel, Settings, SettingsEffect, SettingsViewModel, SetupEffect, SetupViewModel,
    SteamAction, ToolchainConsent,
};

use crate::input::Nav;
use crate::view::{
    AboutSnapshot, ContinueSnapshot, SavesSnapshot, SettingsSnapshot, SetupSnapshot, Snapshot,
    SteamSnapshot,
};

/// Work for an adapter to perform.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppEffect {
    /// A Continue-session step (pull, launch or push).
    Session(SessionEffect),
    /// Persist the complete settings value that was just committed.
    ApplySettings(Settings),
    /// Begin the setup attempt with this identity.
    StartSetup { attempt: AttemptId },
    /// Browse for a game copy using a bounded file picker.
    BrowseCopy,
    /// A save backup, restore or sync retry. Leaving the page is handled
    /// inside the app and never appears here.
    Saves(SavesEffect),
    /// Steam shortcut registration, removal, or status check (provisional R18, SPEC M14).
    Steam(SteamAction),
}

/// Completions an adapter feeds back.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppEvent {
    Setup(SetupEvent),
    SetupProgress {
        attempt: AttemptId,
        progress_per_mille: u16,
    },
    Session(SessionEvent),
    SyncStatus(SaveSyncStatus),
    SaveMtime(Option<u64>),
    Steam(SteamSnapshot),
}

/// Composes the page models and routes one [`Nav`] input to the right one.
#[derive(Debug)]
pub struct App {
    pages: PageSwitcher,
    launch_mode: LaunchMode,
    settings_vm: SettingsViewModel,
    continue_vm: ContinueViewModel,
    setup_vm: SetupViewModel,
    saves: SavesViewModel,
    about: AboutViewModel,
    session: ContinueSession,
    setup: SetupProgress,
    generation_verified: bool,
    setup_started: Cell<bool>,
    steam: SteamSnapshot,
}

impl App {
    /// Creates the app in [`LaunchMode::Standard`]. Without a verified generation
    /// the first page is Setup and Continue is refused until setup reaches `Ready`.
    pub fn new(
        settings: Settings,
        saves: SavesViewModel,
        about: AboutSummary,
        generation_verified: bool,
    ) -> Self {
        Self::with_launch_mode(
            settings,
            saves,
            about,
            generation_verified,
            LaunchMode::Standard,
        )
    }

    /// Creates the app with an explicit [`LaunchMode`].
    ///
    /// [`LaunchMode::GameMode`] opens directly on `LauncherPage::Continue` with
    /// `Focus::Continue` per SPEC M14.
    pub fn with_launch_mode(
        settings: Settings,
        saves: SavesViewModel,
        about: AboutSummary,
        generation_verified: bool,
        launch_mode: LaunchMode,
    ) -> Self {
        let mut setup = SetupProgress::new();
        if generation_verified {
            // No setup runs for an already verified generation: settle the
            // model at Ready so it neither shows phantom work nor accepts
            // completions nobody asked for.
            let attempt = setup.attempt();
            for stage in [SetupStage::CopyVerification, SetupStage::SyntheticBuild] {
                setup.apply(SetupEvent::StageCompleted { attempt, stage });
            }
        }
        let continue_card = ContinueCardSummary::from_relay_and_mtime(
            saves.slots().first(),
            None,
            saves.sync_status(),
        );
        let setup_vm = SetupViewModel::new(setup.state(), generation_verified);
        Self {
            pages: PageSwitcher::for_launch(generation_verified, launch_mode),
            launch_mode,
            settings_vm: SettingsViewModel::new(settings),
            continue_vm: ContinueViewModel::new(continue_card, generation_verified),
            setup_vm,
            saves,
            about: AboutViewModel::new(about),
            session: ContinueSession::new(),
            setup,
            generation_verified,
            // Do not mark setup started until `start()` or an interactive
            // `"Start / Retry Setup"` press actually dispatches `StartSetup`.
            setup_started: Cell::new(false),
            steam: SteamSnapshot::default(),
        }
    }

    /// Returns the effect the adapter must run once at startup: the first
    /// setup attempt when no generation is verified and toolchain consent allows
    /// building, otherwise nothing.
    pub fn start(&self) -> Option<AppEffect> {
        (!self.generation_verified && self.setup_vm.toolchain_consent().allows_build()).then(|| {
            self.setup_started.set(true);
            AppEffect::StartSetup {
                attempt: self.setup.attempt(),
            }
        })
    }

    /// Configures toolchain consent for Setup.
    pub fn set_toolchain_consent(&mut self, consent: ToolchainConsent) {
        self.setup_vm.set_toolchain_consent(consent);
        if !consent.allows_build() {
            self.setup_started.set(false);
        }
    }

    /// Marks the active `InProgress` setup attempt as not yet started so an
    /// interactive `"Start / Retry Setup"` confirmation can dispatch it once
    /// prerequisites (such as selecting a game copy or granting consent) are met.
    pub fn mark_setup_unstarted(&mut self) {
        if matches!(self.setup.state(), SetupState::InProgress { .. }) {
            self.setup_started.set(false);
        }
    }

    /// Updates the Continue card's save-file mtime (provisional R15; never parses save bytes).
    pub fn set_save_mtime(&mut self, file_mtime_unix_secs: Option<u64>) {
        self.continue_vm.set_file_mtime(file_mtime_unix_secs);
    }

    /// Updates Setup progress (`0..=1000`) and redacted status text.
    pub fn set_setup_progress(
        &mut self,
        progress_per_mille: u16,
        status_message: impl Into<String>,
    ) {
        self.setup_vm
            .set_progress(progress_per_mille, status_message);
    }

    /// Replaces the Saves page backup list after a backup or restore finishes.
    pub fn set_saves_backups(&mut self, backups: Vec<SaveBackupSummary>) {
        self.saves.set_backups(backups);
    }

    /// Replaces both Saves page slot and backup summaries after save or session updates.
    pub fn set_saves_slots_and_backups(
        &mut self,
        slots: Vec<oot_contracts::SaveSlotSummary>,
        backups: Vec<SaveBackupSummary>,
    ) {
        self.saves.set_slots_and_backups(slots, backups);
    }

    /// Opens a page directly, for adapters such as tabs. Returns whether the
    /// page changed.
    pub fn select_page(&mut self, page: LauncherPage) -> bool {
        let changed = self.pages.handle(PageNavAction::Select(page)).is_some();
        self.sync_focus();
        changed
    }

    /// Requests a Steam shortcut action for the adapter to execute.
    pub const fn trigger_steam(&self, action: SteamAction) -> AppEffect {
        AppEffect::Steam(action)
    }

    /// Replaces the draft settings while the Settings page is open.
    pub fn set_draft_settings(&mut self, settings: Settings) -> bool {
        self.settings_vm.set_draft_settings(settings)
    }

    /// Applies one button press.
    pub fn press(&mut self, nav: Nav) -> Option<AppEffect> {
        if let Some(action) = nav.page_action() {
            self.pages.handle(action);
            self.sync_focus();
            return None;
        }
        if nav == Nav::Menu {
            let target = if self.pages.current() == LauncherPage::Settings {
                LauncherPage::Continue
            } else {
                LauncherPage::Settings
            };
            self.select_page(target);
            return None;
        }
        match self.pages.current() {
            LauncherPage::Continue => self.press_continue(nav),
            LauncherPage::Settings => self.press_settings(nav),
            LauncherPage::Setup => self.press_setup(nav),
            LauncherPage::Saves => self.press_saves(nav),
            LauncherPage::About => self.press_about(nav),
        }
    }

    /// Applies one adapter completion.
    pub fn apply(&mut self, event: AppEvent) -> Option<AppEffect> {
        match event {
            AppEvent::Setup(event) => {
                self.setup.apply(event);
                if matches!(self.setup.state(), SetupState::Ready { .. }) {
                    let first_time = !self.generation_verified;
                    self.generation_verified = true;
                    self.continue_vm.set_generation_verified(true);
                    if first_time && self.pages.current() == LauncherPage::Setup {
                        self.select_page(LauncherPage::Continue);
                    }
                }
                self.setup_started
                    .set(matches!(self.setup.state(), SetupState::InProgress { .. }));
                self.setup_vm
                    .sync_state(self.setup.state(), self.generation_verified);
                None
            }
            AppEvent::SetupProgress {
                attempt,
                progress_per_mille,
            } => {
                if attempt == self.setup.attempt()
                    && matches!(self.setup.state(), SetupState::InProgress { .. })
                {
                    let msg = self.setup_vm.status_message().to_owned();
                    self.setup_vm.set_progress(progress_per_mille, msg);
                }
                None
            }
            // A rejected completion (stale or unexpected) leaves the session
            // unchanged, so there is nothing to surface.
            AppEvent::Session(event) => match self.session.apply(event) {
                Ok(Some(effect)) => Some(AppEffect::Session(effect)),
                _ => None,
            },
            AppEvent::SyncStatus(status) => {
                self.saves.set_sync_status(status);
                self.continue_vm.set_sync_status(status);
                None
            }
            AppEvent::SaveMtime(mtime) => {
                self.continue_vm.set_file_mtime(mtime);
                None
            }
            AppEvent::Steam(steam) => {
                self.steam = steam;
                None
            }
        }
    }

    /// Plain-data view of the whole app.
    pub fn snapshot(&self) -> Snapshot {
        let card = self.continue_vm.card();
        Snapshot {
            page: self.pages.current(),
            launch_mode: self.launch_mode,
            generation_verified: self.generation_verified,
            continue_focus: self.settings_vm.launcher_focus().focus(),
            settings: self.settings_vm.committed(),
            draft_settings: self.settings_vm.draft(),
            session: self.session.state(),
            setup: self.setup.state(),
            setup_attempt: self.setup.attempt(),
            continue_card: ContinueSnapshot {
                has_save: card.save_name.is_some() || card.file_mtime_unix_secs.is_some(),
                save_name: card.save_name.clone(),
                progress_summary: card.progress_summary.clone(),
                last_device: card.last_device.clone(),
                updated_at_utc: card.updated_at_utc.clone(),
                file_mtime_unix_secs: card.file_mtime_unix_secs,
                sync_status: card.sync_status,
                can_continue: self.continue_vm.can_continue(),
                primary_label: self.continue_vm.primary_action_label(),
            },
            setup_view: SetupSnapshot {
                stage_label: self.setup_vm.stage_label(),
                progress_per_mille: self.setup_vm.progress_per_mille(),
                status_message: self.setup_vm.status_message().to_owned(),
                refusal_reason: self.setup_vm.refusal_reason(),
                refusal_message: self.setup_vm.refusal_message(),
                toolchain_consent: self.setup_vm.toolchain_consent(),
                focus: self.setup_vm.focus(),
            },
            settings_view: {
                let effective = self
                    .settings_vm
                    .draft()
                    .unwrap_or_else(|| self.settings_vm.committed());
                let bp = effective.button_prompts();
                let stereo = effective.stereo_mode();
                SettingsSnapshot {
                    focus: self.settings_vm.focus(),
                    resolution_scale: self.settings_vm.resolution_scale(),
                    upscaling_filter: self.settings_vm.upscaling_filter(),
                    hos_fps_cap: self.settings_vm.hos_fps_cap(),
                    extras_enabled: self.settings_vm.extras_enabled(),
                    button_prompts: bp,
                    button_prompts_label: bp.label(),
                    stereo_mode: stereo,
                    stereo_mode_label: stereo.label(),
                    sbs_video_swap: effective.sbs_video_swap(),
                    dirty: self.settings_vm.is_dirty(),
                }
            },
            saves: SavesSnapshot {
                focus: self.saves.focus(),
                slot_count: self.saves.slots().len(),
                backup_count: self.saves.backups().len(),
                selected_slot: self.saves.selected_slot(),
                selected_backup: self.saves.selected_backup(),
                sync_status: self.saves.sync_status(),
                pending_restore_confirm: self.saves.pending_restore_confirm(),
            },
            about: AboutSnapshot {
                focus: self.about.focus(),
                license_expanded: self.about.license_expanded(),
                app_version: self.about.summary().app_version().to_owned(),
                copy_tuple: self.about.summary().copy_tuple_display(),
                platform: self.about.summary().platform_summary(),
            },
            steam: self.steam,
        }
    }

    /// Handles a [`Nav`] input on the Continue page and updates Settings-open focus routing.
    fn press_continue(&mut self, nav: Nav) -> Option<AppEffect> {
        let effect = self
            .settings_vm
            .launcher_focus_mut()
            .handle(nav.focus_action()?);
        if self.settings_vm.is_open() {
            self.settings_vm.open();
            self.pages.select(LauncherPage::Settings);
        } else {
            self.pages.select(LauncherPage::Continue);
        }
        match effect? {
            FocusEffect::ApplySettings(settings) => Some(AppEffect::ApplySettings(settings)),
            FocusEffect::Continue => self.continue_requested(),
        }
    }

    /// Handles a [`Nav`] input on the Settings page and returns to Continue when closed.
    fn press_settings(&mut self, nav: Nav) -> Option<AppEffect> {
        let effect = self.settings_vm.handle(nav.settings_action()?)?;
        self.pages.select(LauncherPage::Continue);
        match effect {
            SettingsEffect::Apply(settings) => Some(AppEffect::ApplySettings(settings)),
            SettingsEffect::Discard => None,
        }
    }

    /// Starts or retries a Continue play session, or redirects to Setup if unverified.
    fn continue_requested(&mut self) -> Option<AppEffect> {
        if !self.generation_verified {
            self.pages.select(LauncherPage::Setup);
            return None;
        }
        let result = match self.session.state() {
            SessionState::Idle => self.session.start(),
            SessionState::Failed { .. } => self.session.retry(),
            _ => return None,
        };
        result.ok().map(AppEffect::Session)
    }

    /// Handles a [`Nav`] input on the Setup page, starting/retrying setup or exiting once ready.
    fn press_setup(&mut self, nav: Nav) -> Option<AppEffect> {
        if matches!(self.setup.state(), SetupState::Ready { .. }) {
            if nav == Nav::Back && self.generation_verified {
                self.pages.handle(PageNavAction::Back);
            }
            return None;
        }
        let effect = self.setup_vm.handle(nav.setup_action()?)?;
        match effect {
            SetupEffect::StartOrRetrySetup => {
                if matches!(self.setup.state(), SetupState::InProgress { .. }) {
                    if !self.setup_started.get() {
                        self.setup_started.set(true);
                        return Some(AppEffect::StartSetup {
                            attempt: self.setup.attempt(),
                        });
                    }
                    return None;
                }
                let attempt = self.setup.retry().ok()?;
                self.setup_started.set(true);
                self.setup_vm
                    .sync_state(self.setup.state(), self.generation_verified);
                Some(AppEffect::StartSetup { attempt })
            }
            SetupEffect::ExitToContinue => {
                if self.generation_verified {
                    self.pages.handle(PageNavAction::Back);
                }
                None
            }
            SetupEffect::BrowseCopy => Some(AppEffect::BrowseCopy),
            SetupEffect::ToggleToolchainConsent => None,
        }
    }

    /// Handles a [`Nav`] input on the Saves page, returning to Continue or emitting a save effect.
    fn press_saves(&mut self, nav: Nav) -> Option<AppEffect> {
        match self.saves.handle(nav.saves_action()?)? {
            SavesEffect::ExitToContinue => {
                self.pages.handle(PageNavAction::Back);
                None
            }
            effect => Some(AppEffect::Saves(effect)),
        }
    }

    /// Handles a [`Nav`] input on the About page, returning to Continue when backed out.
    fn press_about(&mut self, nav: Nav) -> Option<AppEffect> {
        if let Some(AboutEffect::ExitToContinue) = self.about.handle(nav.about_action()?) {
            self.pages.handle(PageNavAction::Back);
        }
        None
    }

    /// Keeps the Settings editor draft in step with the active page.
    fn sync_focus(&mut self) {
        let on_settings = self.pages.current() == LauncherPage::Settings;
        let open = self.settings_vm.is_open();
        if on_settings && !open {
            self.settings_vm.open();
        } else if !on_settings && open {
            self.settings_vm.close();
        }
    }
}
