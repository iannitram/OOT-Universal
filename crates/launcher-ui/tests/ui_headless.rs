//! Headless Slint UI tests using `i-slint-backend-testing` (E8 + E10).
//!
//! Verifies rendering of `oot_launcher::Snapshot` (Continue, Setup, Settings,
//! Saves/Conflict, About) and forwarding of `Nav` + keyboard events without
//! requiring a display server.

#![cfg(not(any(target_os = "android", target_os = "ios")))]

use std::cell::{Cell, RefCell};
use std::ffi::OsStr;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gilrs::{Button, EventType};
use i_slint_backend_testing::ElementHandle;
use oot_contracts::continue_session::{
    Effect as SessionEffect, Event as SessionEvent, Exit as SessionExit, PullResult,
    State as SessionState,
};
use oot_contracts::setup_progress::{CopyRefusalReason, SetupEvent, SetupFailure, SetupStage};
use oot_contracts::{
    AboutSummary, Architecture, CopyIdentity, LaunchMode, LauncherPage, LicenseInfo,
    SaveBackupSummary, SaveSlotSummary, SaveSyncStatus, SavesViewModel, Settings, SteamAction,
    SteamShortcutState, TargetPlatform, TargetProfile, ToolchainConsent,
};
use oot_launcher::headless::{parse_args, resolve_env_defaults_from};
use oot_launcher::{App, AppEffect, AppEvent, Nav, SteamSnapshot};
use oot_launcher_ui::input::{GamepadConfig, GamepadPoller};
use oot_launcher_ui::{build_app_from_config, nav_from_code, LauncherUiController, MainWindow};
use slint::platform::{Key, PointerEventButton, WindowEvent};
use slint::ComponentHandle;

thread_local! {
    static INIT_TESTING_BACKEND: Cell<bool> = const { Cell::new(false) };
}

fn init_headless_slint() {
    INIT_TESTING_BACKEND.with(|initialized| {
        if !initialized.get() {
            i_slint_backend_testing::init_no_event_loop();
            initialized.set(true);
        }
    });
}

fn sample_about() -> AboutSummary {
    let copy = CopyIdentity::new("0400486024DEC000", "v131072", "E0F3CCFA").unwrap();
    let target = TargetProfile::new(Architecture::X86_64, TargetPlatform::Linux).unwrap();
    AboutSummary::new("0.1.0", copy, target, LicenseInfo::gpl_v3_default()).unwrap()
}

fn sample_saves(sync_status: SaveSyncStatus) -> SavesViewModel {
    SavesViewModel::new(
        vec![SaveSlotSummary {
            slot_id: "slot-1".to_owned(),
            display_name: "Hero of Time".to_owned(),
            progress_summary: "Forest Temple".to_owned(),
            last_device: "Handheld".to_owned(),
            updated_at_utc: "2026-12-13T00:00:00Z".to_owned(),
            has_backup: true,
        }],
        vec![SaveBackupSummary {
            backup_id: "bak-1".to_owned(),
            slot_id: "slot-1".to_owned(),
            created_at_utc: "2026-12-12T23:00:00Z".to_owned(),
            verified: true,
        }],
        sync_status,
    )
}

fn make_controller(
    verified: bool,
    sync_status: SaveSyncStatus,
) -> (LauncherUiController, Rc<RefCell<Vec<AppEffect>>>) {
    init_headless_slint();
    let window = MainWindow::new().expect("MainWindow initializes with testing backend");
    let app = App::new(
        Settings::default(),
        sample_saves(sync_status),
        sample_about(),
        verified,
    );
    let effects = Rc::new(RefCell::new(Vec::new()));
    let effects_sink = Rc::clone(&effects);
    let controller = LauncherUiController::bind(window, app, move |effect| {
        effects_sink.borrow_mut().push(effect);
    });
    (controller, effects)
}

#[test]
fn setup_renders_progress_refusal_and_unlocks_continue_on_ready() {
    let (controller, effects) = make_controller(false, SaveSyncStatus::Synced);
    let win = controller.window();

    assert_eq!(win.get_active_page(), 1); // Setup
    assert!(!win.get_generation_verified());
    assert_eq!(win.get_continue_primary_label().as_str(), "Setup Required");
    assert_eq!(win.get_setup_stage_label().as_str(), "Copy verification");

    // Require toolchain consent and check Slint projection.
    controller.with_app(|app| {
        app.set_toolchain_consent(ToolchainConsent::Pending);
    });
    assert!(win.get_setup_show_consent());
    assert_eq!(win.get_setup_toolchain_consent().as_str(), "Pending");

    // Progress updates reflect in Slint.
    let attempt = controller.snapshot().setup_attempt;
    controller.apply_event(AppEvent::SetupProgress {
        attempt,
        progress_per_mille: 450,
    });
    assert_eq!(win.get_setup_progress_per_mille(), 450);

    // Refusal renders on Setup page.
    controller.apply_event(AppEvent::Setup(SetupEvent::Failed {
        attempt,
        failure: SetupFailure::CopyRejected {
            reason: CopyRefusalReason::WrongUpdate,
        },
    }));
    assert!(win.get_setup_has_refusal());
    assert!(win.get_setup_refusal_message().as_str().contains("update"));

    // Grant consent and retry via Slint nav callback.
    win.invoke_nav(4); // PrimaryAction while Pending -> focuses ToolchainConsent
    assert_eq!(win.get_setup_focus(), 1);
    win.invoke_nav(4); // Confirm on ToolchainConsent -> Granted
    assert_eq!(win.get_setup_toolchain_consent().as_str(), "Granted");
    win.invoke_nav(1); // Down -> PrimaryAction
    win.invoke_nav(4); // Confirm -> StartSetup
    let retry_attempt = controller.snapshot().setup_attempt;
    assert_ne!(retry_attempt, attempt);
    assert_eq!(
        effects.borrow().last().copied(),
        Some(AppEffect::StartSetup {
            attempt: retry_attempt
        })
    );

    // Complete setup -> transitions to Continue.
    controller.apply_event(AppEvent::Setup(SetupEvent::StageCompleted {
        attempt: retry_attempt,
        stage: SetupStage::CopyVerification,
    }));
    controller.apply_event(AppEvent::Setup(SetupEvent::StageCompleted {
        attempt: retry_attempt,
        stage: SetupStage::SyntheticBuild,
    }));
    assert!(win.get_generation_verified());
    assert_eq!(win.get_active_page(), 0); // Continue
    assert_eq!(win.get_continue_primary_label().as_str(), "Continue");
}

