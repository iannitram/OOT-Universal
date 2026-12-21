// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Cross-OS device profiles, display scaling, and frame/vblank pacing defaults
//! for first-run launcher configuration (`#481`).
//!
//! Composes [`oot_platform_support::device_profile`],
//! [`oot_platform_support::device_targets`], [`oot_platform_support::screen_fit`],
//! [`oot_platform_support::frame_pacing`], and
//! [`oot_platform_support::vblank_pacing`] across all four 1.0 target platforms
//! (`Linux/SteamOS x86_64`, `Windows x86_64`, `macOS arm64`, `Android arm64`).
//!
//! Targets outside the 1.0 matrix (such as `aarch64-apple-ios` cross-checks)
//! receive pure-Rust fallback stubs so workspace compilation remains clean.

use std::ffi::OsStr;
use std::num::NonZeroU32;

use oot_contracts::{
    Architecture, FrameCap, FramePacingMode, Resolution, Settings, TargetPlatform, TargetProfile,
    Upscaler, UpscalerMode, UpscalerQuality, UpscalingConfig, DEFAULT_UPSCALER_SHARPNESS,
    SETTINGS_SCHEMA_VERSION,
};

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
use oot_platform_support::{
    device_profile::{
        builtin as builtin_profiles, by_id as profile_by_id, detect_with_os_release, for_device,
        is_handheld_cpu, is_steamos, DeviceProfile,
    },
    device_targets::{
        self, classify, classify_android, AndroidDeviceClass, DeviceClass, Signals, Target,
        TargetOs, Targets, TARGET_30_720, TARGET_60_1080,
    },
    frame_pacing::{
        self, frame_interval_ns, select_present_mode, FramePacer, PacingPreference, PresentMode,
        SlowPresentTracker,
    },
    screen_fit::{
        self, choose, fit_aspect_viewport, game_mode, sdl_video_driver_hint, Choice, Fit, Layout,
        Rect, ScreenPlatform, WindowMode, DEFAULT_DESIGN, WINDOW_MIN, WINDOW_START,
    },
    vblank_pacing::{self, vblanks_per_tick, VblankMeasure, VblankTicks, TICK_30_NS, TICK_60_NS},
};

/// Re-exported `screen_fit` text-size preset on 1.0 platforms.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub use oot_platform_support::screen_fit::TextSize as DisplayTextSize;

/// Fallback `DisplayTextSize` enum for non-1.0 cross-check targets (e.g. `iOS`).
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
)))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum DisplayTextSize {
    /// `0.85x` normal text scale.
    Small,
    /// `1.0x` default text scale.
    #[default]
    Normal,
    /// `1.2x` large text scale.
    Large,
    /// `1.4x` extra-large text scale.
    Larger,
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
)))]
impl DisplayTextSize {
    /// Multiplicative font-size factor relative to [`Self::Normal`].
    pub const fn factor(self) -> f32 {
        match self {
            Self::Small => 0.85,
            Self::Normal => 1.0,
            Self::Large => 1.2,
            Self::Larger => 1.4,
        }
    }
}

/// Logical display & environment inputs used to compute [`FirstRunProfileDefaults`].
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayEnvironmentInput<'a> {
    /// Physical surface width in pixels.
    pub surface_width_px: u32,
    /// Physical surface height in pixels.
    pub surface_height_px: u32,
    /// Display DPI scale factor (`1.0` on standard displays).
    pub scale_factor: f32,
    /// Display refresh rate in Hz (`60`, `90`, `120`, etc.).
    pub refresh_hz: u32,
    /// CPU model string (used on Linux to distinguish handheld vs large-APU tablets).
    pub cpu_model: &'a str,
    /// Contents of `/etc/os-release` on Linux (empty elsewhere).
    pub os_release: &'a str,
    /// Value of `XDG_CURRENT_DESKTOP`, if set.
    pub xdg_current_desktop: Option<&'a str>,
    /// Whether `SteamGamepadUI` is active.
    pub steam_gamepad_ui: bool,
    /// Explicit `--fullscreen` flag requested by the caller.
    pub fullscreen_flag: bool,
    /// Value of `SDL_VIDEO_DRIVER`, if set by the user.
    pub sdl_video_driver: Option<&'a OsStr>,
    /// Value of `DISPLAY`, if set on Linux/X11.
    pub display_env: Option<&'a OsStr>,
    /// Player text-size preset.
    pub text_size: DisplayTextSize,
}

