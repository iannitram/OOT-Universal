//! Headless Slint projection and interactive callback tests for U13 upscaling & frame-pacing settings.
//!
//! Verifies that `sync_snapshot_to_window` projects default (`Auto`), custom
//! Vulkan FSR (`FsrVulkan`), and Apple MetalFX (`MetalFxTemporal`) settings
//! onto `MainWindow`'s dedicated U13 getters, and that interactive U13 Slint
//! callbacks and `UiIntent` handlers mutate draft settings, clamp sharpness
//! to `0..=100`, update `MainWindow`, and commit cleanly on Apply without
//! requiring a display server.

#![cfg(not(any(target_os = "android", target_os = "ios")))]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use oot_contracts::{
    AboutSummary, Architecture, CopyIdentity, FramePacingMode, LicenseInfo, SaveSyncStatus,
    SavesViewModel, Settings, TargetPlatform, TargetProfile, UpscalerMode, UpscalerQuality,
    UpscalingConfig,
};
use oot_launcher::{App, AppEffect};
use oot_launcher_ui::{sync_snapshot_to_window, LauncherUiController, MainWindow, UiIntent};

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

fn about_for_target(target: TargetProfile) -> AboutSummary {
    let copy = CopyIdentity::new("0400486024DEC000", "v131072", "E0F3CCFA").unwrap();
    AboutSummary::new("0.1.0", copy, target, LicenseInfo::gpl_v3_default()).unwrap()
}

fn empty_saves() -> SavesViewModel {
    SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::Synced)
}

fn make_controller_for_target(
    target: TargetProfile,
    settings: Settings,
) -> (LauncherUiController, Rc<RefCell<Vec<AppEffect>>>) {
    init_headless_slint();
    let window = MainWindow::new().expect("MainWindow initializes with testing backend");
    let app = App::new(settings, empty_saves(), about_for_target(target), true);
    let effects = Rc::new(RefCell::new(Vec::new()));
    let effects_sink = Rc::clone(&effects);
    let controller = LauncherUiController::bind(window, app, move |effect| {
        effects_sink.borrow_mut().push(effect);
    });
    (controller, effects)
}

#[test]
fn sync_projects_default_auto_upscaling_settings_on_vulkan_target() {
    init_headless_slint();
    let window = MainWindow::new().expect("MainWindow initializes with testing backend");
    let linux = TargetProfile::new(Architecture::X86_64, TargetPlatform::Linux).unwrap();
    let app = App::new(
        Settings::default(),
        empty_saves(),
        about_for_target(linux),
        true,
    );

    sync_snapshot_to_window(&window, &app.snapshot());

    assert_eq!(
        window.get_settings_upscaling_summary().as_str(),
        "Vulkan / Off (Pacing: Auto)"
    );
    assert_eq!(window.get_settings_upscaler_mode().as_str(), "Auto");
    assert_eq!(window.get_settings_upscaler_quality().as_str(), "Quality");
    assert_eq!(window.get_settings_upscaler_sharpness(), 50);
    assert_eq!(window.get_settings_frame_pacing().as_str(), "Auto");
    assert_eq!(window.get_settings_graphics_backend().as_str(), "Vulkan");
}

#[test]
fn sync_projects_custom_fsr_vulkan_upscaling_settings() {
    init_headless_slint();
    let window = MainWindow::new().expect("MainWindow initializes with testing backend");
    let linux = TargetProfile::new(Architecture::X86_64, TargetPlatform::Linux).unwrap();
    let config = UpscalingConfig::new(
        UpscalerMode::FsrVulkan,
        UpscalerQuality::Balanced,
        75,
        FramePacingMode::LowLatency,
    )
    .expect("valid U13 FSR config");
    let settings = Settings::default().with_upscaling_config(config);
    let app = App::new(settings, empty_saves(), about_for_target(linux), true);

    sync_snapshot_to_window(&window, &app.snapshot());

    assert_eq!(
        window.get_settings_upscaling_summary().as_str(),
        "Vulkan / FSR (Vulkan) - Balanced (Sharpness 75%, Pacing: Low Latency)"
    );
    assert_eq!(window.get_settings_upscaler_mode().as_str(), "FSR (Vulkan)");
    assert_eq!(window.get_settings_upscaler_quality().as_str(), "Balanced");
    assert_eq!(window.get_settings_upscaler_sharpness(), 75);
    assert_eq!(window.get_settings_frame_pacing().as_str(), "Low Latency");
    assert_eq!(window.get_settings_graphics_backend().as_str(), "Vulkan");
}