#[test]
fn continue_card_projects_metadata_and_launches_session_on_confirm() {
    let (controller, effects) = make_controller(true, SaveSyncStatus::Synced);
    let win = controller.window();

    assert_eq!(win.get_active_page(), 0);
    assert!(win.get_continue_has_save());
    assert_eq!(win.get_continue_save_name().as_str(), "Hero of Time");
    assert_eq!(
        win.get_continue_progress_summary().as_str(),
        "Forest Temple"
    );
    assert_eq!(win.get_continue_last_device().as_str(), "Handheld");
    assert!(win.get_continue_can_continue());

    controller.apply_event(AppEvent::SaveMtime(Some(1_734_000_123)));
    assert_eq!(win.get_continue_file_mtime().as_str(), "1734000123");

    // Press Confirm via Slint nav callback -> emits Session Pull.
    win.invoke_nav(4);
    let effect = effects.borrow().last().copied();
    let Some(AppEffect::Session(SessionEffect::Pull { operation })) = effect else {
        panic!("expected Session Pull effect, got {effect:?}");
    };
    assert!(win.get_session_status().as_str().contains("Pulling"));

    controller.apply_event(AppEvent::Session(SessionEvent::PullCompleted {
        operation,
        result: PullResult::Usable,
    }));
    assert!(win.get_session_status().as_str().contains("Launching"));
}

#[test]
fn settings_page_nav_forwarding_edits_and_applies_provisional_fields() {
    let (controller, effects) = make_controller(true, SaveSyncStatus::Synced);
    let win = controller.window();

    // Unknown nav codes are safely ignored without panic.
    assert_eq!(nav_from_code(99), None);
    win.invoke_nav(99);
    assert_eq!(win.get_active_page(), 0);

    // Menu (6) opens Settings (page 2).
    win.invoke_nav(6);
    assert_eq!(win.get_active_page(), 2);
    assert_eq!(win.get_settings_focus(), 4); // Apply
    assert_eq!(win.get_settings_resolution_scale(), 1);
    assert_eq!(win.get_settings_upscaling_filter(), 0);
    assert_eq!(win.get_settings_hos_fps_cap(), 0);
    assert!(!win.get_settings_extras_enabled());

    // Down -> Back (5) -> ResolutionScale (0), Right -> scale 2.
    win.invoke_nav(1);
    win.invoke_nav(1);
    assert_eq!(win.get_settings_focus(), 0);
    win.invoke_nav(3);
    assert_eq!(win.get_settings_resolution_scale(), 2);
    assert!(win.get_settings_dirty());

    // Down -> UpscalingFilter (1), Right -> filter 1.
    win.invoke_nav(1);
    win.invoke_nav(3);
    assert_eq!(win.get_settings_upscaling_filter(), 1);

    // Down -> FrameCap (2), Confirm -> 30 FPS (HOS_FPS_CAP=30).
    win.invoke_nav(1);
    win.invoke_nav(4);
    assert_eq!(win.get_settings_hos_fps_cap(), 30);

    // Down -> Extras (3) -> Apply (4) -> Confirm commits.
    win.invoke_nav(1);
    win.invoke_nav(1);
    assert_eq!(win.get_settings_focus(), 4);
    win.invoke_nav(4);

    assert_eq!(win.get_active_page(), 0);
    assert!(!win.get_settings_dirty());
    assert!(matches!(
        effects.borrow().last(),
        Some(AppEffect::ApplySettings(_))
    ));
}

#[test]
fn saves_conflict_and_about_pages_render_and_forward_keyboard_events() {
    let (controller, _effects) = make_controller(true, SaveSyncStatus::Conflict);
    let win = controller.window();

    // Tab selection to Saves (page 3).
    win.invoke_select_page(3);
    assert_eq!(win.get_active_page(), 3);
    assert_eq!(win.get_saves_sync_status().as_str(), "Conflict");
    assert!(win.get_saves_is_conflict());
    assert!(!win.get_saves_is_held());

    // HeldElsewhere updates banner flag.
    controller.apply_event(AppEvent::SyncStatus(SaveSyncStatus::HeldElsewhere));
    assert!(!win.get_saves_is_conflict());
    assert!(win.get_saves_is_held());

    // Two-step restore confirmation on Saves: Slot(0) -> Backup -> Restore -> arm -> Back cancels.
    assert_eq!(win.get_saves_focus(), 0);
    win.invoke_nav(1); // Down -> Backup (1)
    win.invoke_nav(1); // Down -> Restore (2)
    assert_eq!(win.get_saves_focus(), 2);
    assert!(!win.get_saves_pending_restore());
    win.invoke_nav(4); // Confirm arms restore
    assert!(win.get_saves_pending_restore());
    win.invoke_nav(5); // Back cancels armed restore without leaving Saves
    assert!(!win.get_saves_pending_restore());
    assert_eq!(win.get_active_page(), 3);

    // Keyboard FocusScope forwarding: activate window, then PageDown -> About (page 4).
    win.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    let page_down: slint::SharedString = Key::PageDown.into();
    win.window().dispatch_event(WindowEvent::KeyPressed {
        text: page_down.clone(),
    });
    win.window()
        .dispatch_event(WindowEvent::KeyReleased { text: page_down });
    assert_eq!(win.get_active_page(), 4);
    assert_eq!(win.get_about_app_version().as_str(), "0.1.0");
    assert_eq!(win.get_about_license_spdx().as_str(), "GPL-3.0-only");
    assert!(!win.get_about_license_expanded());

    // Return toggles LicenseDetails on About.
    let ret: slint::SharedString = Key::Return.into();
    win.window()
        .dispatch_event(WindowEvent::KeyPressed { text: ret.clone() });
    win.window()
        .dispatch_event(WindowEvent::KeyReleased { text: ret });
    assert!(win.get_about_license_expanded());
    assert_eq!(controller.snapshot().page, LauncherPage::About);
}

