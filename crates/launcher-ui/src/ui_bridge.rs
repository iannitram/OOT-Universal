//! Bridge projecting [`oot_launcher::Snapshot`] into Slint's [`MainWindow`]
//! and forwarding [`Nav`] events back to [`oot_launcher::App`].

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

use oot_contracts::continue_session::State as SessionState;
use oot_contracts::launcher_focus::Focus;
use oot_contracts::setup_progress::SetupState;
use oot_contracts::{
    AboutFocus, LauncherPage, LicenseInfo, SaveSyncStatus, SavesFocus, SettingsFocus, SetupFocus,
    ToolchainConsent,
};
use oot_launcher::{App, AppEffect, AppEvent, Nav, Snapshot};

slint::include_modules!();

/// Converts a Slint `nav(int)` callback code into [`Nav`].
///
/// Unknown codes return `None` and are safely ignored.
pub const fn nav_from_code(code: i32) -> Option<Nav> {
    match code {
        0 => Some(Nav::Up),
        1 => Some(Nav::Down),
        2 => Some(Nav::Left),
        3 => Some(Nav::Right),
        4 => Some(Nav::Confirm),
        5 => Some(Nav::Back),
        6 => Some(Nav::Menu),
        7 => Some(Nav::PageNext),
        8 => Some(Nav::PagePrev),
        _ => None,
    }
}

/// Converts [`Nav`] into its Slint callback integer code (`0..=8`).
pub const fn code_from_nav(nav: Nav) -> i32 {
    match nav {
        Nav::Up => 0,
        Nav::Down => 1,
        Nav::Left => 2,
        Nav::Right => 3,
        Nav::Confirm => 4,
        Nav::Back => 5,
        Nav::Menu => 6,
        Nav::PageNext => 7,
        Nav::PagePrev => 8,
    }
}

/// Maps a tab index (`0..=4`) to [`LauncherPage`].
pub const fn page_from_index(index: i32) -> Option<LauncherPage> {
    match index {
        0 => Some(LauncherPage::Continue),
        1 => Some(LauncherPage::Setup),
        2 => Some(LauncherPage::Settings),
        3 => Some(LauncherPage::Saves),
        4 => Some(LauncherPage::About),
        _ => None,
    }
}

/// Maps [`LauncherPage`] to its tab index (`0..=4`).
pub const fn index_from_page(page: LauncherPage) -> i32 {
    match page {
        LauncherPage::Continue => 0,
        LauncherPage::Setup => 1,
        LauncherPage::Settings => 2,
        LauncherPage::Saves => 3,
        LauncherPage::About => 4,
    }
}

/// Maps Continue-page focus (`0` = primary Continue, `1` = secondary actions) to its Slint tab index.
const fn index_from_continue_focus(focus: Focus) -> i32 {
    match focus {
        Focus::Continue => 0,
        Focus::Settings | Focus::Apply | Focus::Back => 1,
    }
}

/// Maps Setup-page focus to its Slint focus index (`0..=3`).
const fn index_from_setup_focus(focus: SetupFocus) -> i32 {
    match focus {
        SetupFocus::SelectCopy => 0,
        SetupFocus::ToolchainConsent => 1,
        SetupFocus::PrimaryAction => 2,
        SetupFocus::Back => 3,
    }
}

/// Maps Settings-page focus to its Slint focus index (`0..=5`).
const fn index_from_settings_focus(focus: SettingsFocus) -> i32 {
    match focus {
        SettingsFocus::ResolutionScale => 0,
        SettingsFocus::UpscalingFilter => 1,
        SettingsFocus::FrameCap => 2,
        SettingsFocus::Extras => 3,
        SettingsFocus::Apply => 4,
        SettingsFocus::Back => 5,
    }
}

/// Maps Saves-page focus to its Slint focus index (`0..=4`).
const fn index_from_saves_focus(focus: SavesFocus) -> i32 {
    match focus {
        SavesFocus::Slot(_) => 0,
        SavesFocus::Backup => 1,
        SavesFocus::Restore => 2,
        SavesFocus::Retry => 3,
        SavesFocus::Back => 4,
    }
}

/// Maps About-page focus to its Slint focus index (`0..=1`).
const fn index_from_about_focus(focus: AboutFocus) -> i32 {
    match focus {
        AboutFocus::LicenseDetails => 0,
        AboutFocus::Back => 1,
    }
}

