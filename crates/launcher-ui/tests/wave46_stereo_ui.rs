// SPDX-License-Identifier: GPL-3.0-only
//! Headless Slint UI tests for Wave 46 stereoscopic 3D SBS & video auto-swap Settings controls.

#![cfg(not(any(target_os = "android", target_os = "ios")))]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use oot_contracts::{
    AboutSummary, Architecture, CopyIdentity, LicenseInfo, SaveSyncStatus, SavesViewModel,
    Settings, StereoMode, TargetPlatform, TargetProfile,
};
use oot_launcher::{App, AppEffect};
use oot_launcher_ui::{LauncherUiController, MainWindow, UiIntent};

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

fn make_controller(settings: Settings) -> (LauncherUiController, Rc<RefCell<Vec<AppEffect>>>) {
    init_headless_slint();
    let window = MainWindow::new().expect("MainWindow initializes with testing backend");
    let copy = CopyIdentity::new("0400486024DEC000", "v131072", "E0F3CCFA").unwrap();
    let target = TargetProfile::new(Architecture::X86_64, TargetPlatform::Windows).unwrap();
    let about = AboutSummary::new("0.1.0", copy, target, LicenseInfo::gpl_v3_default()).unwrap();
    let saves = SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::Synced);
    let app = App::new(settings, saves, about, true);
    let effects = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&effects);
    let controller = LauncherUiController::bind(window, app, move |effect| {
        sink.borrow_mut().push(effect);
    });
    (controller, effects)
}

#[test]
fn stereo_mode_and_sbs_video_swap_callbacks_update_window_and_commit_on_apply() {
    let (controller, effects) = make_controller(Settings::default());
    let win = controller.window();

    // Defaults projected cleanly before opening Settings.
    assert_eq!(win.get_settings_stereo_mode().as_str(), "Off (2D)");
    assert!(win.get_settings_sbs_video_swap());

    // Intents are ignored when Settings draft is closed.
    assert!(!controller.dispatch_intent(UiIntent::CycleStereoMode));
    assert!(!controller.dispatch_intent(UiIntent::ToggleSbsVideoSwap));

    // Open Settings page (index 2).
    win.invoke_select_page(2);
    assert_eq!(win.get_active_page(), 2);
    assert!(!win.get_settings_dirty());

    // Cycle stereo mode: Off -> Auto -> Full SBS -> Half SBS -> Off -> Full SBS.
    win.invoke_cycle_stereo_mode();
    assert_eq!(
        win.get_settings_stereo_mode().as_str(),
        "Auto (XREAL Glasses)"
    );
    assert!(win.get_settings_dirty());

    assert!(controller.dispatch_intent(UiIntent::CycleStereoMode));
    assert_eq!(
        win.get_settings_stereo_mode().as_str(),
        "Full SBS (3840x1080)"
    );

    win.invoke_cycle_stereo_mode();
    assert_eq!(
        win.get_settings_stereo_mode().as_str(),
        "Half SBS (1920x1080)"
    );

    win.invoke_cycle_stereo_mode();
    assert_eq!(win.get_settings_stereo_mode().as_str(), "Off (2D)");

    win.invoke_cycle_stereo_mode();
    win.invoke_cycle_stereo_mode();
    assert_eq!(
        win.get_settings_stereo_mode().as_str(),
        "Full SBS (3840x1080)"
    );

    // Toggle 3D SBS video auto-swap: true -> false -> true -> false.
    win.invoke_toggle_sbs_video_swap();
    assert!(!win.get_settings_sbs_video_swap());
    assert!(controller.dispatch_intent(UiIntent::ToggleSbsVideoSwap));
    assert!(win.get_settings_sbs_video_swap());
    win.invoke_toggle_sbs_video_swap();
    assert!(!win.get_settings_sbs_video_swap());

    // Apply (page 2, target 4) commits both stereo settings cleanly.
    win.invoke_activate_target(2, 4);
    assert!(!win.get_settings_dirty());
    let expected = Settings::default()
        .with_stereo_mode(StereoMode::FullSbs)
        .with_sbs_video_swap(false);
    assert_eq!(
        effects.borrow().last().copied(),
        Some(AppEffect::ApplySettings(expected))
    );
    assert_eq!(controller.snapshot().settings, expected);
}

#[test]
fn stereo_callbacks_are_ignored_while_file_picker_modal_is_open() {
    let (controller, _effects) = make_controller(Settings::default());
    let win = controller.window();

    win.invoke_select_page(2);
    win.set_picker_open(true);

    win.invoke_cycle_stereo_mode();
    win.invoke_toggle_sbs_video_swap();
    assert!(!controller.dispatch_intent(UiIntent::CycleStereoMode));
    assert!(!controller.dispatch_intent(UiIntent::ToggleSbsVideoSwap));

    assert_eq!(win.get_settings_stereo_mode().as_str(), "Off (2D)");
    assert!(win.get_settings_sbs_video_swap());
    assert!(!win.get_settings_dirty());
}

#[test]
fn stereo_draft_changes_discard_on_back_and_survive_base_r10_field_edits() {
    let initial = Settings::default();
    let (controller, effects) = make_controller(initial);
    let win = controller.window();

    // Open Settings, edit stereo mode + video swap, then click Back (Discard) (page 2, target 5).
    win.invoke_select_page(2);
    win.invoke_cycle_stereo_mode();
    win.invoke_toggle_sbs_video_swap();
    assert!(win.get_settings_dirty());
    assert_eq!(
        win.get_settings_stereo_mode().as_str(),
        "Auto (XREAL Glasses)"
    );
    assert!(!win.get_settings_sbs_video_swap());

    win.invoke_activate_target(2, 5);
    assert_eq!(win.get_active_page(), 0);
    assert!(!win.get_settings_dirty());
    assert_eq!(win.get_settings_stereo_mode().as_str(), "Off (2D)");
    assert!(win.get_settings_sbs_video_swap());
    assert!(effects.borrow().is_empty());
    assert_eq!(controller.snapshot().settings, initial);

    // Reopen Settings, configure Full SBS + Auto-Swap Off, then step Resolution, Upscaling,
    // FPS Cap, and Extras (page 2 targets 0..=3) — stereo settings MUST NOT be wiped out!
    win.invoke_select_page(2);
    win.invoke_cycle_stereo_mode();
    win.invoke_cycle_stereo_mode();
    win.invoke_toggle_sbs_video_swap();
    assert_eq!(
        win.get_settings_stereo_mode().as_str(),
        "Full SBS (3840x1080)"
    );
    assert!(!win.get_settings_sbs_video_swap());

    for base_target in [0, 1, 2, 3] {
        win.invoke_activate_target(2, base_target);
        assert_eq!(
            win.get_settings_stereo_mode().as_str(),
            "Full SBS (3840x1080)",
            "target {base_target} wiped stereo_mode"
        );
        assert!(
            !win.get_settings_sbs_video_swap(),
            "target {base_target} wiped sbs_video_swap"
        );
    }

    // Apply (page 2, target 4) commits both base and stereo settings intact.
    win.invoke_activate_target(2, 4);
    let committed = controller.snapshot().settings;
    assert_eq!(committed.stereo_mode(), StereoMode::FullSbs);
    assert!(!committed.sbs_video_swap());
    assert!(committed.extras_enabled());
}