#[test]
fn synchronous_reentrant_apply_event_inside_on_effect_does_not_panic() {
    init_headless_slint();
    let window = MainWindow::new().expect("MainWindow initializes with testing backend");
    let app = App::new(
        Settings::default(),
        sample_saves(SaveSyncStatus::Synced),
        sample_about(),
        false,
    );
    let slot: Rc<RefCell<Option<Rc<LauncherUiController>>>> = Rc::new(RefCell::new(None));
    let slot_for_cb = Rc::clone(&slot);
    let observed = Rc::new(RefCell::new(Vec::new()));
    let observed_for_cb = Rc::clone(&observed);

    let controller = Rc::new(LauncherUiController::bind(window, app, move |effect| {
        observed_for_cb.borrow_mut().push(effect);
        if let AppEffect::StartSetup { attempt } = effect {
            if let Some(ctrl) = slot_for_cb.borrow().as_ref() {
                ctrl.apply_event(AppEvent::Setup(SetupEvent::StageCompleted {
                    attempt,
                    stage: SetupStage::CopyVerification,
                }));
                ctrl.apply_event(AppEvent::Setup(SetupEvent::StageCompleted {
                    attempt,
                    stage: SetupStage::SyntheticBuild,
                }));
            }
        }
    }));
    *slot.borrow_mut() = Some(Rc::clone(&controller));

    // Trigger failure then Confirm retry -> synchronously fires on_effect -> re-entrantly completes setup.
    let first_attempt = controller.snapshot().setup_attempt;
    controller.apply_event(AppEvent::Setup(SetupEvent::Failed {
        attempt: first_attempt,
        failure: SetupFailure::CopyRejected {
            reason: CopyRefusalReason::WrongUpdate,
        },
    }));
    controller.dispatch_nav(Nav::Confirm);

    let win = controller.window();
    assert!(win.get_generation_verified());
    assert!(win.get_setup_is_ready());
    assert_eq!(win.get_active_page(), 0);
    assert_eq!(observed.borrow().len(), 1);
}

#[test]
fn pointer_clicks_align_focus_across_pages_and_render_empty_states() {
    // 1. Setup page: mismatched focus vs click on ToolchainConsent.
    let (setup_ctrl, _) = make_controller(false, SaveSyncStatus::Synced);
    let setup_win = setup_ctrl.window();
    setup_ctrl.with_app(|a| a.set_toolchain_consent(ToolchainConsent::Pending));
    assert_eq!(setup_win.get_setup_focus(), 2); // PrimaryAction
    let consent_btn = ElementHandle::find_by_element_id(setup_win, "SetupPage::consent_btn")
        .next()
        .expect("consent_btn exists when Pending");
    consent_btn.mock_single_click(PointerEventButton::Left);
    assert_eq!(setup_win.get_setup_toolchain_consent().as_str(), "Granted");

    // 2. Settings page: focus starts at Apply (4); clicking frame_cap_row toggles FPS,
    //    then while focus is on FrameCap (2), clicking apply_btn commits!
    let (ctrl, effects) = make_controller(true, SaveSyncStatus::Synced);
    let win = ctrl.window();
    win.invoke_nav(6); // Open Settings (focus = Apply = 4)
    assert_eq!(win.get_settings_focus(), 4);
    let fps_row = ElementHandle::find_by_element_id(win, "SettingsPage::frame_cap_row")
        .next()
        .expect("frame_cap_row exists");
    fps_row.mock_single_click(PointerEventButton::Left);
    assert_eq!(win.get_settings_focus(), 2);
    assert_eq!(win.get_settings_hos_fps_cap(), 30);

    let apply_btn = ElementHandle::find_by_element_id(win, "SettingsPage::apply_btn")
        .next()
        .expect("apply_btn exists");
    apply_btn.mock_single_click(PointerEventButton::Left);
    assert_eq!(win.get_active_page(), 0);
    assert!(matches!(
        effects.borrow().last(),
        Some(AppEffect::ApplySettings(_))
    ));

    // When verified, Setup page hides action buttons (`setup-is-ready`).
    win.invoke_select_page(1);
    assert!(win.get_setup_is_ready());
    assert!(
        ElementHandle::find_by_element_id(win, "SetupPage::start_setup_btn")
            .next()
            .is_none()
    );

    // 3. Saves page: mismatched focus clicks on Backup, Restore (two-step), and Retry Sync.
    win.invoke_select_page(3);
    assert!(!win.get_saves_can_retry());
    ctrl.apply_event(AppEvent::SyncStatus(SaveSyncStatus::Conflict));
    assert!(win.get_saves_can_retry());
    assert_eq!(win.get_saves_focus(), 0); // Slot

    let backup_btn = ElementHandle::find_by_element_id(win, "SavesPage::backup_btn")
        .next()
        .expect("backup_btn exists");
    backup_btn.mock_single_click(PointerEventButton::Left);
    assert!(matches!(
        effects.borrow().last(),
        Some(AppEffect::Saves(oot_contracts::SavesEffect::BackupSlot {
            slot_index: 0
        }))
    ));

    let restore_btn = ElementHandle::find_by_element_id(win, "SavesPage::restore_btn")
        .next()
        .expect("restore_btn exists");
    restore_btn.mock_single_click(PointerEventButton::Left);
    assert!(win.get_saves_pending_restore());
    restore_btn.mock_single_click(PointerEventButton::Left);
    assert!(!win.get_saves_pending_restore());
    assert!(matches!(
        effects.borrow().last(),
        Some(AppEffect::Saves(
            oot_contracts::SavesEffect::RestoreBackup { backup_index: 0 }
        ))
    ));

    let retry_btn = ElementHandle::find_by_element_id(win, "SavesPage::retry_btn")
        .next()
        .expect("retry_btn exists");
    retry_btn.mock_single_click(PointerEventButton::Left);
    assert!(matches!(
        effects.borrow().last(),
        Some(AppEffect::Saves(oot_contracts::SavesEffect::RetrySync))
    ));

    // 4. About page: focus starts at LicenseDetails (0); clicking about_back_btn exits to Continue!
    win.invoke_select_page(4);
    assert_eq!(win.get_about_focus(), 0);
    let about_back_btn = ElementHandle::find_by_element_id(win, "AboutPage::about_back_btn")
        .next()
        .expect("about_back_btn exists");
    about_back_btn.mock_single_click(PointerEventButton::Left);
    assert_eq!(win.get_active_page(), 0);

    // 5. Empty Saves selection (-1 -> "None") and Continue with mtime-only (empty save_name).
    init_headless_slint();
    let empty_win = MainWindow::new().unwrap();
    let empty_app = App::new(
        Settings::default(),
        SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::Synced),
        sample_about(),
        true,
    );
    let empty_ctrl = LauncherUiController::bind(empty_win, empty_app, |_| {});
    empty_ctrl.apply_event(AppEvent::SaveMtime(Some(1_700_000_000)));
    let ew = empty_ctrl.window();
    assert!(ew.get_continue_has_save());
    assert_eq!(ew.get_continue_save_name().as_str(), "");
    assert!(
        ElementHandle::find_by_accessible_label(ew, "Local save detected")
            .next()
            .is_some(),
        "empty save_name with mtime should render 'Local save detected'"
    );

    ew.invoke_select_page(3);
    assert_eq!(ew.get_saves_selected_slot(), -1);
    assert_eq!(ew.get_saves_selected_backup(), -1);
    let selection_el = ElementHandle::find_by_element_id(ew, "SavesPage::saves_selection_text")
        .next()
        .expect("saves_selection_text exists");
    assert_eq!(
        selection_el.accessible_label().as_deref(),
        Some("Selected Slot: None | Selected Backup: None")
    );
}

