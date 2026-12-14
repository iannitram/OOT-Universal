//! Headless Slint UI tests using `i-slint-backend-testing` (E8 + E10).
//!
//! Verifies rendering of `oot_launcher::Snapshot` (Continue, Setup, Settings,
//! Saves/Conflict, About) and forwarding of `Nav` + keyboard events without
//! requiring a display server.

#![cfg(not(any(target_os = "android", target_os = "ios")))]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use i_slint_backend_testing::ElementHandle;
use oot_contracts::continue_session::{Effect as SessionEffect, Event as SessionEvent, PullResult};
use oot_contracts::setup_progress::{CopyRefusalReason, SetupEvent, SetupFailure, SetupStage};
use oot_contracts::{
    AboutSummary, Architecture, CopyIdentity, LauncherPage, LicenseInfo, SaveBackupSummary,
    SaveSlotSummary, SaveSyncStatus, SavesViewModel, Settings, TargetPlatform, TargetProfile,
    ToolchainConsent,
};
use oot_launcher::{App, AppEffect, AppEvent, Nav};
use oot_launcher_ui::{nav_from_code, LauncherUiController, MainWindow};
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
