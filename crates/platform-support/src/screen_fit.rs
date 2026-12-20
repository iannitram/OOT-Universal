// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Cross-platform launcher screen-fit scaler, safe-margin calculator, SteamOS Game Mode &
//! X11-first SDL video-driver policy, and integer aspect-preserving viewport fitter (`#424`).
//!
//! Adapted from `iannitram/universal-libs` (`v0.4.0` @
//! `b9766eba18fad132cf24f34225b66f62abd141dc`, commit
//! `df54f801cdfc5f38d8eb0f91f4036435e4470eae`):
//! - `crates/universal-core/src/screen_fit.rs` (from `iannitram/ACNH-Universal`
//!   `app/src/vm/layout.rs` @ `b7cc8f74405e32454a227ebd36d80239091b688a`); and
//! - `crates/linux/src/lib.rs` (`game_mode`, `sdl_video_driver_hint`, from
//!   `iannitram/ACNH-Universal` `app/src/vm/layout.rs` and
//!   `crates/runtime/src/platform/sdl/event_loop.rs` @
//!   `b7cc8f74405e32454a227ebd36d80239091b688a`).
//!
//! Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
//! Copyright (c) 2026 ACNHRecomp contributors
//! Copyright (c) 2026 iannitram and universal-libs contributors
//! See `crates/platform-support/licenses/universal-libs-MIT.txt`.

use std::ffi::OsStr;

/// Default launcher design resolution (`1280x800` 16:10 AMD handheld), long side by short side.
pub const DEFAULT_DESIGN: (f32, f32) = (1280.0, 800.0);
/// Per-edge safe margin share (`5%` of window width and height).
pub const SAFE_MARGIN: f32 = 0.05;
/// Aspect-ratio threshold (`width / height < 1.4`) below which [`Layout::Narrow`] is preferred.
pub const NARROW_BELOW: f32 = 1.4;
/// Minimum layout scale floor (`0.25`) explored by [`choose`].
pub const MIN_SCALE: f32 = 0.25;
/// Multiplicative shrink step (`0.95`) applied on each retry pass in [`choose`].
pub const SHRINK_STEP: f32 = 0.95;
/// Minimum desktop window dimensions in logical pixels (`720x480`).
pub const WINDOW_MIN: (f32, f32) = (720.0, 480.0);
/// Initial desktop window dimensions in logical pixels (`960x600`).
pub const WINDOW_START: (f32, f32) = (960.0, 600.0);
/// Canonical settings key storing the player's text-size preset (`"text_size"`).
pub const TEXT_SIZE_KEY: &str = "text_size";

/// Returns `true` when the launcher runs inside SteamOS Game Mode (`XDG_CURRENT_DESKTOP` contains
/// a `:`-delimited `"gamescope"` token, or `SteamGamepadUI` is active).
#[must_use]
pub fn game_mode(xdg_current_desktop: Option<&str>, steam_gamepad_ui: bool) -> bool {
    steam_gamepad_ui
        || xdg_current_desktop.is_some_and(|desktops| desktops.split(':').any(|d| d == "gamescope"))
}

/// Returns `Some("x11,wayland")` on Linux when `DISPLAY` names a non-empty X server and the user
/// has not explicitly set `SDL_VIDEO_DRIVER` (even to an empty value), or `None` to leave SDL's
/// default video driver selection untouched.
#[must_use]
pub fn sdl_video_driver_hint(
    sdl_video_driver: Option<&OsStr>,
    display: Option<&OsStr>,
) -> Option<&'static str> {
    let x_server = display.is_some_and(|d| !d.is_empty());
    (sdl_video_driver.is_none() && x_server).then_some("x11,wayland")
}

/// Player-selectable UI text scale preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum TextSize {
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

impl TextSize {
    /// Ordered list of all four text-size presets.
    pub const ALL: [Self; 4] = [Self::Small, Self::Normal, Self::Large, Self::Larger];

    /// Multiplicative font-size factor relative to [`Self::Normal`].
    #[must_use]
    pub const fn factor(self) -> f32 {
        match self {
            Self::Small => 0.85,
            Self::Normal => 1.0,
            Self::Large => 1.2,
            Self::Larger => 1.4,
        }
    }

