// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Display scaling, Game Mode bootstrap, and mobile form-factor defaults for
//! `oot-launcher-ui` (`#481`).
//!
//! Exposes:
//! - [`DesktopDisplayBootstrap`] (desktop targets only, backed by
//!   `oot_launcher::services::device_defaults`).
//! - [`MobileDisplayBootstrap`] (unconditional cross-platform pure-Rust defaults
//!   for Android phone `720p30`, foldable `720p30`, and `>= 600 dp` tablet `1080p60`,
//!   bridging cleanly with [`crate::mobile::MobileShellController`]).

use crate::mobile::{MobilePlatform, MobileShellConfig, MobileShellController};

/// Minimum `smallestScreenWidthDp` threshold for Android tablets (`>= 600 dp`).
pub const MOBILE_TABLET_MIN_DP: i32 = 600;

/// Android mobile form factor classification used for initial display defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MobileFormFactor {
    /// Standard Android phone (`smallest_dp < 600`, no hinge) — `720p30`.
    Phone,
    /// Android foldable device (hinge sensor present) — `720p30`.
    Foldable,
    /// Android tablet (`smallest_dp >= 600`, no hinge) — `1080p60`.
    Tablet,
}

impl MobileFormFactor {
    /// Classifies an Android form factor from `smallest_dp` and hinge presence.
    ///
    /// Hinge presence takes precedence over screen width so unfolded foldables
    /// remain classified as [`Self::Foldable`].
    pub const fn classify(smallest_dp: i32, hinge: bool) -> Self {
        if hinge {
            Self::Foldable
        } else if smallest_dp >= MOBILE_TABLET_MIN_DP {
            Self::Tablet
        } else {
            Self::Phone
        }
    }

    /// Lowercase canonical profile identifier matching `device_profile`.
    pub const fn profile_id(self) -> &'static str {
        match self {
            Self::Phone => "android-phone",
            Self::Foldable => "android-foldable",
            Self::Tablet => "android-tablet",
        }
    }

    /// Default vertical render resolution (`720` on phone/foldable, `1080` on tablet).
    pub const fn render_height(self) -> u32 {
        match self {
            Self::Phone | Self::Foldable => 720,
            Self::Tablet => 1080,
        }
    }

    /// Default target FPS (`30` on phone/foldable, `60` on tablet).
    pub const fn target_fps(self) -> u32 {
        match self {
            Self::Phone | Self::Foldable => 30,
            Self::Tablet => 60,
        }
    }
}

/// Cross-platform Android display bootstrap bridging cleanly with [`MobileShellController`].
#[derive(Debug, Clone, PartialEq)]
pub struct MobileDisplayBootstrap {
    /// Classified Android form factor.
    pub form_factor: MobileFormFactor,
    /// Canonical builtin device profile id (`"android-phone"`, `"android-foldable"`, `"android-tablet"`).
    pub profile_id: &'static str,
    /// Always `true` on mobile platforms.
    pub fullscreen: bool,
    /// Default target frame rate (`30` or `60`).
    pub target_fps: u32,
    /// Default vertical render height (`720` or `1080`).
    pub render_height: u32,
    /// Whether the display aspect ratio favors a narrow stacked layout (`< 1.4:1`).
    pub narrow_layout: bool,
    /// Logical viewport width in dp.
    pub viewport_width_dp: u32,
    /// Logical viewport height in dp.
    pub viewport_height_dp: u32,
    /// Computed UI scale relative to `1280x800`.
    pub ui_scale: f32,
    /// Default text scale factor (`1.0` unless overridden).
    pub text_scale: f32,
    /// Display vblanks per game tick (`0` if refresh rate is not an integer multiple).
    pub vblanks_per_tick: i32,
}

impl MobileDisplayBootstrap {
    /// Computes pure-Rust mobile display bootstrap defaults for an Android device.
    pub fn for_android(
        smallest_dp: i32,
        hinge: bool,
        viewport_width_dp: u32,
        viewport_height_dp: u32,
        refresh_hz: u32,
    ) -> Self {
        let form_factor = MobileFormFactor::classify(smallest_dp, hinge);
        let target_fps = form_factor.target_fps();
        let render_height = form_factor.render_height();
        let w = (viewport_width_dp as f32).max(1.0);
        let h = (viewport_height_dp as f32).max(1.0);
        let narrow_layout = (w / h) < 1.4;
        let ui_scale = (w.max(h) / 1280.0).min(w.min(h) / 800.0).max(0.25);
        let vblanks_per_tick = if refresh_hz == 0 || target_fps == 0 {
            0
        } else {
            let ratio = refresh_hz as f64 / target_fps as f64;
            let k = ratio.round();
            if (1.0..=8.0).contains(&k) && (ratio - k).abs() <= 0.03 * k {
                k as i32
            } else {
                0
            }
        };

        Self {
            form_factor,
            profile_id: form_factor.profile_id(),
            fullscreen: true,
            target_fps,
            render_height,
            narrow_layout,
            viewport_width_dp,
            viewport_height_dp,
            ui_scale,
            text_scale: ui_scale,
            vblanks_per_tick,
        }
    }