#[test]
fn sync_projects_metalfx_temporal_on_macos_and_flags_incompatible_on_linux() {
    init_headless_slint();
    let window = MainWindow::new().expect("MainWindow initializes with testing backend");
    let config = UpscalingConfig::new(
        UpscalerMode::MetalFxTemporal,
        UpscalerQuality::UltraQuality,
        60,
        FramePacingMode::Smooth,
    )
    .expect("valid U13 MetalFX Temporal config");
    let settings = Settings::default().with_upscaling_config(config);

    let macos = TargetProfile::new(Architecture::Aarch64, TargetPlatform::MacOS).unwrap();
    let macos_app = App::new(settings, empty_saves(), about_for_target(macos), true);
    sync_snapshot_to_window(&window, &macos_app.snapshot());

    assert_eq!(
        window.get_settings_upscaling_summary().as_str(),
        "Metal / MetalFX Temporal - Ultra Quality (Sharpness 60%, Pacing: Smooth)"
    );
    assert_eq!(
        window.get_settings_upscaler_mode().as_str(),
        "MetalFX Temporal"
    );
    assert_eq!(
        window.get_settings_upscaler_quality().as_str(),
        "Ultra Quality"
    );
    assert_eq!(window.get_settings_upscaler_sharpness(), 60);
    assert_eq!(window.get_settings_frame_pacing().as_str(), "Smooth");
    assert_eq!(window.get_settings_graphics_backend().as_str(), "Metal");

    let linux = TargetProfile::new(Architecture::X86_64, TargetPlatform::Linux).unwrap();
    let linux_app = App::new(settings, empty_saves(), about_for_target(linux), true);
    sync_snapshot_to_window(&window, &linux_app.snapshot());

    assert_eq!(
        window.get_settings_upscaling_summary().as_str(),
        "Vulkan / MetalFX Temporal [Unsupported on target]"
    );
    assert_eq!(
        window.get_settings_upscaler_mode().as_str(),
        "MetalFX Temporal"
    );
    assert_eq!(window.get_settings_graphics_backend().as_str(), "Vulkan");
}