    /// Lowercase serialized settings token (`"small"`, `"normal"`, `"large"`, `"larger"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Normal => "normal",
            Self::Large => "large",
            Self::Larger => "larger",
        }
    }

    /// Parses a case-insensitive settings string, defaulting to [`Self::Normal`] on unknown or
    /// missing values.
    #[must_use]
    pub fn parse(value: Option<&str>) -> Self {
        let value = value.map(|v| v.trim().to_ascii_lowercase());
        Self::ALL
            .into_iter()
            .find(|size| Some(size.as_str()) == value.as_deref())
            .unwrap_or_default()
    }

    /// Zero-based index into [`Self::ALL`].
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Resolves a picker index into [`TextSize`], defaulting to [`Self::Normal`] when out of range.
    #[must_use]
    pub fn from_index(index: i32) -> Self {
        usize::try_from(index)
            .ok()
            .and_then(|idx| Self::ALL.get(idx).copied())
            .unwrap_or_default()
    }
}

/// Supported 1.0 target platforms for window-mode selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScreenPlatform {
    /// Linux / SteamOS desktop & handhelds.
    Linux,
    /// Windows 11 desktop.
    Windows,
    /// Apple Silicon macOS.
    Macos,
    /// Android mobile & tablet devices (always fullscreen).
    Android,
}

/// Initial launcher presentation mode (fullscreen vs. chrome window).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WindowMode {
    /// Borderless fullscreen presentation.
    FullScreen,
    /// Standard desktop window ([`WINDOW_START`] initial, [`WINDOW_MIN`] minimum).
    Window,
}

impl WindowMode {
    /// Desktop window-mode detection from `--fullscreen` (`flag`), `XDG_CURRENT_DESKTOP`
    /// (`desktop`), and `SteamGamepadUI` (`gamepad_ui`).
    #[must_use]
    pub fn detect(flag: bool, desktop: Option<&str>, gamepad_ui: bool) -> Self {
        if flag || game_mode(desktop, gamepad_ui) {
            Self::FullScreen
        } else {
            Self::Window
        }
    }

    /// Platform-aware window-mode detection: [`ScreenPlatform::Android`] is always fullscreen,
    /// while desktop platforms follow [`Self::detect`].
    #[must_use]
    pub fn detect_for(
        platform: ScreenPlatform,
        flag: bool,
        desktop: Option<&str>,
        gamepad_ui: bool,
    ) -> Self {
        match platform {
            ScreenPlatform::Android => Self::FullScreen,
            ScreenPlatform::Linux | ScreenPlatform::Windows | ScreenPlatform::Macos => {
                Self::detect(flag, desktop, gamepad_ui)
            }
        }
    }

    /// Starting logical window size before the windowing system reports actual dimensions.
    #[must_use]
    pub fn start_size(self, design: (f32, f32)) -> (f32, f32) {
        match self {
            Self::FullScreen => design_or_default(design),
            Self::Window => WINDOW_START,
        }
    }
}

/// Launcher page arrangement selected by aspect ratio and fit checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Layout {
    /// Side-by-side layout for `>= 1.4:1` aspect ratios (`3:2`, `16:10`, `16:9`, `20:9`).
    Wide,
    /// Stacked layout for `< 1.4:1` aspect ratios (`6:5` open foldable, `4:3`, portrait).
    Narrow,
}

impl Layout {
    /// Returns the alternate layout tried when the preferred layout does not fit at a given scale.
    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::Wide => Self::Narrow,
            Self::Narrow => Self::Wide,
        }
    }
}

/// Logical-pixel axis-aligned rectangle from the window's top-left origin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    /// Left coordinate in logical pixels.
    pub x: f32,
    /// Top coordinate in logical pixels.
    pub y: f32,
    /// Width in logical pixels.
    pub width: f32,
    /// Height in logical pixels.
    pub height: f32,
}

impl Rect {
    /// Returns `true` when `self` has non-negative dimensions and lies inside `outer` within
    /// `0.01` logical pixels of floating-point rounding tolerance.
    #[must_use]
    pub fn inside(&self, outer: &Self) -> bool {
        const EPS: f32 = 0.01;
        self.width >= 0.0
            && self.height >= 0.0
            && self.x >= outer.x - EPS
            && self.y >= outer.y - EPS
            && self.x + self.width <= outer.x + outer.width + EPS
            && self.y + self.height <= outer.y + outer.height + EPS
    }
}