#[test]
fn game_mode_flag_and_steam_deck_env_open_main_window_on_continue_fullscreen() {
    init_headless_slint();

    // 1. `--game-mode` CLI flag opens MainWindow on Continue even before setup is verified.
    let mut flag_cfg = parse_args(["--game-mode".to_owned()]).unwrap();
    resolve_env_defaults_from(&mut flag_cfg, None, None);
    let flag_win = MainWindow::new().unwrap();
    let flag_app = build_app_from_config(
        &flag_cfg,
        Settings::default(),
        sample_saves(SaveSyncStatus::Synced),
        sample_about(),
    );
    let flag_ctrl = LauncherUiController::bind(flag_win, flag_app, |_| {});
    let fw = flag_ctrl.window();
    assert_eq!(flag_ctrl.snapshot().launch_mode, LaunchMode::GameMode);
    assert_eq!(fw.get_active_page(), 0); // Continue
    assert_eq!(fw.get_continue_focus(), 0); // Focus::Continue
    assert!(fw.get_fullscreen());

    // 2. `SteamDeck=1` without `--game-mode` also enters GameMode on Continue fullscreen.
    let mut deck_cfg = parse_args(Vec::<String>::new()).unwrap();
    resolve_env_defaults_from(&mut deck_cfg, Some(OsStr::new("1")), None);
    let deck_win = MainWindow::new().unwrap();
    let deck_app = build_app_from_config(
        &deck_cfg,
        Settings::default(),
        sample_saves(SaveSyncStatus::Synced),
        sample_about(),
    );
    let deck_ctrl = LauncherUiController::bind(deck_win, deck_app, |_| {});
    let dw = deck_ctrl.window();
    assert_eq!(deck_ctrl.snapshot().launch_mode, LaunchMode::GameMode);
    assert_eq!(dw.get_active_page(), 0); // Continue
    assert_eq!(dw.get_continue_focus(), 0); // Focus::Continue
    assert!(dw.get_fullscreen());

    // 3. Standard mode starts non-fullscreen.
    let mut std_cfg = parse_args(Vec::<String>::new()).unwrap();
    resolve_env_defaults_from(&mut std_cfg, Some(OsStr::new("0")), None);
    let std_win = MainWindow::new().unwrap();
    let std_app = build_app_from_config(
        &std_cfg,
        Settings::default(),
        sample_saves(SaveSyncStatus::Synced),
        sample_about(),
    );
    let std_ctrl = LauncherUiController::bind(std_win, std_app, |_| {});
    assert!(!std_ctrl.window().get_fullscreen());
}

#[test]
fn add_to_steam_ui_button_emits_effect_and_about_lists_shipped_attributions() {
    let (ctrl, effects) = make_controller(true, SaveSyncStatus::Synced);
    let win = ctrl.window();

    win.invoke_select_page(4); // About
    assert_eq!(win.get_active_page(), 4);
    assert_eq!(win.get_steam_state().as_str(), "Unknown");
    assert!(!win.get_steam_artwork_complete());
    assert!(!win.get_steam_restart_required());

    // Clicking "Add to Steam" emits AppEffect::Steam(SteamAction::AddToSteam).
    let add_btn = ElementHandle::find_by_element_id(win, "AboutPage::add_to_steam_btn")
        .next()
        .expect("add_to_steam_btn exists on AboutPage");
    add_btn.mock_single_click(PointerEventButton::Left);
    assert_eq!(
        effects.borrow().last().copied(),
        Some(AppEffect::Steam(SteamAction::AddToSteam))
    );

    // SteamSnapshot event updates Slint status properties.
    ctrl.apply_event(AppEvent::Steam(SteamSnapshot {
        state: SteamShortcutState::RestartRequired,
        artwork_complete: true,
        restart_required: true,
    }));
    assert_eq!(win.get_steam_state().as_str(), "RestartRequired");
    assert!(win.get_steam_artwork_complete());
    assert!(win.get_steam_restart_required());

    // Expanding License Details surfaces shipped binary attributions.
    win.invoke_nav(4); // Confirm -> toggle LicenseDetails
    assert!(win.get_about_license_expanded());
    let notice_el = ElementHandle::find_by_element_id(win, "AboutPage::attributions_summary")
        .next()
        .expect("attributions_summary exists when license expanded");
    let text = notice_el.accessible_label().unwrap_or_default();
    for expected in [
        "ProjectReLink",
        "Slint",
        "GPL-3.0-only",
        "gilrs",
        "Apache-2.0 OR MIT",
        "ruzstd",
        "sha2",
        "serde",
        "RedTunic",
        "GPL-3.0-or-later",
        "licenses/NOTICE.txt",
    ] {
        assert!(
            text.contains(expected),
            "attributions summary missing `{expected}` in: {text}"
        );
    }
}