#[test]
fn interactive_u13_intents_cycle_settings_clamp_sharpness_and_apply_on_linux() {
    let linux = TargetProfile::new(Architecture::X86_64, TargetPlatform::Linux).unwrap();
    let (controller, effects) = make_controller_for_target(linux, Settings::default());
    let win = controller.window();

    // Closed Settings page ignores U13 intents until Settings is opened.
    assert!(!controller.dispatch_intent(UiIntent::CycleUpscalerMode));
    assert_eq!(win.get_settings_upscaler_mode().as_str(), "Auto");

    // Open Settings page (index 2).
    win.invoke_select_page(2);
    assert_eq!(win.get_active_page(), 2);
    assert!(!win.get_settings_dirty());

    // Cycle mode on Linux/Vulkan: Auto -> FSR (Vulkan) -> Auto -> FSR (Vulkan).
    win.invoke_cycle_upscaler_mode();
    assert_eq!(win.get_settings_upscaler_mode().as_str(), "FSR (Vulkan)");
    assert!(win.get_settings_dirty());
    assert_eq!(
        win.get_settings_upscaling_summary().as_str(),
        "Vulkan / FSR (Vulkan) - Quality (Sharpness 50%, Pacing: Auto)"
    );
    assert!(controller.dispatch_intent(UiIntent::CycleUpscalerMode));
    assert_eq!(win.get_settings_upscaler_mode().as_str(), "Auto");
    win.invoke_cycle_upscaler_mode();
    assert_eq!(win.get_settings_upscaler_mode().as_str(), "FSR (Vulkan)");

    // Cycle quality preset: Quality -> Balanced -> Performance -> Ultra Quality -> Quality -> Balanced.
    win.invoke_cycle_upscaler_quality();
    assert_eq!(win.get_settings_upscaler_quality().as_str(), "Balanced");
    assert!(controller.dispatch_intent(UiIntent::CycleUpscalerQuality));
    assert_eq!(win.get_settings_upscaler_quality().as_str(), "Performance");
    win.invoke_cycle_upscaler_quality();
    assert_eq!(
        win.get_settings_upscaler_quality().as_str(),
        "Ultra Quality"
    );
    win.invoke_cycle_upscaler_quality();
    assert_eq!(win.get_settings_upscaler_quality().as_str(), "Quality");
    win.invoke_cycle_upscaler_quality();
    assert_eq!(win.get_settings_upscaler_quality().as_str(), "Balanced");

    // Cycle frame pacing: Auto -> Low Latency -> Smooth -> Auto -> Low Latency.
    win.invoke_cycle_frame_pacing();
    assert_eq!(win.get_settings_frame_pacing().as_str(), "Low Latency");
    assert!(controller.dispatch_intent(UiIntent::CycleFramePacing));
    assert_eq!(win.get_settings_frame_pacing().as_str(), "Smooth");
    win.invoke_cycle_frame_pacing();
    assert_eq!(win.get_settings_frame_pacing().as_str(), "Auto");
    win.invoke_cycle_frame_pacing();
    assert_eq!(win.get_settings_frame_pacing().as_str(), "Low Latency");

    // Adjust sharpness with +/- deltas and verify clamping at 0 and 100 (including extreme deltas).
    win.invoke_adjust_upscaler_sharpness(10);
    assert_eq!(win.get_settings_upscaler_sharpness(), 60);
    win.invoke_adjust_upscaler_sharpness(-10);
    assert_eq!(win.get_settings_upscaler_sharpness(), 50);
    assert!(controller.dispatch_intent(UiIntent::AdjustUpscalerSharpness(60)));
    assert_eq!(win.get_settings_upscaler_sharpness(), 100);
    win.invoke_adjust_upscaler_sharpness(10);
    assert_eq!(win.get_settings_upscaler_sharpness(), 100);
    assert!(controller.dispatch_intent(UiIntent::AdjustUpscalerSharpness(i32::MAX)));
    assert_eq!(win.get_settings_upscaler_sharpness(), 100);
    assert!(controller.dispatch_intent(UiIntent::AdjustUpscalerSharpness(-120)));
    assert_eq!(win.get_settings_upscaler_sharpness(), 0);
    win.invoke_adjust_upscaler_sharpness(-10);
    assert_eq!(win.get_settings_upscaler_sharpness(), 0);
    assert!(controller.dispatch_intent(UiIntent::AdjustUpscalerSharpness(i32::MIN)));
    assert_eq!(win.get_settings_upscaler_sharpness(), 0);
    win.invoke_adjust_upscaler_sharpness(70);
    assert_eq!(win.get_settings_upscaler_sharpness(), 70);

    assert_eq!(
        win.get_settings_upscaling_summary().as_str(),
        "Vulkan / FSR (Vulkan) - Balanced (Sharpness 70%, Pacing: Low Latency)"
    );

    // Confirm Apply (page 2, target 4) commits the U13 config via AppEffect::ApplySettings.
    win.invoke_activate_target(2, 4);
    assert!(!win.get_settings_dirty());
    let expected = Settings::default().with_upscaling_config(
        UpscalingConfig::new(
            UpscalerMode::FsrVulkan,
            UpscalerQuality::Balanced,
            70,
            FramePacingMode::LowLatency,
        )
        .expect("valid committed U13 config"),
    );
    assert_eq!(
        effects.borrow().last().copied(),
        Some(AppEffect::ApplySettings(expected))
    );
    assert_eq!(controller.snapshot().settings, expected);
}