    /// Converts this bootstrap into a [`MobileShellConfig`] suitable for [`MobileShellController`].
    pub fn to_mobile_shell_config(&self) -> MobileShellConfig {
        let mut cfg = MobileShellConfig::default_for(MobilePlatform::AndroidNativeActivity);
        cfg.viewport_width = self.viewport_width_dp;
        cfg.viewport_height = self.viewport_height_dp;
        cfg
    }

    /// Builds a ready-to-use [`MobileShellController`] initialized with this display bootstrap.
    pub fn build_shell_controller(&self) -> MobileShellController {
        MobileShellController::new(self.to_mobile_shell_config())
    }
}

/// Desktop Slint display bootstrap consuming `oot_launcher::services::device_defaults`.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
#[derive(Debug, Clone, PartialEq)]
pub struct DesktopDisplayBootstrap {
    /// Initial Slint window width in logical pixels.
    pub initial_width: f32,
    /// Initial Slint window height in logical pixels.
    pub initial_height: f32,
    /// Minimum Slint window width in logical pixels.
    pub min_width: f32,
    /// Minimum Slint window height in logical pixels.
    pub min_height: f32,
    /// Whether to open the Slint window fullscreen.
    pub fullscreen: bool,
    /// UI geometry scale factor relative to `1280x800`.
    pub ui_scale: f32,
    /// Font scale factor incorporating the player's text-size preset.
    pub text_scale: f32,
    /// Safe horizontal margin on each side in logical pixels.
    pub safe_margin_x: f32,
    /// Safe vertical margin on each side in logical pixels.
    pub safe_margin_y: f32,
    /// Optional Linux SDL video driver hint (`Some("x11,wayland")` or `None`).
    pub sdl_video_driver_hint: Option<&'static str>,
    /// Whether SteamOS Game Mode auto-Continue should be enabled.
    pub game_mode_auto_continue: bool,
    /// Display vblanks per game tick.
    pub vblanks_per_tick: i32,
    /// Frame interval in nanoseconds.
    pub frame_interval_ns: u64,
    /// Canonical device profile id.
    pub profile_id: &'static str,
    /// First-run validated launcher settings.
    pub first_run_settings: oot_contracts::Settings,
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
impl DesktopDisplayBootstrap {
    /// Constructs a [`DesktopDisplayBootstrap`] from computed [`oot_launcher::services::device_defaults::FirstRunProfileDefaults`].
    pub fn from_defaults(
        defaults: oot_launcher::services::device_defaults::FirstRunProfileDefaults,
    ) -> Self {
        Self {
            initial_width: defaults.start_width,
            initial_height: defaults.start_height,
            min_width: defaults.min_width,
            min_height: defaults.min_height,
            fullscreen: defaults.fullscreen,
            ui_scale: defaults.ui_scale,
            text_scale: defaults.text_scale,
            safe_margin_x: defaults.safe_margin_x,
            safe_margin_y: defaults.safe_margin_y,
            sdl_video_driver_hint: defaults.sdl_video_driver_hint,
            game_mode_auto_continue: defaults.in_game_mode,
            vblanks_per_tick: defaults.vblanks_per_tick,
            frame_interval_ns: defaults.frame_interval_ns,
            profile_id: defaults.profile_id,
            first_run_settings: defaults.settings,
        }
    }

    /// Detects desktop display bootstrap defaults from the current host environment.
    pub fn for_host(
        surface_width_px: u32,
        surface_height_px: u32,
        scale_factor: f32,
        refresh_hz: u32,
    ) -> Self {
        let defaults = oot_launcher::services::device_defaults::detect_host_first_run_defaults(
            surface_width_px,
            surface_height_px,
            scale_factor,
            refresh_hz,
        );
        Self::from_defaults(defaults)
    }
}