/// Returns the Slint focus index for the active `page_index`, or `-1` if out of range.
const fn current_focus_index(snapshot: &Snapshot, page_index: i32) -> i32 {
    match page_index {
        0 => index_from_continue_focus(snapshot.continue_focus),
        1 => index_from_setup_focus(snapshot.setup_view.focus),
        2 => index_from_settings_focus(snapshot.settings_view.focus),
        3 => index_from_saves_focus(snapshot.saves.focus),
        4 => index_from_about_focus(snapshot.about.focus),
        _ => -1,
    }
}

/// Formats [`SaveSyncStatus`] into the label string expected by Slint bindings.
fn format_sync_status(status: SaveSyncStatus) -> &'static str {
    match status {
        SaveSyncStatus::Synced => "Synced",
        SaveSyncStatus::Syncing => "Syncing",
        SaveSyncStatus::PendingPush => "PendingPush",
        SaveSyncStatus::OfflineDeferred => "OfflineDeferred",
        SaveSyncStatus::HeldElsewhere => "HeldElsewhere",
        SaveSyncStatus::Conflict => "Conflict",
        SaveSyncStatus::Failed(_) => "Failed",
    }
}

/// Formats [`SessionState`] into a display status string for the Continue page.
fn format_session_state(state: SessionState) -> String {
    match state {
        SessionState::Idle => "Idle".to_owned(),
        SessionState::Pulling { .. } => "Pulling".to_owned(),
        SessionState::Launching { .. } => "Launching".to_owned(),
        SessionState::Running { .. } => "Running".to_owned(),
        SessionState::Pushing { .. } => "Pushing".to_owned(),
        SessionState::Failed { error } => format!("Failed ({error:?})"),
    }
}

/// Formats [`ToolchainConsent`] into the label string expected by Slint setup bindings.
const fn format_consent(consent: ToolchainConsent) -> &'static str {
    match consent {
        ToolchainConsent::NotRequired => "NotRequired",
        ToolchainConsent::Pending => "Pending",
        ToolchainConsent::Granted => "Granted",
        ToolchainConsent::Declined => "Declined",
    }
}

/// Projects one [`Snapshot`] onto all properties of [`MainWindow`].
pub fn sync_snapshot_to_window(window: &MainWindow, snapshot: &Snapshot) {
    window.set_active_page(index_from_page(snapshot.page));
    window.set_generation_verified(snapshot.generation_verified);

    // Continue card
    let card = &snapshot.continue_card;
    window.set_continue_focus(index_from_continue_focus(snapshot.continue_focus));
    window.set_continue_has_save(card.has_save);
    window.set_continue_save_name(card.save_name.as_deref().unwrap_or("").into());
    window.set_continue_progress_summary(card.progress_summary.as_deref().unwrap_or("").into());
    window.set_continue_last_device(card.last_device.as_deref().unwrap_or("").into());
    window.set_continue_updated_at(card.updated_at_utc.as_deref().unwrap_or("").into());
    let mtime_text = card
        .file_mtime_unix_secs
        .map_or_else(|| "None".to_owned(), |s| s.to_string());
    window.set_continue_file_mtime(mtime_text.into());
    window.set_continue_sync_status(format_sync_status(card.sync_status).into());
    window.set_continue_can_continue(card.can_continue);
    window.set_continue_primary_label(card.primary_label.into());
    window.set_session_status(format_session_state(snapshot.session).into());

    // Setup page
    let setup = &snapshot.setup_view;
    window.set_setup_stage_label(setup.stage_label.into());
    window.set_setup_progress_per_mille(i32::from(setup.progress_per_mille));
    window.set_setup_status_message(setup.status_message.as_str().into());
    window.set_setup_has_refusal(setup.refusal_message.is_some());
    window.set_setup_refusal_message(setup.refusal_message.unwrap_or("").into());
    window.set_setup_toolchain_consent(format_consent(setup.toolchain_consent).into());
    window.set_setup_show_consent(setup.toolchain_consent != ToolchainConsent::NotRequired);
    window.set_setup_is_ready(matches!(snapshot.setup, SetupState::Ready { .. }));
    window.set_setup_focus(index_from_setup_focus(setup.focus));

    // Settings page
    let settings = &snapshot.settings_view;
    window.set_settings_focus(index_from_settings_focus(settings.focus));
    window.set_settings_resolution_scale(i32::from(settings.resolution_scale));
    window.set_settings_upscaling_filter(i32::from(settings.upscaling_filter));
    window.set_settings_hos_fps_cap(settings.hos_fps_cap as i32);
    window.set_settings_extras_enabled(settings.extras_enabled);
    window.set_settings_dirty(settings.dirty);

    // Saves / conflict page
    let saves = &snapshot.saves;
    window.set_saves_sync_status(format_sync_status(saves.sync_status).into());
    window.set_saves_is_conflict(saves.sync_status == SaveSyncStatus::Conflict);
    window.set_saves_is_held(saves.sync_status == SaveSyncStatus::HeldElsewhere);
    window.set_saves_can_retry(saves.sync_status.is_retryable());
    window.set_saves_slot_count(saves.slot_count as i32);
    window.set_saves_backup_count(saves.backup_count as i32);
    window.set_saves_selected_slot(saves.selected_slot.map_or(-1, |i| i as i32));
    window.set_saves_selected_backup(saves.selected_backup.map_or(-1, |i| i as i32));
    window.set_saves_pending_restore(saves.pending_restore_confirm.is_some());
    window.set_saves_focus(index_from_saves_focus(saves.focus));

    // About page
    let about = &snapshot.about;
    let license = LicenseInfo::gpl_v3_default();
    window.set_about_app_version(about.app_version.as_str().into());
    window.set_about_copy_tuple(about.copy_tuple.as_str().into());
    window.set_about_platform(about.platform.as_str().into());
    window.set_about_license_spdx(license.spdx_id.into());
    window.set_about_license_summary(license.summary.into());
    window.set_about_license_expanded(about.license_expanded);
    window.set_about_focus(index_from_about_focus(about.focus));
}

