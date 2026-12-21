// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Integration tests for Wave 28.3 cross-OS device profiles, display scaling, and pacing defaults (`#481`).

use std::ffi::OsStr;

use oot_contracts::{FrameCap, FramePacingMode, TargetPlatform};
use oot_launcher::services::device_defaults::{
    detect_first_run_defaults, detect_first_run_defaults_for_android,
    detect_host_first_run_defaults, first_run_settings_for_defaults, DisplayEnvironmentInput,
    DisplayTextSize, FirstRunProfileDefaults,
};

#[test]
fn detects_all_eight_builtin_profiles_across_four_platforms() {
    assert_eq!(FirstRunProfileDefaults::builtin_profile_count(), 8);

    let mut deck_in = DisplayEnvironmentInput::baseline(1280, 800);
    deck_in.cpu_model = "AMD Custom APU 0405";
    deck_in.os_release = "ID=steamos\n";
    deck_in.xdg_current_desktop = Some("gamescope");
    deck_in.refresh_hz = 90;
    let deck = detect_first_run_defaults("linux", &deck_in);
    assert_eq!(deck.profile_id, "amd-handheld");
    assert!(deck.is_steamos);
    assert!(deck.is_handheld_cpu);
    assert!(deck.in_game_mode);
    assert!(deck.fullscreen);
    assert_eq!(deck.render_height, 720);
    assert_eq!(deck.target_fps, 60);
    assert_eq!(deck.present_mode, "fifo");
    assert_eq!(deck.viewport_16_9, Some((0, 40, 1280, 720)));
    assert_eq!(deck.settings.frame_cap(), FrameCap::Fps60);
    assert_eq!(deck.settings.frame_pacing(), FramePacingMode::Smooth);

    let mut halo_in = DisplayEnvironmentInput::baseline(2560, 1600);
    halo_in.cpu_model = "AMD Ryzen AI MAX+ 395";
    halo_in.refresh_hz = 120;
    halo_in.display_env = Some(OsStr::new(":0"));
    let halo = detect_first_run_defaults("linux", &halo_in);
    assert_eq!(halo.profile_id, "strix-halo-tablet");
    assert_eq!(halo.render_height, 1080);
    assert_eq!(halo.vblanks_per_tick, 2);
    assert_eq!(halo.sdl_video_driver_hint, Some("x11,wayland"));

    let win = detect_first_run_defaults("windows", &DisplayEnvironmentInput::baseline(1920, 1080));
    assert_eq!(win.profile_id, "desktop");
    assert!(!win.fullscreen);
    assert_eq!(win.start_width, 960.0);
    assert_eq!(win.start_height, 600.0);
    assert_eq!(win.sdl_video_driver_hint, None);
    assert_eq!(
        win.target_profile.map(|p| p.platform()),
        Some(TargetPlatform::Windows)
    );

    let mut mac_in = DisplayEnvironmentInput::baseline(2560, 1600);
    mac_in.refresh_hz = 120;
    mac_in.text_size = DisplayTextSize::Large;
    let mac = detect_first_run_defaults("mac", &mac_in);
    assert_eq!(mac.profile_id, "mac");
    assert!(!mac.fullscreen);
    assert_eq!(mac.vblanks_per_tick, 2);
    assert!(mac.text_scale > mac.ui_scale);
    assert_eq!(
        mac.target_profile.map(|p| p.platform()),
        Some(TargetPlatform::MacOS)
    );
}

#[test]
fn android_profiles_classify_phone_foldable_and_tablet_with_hinge_precedence() {
    let phone_in = DisplayEnvironmentInput::baseline(1080, 2400);
    let phone = detect_first_run_defaults_for_android(412, false, &phone_in);
    assert_eq!(phone.profile_id, "android-phone");
    assert!(phone.fullscreen);
    assert!(phone.is_narrow_layout());
    assert_eq!(phone.render_height, 720);
    assert_eq!(phone.target_fps, 30);
    assert_eq!(phone.settings.frame_cap(), FrameCap::Fps30);

    let fold_in = DisplayEnvironmentInput::baseline(2208, 1840);
    let fold = detect_first_run_defaults_for_android(840, true, &fold_in);
    assert_eq!(fold.profile_id, "android-foldable");
    assert!(fold.is_narrow_layout());
    assert_eq!(fold.target_fps, 30);
    assert_eq!(fold.render_height, 720);

    let tablet_in = DisplayEnvironmentInput::baseline(2560, 1600);
    let tablet = detect_first_run_defaults_for_android(800, false, &tablet_in);
    assert_eq!(tablet.profile_id, "android-tablet");
    assert!(!tablet.is_narrow_layout());
    assert_eq!(tablet.target_fps, 60);
    assert_eq!(tablet.render_height, 1080);
    assert_eq!(tablet.settings.frame_cap(), FrameCap::Fps60);
}

#[test]
fn first_run_settings_and_host_detection_produce_valid_schema_v2() {
    let s = first_run_settings_for_defaults(720, 30, true, None);
    assert_eq!(s.frame_cap(), FrameCap::Fps30);
    assert_eq!(s.frame_pacing(), FramePacingMode::Smooth);

    let host = detect_host_first_run_defaults(1920, 1080, 1.0, 60);
    assert_eq!(host.frame_interval_ns, 16_666_666);
    assert_eq!(host.vblanks_per_tick, 1);
    assert!(!host.profile_id.is_empty());
}

#[test]
fn edge_case_scale_factor_and_refresh_hz_stay_finite_and_positive() {
    let mut bad_in = DisplayEnvironmentInput::baseline(1920, 1080);
    bad_in.scale_factor = f32::NAN;
    bad_in.refresh_hz = u32::MAX;
    let out = detect_first_run_defaults("linux", &bad_in);
    assert!(out.ui_scale.is_finite() && out.ui_scale > 0.0);
    assert!(out.text_scale.is_finite() && out.text_scale > 0.0);

    bad_in.scale_factor = -2.0;
    let neg = detect_first_run_defaults("windows", &bad_in);
    assert!(neg.ui_scale.is_finite() && neg.ui_scale > 0.0);
    assert!(neg.text_scale.is_finite() && neg.text_scale > 0.0);
}
