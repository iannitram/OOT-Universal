// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Integration tests for Wave 28.3 `oot-launcher-ui` display defaults (`#481`).

use oot_launcher_ui::display_defaults::{MobileDisplayBootstrap, MobileFormFactor};

#[test]
fn mobile_display_bootstrap_covers_phone_foldable_and_tablet() {
    let phone = MobileDisplayBootstrap::for_android(412, false, 1080, 2400, 60);
    assert_eq!(phone.form_factor, MobileFormFactor::Phone);
    assert_eq!(phone.profile_id, "android-phone");
    assert!(phone.fullscreen);
    assert!(phone.narrow_layout);
    assert_eq!(phone.render_height, 720);
    assert_eq!(phone.target_fps, 30);
    assert_eq!(phone.vblanks_per_tick, 2);

    let foldable = MobileDisplayBootstrap::for_android(840, true, 2208, 1840, 120);
    assert_eq!(foldable.form_factor, MobileFormFactor::Foldable);
    assert_eq!(foldable.profile_id, "android-foldable");
    assert!(foldable.narrow_layout);
    assert_eq!(foldable.target_fps, 30);
    assert_eq!(foldable.vblanks_per_tick, 4);

    let tablet = MobileDisplayBootstrap::for_android(600, false, 2560, 1600, 120);
    assert_eq!(tablet.form_factor, MobileFormFactor::Tablet);
    assert_eq!(tablet.profile_id, "android-tablet");
    assert!(!tablet.narrow_layout);
    assert_eq!(tablet.render_height, 1080);
    assert_eq!(tablet.target_fps, 60);
    assert_eq!(tablet.vblanks_per_tick, 2);

    let controller = tablet.build_shell_controller();
    assert_eq!(controller.config().viewport_width, 2560);
    assert_eq!(controller.config().viewport_height, 1600);
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[test]
fn desktop_display_bootstrap_wires_launcher_device_defaults() {
    use oot_launcher_ui::display_defaults::DesktopDisplayBootstrap;

    let boot = DesktopDisplayBootstrap::for_host(1280, 800, 1.0, 60);
    assert!(!boot.profile_id.is_empty());
    assert!(boot.min_width >= 720.0);
    assert!(boot.min_height >= 480.0);
    assert!(boot.ui_scale > 0.0);
    assert!(boot.text_scale > 0.0);
    assert_eq!(boot.vblanks_per_tick, 1);
    assert_eq!(boot.frame_interval_ns, 16_666_666);
}
