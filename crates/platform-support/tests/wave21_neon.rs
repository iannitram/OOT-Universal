// SPDX-License-Identifier: GPL-3.0-only
//! End-to-end Wave 21 integration tests exercising `display_runtime`, `aspect`, and `envflag`
//! across the 5 target 1.0 device profiles.

use std::ffi::OsString;
use std::time::Duration;

use oot_platform_support::aspect::{aspect_factor, perspective, render_size};
use oot_platform_support::display_runtime::{
    natural_extent, needs_rebuild, transform_rotation, Debounce, DynamicResolution, DEBOUNCE,
    MIN_HEIGHT, RESIZE_DEADLINE,
};
use oot_platform_support::envflag;

#[derive(Clone, Copy)]
struct DeviceProfile {
    name: &'static str,
    width: u32,
    height: u32,
    rotation_bits: u32,
    target_h: u32,
    fps: u32,
}

const PROFILES: [DeviceProfile; 5] = [
    DeviceProfile {
        name: "linux_handheld_16_10",
        width: 1280,
        height: 800,
        rotation_bits: 0x1,
        target_h: 720,
        fps: 60,
    },
    DeviceProfile {
        name: "windows_desktop_21_9",
        width: 3440,
        height: 1440,
        rotation_bits: 0x1,
        target_h: 1080,
        fps: 60,
    },
    DeviceProfile {
        name: "macos_apple_silicon_16_10",
        width: 3024,
        height: 1964,
        rotation_bits: 0x1,
        target_h: 1080,
        fps: 60,
    },
    DeviceProfile {
        name: "android_fold_inner_6_5",
        width: 2208,
        height: 1840,
        rotation_bits: 0x2,
        target_h: 900,
        fps: 60,
    },
    DeviceProfile {
        name: "android_phone_cover_2092_1080",
        width: 2092,
        height: 1080,
        rotation_bits: 0x1,
        target_h: 720,
        fps: 30,
    },
];

#[test]
fn wave21_resize_debounce_rebuild_aspect_and_dynres_across_five_profiles() {
    let vert_plus = envflag::flag_with(
        |k| (k == "OOT_VERT_PLUS").then(|| OsString::from("on")),
        "OOT_VERT_PLUS",
        false,
    );
    assert!(vert_plus);

    let base_fov = 60.0f32.to_radians();
    let mut prev_swap = (1920, 1080);
    let mut prev_rot = 0;

    for profile in PROFILES {
        let mut deb = Debounce::new();
        // Simulate a 3-event resize burst settling within RESIZE_DEADLINE.
        deb.push((profile.width / 2, profile.height / 2), Duration::ZERO);
        deb.push((profile.width, profile.height), Duration::from_millis(40));
        assert_eq!(deb.poll(Duration::from_millis(100)), None);
        let settled_at = Duration::from_millis(40) + DEBOUNCE;
        assert!(settled_at < RESIZE_DEADLINE, "{}", profile.name);
        let (w, h) = deb.poll(settled_at).expect("settled resize");

        let rot = transform_rotation(profile.rotation_bits).expect("valid transform");
        assert!(
            needs_rebuild((w, h), prev_swap, rot, prev_rot),
            "{} should rebuild",
            profile.name
        );
        let swap = natural_extent(w, h, rot);
        assert!(!needs_rebuild((w, h), swap, rot, rot));
        prev_swap = swap;
        prev_rot = rot;

        let k = aspect_factor(f64::from(w) / f64::from(h));
        let persp = perspective(base_fov, k, vert_plus);
        assert!(persp.aspect > 0.0 && persp.fov_y >= base_fov);

        let (rw, rh) = render_size(w, h, 1.0, profile.target_h);
        assert_eq!(rw % 2, 0);
        assert_eq!(rh % 2, 0);
        assert!(rw.min(rh) <= profile.target_h);

        let mut dr = DynamicResolution::new(profile.target_h, profile.fps);
        assert_eq!(dr.height(), profile.target_h);
        let budget_ns = dr.budget().as_nanos() as u64;
        let slow_ns = budget_ns * 2;
        let mut now = Duration::ZERO;
        let mut stepped = None;
        for _ in 0..300 {
            now += Duration::from_nanos(slow_ns);
            if let Some(next_h) = dr.on_frame(slow_ns, now) {
                stepped = Some(next_h);
                break;
            }
        }
        assert!(
            stepped.is_some_and(|h_next| h_next < profile.target_h && h_next >= MIN_HEIGHT),
            "{} failed to step down: {:?}",
            profile.name,
            stepped
        );
    }
}