#[test]
fn gamepad_polling_pauses_while_session_running_and_resumes_when_idle() {
    let (ctrl, effects) = make_controller(true, SaveSyncStatus::Synced);
    let paused_flag = Arc::new(AtomicBool::new(false));
    let mut poller =
        GamepadPoller::with_pause_flag(GamepadConfig::default(), Arc::clone(&paused_flag));
    let mut next_ts = Duration::from_millis(16);

    let feed =
        |poller: &mut GamepadPoller, session: SessionState, ts: Duration, events: &[EventType]| {
            let mut iter = events.iter().cloned().map(|ev| (0usize, ev));
            let navs = poller.poll_events_for_session(session, ts, || iter.next());
            for nav in navs {
                ctrl.dispatch_nav(nav);
            }
        };

    // 1. When Idle, South button launches Continue session -> Pulling.
    let south = Button::South.to_nec().unwrap();
    let dpad_down = Button::DPadDown.to_nec().unwrap();
    feed(
        &mut poller,
        ctrl.snapshot().session,
        next_ts,
        &[
            EventType::ButtonPressed(Button::South, south),
            EventType::ButtonReleased(Button::South, south),
        ],
    );
    let Some(AppEffect::Session(SessionEffect::Pull { operation: pull_op })) =
        effects.borrow().last().copied()
    else {
        panic!("expected Session Pull from gamepad confirm");
    };

    // Advance session: Pulling -> Launching -> Running.
    let Some(AppEffect::Session(SessionEffect::Launch {
        operation: launch_op,
    })) = ctrl.apply_event(AppEvent::Session(SessionEvent::PullCompleted {
        operation: pull_op,
        result: PullResult::Usable,
    }))
    else {
        panic!("expected Launch effect");
    };
    ctrl.apply_event(AppEvent::Session(SessionEvent::LaunchCompleted {
        operation: launch_op,
    }));
    assert!(matches!(
        ctrl.snapshot().session,
        SessionState::Running { .. }
    ));

    // 2. While SessionState::Running, gamepad events MUST be ignored (never dispatched to UI).
    let page_before = ctrl.snapshot().page;
    let focus_before = ctrl.snapshot().continue_focus;
    next_ts += Duration::from_millis(100);
    feed(
        &mut poller,
        ctrl.snapshot().session,
        next_ts,
        &[EventType::ButtonPressed(Button::DPadDown, dpad_down)],
    );
    assert_eq!(ctrl.snapshot().page, page_before);
    assert_eq!(ctrl.snapshot().continue_focus, focus_before);

    // Also verify external AtomicBool pause flag pauses polling even when Idle.
    let Some(AppEffect::Session(SessionEffect::Push { operation: push_op })) =
        ctrl.apply_event(AppEvent::Session(SessionEvent::Exited {
            operation: launch_op,
            outcome: SessionExit::Clean,
        }))
    else {
        panic!("expected Push effect");
    };
    ctrl.apply_event(AppEvent::Session(SessionEvent::PushCompleted {
        operation: push_op,
    }));
    assert_eq!(ctrl.snapshot().session, SessionState::Idle);

    paused_flag.store(true, Ordering::Release);
    next_ts += Duration::from_millis(100);
    feed(
        &mut poller,
        ctrl.snapshot().session,
        next_ts,
        &[EventType::ButtonPressed(Button::DPadDown, dpad_down)],
    );
    assert_eq!(ctrl.snapshot().continue_focus, focus_before);

    // 3. When unpaused and Idle, polling resumes and drives navigation cleanly.
    paused_flag.store(false, Ordering::Release);
    next_ts += Duration::from_millis(100);
    feed(
        &mut poller,
        ctrl.snapshot().session,
        next_ts,
        &[EventType::ButtonPressed(Button::DPadDown, dpad_down)],
    );
    assert_ne!(ctrl.snapshot().continue_focus, focus_before);
}