/// Candidate layout parameters evaluated by a caller's `fits` predicate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fit {
    /// Chosen page layout (`Wide` or `Narrow`).
    pub layout: Layout,
    /// Logical window width.
    pub width: f32,
    /// Logical window height.
    pub height: f32,
    /// Geometry/spacing scale relative to the design resolution.
    pub scale: f32,
    /// Font scale (`scale * text_size.factor()`).
    pub text_scale: f32,
    /// Horizontal safe margin on each side (`width * SAFE_MARGIN`).
    pub margin_x: f32,
    /// Vertical safe margin on top and bottom (`height * SAFE_MARGIN`).
    pub margin_y: f32,
}

impl Fit {
    /// Inner drawable safe-area rectangle after subtracting [`Self::margin_x`] and
    /// [`Self::margin_y`] on both sides.
    #[must_use]
    pub fn safe_area(&self) -> Rect {
        Rect {
            x: self.margin_x,
            y: self.margin_y,
            width: self.width - 2.0 * self.margin_x,
            height: self.height - 2.0 * self.margin_y,
        }
    }
}

/// Result returned by [`choose`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Choice {
    /// Selected layout and scale values.
    pub fit: Fit,
    /// `true` when `fits` accepted `fit`; `false` when nothing fit down to [`MIN_SCALE`].
    pub fitted: bool,
}

fn design_or_default(design: (f32, f32)) -> (f32, f32) {
    let ok = |v: f32| v.is_finite() && v > 0.0;
    if ok(design.0) && ok(design.1) {
        (design.0.max(design.1), design.0.min(design.1))
    } else {
        DEFAULT_DESIGN
    }
}

/// Computes the layout and UI/text scales for a `width_px` by `height_px` physical-pixel window at
/// `scale_factor`, designed against `design` with `text_size`.
///
/// Guards against non-finite intermediate scales (for example extreme pixel counts divided by
/// subnormal positive `scale_factor` values) so the shrink loop always terminates deterministically.
pub fn choose(
    width_px: u32,
    height_px: u32,
    scale_factor: f32,
    design: (f32, f32),
    text_size: TextSize,
    fits: impl Fn(&Fit) -> bool,
) -> Choice {
    let scale_factor = if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    };
    let (design_long, design_short) = design_or_default(design);
    let width = (width_px as f32 / scale_factor).max(1.0);
    let height = (height_px as f32 / scale_factor).max(1.0);
    if !width.is_finite() || !height.is_finite() {
        let fallback_fit = Fit {
            layout: Layout::Wide,
            width: DEFAULT_DESIGN.0,
            height: DEFAULT_DESIGN.1,
            scale: MIN_SCALE,
            text_scale: MIN_SCALE * text_size.factor(),
            margin_x: DEFAULT_DESIGN.0 * SAFE_MARGIN,
            margin_y: DEFAULT_DESIGN.1 * SAFE_MARGIN,
        };
        return Choice {
            fit: fallback_fit,
            fitted: false,
        };
    }
    let preferred = if width / height < NARROW_BELOW {
        Layout::Narrow
    } else {
        Layout::Wide
    };
    let make_fit = |layout: Layout, scale: f32| Fit {
        layout,
        width,
        height,
        scale,
        text_scale: scale * text_size.factor(),
        margin_x: width * SAFE_MARGIN,
        margin_y: height * SAFE_MARGIN,
    };
    let mut scale = (width.max(height) / design_long).min(width.min(height) / design_short);
    if !scale.is_finite() {
        return Choice {
            fit: make_fit(preferred, MIN_SCALE),
            fitted: false,
        };
    }
    while scale > MIN_SCALE {
        for layout in [preferred, preferred.other()] {
            let candidate = make_fit(layout, scale);
            if fits(&candidate) {
                return Choice {
                    fit: candidate,
                    fitted: true,
                };
            }
        }
        scale *= SHRINK_STEP;
    }
    Choice {
        fit: make_fit(preferred, MIN_SCALE),
        fitted: false,
    }
}