impl<'a> DisplayEnvironmentInput<'a> {
    /// Builds a baseline 1080p60 input with no special environment overrides.
    pub const fn baseline(surface_width_px: u32, surface_height_px: u32) -> Self {
        Self {
            surface_width_px,
            surface_height_px,
            scale_factor: 1.0,
            refresh_hz: 60,
            cpu_model: "",
            os_release: "",
            xdg_current_desktop: None,
            steam_gamepad_ui: false,
            fullscreen_flag: false,
            sdl_video_driver: None,
            display_env: None,
            text_size: DisplayTextSize::Normal,
        }
    }
}

/// Resolved first-run profile, window scaling, pacing, and validated `Settings` defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct FirstRunProfileDefaults {
    /// Canonical builtin device profile id (e.g. `"amd-handheld"`, `"desktop"`, `"mac"`).
    pub profile_id: &'static str,
    /// Human-readable device profile name.
    pub profile_name: &'static str,
    /// Lowercase OS key (`"linux"`, `"windows"`, `"mac"`, `"android"`).
    pub os_key: &'static str,
    /// Lowercase device class name (`"computer"`, `"tablet"`, `"foldable"`, `"phone"`).
    pub device_class: &'static str,
    /// Whether SteamOS / `ID=steamos` was detected from `os_release`.
    pub is_steamos: bool,
    /// Whether the CPU model string matched a known handheld x86 APU.
    pub is_handheld_cpu: bool,
    /// Whether SteamOS / Gamescope Game Mode is active.
    pub in_game_mode: bool,
    /// Whether the launcher window should open fullscreen by default.
    pub fullscreen: bool,
    /// Initial logical window width in pixels.
    pub start_width: f32,
    /// Initial logical window height in pixels.
    pub start_height: f32,
    /// Minimum logical window width in pixels.
    pub min_width: f32,
    /// Minimum logical window height in pixels.
    pub min_height: f32,
    /// Selected layout orientation (`"wide"` or `"narrow"`).
    pub layout_name: &'static str,
    /// Computed geometry/UI scale relative to `1280x800`.
    pub ui_scale: f32,
    /// Computed text scale (`ui_scale * text_size.factor()`).
    pub text_scale: f32,
    /// Safe horizontal margin in logical pixels on each edge.
    pub safe_margin_x: f32,
    /// Safe vertical margin in logical pixels on each edge.
    pub safe_margin_y: f32,
    /// Inner drawable safe-area `(x, y, width, height)` in logical pixels.
    pub safe_area: (f32, f32, f32, f32),
    /// Centered integer `16:9` aspect-preserving viewport `(x, y, width, height)`.
    pub viewport_16_9: Option<(u32, u32, u32, u32)>,
    /// Optional Linux SDL video driver hint (`Some("x11,wayland")` or `None`).
    pub sdl_video_driver_hint: Option<&'static str>,
    /// Target frame rate cap (`30` or `60`).
    pub target_fps: u32,
    /// Target vertical render height in pixels (`720` or `1080`).
    pub render_height: u32,
    /// Default swapchain present mode label (`"fifo"`, `"mailbox"`, `"immediate"`, `"fifo_relaxed"`).
    pub present_mode: &'static str,
    /// Frame interval in nanoseconds derived from `target_fps`.
    pub frame_interval_ns: u64,
    /// Display vblanks per game tick (`0` if refresh rate is not an integer multiple within 3%).
    pub vblanks_per_tick: i32,
    /// Display refresh period in nanoseconds used for vblank pacing (`0.0` if invalid).
    pub display_period_ns: f64,
    /// Validated [`TargetProfile`] for the detected platform, when in the 1.0 matrix.
    pub target_profile: Option<TargetProfile>,
    /// Validated schema-v2 [`Settings`] ready for first-run initialization.
    pub settings: Settings,
}

impl FirstRunProfileDefaults {
    /// Returns the total number of builtin 1.0 profiles (`8` on 1.0 targets, `0` on fallback).
    pub fn builtin_profile_count() -> usize {
        #[cfg(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "android",
            windows
        ))]
        {
            builtin_profiles().len()
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "macos",
            target_os = "android",
            windows
        )))]
        {
            0
        }
    }

    /// Returns whether the initial display layout selected `"narrow"` (e.g. foldable or portrait).
    pub fn is_narrow_layout(&self) -> bool {
        self.layout_name == "narrow"
    }
}