#[test]
fn production_setup_errors_surface_consent_and_sanitized_failures_without_wedging() {
    use oot_launcher::headless::HeadlessError;
    use oot_launcher::services::SetupServiceError;
    use oot_launcher_ui::apply_production_setup_error;

    let (ctrl, effects) = make_controller(false, SaveSyncStatus::Synced);
    let win = ctrl.window();
    assert_eq!(win.get_active_page(), 1); // Setup

    // 1. Interactive Start/Retry Setup works without `--auto-setup`.
    win.invoke_nav(4); // Confirm on PrimaryAction -> StartSetup
    let first_attempt = ctrl.snapshot().setup_attempt;
    assert_eq!(
        effects.borrow().last().copied(),
        Some(AppEffect::StartSetup {
            attempt: first_attempt
        })
    );

    // 2. ToolchainConsentRequired exposes consent toggle and un-wedges setup_started.
    apply_production_setup_error(
        &ctrl,
        first_attempt,
        &HeadlessError::Setup(SetupServiceError::ToolchainConsentRequired),
    );
    assert!(win.get_setup_show_consent());
    assert_eq!(win.get_setup_toolchain_consent().as_str(), "Pending");
    assert!(win.get_setup_status_message().as_str().contains("consent"));

    // Grant consent and confirm PrimaryAction -> dispatches StartSetup cleanly.
    win.invoke_nav(4); // Focus moves to ToolchainConsent
    win.invoke_nav(4); // Toggle -> Granted
    assert_eq!(win.get_setup_toolchain_consent().as_str(), "Granted");
    win.invoke_nav(1); // Down -> PrimaryAction
    win.invoke_nav(4); // Confirm -> StartSetup
    assert_eq!(effects.borrow().len(), 2);

    // 3. Other setup failure transitions to Failed, redacts paths, and permits retry.
    apply_production_setup_error(
        &ctrl,
        first_attempt,
        &HeadlessError::Layout("failed at /home/SecretUser/oot/saves".to_owned()),
    );
    assert!(matches!(
        ctrl.snapshot().setup,
        oot_contracts::setup_progress::SetupState::Failed { .. }
    ));
    let msg = win.get_setup_status_message().to_string();
    assert!(!msg.contains("SecretUser"), "leaked path in UI: {msg}");
    assert!(!msg.contains('/'), "leaked slash in UI: {msg}");

    win.invoke_nav(4); // Retry allocates new AttemptId and dispatches StartSetup
    let retry_attempt = ctrl.snapshot().setup_attempt;
    assert_ne!(retry_attempt, first_attempt);
    assert_eq!(
        effects.borrow().last().copied(),
        Some(AppEffect::StartSetup {
            attempt: retry_attempt
        })
    );
}

#[test]
fn gamepad_poller_drains_queued_events_while_paused_without_replaying_on_exit() {
    use std::collections::VecDeque;

    let (ctrl, _effects) = make_controller(true, SaveSyncStatus::Synced);
    let paused_flag = Arc::new(AtomicBool::new(true));
    let mut poller =
        GamepadPoller::with_pause_flag(GamepadConfig::default(), Arc::clone(&paused_flag));
    let dpad_down = Button::DPadDown.to_nec().unwrap();

    // Queue in-game inputs while paused (simulating evdev events buffered during gameplay).
    let mut hardware_queue: VecDeque<(usize, EventType)> = VecDeque::from(vec![
        (0, EventType::ButtonPressed(Button::DPadDown, dpad_down)),
        (0, EventType::ButtonReleased(Button::DPadDown, dpad_down)),
        (0, EventType::ButtonPressed(Button::DPadDown, dpad_down)),
    ]);

    let paused_navs =
        poller.poll_events_for_session(SessionState::Idle, Duration::from_millis(100), || {
            hardware_queue.pop_front()
        });
    assert!(paused_navs.is_empty());
    assert!(
        hardware_queue.is_empty(),
        "paused poll must drain queued hardware events so they cannot replay after exit"
    );

    // Unpause (game exited) and poll with no new post-exit inputs -> 0 stale inputs replay!
    paused_flag.store(false, Ordering::Release);
    let resumed_navs =
        poller.poll_events_for_session(SessionState::Idle, Duration::from_millis(200), || {
            hardware_queue.pop_front()
        });
    assert!(resumed_navs.is_empty());
    assert_eq!(ctrl.snapshot().page, LauncherPage::Continue);
}

