//! The launcher application: page models composed behind one input.

use oot_contracts::continue_session::{
    ContinueSession, Effect as SessionEffect, Event as SessionEvent, State as SessionState,
};
use oot_contracts::launcher_focus::{
    Action as FocusAction, Effect as FocusEffect, Focus, LauncherFocus,
};
use oot_contracts::setup_progress::{AttemptId, SetupEvent, SetupProgress, SetupStage, SetupState};
use oot_contracts::{
    AboutEffect, AboutSummary, AboutViewModel, LauncherPage, PageNavAction, PageSwitcher,
    SaveSyncStatus, SavesEffect, SavesViewModel, Settings,
};

use crate::input::Nav;
use crate::view::{AboutSnapshot, SavesSnapshot, Snapshot};

/// Work for an adapter to perform.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppEffect {
    /// A Continue-session step (pull, launch or push).
    Session(SessionEffect),
    /// Persist the complete settings value that was just committed.
    ApplySettings(Settings),
    /// Begin the setup attempt with this identity.
    StartSetup { attempt: AttemptId },
    /// A save backup, restore or sync retry. Leaving the page is handled
    /// inside the app and never appears here.
    Saves(SavesEffect),
}

/// Completions an adapter feeds back.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AppEvent {
    Setup(SetupEvent),
    Session(SessionEvent),
    SyncStatus(SaveSyncStatus),
}

/// Composes the page models and routes one [`Nav`] input to the right one.
#[derive(Debug)]
pub struct App {
    pages: PageSwitcher,
    focus: LauncherFocus,
    saves: SavesViewModel,
    about: AboutViewModel,
    session: ContinueSession,
    setup: SetupProgress,
    generation_verified: bool,
}

impl App {
    /// Creates the app. Without a verified generation the first page is Setup
    /// and Continue is refused until setup reaches `Ready`.
    pub fn new(
        settings: Settings,
        saves: SavesViewModel,
        about: AboutSummary,
        generation_verified: bool,
    ) -> Self {
        let initial = if generation_verified {
            LauncherPage::Continue
        } else {
            LauncherPage::Setup
        };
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
        Self {
            pages: PageSwitcher::new(initial),
            focus: LauncherFocus::new(settings),
            saves,
            about: AboutViewModel::new(about),
            session: ContinueSession::new(),
            setup,
            generation_verified,
        }
    }

    /// Returns the effect the adapter must run once at startup: the first
    /// setup attempt when no generation is verified, otherwise nothing.
    pub fn start(&self) -> Option<AppEffect> {
        (!self.generation_verified).then(|| AppEffect::StartSetup {
            attempt: self.setup.attempt(),
        })
    }

    /// Opens a page directly, for adapters such as tabs. Returns whether the
    /// page changed.
    pub fn select_page(&mut self, page: LauncherPage) -> bool {
        let changed = self.pages.handle(PageNavAction::Select(page)).is_some();
        self.sync_focus();
        changed
    }

    /// Replaces the draft settings while the Settings page is open.
    pub fn set_draft_settings(&mut self, settings: Settings) -> bool {
        self.focus.set_draft_settings(settings)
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
            LauncherPage::Continue | LauncherPage::Settings => self.press_focus(nav),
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
                    if first_time && self.pages.current() == LauncherPage::Setup {
                        self.select_page(LauncherPage::Continue);
                    }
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
                None
            }
        }
    }

    /// Plain-data view of the whole app.
    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            page: self.pages.current(),
            generation_verified: self.generation_verified,
            continue_focus: self.focus.focus(),
            settings: self.focus.settings(),
            draft_settings: self.focus.draft_settings(),
            session: self.session.state(),
            setup: self.setup.state(),
            setup_attempt: self.setup.attempt(),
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
        }
    }

    fn press_focus(&mut self, nav: Nav) -> Option<AppEffect> {
        let effect = self.focus.handle(nav.focus_action()?);
        let page = if self.focus.draft_settings().is_some() {
            LauncherPage::Settings
        } else {
            LauncherPage::Continue
        };
        self.pages.select(page);
        match effect? {
            FocusEffect::ApplySettings(settings) => Some(AppEffect::ApplySettings(settings)),
            FocusEffect::Continue => self.continue_requested(),
        }
    }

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

    fn press_setup(&mut self, nav: Nav) -> Option<AppEffect> {
        match nav {
            Nav::Confirm => self
                .setup
                .retry()
                .ok()
                .map(|attempt| AppEffect::StartSetup { attempt }),
            Nav::Back if self.generation_verified => {
                self.pages.handle(PageNavAction::Back);
                None
            }
            _ => None,
        }
    }

    fn press_saves(&mut self, nav: Nav) -> Option<AppEffect> {
        match self.saves.handle(nav.saves_action()?)? {
            SavesEffect::ExitToContinue => {
                self.pages.handle(PageNavAction::Back);
                None
            }
            effect => Some(AppEffect::Saves(effect)),
        }
    }

    fn press_about(&mut self, nav: Nav) -> Option<AppEffect> {
        if let Some(AboutEffect::ExitToContinue) = self.about.handle(nav.about_action()?) {
            self.pages.handle(PageNavAction::Back);
        }
        None
    }

    /// Keeps the focus model's Settings draft in step with the active page.
    fn sync_focus(&mut self) {
        let on_settings = self.pages.current() == LauncherPage::Settings;
        let open = self.focus.draft_settings().is_some();
        if on_settings && !open {
            if self.focus.focus() == Focus::Continue {
                self.focus.handle(FocusAction::Next);
            }
            self.focus.handle(FocusAction::Confirm);
        } else if !on_settings && open {
            self.focus.handle(FocusAction::Back);
        }
    }
}