/// Converts a render height and target FPS into a validated schema-v2 [`Settings`] value.
pub fn first_run_settings_for_defaults(
    render_height: u32,
    target_fps: u32,
    present_fifo: bool,
    target_profile: Option<TargetProfile>,
) -> Settings {
    let width_px = (u64::from(render_height).saturating_mul(16) / 9)
        .max(1)
        .min(u64::from(u32::MAX)) as u32;
    let resolution = match (NonZeroU32::new(width_px), NonZeroU32::new(render_height)) {
        (Some(width), Some(height)) => Resolution::Explicit { width, height },
        _ => Resolution::Native,
    };
    let frame_cap = if target_fps <= 30 {
        FrameCap::Fps30
    } else {
        FrameCap::Fps60
    };
    let frame_pacing = if present_fifo {
        FramePacingMode::Smooth
    } else {
        FramePacingMode::Auto
    };
    let upscaling_config = UpscalingConfig::new(
        UpscalerMode::Auto,
        UpscalerQuality::Quality,
        DEFAULT_UPSCALER_SHARPNESS,
        frame_pacing,
    )
    .unwrap_or_default();
    let settings = Settings::new(
        SETTINGS_SCHEMA_VERSION,
        resolution,
        frame_cap,
        Upscaler::Off,
        false,
    )
    .unwrap_or_default()
    .with_upscaling_config(upscaling_config);
    if let Some(target) = target_profile {
        if settings.validate_for_target(target).is_err() {
            return Settings::default().with_upscaling_config(upscaling_config);
        }
    }
    settings
}