#[test]
fn file_picker_modal_scrolls_cancels_and_blocks_background_callbacks() {
    use oot_launcher::file_picker::{FilePicker, PickerLimits};
    use oot_launcher_ui::sync_picker_to_window;
    use slint::Model;

    let root = std::env::temp_dir().join(format!("oot-ui-picker-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    for idx in 0..36 {
        std::fs::write(root.join(format!("copy-{idx:02}.nup")), b"x").unwrap();
    }

    let (ctrl, effects) = make_controller(false, SaveSyncStatus::Synced);
    let win = ctrl.window();
    let cancelled = Rc::new(Cell::new(false));
    let cancelled_for_cb = Rc::clone(&cancelled);
    let win_weak = win.as_weak();
    win.on_picker_cancel(move || {
        cancelled_for_cb.set(true);
        if let Some(w) = win_weak.upgrade() {
            sync_picker_to_window(&w, None);
        }
    });

    let mut picker = FilePicker::open(&root, PickerLimits::default()).unwrap();
    sync_picker_to_window(win, Some(&picker));
    assert!(win.get_picker_open());
    assert_eq!(win.get_picker_entries().row_count(), 36);
    assert_eq!(win.get_picker_viewport_y(), 0.0);

    // Background callbacks (`select-page`, `activate-target`, `trigger-steam`) are blocked while open.
    win.invoke_select_page(4);
    assert_eq!(win.get_active_page(), 1);
    win.invoke_activate_target(1, 2);
    win.invoke_trigger_steam(0);
    assert!(effects.borrow().is_empty());

    // Navigating down 25 items scrolls the Flickable viewport so selection stays visible.
    for _ in 0..25 {
        let _ = picker.press(Nav::Down).unwrap();
    }
    sync_picker_to_window(win, Some(&picker));
    assert_eq!(win.get_picker_selected_index(), 25);
    assert!(
        win.get_picker_viewport_y() < 0.0,
        "expected negative scroll offset for item 25, got {}",
        win.get_picker_viewport_y()
    );

    // Clicking the modal Cancel button invokes picker-cancel and closes the overlay.
    let cancel_btn = ElementHandle::find_by_element_id(win, "MainWindow::picker_cancel_btn")
        .next()
        .expect("picker_cancel_btn exists when picker-open is true");
    cancel_btn.mock_single_click(PointerEventButton::Left);
    assert!(cancelled.get());
    assert!(!win.get_picker_open());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn apply_completed_session_batch_skips_duplicate_push_refreshes_slots_and_drains_final_gamepad_events(
) {
    use oot_contracts::{SaveBackupSummary, SaveSlotSummary, SaveSyncFailure};
    use oot_launcher_ui::apply_completed_session_batch;
    use std::collections::VecDeque;

    init_headless_slint();
    let empty_win = MainWindow::new().unwrap();
    let rec: Rc<RefCell<Vec<AppEffect>>> = Rc::new(RefCell::new(Vec::new()));
    let rec_for_cb = Rc::clone(&rec);
    let empty_app = App::new(
        Settings::default(),
        SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::Synced),
        sample_about(),
        true,
    );
    let empty_ctrl = LauncherUiController::bind(empty_win, empty_app, move |fx| {
        rec_for_cb.borrow_mut().push(fx);
    });
    assert_eq!(empty_ctrl.window().get_saves_slot_count(), 0);
    assert_eq!(empty_ctrl.window().get_saves_backup_count(), 0);

    // 1. Trigger Continue -> emits exactly 1 `SessionEffect::Pull`.
    let Some(AppEffect::Session(SessionEffect::Pull { operation: pull_op })) =
        empty_ctrl.dispatch_nav(Nav::Confirm)
    else {
        panic!("expected SessionEffect::Pull");
    };
    assert_eq!(rec.borrow().len(), 1);

    // Compute the exact correlated OperationIds via a mirror `App`.
    let mut mirror = App::new(
        Settings::default(),
        SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::Synced),
        sample_about(),
        true,
    );
    let Some(AppEffect::Session(SessionEffect::Pull {
        operation: mirror_pull,
    })) = mirror.press(Nav::Confirm)
    else {
        panic!("mirror pull");
    };
    assert_eq!(mirror_pull, pull_op);
    let Some(AppEffect::Session(SessionEffect::Launch {
        operation: launch_op,
    })) = mirror.apply(AppEvent::Session(SessionEvent::PullCompleted {
        operation: pull_op,
        result: PullResult::Usable,
    }))
    else {
        panic!("mirror launch");
    };
    let _ = mirror.apply(AppEvent::Session(SessionEvent::LaunchCompleted {
        operation: launch_op,
    }));
    let Some(AppEffect::Session(SessionEffect::Push { operation: push_op })) =
        mirror.apply(AppEvent::Session(SessionEvent::Exited {
            operation: launch_op,
            outcome: SessionExit::Clean,
        }))
    else {
        panic!("mirror push");
    };

    // 2. Apply completed worker batch ending in `PushFailed` + `StorageError` and newly created save slot/backup.
    let slots = vec![SaveSlotSummary {
        slot_id: "local".to_owned(),
        display_name: "Local Save".to_owned(),
        progress_summary: String::new(),
        last_device: String::new(),
        updated_at_utc: String::new(),
        has_backup: true,
    }];
    let backups = vec![SaveBackupSummary {
        backup_id: "gen-0001".to_owned(),
        slot_id: "local".to_owned(),
        created_at_utc: String::new(),
        verified: true,
    }];
    apply_completed_session_batch(
        &empty_ctrl,
        [
            SessionEvent::PullCompleted {
                operation: pull_op,
                result: PullResult::Usable,
            },
            SessionEvent::LaunchCompleted {
                operation: launch_op,
            },
            SessionEvent::Exited {
                operation: launch_op,
                outcome: SessionExit::Clean,
            },
            SessionEvent::PushFailed { operation: push_op },
        ],
        SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
        Some(1_700_000_900),
        slots,
        backups,
    );

    // Intermediate `SessionEvent::Exited` MUST NOT emit a duplicate `SessionEffect::Push`!
    assert_eq!(
        rec.borrow().len(),
        1,
        "completed session batch replay must not trigger duplicate on_effect Push"
    );
    assert_eq!(
        empty_ctrl.snapshot().session,
        SessionState::Failed {
            error: oot_contracts::continue_session::SessionError::PushFailed
        }
    );
    assert_eq!(
        empty_ctrl.snapshot().saves.sync_status,
        SaveSyncStatus::Failed(SaveSyncFailure::StorageError)
    );
    assert_eq!(empty_ctrl.window().get_saves_slot_count(), 1);
    assert_eq!(empty_ctrl.window().get_saves_backup_count(), 1);
    assert_eq!(empty_ctrl.window().get_saves_selected_slot(), 0);
    assert_eq!(empty_ctrl.window().get_saves_selected_backup(), 0);

    // Pressing Confirm now explicitly dispatches a user-requested retry `SessionEffect::Push`.
    let retry_fx = empty_ctrl.dispatch_nav(Nav::Confirm);
    assert!(matches!(
        retry_fx,
        Some(AppEffect::Session(SessionEffect::Push { .. }))
    ));
    assert_eq!(rec.borrow().len(), 2);

    // 3. Simulate a `< 16 ms` session where inputs arrived before exit without an intervening paused tick:
    // calling `drain_pending_events` before clearing `paused_flag` discards pre-exit South presses.
    let paused_flag = Arc::new(AtomicBool::new(true));
    let mut poller =
        GamepadPoller::with_pause_flag(GamepadConfig::default(), Arc::clone(&paused_flag));
    let south = Button::South.to_nec().unwrap();
    let mut queue: VecDeque<(usize, EventType)> = VecDeque::from(vec![
        (0, EventType::ButtonPressed(Button::South, south)),
        (0, EventType::ButtonReleased(Button::South, south)),
    ]);
    poller.drain_pending_events(|| queue.pop_front());
    paused_flag.store(false, Ordering::Release);
    let post_exit_navs =
        poller.poll_events_for_session(SessionState::Idle, Duration::from_millis(32), || {
            queue.pop_front()
        });
    assert!(post_exit_navs.is_empty());
}