/// Computes an integer centered pillarbox/letterbox viewport `(x, y, width, height)` fitting
/// `content_w:content_h` inside `surface_w x surface_h` without 32-bit multiplication overflow.
///
/// Returns `None` if any input dimension is `0`.
#[must_use]
pub fn fit_aspect_viewport(
    surface_w: u32,
    surface_h: u32,
    content_w: u32,
    content_h: u32,
) -> Option<(u32, u32, u32, u32)> {
    if surface_w == 0 || surface_h == 0 || content_w == 0 || content_h == 0 {
        return None;
    }
    let sw = u64::from(surface_w);
    let sh = u64::from(surface_h);
    let cw = u64::from(content_w);
    let ch = u64::from(content_h);

    let (vp_w, vp_h) = if sw * ch <= sh * cw {
        let fitted_h = ((sw * ch) / cw).max(1).min(sh);
        (sw, fitted_h)
    } else {
        let fitted_w = ((sh * cw) / ch).max(1).min(sw);
        (fitted_w, sh)
    };

    let x = ((sw - vp_w) / 2) as u32;
    let y = ((sh - vp_h) / 2) as u32;
    Some((x, y, vp_w as u32, vp_h as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steam_game_mode_and_sdl_hint_follow_upstream_rules() {
        assert!(!game_mode(None, false));
        assert!(game_mode(None, true));
        assert!(game_mode(Some("KDE:gamescope"), false));
        assert!(!game_mode(Some("gamescope-session"), false));

        let os = OsStr::new;
        assert_eq!(
            sdl_video_driver_hint(None, Some(os(":0"))),
            Some("x11,wayland")
        );
        assert_eq!(
            sdl_video_driver_hint(Some(os("wayland")), Some(os(":0"))),
            None
        );
        assert_eq!(sdl_video_driver_hint(Some(os("")), Some(os(":0"))), None);
        assert_eq!(sdl_video_driver_hint(None, Some(os(""))), None);
    }

    #[test]
    fn window_mode_and_text_size_round_trip() {
        assert_eq!(
            WindowMode::detect_for(ScreenPlatform::Android, false, None, false),
            WindowMode::FullScreen
        );
        assert_eq!(
            WindowMode::detect_for(ScreenPlatform::Linux, false, None, false),
            WindowMode::Window
        );
        assert_eq!(
            WindowMode::detect_for(ScreenPlatform::Linux, false, Some("gamescope"), false),
            WindowMode::FullScreen
        );
        assert_eq!(TextSize::parse(Some(" LARGER ")), TextSize::Larger);
        assert_eq!(TextSize::from_index(-1), TextSize::Normal);
        for size in TextSize::ALL {
            assert_eq!(TextSize::from_index(size.index() as i32), size);
        }
    }

    #[test]
    fn choose_classifies_foldable_narrow_and_handheld_wide() {
        let foldable = choose(2208, 1840, 1.0, DEFAULT_DESIGN, TextSize::Normal, |_| true);
        assert!(foldable.fitted);
        assert_eq!(foldable.fit.layout, Layout::Narrow);

        let deck = choose(1280, 800, 1.0, DEFAULT_DESIGN, TextSize::Normal, |_| true);
        assert!(deck.fitted);
        assert_eq!(deck.fit.layout, Layout::Wide);
        assert!((deck.fit.scale - 1.0).abs() < 1e-6);
    }

    #[test]
    fn choose_terminates_on_non_finite_scale() {
        let extreme = choose(
            u32::MAX,
            u32::MAX,
            1.0e-40,
            DEFAULT_DESIGN,
            TextSize::Larger,
            |_| true,
        );
        assert!(!extreme.fitted);
        assert_eq!(extreme.fit.scale, MIN_SCALE);
        assert!(extreme.fit.width.is_finite() && extreme.fit.height.is_finite());
    }

    #[test]
    fn fit_aspect_viewport_centers_letterbox_and_pillarbox_safely() {
        // 16:9 inside 16:10 (1280x800) -> 1280x720 letterboxed at y = 40.
        assert_eq!(
            fit_aspect_viewport(1280, 800, 16, 9),
            Some((0, 40, 1280, 720))
        );
        // 16:9 inside 21:9 (2520x1080) -> 1920x1080 pillarboxed at x = 300.
        assert_eq!(
            fit_aspect_viewport(2520, 1080, 16, 9),
            Some((300, 0, 1920, 1080))
        );
        assert_eq!(fit_aspect_viewport(0, 800, 16, 9), None);
        assert!(fit_aspect_viewport(u32::MAX, u32::MAX, u32::MAX, u32::MAX).is_some());
    }
}