/// Maps a 1.0 OS key (`"linux"`, `"windows"`, `"mac"`, `"android"`) to a [`TargetProfile`].
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn target_profile_for_os(os: TargetOs) -> Option<TargetProfile> {
    let (arch, platform) = match os {
        TargetOs::Linux => (Architecture::X86_64, TargetPlatform::Linux),
        TargetOs::Windows => (Architecture::X86_64, TargetPlatform::Windows),
        TargetOs::Mac => (Architecture::Aarch64, TargetPlatform::MacOS),
        TargetOs::Android => (Architecture::Aarch64, TargetPlatform::Android),
    };
    TargetProfile::new(arch, platform).ok()
}

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn screen_platform_for(os: TargetOs) -> ScreenPlatform {
    match os {
        TargetOs::Linux => ScreenPlatform::Linux,
        TargetOs::Windows => ScreenPlatform::Windows,
        TargetOs::Mac => ScreenPlatform::Macos,
        TargetOs::Android => ScreenPlatform::Android,
    }
}

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn present_mode_label(mode: PresentMode) -> &'static str {
    match mode {
        PresentMode::Fifo => "fifo",
        PresentMode::Mailbox => "mailbox",
        PresentMode::Immediate => "immediate",
        PresentMode::FifoRelaxed => "fifo_relaxed",
    }
}

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn build_defaults_for(
    os: TargetOs,
    signals: Signals,
    input: &DisplayEnvironmentInput<'_>,
) -> FirstRunProfileDefaults {
    let profile: &'static DeviceProfile =
        for_device(os, input.cpu_model, input.os_release, signals);
    let _ = detect_with_os_release(os, input.cpu_model, input.os_release);
    let _ = profile_by_id(profile.id);
    let class: DeviceClass = classify(os, signals);
    let default_targets = Targets::default();
    let _ = (TARGET_30_720, TARGET_60_1080);
    let class_target: Target = default_targets.target(class);
    let _ = device_targets::target(class);
    let profile_target = profile.target();
    let target_fps = class_target.fps.clamp(30, 60);
    let render_height = profile_target.render_height;

    let steamos = os == TargetOs::Linux && is_steamos(input.os_release);
    let handheld = os == TargetOs::Linux && is_handheld_cpu(input.cpu_model);
    let in_game_mode =
        os == TargetOs::Linux && game_mode(input.xdg_current_desktop, input.steam_gamepad_ui);

    let screen_platform = screen_platform_for(os);
    let window_mode = WindowMode::detect_for(
        screen_platform,
        input.fullscreen_flag || profile.fullscreen,
        input.xdg_current_desktop,
        input.steam_gamepad_ui,
    );
    let design = profile
        .window_size
        .map_or(DEFAULT_DESIGN, |(w, h)| (w as f32, h as f32));
    let (start_width, start_height) = window_mode.start_size(design);

    let safe_scale = if input.scale_factor.is_finite() && input.scale_factor > 0.0 {
        input.scale_factor
    } else {
        1.0
    };
    let choice: Choice = choose(
        input.surface_width_px,
        input.surface_height_px,
        safe_scale,
        DEFAULT_DESIGN,
        input.text_size,
        |_| true,
    );
    let fit: Fit = choice.fit;
    let safe: Rect = fit.safe_area();
    let viewport_16_9 = fit_aspect_viewport(input.surface_width_px, input.surface_height_px, 16, 9);
    let _ = screen_fit::SAFE_MARGIN;

    let sdl_hint = if os == TargetOs::Linux {
        sdl_video_driver_hint(input.sdl_video_driver, input.display_env)
    } else {
        None
    };

    let pref = if profile.present_fifo {
        PacingPreference::VsyncStrict
    } else {
        PacingPreference::LowLatencyTearFree
    };
    let supported_modes = [PresentMode::Fifo, PresentMode::Mailbox];
    let present_mode = select_present_mode(&supported_modes, pref);
    let interval_ns = frame_interval_ns(target_fps).unwrap_or(frame_pacing::NS_PER_SECOND / 60);
    let _ = FramePacer::from_fps(target_fps);
    let _ = SlowPresentTracker::with_default_threshold();

    let display_period_ns = if input.refresh_hz > 0 {
        1_000_000_000.0 / f64::from(input.refresh_hz)
    } else {
        0.0
    };
    let tick_ns = if target_fps <= 30 {
        TICK_30_NS
    } else {
        TICK_60_NS
    };
    let vblanks = vblanks_per_tick(display_period_ns, tick_ns);
    let refresh_hz_i32 = i32::try_from(input.refresh_hz).unwrap_or(i32::MAX);
    let _ = (
        vblank_pacing::FASTEST_VBLANK_NS,
        VblankTicks::new(display_period_ns, vblanks, 0),
        VblankMeasure::new(refresh_hz_i32, display_period_ns),
    );

    let target_profile = target_profile_for_os(os);
    let settings = first_run_settings_for_defaults(
        render_height,
        target_fps,
        profile.present_fifo,
        target_profile,
    );

    FirstRunProfileDefaults {
        profile_id: profile.id,
        profile_name: profile.name,
        os_key: os.key(),
        device_class: class.name(),
        is_steamos: steamos,
        is_handheld_cpu: handheld,
        in_game_mode,
        fullscreen: window_mode == WindowMode::FullScreen,
        start_width,
        start_height,
        min_width: WINDOW_MIN.0,
        min_height: WINDOW_MIN.1,
        layout_name: match fit.layout {
            Layout::Wide => "wide",
            Layout::Narrow => "narrow",
        },
        ui_scale: fit.scale,
        text_scale: fit.text_scale,
        safe_margin_x: fit.margin_x,
        safe_margin_y: fit.margin_y,
        safe_area: (safe.x, safe.y, safe.width, safe.height),
        viewport_16_9,
        sdl_video_driver_hint: sdl_hint,
        target_fps,
        render_height,
        present_mode: present_mode_label(present_mode),
        frame_interval_ns: interval_ns,
        vblanks_per_tick: vblanks,
        display_period_ns,
        target_profile,
        settings,
    }
}

/// Computes first-run defaults for a desktop/computer OS key (`"linux"`, `"windows"`, `"mac"`).
///
/// Unknown OS keys fall back to Linux (`"amd-handheld"` on 1.0 targets, or stub defaults on
/// non-1.0 cross-check targets).
pub fn detect_first_run_defaults(
    os_key: &str,
    input: &DisplayEnvironmentInput<'_>,
) -> FirstRunProfileDefaults {
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    {
        let os = match os_key.trim().to_ascii_lowercase().as_str() {
            "windows" => TargetOs::Windows,
            "mac" | "macos" => TargetOs::Mac,
            "android" => TargetOs::Android,
            _ => TargetOs::Linux,
        };
        build_defaults_for(os, Signals::None, input)
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    )))]
    {
        let _ = os_key;
        fallback_defaults(input)
    }
}