#[test]
fn steam_ui_controls_emit_remove_and_refresh_effects_and_track_state_transitions() {
    let (ctrl, effects) = make_controller(true, SaveSyncStatus::Synced);
    let win = ctrl.window();

    win.invoke_select_page(4); // About
    assert_eq!(win.get_active_page(), 4);
    assert_eq!(win.get_steam_state().as_str(), "Unknown");

    // 1. Refresh Status emits RefreshStatus and transitions to Registered.
    let refresh_btn = ElementHandle::find_by_element_id(win, "AboutPage::refresh_steam_btn")
        .next()
        .expect("refresh_steam_btn exists on AboutPage");
    refresh_btn.mock_single_click(PointerEventButton::Left);
    assert_eq!(
        effects.borrow().last().copied(),
        Some(AppEffect::Steam(SteamAction::RefreshStatus))
    );
    ctrl.apply_event(AppEvent::Steam(SteamSnapshot {
        state: SteamShortcutState::Registered,
        artwork_complete: true,
        restart_required: false,
    }));
    assert_eq!(win.get_steam_state().as_str(), "Registered");
    assert!(win.get_steam_artwork_complete());
    assert!(!win.get_steam_restart_required());

    // 2. Remove from Steam emits RemoveFromSteam and transitions to Absent.
    let remove_btn = ElementHandle::find_by_element_id(win, "AboutPage::remove_from_steam_btn")
        .next()
        .expect("remove_from_steam_btn exists on AboutPage");
    remove_btn.mock_single_click(PointerEventButton::Left);
    assert_eq!(
        effects.borrow().last().copied(),
        Some(AppEffect::Steam(SteamAction::RemoveFromSteam))
    );
    ctrl.apply_event(AppEvent::Steam(SteamSnapshot {
        state: SteamShortcutState::Absent,
        artwork_complete: false,
        restart_required: false,
    }));
    assert_eq!(win.get_steam_state().as_str(), "Absent");
    assert!(!win.get_steam_artwork_complete());
    assert!(!win.get_steam_restart_required());
}

#[test]
fn synthetic_setup_flag_parses_and_builds_setup_app_emitting_start_setup() {
    init_headless_slint();
    let mut cfg = parse_args(["--synthetic-setup".to_owned()]).unwrap();
    resolve_env_defaults_from(&mut cfg, None, None);
    assert!(cfg.synthetic_setup);
    assert!(cfg.should_delegate_to_gui());

    let win = MainWindow::new().unwrap();
    let app = build_app_from_config(
        &cfg,
        Settings::default(),
        sample_saves(SaveSyncStatus::Synced),
        sample_about(),
    );
    let effects = Rc::new(RefCell::new(Vec::new()));
    let effects_sink = Rc::clone(&effects);
    let ctrl = LauncherUiController::bind(win, app, move |fx| {
        effects_sink.borrow_mut().push(fx);
    });
    assert_eq!(ctrl.window().get_active_page(), 1); // Setup
    ctrl.window().invoke_nav(4); // Confirm -> StartSetup
    assert!(matches!(
        effects.borrow().last(),
        Some(AppEffect::StartSetup { .. })
    ));
}

#[test]
fn saves_page_builtin_relay_card_cycles_providers_and_fires_connect_and_signout() {
    use oot_launcher_ui::{UiIntent, UiRelayProvider};

    let (ctrl, _effects) = make_controller(true, SaveSyncStatus::Synced);
    let win = ctrl.window();
    let seen = Rc::new(RefCell::new(Vec::<(UiIntent, UiRelayProvider)>::new()));
    let seen_cb = Rc::clone(&seen);
    ctrl.set_relay_handler(move |intent, provider| {
        seen_cb.borrow_mut().push((intent, provider));
    });

    win.invoke_select_page(3); // Saves
    assert_eq!(win.get_active_page(), 3);
    assert_eq!(win.get_saves_relay_provider().as_str(), "Local Only");
    assert!(!win.get_saves_relay_connected());

    // Cycle provider through Google Drive -> Nextcloud -> Dropbox via Slint button clicks.
    let provider_btn = ElementHandle::find_by_element_id(win, "SavesPage::relay_provider_btn")
        .next()
        .expect("relay_provider_btn exists on SavesPage");
    provider_btn.mock_single_click(PointerEventButton::Left);
    assert_eq!(win.get_saves_relay_provider().as_str(), "Google Drive");
    provider_btn.mock_single_click(PointerEventButton::Left);
    assert_eq!(win.get_saves_relay_provider().as_str(), "Nextcloud");
    provider_btn.mock_single_click(PointerEventButton::Left);
    assert_eq!(win.get_saves_relay_provider().as_str(), "Dropbox");

    // Click Connect / Sign In -> fires ConnectRelayProvider for Dropbox.
    let connect_btn = ElementHandle::find_by_element_id(win, "SavesPage::relay_connect_btn")
        .next()
        .expect("relay_connect_btn exists on SavesPage");
    connect_btn.mock_single_click(PointerEventButton::Left);
    assert_eq!(
        seen.borrow().last().copied(),
        Some((UiIntent::ConnectRelayProvider, UiRelayProvider::Dropbox))
    );

    // Host updates connected state -> badge reflects connected Dropbox.
    ctrl.set_relay_state(UiRelayProvider::Dropbox, true, "Connected (Dropbox)");
    assert!(win.get_saves_relay_connected());
    assert_eq!(win.get_saves_relay_status().as_str(), "Connected (Dropbox)");

    // Click Sign Out -> reverts to Local Only and fires DisconnectRelay.
    let signout_btn = ElementHandle::find_by_element_id(win, "SavesPage::relay_signout_btn")
        .next()
        .expect("relay_signout_btn exists on SavesPage");
    signout_btn.mock_single_click(PointerEventButton::Left);
    assert_eq!(win.get_saves_relay_provider().as_str(), "Local Only");
    assert!(!win.get_saves_relay_connected());
    assert_eq!(
        seen.borrow().last().copied(),
        Some((UiIntent::DisconnectRelay, UiRelayProvider::LocalOnly))
    );

    // While file picker modal is open, relay callbacks are ignored.
    win.set_picker_open(true);
    win.invoke_cycle_relay_provider();
    assert_eq!(win.get_saves_relay_provider().as_str(), "Local Only");
}