/// Moves focus on `page_index` via [`Nav::Down`] until `target_focus` is reached and confirms it.
///
/// Returns `None` if `app` is on a different page or `target_focus` cannot be reached within the page step budget.
fn activate_target_on_app(app: &mut App, page_index: i32, target_focus: i32) -> Option<AppEffect> {
    let snap = app.snapshot();
    if index_from_page(snap.page) != page_index {
        return None;
    }
    if page_index == 1 && target_focus == 3 && snap.generation_verified {
        return app.press(Nav::Back);
    }
    let max_steps = match page_index {
        0 => 2,
        1 => 4,
        2 => 6,
        3 => snap.saves.slot_count.saturating_add(5).min(64),
        4 => 2,
        _ => return None,
    };
    for _ in 0..max_steps {
        if current_focus_index(&app.snapshot(), page_index) == target_focus {
            return app.press(Nav::Confirm);
        }
        let _ = app.press(Nav::Down);
    }
    if current_focus_index(&app.snapshot(), page_index) == target_focus {
        app.press(Nav::Confirm)
    } else {
        None
    }
}

type EffectHandler = Box<dyn FnMut(AppEffect)>;

struct ControllerCore {
    app: RefCell<App>,
    pending_effects: RefCell<VecDeque<AppEffect>>,
    draining: Cell<bool>,
    on_effect: RefCell<Option<EffectHandler>>,
}

struct DrainGuard<'a> {
    core: &'a ControllerCore,
    handler: Option<EffectHandler>,
}

impl Drop for DrainGuard<'_> {
    /// Restores the effect handler and clears the re-entrancy `draining` flag even on early return or panic.
    fn drop(&mut self) {
        *self.core.on_effect.borrow_mut() = self.handler.take();
        self.core.draining.set(false);
    }
}

impl ControllerCore {
    /// Enqueues an optional effect and flushes the queue FIFO while guarding against re-entrant handler calls.
    fn enqueue_and_flush(&self, effect: Option<AppEffect>) {
        if let Some(effect) = effect {
            self.pending_effects.borrow_mut().push_back(effect);
        }
        if self.draining.get() {
            return;
        }
        self.draining.set(true);
        // Take the handler out of the RefCell so callbacks can re-entrantly enqueue effects without borrow panics.
        let handler = self.on_effect.borrow_mut().take();
        let mut guard = DrainGuard {
            core: self,
            handler,
        };
        if let Some(cb) = guard.handler.as_mut() {
            loop {
                let next = self.pending_effects.borrow_mut().pop_front();
                let Some(effect) = next else {
                    break;
                };
                cb(effect);
            }
        }
    }
}