/// Computes first-run defaults for an Android device given `smallest_dp` and hinge presence.
pub fn detect_first_run_defaults_for_android(
    smallest_dp: i32,
    hinge: bool,
    input: &DisplayEnvironmentInput<'_>,
) -> FirstRunProfileDefaults {
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    {
        let _android_class: AndroidDeviceClass = classify_android(smallest_dp, hinge);
        let signals = Signals::Android { smallest_dp, hinge };
        build_defaults_for(TargetOs::Android, signals, input)
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    )))]
    {
        let _ = (smallest_dp, hinge);
        fallback_defaults(input)
    }
}

/// Detects first-run defaults for the current host OS using process environment variables.
pub fn detect_host_first_run_defaults(
    surface_width_px: u32,
    surface_height_px: u32,
    scale_factor: f32,
    refresh_hz: u32,
) -> FirstRunProfileDefaults {
    let xdg = std::env::var("XDG_CURRENT_DESKTOP").ok();
    let gamepad_ui = std::env::var("SteamGamepadUI")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
    let sdl_driver = std::env::var_os("SDL_VIDEO_DRIVER");
    let display = std::env::var_os("DISPLAY");
    #[cfg(target_os = "linux")]
    let os_release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    #[cfg(not(target_os = "linux"))]
    let os_release = String::new();

    let input = DisplayEnvironmentInput {
        surface_width_px,
        surface_height_px,
        scale_factor,
        refresh_hz,
        cpu_model: "",
        os_release: &os_release,
        xdg_current_desktop: xdg.as_deref(),
        steam_gamepad_ui: gamepad_ui,
        fullscreen_flag: false,
        sdl_video_driver: sdl_driver.as_deref(),
        display_env: display.as_deref(),
        text_size: DisplayTextSize::Normal,
    };

    #[cfg(target_os = "windows")]
    {
        detect_first_run_defaults("windows", &input)
    }
    #[cfg(target_os = "macos")]
    {
        detect_first_run_defaults("mac", &input)
    }
    #[cfg(target_os = "android")]
    {
        detect_first_run_defaults_for_android(412, false, &input)
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "android")))]
    {
        detect_first_run_defaults("linux", &input)
    }
}

/// Non-1.0 fallback defaults (used only so `aarch64-apple-ios` cross-checks compile cleanly).
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
)))]
fn fallback_defaults(input: &DisplayEnvironmentInput<'_>) -> FirstRunProfileDefaults {
    let settings = first_run_settings_for_defaults(720, 30, true, None);
    let w = (input.surface_width_px as f32).max(1.0);
    let h = (input.surface_height_px as f32).max(1.0);
    FirstRunProfileDefaults {
        profile_id: "unsupported",
        profile_name: "Unsupported target",
        os_key: "unsupported",
        device_class: "phone",
        is_steamos: false,
        is_handheld_cpu: false,
        in_game_mode: false,
        fullscreen: true,
        start_width: 960.0,
        start_height: 600.0,
        min_width: 720.0,
        min_height: 480.0,
        layout_name: if w / h < 1.4 { "narrow" } else { "wide" },
        ui_scale: 1.0,
        text_scale: input.text_size.factor(),
        safe_margin_x: w * 0.05,
        safe_margin_y: h * 0.05,
        safe_area: (w * 0.05, h * 0.05, w * 0.9, h * 0.9),
        viewport_16_9: None,
        sdl_video_driver_hint: None,
        target_fps: 30,
        render_height: 720,
        present_mode: "fifo",
        frame_interval_ns: 33_333_333,
        vblanks_per_tick: 0,
        display_period_ns: if input.refresh_hz > 0 {
            1_000_000_000.0 / f64::from(input.refresh_hz)
        } else {
            0.0
        },
        target_profile: None,
        settings,
    }
}

/// Ensures [`WINDOW_START`] stays referenced cleanly across 1.0 builds.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub const DEFAULT_WINDOW_START: (f32, f32) = WINDOW_START;

/// Fallback default window start size for non-1.0 cross-check targets.
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
)))]
pub const DEFAULT_WINDOW_START: (f32, f32) = (960.0, 600.0);
