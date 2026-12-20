// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Android screen orientation threshold (`600 dp`), panel refresh-rate rounding (`20..=500 Hz`),
//! and `ANativeWindow_setFrameRate` opt-out policy (`U12`, `M18`, `#425`).
//!
//! Adapted from `iannitram/universal-libs` `crates/android/src/screen.rs` (`v0.4.0` @
//! `b9766eba18fad132cf24f34225b66f62abd141dc`, commit
//! `0315d5f5a9451b46867888ef4bdf0faef153e678`), ported from `iannitram/ACNH-Universal`
//! `runtime/src/platform_android_wrapper.cpp`, `runtime/src/frame_rate_policy.h`, and
//! `tests/frame_rate_policy_test.cpp` @ `b7cc8f74405e32454a227ebd36d80239091b688a` (`MIT`).
//!
//! Copyright (c) 2026 ACNHRecomp contributors
//! Copyright (c) 2026 iannitram and universal-libs contributors
//! See `crates/platform-support/licenses/universal-libs-MIT.txt`.

/// Android `ActivityInfo.SCREEN_ORIENTATION_FULL_USER` (`13`): any user-allowed rotation.
pub const ORIENTATION_FULL_USER: i32 = 13;

/// Android `ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE` (`6`): landscape in either direction.
pub const ORIENTATION_SENSOR_LANDSCAPE: i32 = 6;

/// Smallest screen width in `dp` (`600`) at or above which Android allows free rotation.
pub const LARGE_SCREEN_MIN_DP: i32 = 600;

/// Selects the Android activity orientation constant for `Configuration.smallestScreenWidthDp`.
///
/// Screens at or above [`LARGE_SCREEN_MIN_DP`] (`600 dp`, such as tablets and unfolded inner
/// screens) return [`ORIENTATION_FULL_USER`]; phones, cover screens, and unknown (`<= 0`) widths
/// return [`ORIENTATION_SENSOR_LANDSCAPE`].
#[must_use]
pub const fn orientation_for(smallest_width_dp: i32) -> i32 {
    if smallest_width_dp >= LARGE_SCREEN_MIN_DP {
        ORIENTATION_FULL_USER
    } else {
        ORIENTATION_SENSOR_LANDSCAPE
    }
}

/// Converts `Display.getRefreshRate()` into whole `Hz` when within `20.0..=500.0` inclusive
/// (rounding half away from zero so `59.94` becomes `60`), or `None` when out of range / `NaN`.
#[must_use]
pub fn refresh_rate_hz(rate: f32) -> Option<u32> {
    if (20.0..=500.0).contains(&rate) {
        Some(rate.round() as u32)
    } else {
        None
    }
}

/// Android NDK `ANATIVEWINDOW_FRAME_RATE_COMPATIBILITY_FIXED_SOURCE` (`1_i8`).
pub const FRAME_RATE_COMPATIBILITY_FIXED_SOURCE: i8 = 1;

/// Returns whether `ANativeWindow_setFrameRate` (API 30+) should be invoked for `mode`.
///
/// Case-sensitive `"off"`, `"0"`, and `"false"` disable the call as a driver escape hatch; any
/// other setting (including `"auto"`, `""`, or unknown tokens) enables it.
#[must_use]
pub fn should_set_window_frame_rate(mode: &str) -> bool {
    !matches!(mode, "off" | "0" | "false")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orientation_switches_at_600_dp() {
        assert_eq!(orientation_for(-1), ORIENTATION_SENSOR_LANDSCAPE);
        assert_eq!(orientation_for(0), ORIENTATION_SENSOR_LANDSCAPE);
        assert_eq!(orientation_for(599), ORIENTATION_SENSOR_LANDSCAPE);
        assert_eq!(orientation_for(600), ORIENTATION_FULL_USER);
        assert_eq!(orientation_for(900), ORIENTATION_FULL_USER);
    }

    #[test]
    fn refresh_rate_validates_bounds_and_rounds_half_away_from_zero() {
        assert_eq!(refresh_rate_hz(19.9), None);
        assert_eq!(refresh_rate_hz(20.0), Some(20));
        assert_eq!(refresh_rate_hz(59.94), Some(60));
        assert_eq!(refresh_rate_hz(60.5), Some(61));
        assert_eq!(refresh_rate_hz(120.0), Some(120));
        assert_eq!(refresh_rate_hz(500.0), Some(500));
        assert_eq!(refresh_rate_hz(500.1), None);
        assert_eq!(refresh_rate_hz(f32::NAN), None);
        assert_eq!(refresh_rate_hz(f32::INFINITY), None);
    }

    #[test]
    fn window_frame_rate_escape_switch_matches_policy_table() {
        for enabled in ["auto", "", "garbage", "on", "1", "true", "OFF"] {
            assert!(should_set_window_frame_rate(enabled), "{enabled}");
        }
        for disabled in ["off", "0", "false"] {
            assert!(!should_set_window_frame_rate(disabled), "{disabled}");
        }
        assert_eq!(FRAME_RATE_COMPATIBILITY_FIXED_SOURCE, 1_i8);
    }
}