#[test]
fn interactive_u13_mode_cycle_follows_macos_metalfx_capabilities() {
    let macos = TargetProfile::new(Architecture::Aarch64, TargetPlatform::MacOS).unwrap();
    let (controller, _effects) = make_controller_for_target(macos, Settings::default());
    let win = controller.window();

    win.invoke_select_page(2);
    assert_eq!(win.get_settings_graphics_backend().as_str(), "Metal");
    assert_eq!(win.get_settings_upscaler_mode().as_str(), "Auto");

    win.invoke_cycle_upscaler_mode();
    assert_eq!(win.get_settings_upscaler_mode().as_str(), "MetalFX Spatial");
    assert_eq!(
        win.get_settings_upscaling_summary().as_str(),
        "Metal / MetalFX Spatial - Quality (Sharpness 50%, Pacing: Auto)"
    );

    win.invoke_cycle_upscaler_mode();
    assert_eq!(
        win.get_settings_upscaler_mode().as_str(),
        "MetalFX Temporal"
    );
    assert_eq!(
        win.get_settings_upscaling_summary().as_str(),
        "Metal / MetalFX Temporal - Quality (Sharpness 50%, Pacing: Auto)"
    );

    win.invoke_cycle_upscaler_mode();
    assert_eq!(win.get_settings_upscaler_mode().as_str(), "Auto");
    assert_eq!(
        win.get_settings_upscaling_summary().as_str(),
        "Metal / Off (Pacing: Auto)"
    );
}

#[test]
fn u13_callbacks_are_ignored_while_file_picker_modal_is_open() {
    let linux = TargetProfile::new(Architecture::X86_64, TargetPlatform::Linux).unwrap();
    let (controller, _effects) = make_controller_for_target(linux, Settings::default());
    let win = controller.window();

    win.invoke_select_page(2);
    win.set_picker_open(true);

    win.invoke_cycle_upscaler_mode();
    win.invoke_cycle_upscaler_quality();
    win.invoke_cycle_frame_pacing();
    win.invoke_adjust_upscaler_sharpness(10);
    win.invoke_cycle_button_prompts();

    assert_eq!(win.get_settings_upscaler_mode().as_str(), "Auto");
    assert_eq!(win.get_settings_upscaler_quality().as_str(), "Quality");
    assert_eq!(win.get_settings_frame_pacing().as_str(), "Auto");
    assert_eq!(win.get_settings_upscaler_sharpness(), 50);
    assert_eq!(
        win.get_settings_button_prompts().as_str(),
        "Auto (Connected Controller)"
    );
    assert!(!win.get_settings_dirty());
}

#[test]
fn button_prompts_callback_cycles_all_four_modes_and_marks_dirty() {
    let windows = TargetProfile::new(Architecture::X86_64, TargetPlatform::Windows).unwrap();
    let (controller, _effects) = make_controller_for_target(windows, Settings::default());
    let win = controller.window();

    win.invoke_select_page(2);
    assert_eq!(
        win.get_settings_button_prompts().as_str(),
        "Auto (Connected Controller)"
    );

    win.invoke_cycle_button_prompts();
    assert_eq!(
        win.get_settings_button_prompts().as_str(),
        "Nintendo Switch"
    );
    assert!(win.get_settings_dirty());

    win.invoke_cycle_button_prompts();
    assert_eq!(win.get_settings_button_prompts().as_str(), "Xbox");

    win.invoke_cycle_button_prompts();
    assert_eq!(win.get_settings_button_prompts().as_str(), "PlayStation");

    win.invoke_cycle_button_prompts();
    assert_eq!(
        win.get_settings_button_prompts().as_str(),
        "Auto (Connected Controller)"
    );
}