/// Owns a bound [`MainWindow`] and [`App`], synchronizing every [`Nav`] and
/// [`AppEvent`] state transition back into Slint properties.
pub struct LauncherUiController {
    window: MainWindow,
    core: Rc<ControllerCore>,
}

impl LauncherUiController {
    /// Binds `window` callbacks (`nav`, `select-page`, `activate-target`) to
    /// `app` and syncs the initial [`Snapshot`].
    pub fn bind<F>(window: MainWindow, app: App, on_effect: F) -> Self
    where
        F: FnMut(AppEffect) + 'static,
    {
        let core = Rc::new(ControllerCore {
            app: RefCell::new(app),
            pending_effects: RefCell::new(VecDeque::new()),
            draining: Cell::new(false),
            on_effect: RefCell::new(Some(Box::new(on_effect))),
        });

        sync_snapshot_to_window(&window, &core.app.borrow().snapshot());

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_nav(move |code| {
                let Some(nav) = nav_from_code(code) else {
                    return;
                };
                let (effect, snapshot) = {
                    let mut app = core.app.borrow_mut();
                    let effect = app.press(nav);
                    (effect, app.snapshot())
                };
                if let Some(win) = weak.upgrade() {
                    sync_snapshot_to_window(&win, &snapshot);
                }
                core.enqueue_and_flush(effect);
            });
        }

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_select_page(move |index| {
                let Some(page) = page_from_index(index) else {
                    return;
                };
                let snapshot = {
                    let mut app = core.app.borrow_mut();
                    app.select_page(page).then(|| app.snapshot())
                };
                if let Some(snapshot) = snapshot {
                    if let Some(win) = weak.upgrade() {
                        sync_snapshot_to_window(&win, &snapshot);
                    }
                }
            });
        }

        {
            let weak = window.as_weak();
            let core = Rc::clone(&core);
            window.on_activate_target(move |page_index, target_focus| {
                let (effect, snapshot) = {
                    let mut app = core.app.borrow_mut();
                    let effect = activate_target_on_app(&mut app, page_index, target_focus);
                    (effect, app.snapshot())
                };
                if let Some(win) = weak.upgrade() {
                    sync_snapshot_to_window(&win, &snapshot);
                }
                core.enqueue_and_flush(effect);
            });
        }

        Self { window, core }
    }

    /// Returns a reference to the bound Slint [`MainWindow`].
    pub fn window(&self) -> &MainWindow {
        &self.window
    }

    /// Dispatches one [`Nav`] event into [`App`], re-syncs [`MainWindow`], and forwards any effect.
    pub fn dispatch_nav(&self, nav: Nav) -> Option<AppEffect> {
        let (effect, snapshot) = {
            let mut app = self.core.app.borrow_mut();
            let effect = app.press(nav);
            (effect, app.snapshot())
        };
        sync_snapshot_to_window(&self.window, &snapshot);
        self.core.enqueue_and_flush(effect);
        effect
    }

    /// Applies one [`AppEvent`] completion, re-syncs [`MainWindow`], and forwards any follow-up effect.
    pub fn apply_event(&self, event: AppEvent) -> Option<AppEffect> {
        let (effect, snapshot) = {
            let mut app = self.core.app.borrow_mut();
            let effect = app.apply(event);
            (effect, app.snapshot())
        };
        sync_snapshot_to_window(&self.window, &snapshot);
        self.core.enqueue_and_flush(effect);
        effect
    }

    /// Runs a closure with mutable access to [`App`] and re-syncs [`MainWindow`].
    pub fn with_app<R>(&self, f: impl FnOnce(&mut App) -> R) -> R {
        let (out, snapshot) = {
            let mut app = self.core.app.borrow_mut();
            let out = f(&mut app);
            (out, app.snapshot())
        };
        sync_snapshot_to_window(&self.window, &snapshot);
        out
    }

    /// Returns a fresh [`Snapshot`] of the underlying [`App`].
    pub fn snapshot(&self) -> Snapshot {
        self.core.app.borrow().snapshot()
    }

    /// Forces a projection of the current [`Snapshot`] onto [`MainWindow`].
    pub fn sync(&self) {
        let snapshot = self.core.app.borrow().snapshot();
        sync_snapshot_to_window(&self.window, &snapshot);
    }
}
