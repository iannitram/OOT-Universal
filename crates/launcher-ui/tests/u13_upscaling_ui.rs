//! Headless Slint projection tests for U13 upscaling & frame-pacing settings.
//!
//! Verifies that `sync_snapshot_to_window` projects default (`Auto`), custom
//! Vulkan FSR (`FsrVulkan`), and Apple MetalFX (`MetalFxTemporal`) settings
//! onto `MainWindow`'s dedicated U13 getters without requiring a display server.

#![cfg(not(target_os = "android"))]

use std::cell::Cell;

use oot_contracts::{
    AboutSummary, Architecture, CopyIdentity, FramePacingMode, LicenseInfo, SaveSyncStatus,
    SavesViewModel, Settings, TargetPlatform, TargetProfile, UpscalerMode, UpscalerQuality,
    UpscalingConfig,
};
use oot_launcher::App;
use oot_launcher_ui::{sync_snapshot_to_window, MainWindow};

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
