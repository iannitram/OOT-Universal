// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Cross-platform 3D Side-by-Side (SBS) display policy, XREAL AR glasses detection,
//! and per-eye viewport layout computation.
//!
//! Pure standard-library implementation with zero `unsafe` code and zero host-OS
//! API calls: callers supply observed [`DisplayDescriptor`] entries and receive
//! deterministic [`XrealDisplayMatch`], [`StereoModeResolution`], and
//! [`StereoEyeLayout`] results across Windows, Linux/SteamOS, macOS, and Android.

use std::fmt;

/// Official USB Vendor ID shared by XREAL / NREAL AR glasses (`0x3318`).
pub const XREAL_USB_VENDOR_ID: u16 = 0x3318;

/// Standard Full Side-by-Side (Full SBS) framebuffer width (`3840 = 2 * 1920`).
pub const FULL_SBS_WIDTH: u32 = 3840;

/// Standard Full Side-by-Side (Full SBS) framebuffer height (`1080`).
pub const FULL_SBS_HEIGHT: u32 = 1080;

/// Standard Half Side-by-Side (Half SBS) framebuffer width (`1920 = 2 * 960`).
pub const HALF_SBS_WIDTH: u32 = 1920;

/// Standard Half Side-by-Side (Half SBS) framebuffer height (`1080`).
pub const HALF_SBS_HEIGHT: u32 = 1080;

/// Maximum accepted stereo framebuffer width or height (matches common GPU texture limits).
pub const MAX_STEREO_FRAME_DIM: u32 = 16384;

/// Known 3-letter EDID PnP manufacturer IDs reported by XREAL / NREAL glasses.
pub const XREAL_EDID_MANUFACTURERS: [&str; 3] = ["NRL", "XRL", "XRE"];

/// Known XREAL / NREAL USB product IDs under [`XREAL_USB_VENDOR_ID`].
pub const XREAL_PID_AIR: u16 = 0x0424;
/// USB PID for XREAL Air 2.
pub const XREAL_PID_AIR2: u16 = 0x0428;
/// USB PID for XREAL Air 2 Pro.
pub const XREAL_PID_AIR2_PRO: u16 = 0x0432;
/// USB PID for XREAL Air 2 Ultra.
pub const XREAL_PID_AIR2_ULTRA: u16 = 0x0426;
/// USB PID for XREAL One.
pub const XREAL_PID_ONE: u16 = 0x0435;
/// USB PID for XREAL One Pro.
pub const XREAL_PID_ONE_PRO: u16 = 0x0436;

/// Recognized XREAL AR glasses hardware models.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum XrealModel {
    /// Original XREAL / Nreal Air.
    Air,
    /// XREAL Air 2.
    Air2,
    /// XREAL Air 2 Pro.
    Air2Pro,
    /// XREAL Air 2 Ultra.
    Air2Ultra,
    /// XREAL One.
    One,
    /// XREAL One Pro.
    OnePro,
    /// Recognized XREAL / NREAL vendor or EDID match whose exact model is unknown.
    UnknownXreal,
}

impl XrealModel {
    /// Returns a human-readable model label for diagnostics and UI display.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Air => "XREAL Air",
            Self::Air2 => "XREAL Air 2",
            Self::Air2Pro => "XREAL Air 2 Pro",
            Self::Air2Ultra => "XREAL Air 2 Ultra",
            Self::One => "XREAL One",
            Self::OnePro => "XREAL One Pro",
            Self::UnknownXreal => "XREAL Display",
        }
    }
}

impl fmt::Display for XrealModel {
    /// Formats the human-readable [`XrealModel`] label.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// Platform-neutral display descriptor inspected for XREAL AR glasses and SBS capability.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct DisplayDescriptor {
    /// Optional 3-character EDID / PnP manufacturer identifier (for example, `"NRL"` or `"XRL"`).
    pub edid_manufacturer: Option<String>,
    /// Monitor or product name reported by EDID / OS display enumeration.
    pub product_name: String,
    /// Optional USB Vendor ID for the display's companion USB-C HID/MCU interface.
    pub usb_vendor_id: Option<u16>,
    /// Optional USB Product ID for the display's companion USB-C HID/MCU interface.
    pub usb_product_id: Option<u16>,
    /// Active pixel width of the display output.
    pub width: u32,
    /// Active pixel height of the display output.
    pub height: u32,
    /// Active vertical refresh rate in Hz.
    pub refresh_hz: u32,
    /// `true` when the display is attached over external USB-C DisplayPort Alt Mode.
    pub external_usb_c_dp: bool,
}

/// Detected stereoscopic Side-by-Side display mode capability from active pixel geometry.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum SbsDisplayCapability {
    /// Active `3840x1080` Full Side-by-Side (`1920x1080` per eye).
    FullSbs3840x1080,
    /// Active `1920x1080` Half Side-by-Side (`960x1080` per eye, stretched 2x horizontally).
    HalfSbs1920x1080,
    /// Display geometry is not a supported SBS mode (safe fallback to 2D).
    Unsupported2DOnly,
}

impl SbsDisplayCapability {
    /// Returns `true` when the display supports Full SBS (`3840x1080`).
    #[must_use]
    pub const fn supports_full_sbs(self) -> bool {
        matches!(self, Self::FullSbs3840x1080)
    }

    /// Returns `true` when the display supports Half SBS (`1920x1080`) or Full SBS (`3840x1080`).
    #[must_use]
    pub const fn supports_any_sbs(self) -> bool {
        matches!(self, Self::FullSbs3840x1080 | Self::HalfSbs1920x1080)
    }
}

/// Classifies active display pixel dimensions into Full SBS, Half SBS, or 2D-only fallback.
#[must_use]
pub const fn detect_sbs_display_capability(width: u32, height: u32) -> SbsDisplayCapability {
    if width == FULL_SBS_WIDTH && height == FULL_SBS_HEIGHT {
        SbsDisplayCapability::FullSbs3840x1080
    } else if width == HALF_SBS_WIDTH && height == HALF_SBS_HEIGHT {
        SbsDisplayCapability::HalfSbs1920x1080
    } else {
        SbsDisplayCapability::Unsupported2DOnly
    }
}

/// Matched XREAL AR glasses display discovered by [`detect_xreal_display`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct XrealDisplayMatch {
    /// Index into the caller's display slice.
    pub display_index: usize,
    /// Identified XREAL hardware model.
    pub model: XrealModel,
    /// Active display width in pixels.
    pub width: u32,
    /// Active display height in pixels.
    pub height: u32,
    /// Active vertical refresh rate in Hz.
    pub refresh_hz: u32,
    /// Whether the display is attached over external USB-C DisplayPort Alt Mode.
    pub external_usb_c_dp: bool,
    /// Detected Full SBS vs Half SBS vs 2D-only display capability.
    pub sbs_capability: SbsDisplayCapability,
}

impl XrealDisplayMatch {
    /// Returns `true` when the matched XREAL display is currently in `3840x1080` Full SBS mode.
    #[must_use]
    pub const fn is_full_sbs_ready(&self) -> bool {
        self.sbs_capability.supports_full_sbs()
    }

    /// Returns `true` when the matched XREAL display is currently in `1920x1080` Half SBS mode.
    #[must_use]
    pub const fn is_half_sbs_only(&self) -> bool {
        matches!(self.sbs_capability, SbsDisplayCapability::HalfSbs1920x1080)
    }
}

/// Returns `true` when an EDID manufacturer PnP code matches a known XREAL / NREAL code,
/// ignoring surrounding whitespace and trailing NUL bytes from raw OS EDID descriptors.
fn is_xreal_edid_manufacturer(edid: Option<&str>) -> bool {
    let Some(code) = edid.map(|raw| raw.trim_matches(|c: char| c.is_whitespace() || c == '\0'))
    else {
        return false;
    };
    XREAL_EDID_MANUFACTURERS
        .iter()
        .any(|known| known.eq_ignore_ascii_case(code))
}

/// Splits `product_name` into lowercase ASCII alphanumeric word tokens.
fn tokenize_product_name(product_name: &str) -> Vec<String> {
    product_name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|tok| !tok.is_empty())
        .map(str::to_ascii_lowercase)
        .collect()
}

/// Returns `true` when `product_name` clearly identifies an XREAL / NREAL display on word
/// boundaries (rejecting partial substring collisions such as `"UNREAL"` or `"XReality"`).
fn is_xreal_product_name(product_name: &str) -> bool {
    tokenize_product_name(product_name).iter().any(|tok| {
        matches!(
            tok.as_str(),
            "xreal"
                | "nreal"
                | "xrealair"
                | "xrealair2"
                | "xrealair2pro"
                | "xrealair2ultra"
                | "xrealone"
                | "xrealonepro"
                | "nrealair"
                | "nreallight"
                | "nrealone"
        )
    })
}

/// Classifies the specific [`XrealModel`] from verified USB Product ID and tokenized product name.
fn classify_xreal_model(product_name: &str, usb_pid: Option<u16>) -> XrealModel {
    match usb_pid {
        Some(XREAL_PID_ONE_PRO) => return XrealModel::OnePro,
        Some(XREAL_PID_ONE) => return XrealModel::One,
        Some(XREAL_PID_AIR2_ULTRA) => return XrealModel::Air2Ultra,
        Some(XREAL_PID_AIR2_PRO) => return XrealModel::Air2Pro,
        Some(XREAL_PID_AIR2) => return XrealModel::Air2,
        Some(XREAL_PID_AIR) => return XrealModel::Air,
        _ => {}
    }

    let tokens = tokenize_product_name(product_name);
    let has_tok = |target: &str| tokens.iter().any(|t| t == target);
    let has_pair = |a: &str, b: &str| tokens.windows(2).any(|w| w[0] == a && w[1] == b);
    let has_triple = |a: &str, b: &str, c: &str| {
        tokens
            .windows(3)
            .any(|w| w[0] == a && w[1] == b && w[2] == c)
    };

    if has_pair("one", "pro") || has_tok("onepro") || has_tok("xrealonepro") {
        return XrealModel::OnePro;
    }
    if has_pair("xreal", "one")
        || has_pair("nreal", "one")
        || has_tok("xrealone")
        || has_tok("nrealone")
        || (has_tok("one") && !has_tok("air"))
    {
        return XrealModel::One;
    }
    if has_triple("air", "2", "ultra")
        || has_pair("air2", "ultra")
        || has_tok("air2ultra")
        || has_tok("xrealair2ultra")
    {
        return XrealModel::Air2Ultra;
    }
    if has_triple("air", "2", "pro")
        || has_pair("air2", "pro")
        || has_tok("air2pro")
        || has_tok("xrealair2pro")
    {
        return XrealModel::Air2Pro;
    }
    if has_pair("air", "2") || has_tok("air2") || has_tok("xrealair2") {
        return XrealModel::Air2;
    }
    if has_tok("air") || has_tok("xrealair") || has_tok("nrealair") {
        return XrealModel::Air;
    }

    XrealModel::UnknownXreal
}

/// Detects an attached XREAL AR glasses display from `displays`.
///
/// Matches displays via USB VID `0x3318`, XREAL/NREAL EDID manufacturer PnP IDs
/// (`NRL`, `XRL`, `XRE`), or product/monitor names containing `xreal` or `nreal`.
/// Zero-sized displays are ignored so disconnected outputs never trigger stereo mode.
/// When multiple XREAL displays are present, prefers Full SBS over Half SBS over
/// 2D-only, then external USB-C DP, then highest refresh rate, then lowest index.
#[must_use]
pub fn detect_xreal_display(displays: &[DisplayDescriptor]) -> Option<XrealDisplayMatch> {
    let mut best: Option<(u8, u8, u32, usize, XrealDisplayMatch)> = None;

    for (index, display) in displays.iter().enumerate() {
        if display.width == 0 || display.height == 0 {
            continue;
        }
        let vid_match = display.usb_vendor_id == Some(XREAL_USB_VENDOR_ID);
        let edid_match = is_xreal_edid_manufacturer(display.edid_manufacturer.as_deref());
        let name_match = is_xreal_product_name(&display.product_name);
        if !(vid_match || edid_match || name_match) {
            continue;
        }

        let pid_for_model = if vid_match {
            display.usb_product_id
        } else {
            None
        };
        let model = classify_xreal_model(&display.product_name, pid_for_model);
        let sbs_capability = detect_sbs_display_capability(display.width, display.height);
        let cap_rank = match sbs_capability {
            SbsDisplayCapability::FullSbs3840x1080 => 2,
            SbsDisplayCapability::HalfSbs1920x1080 => 1,
            SbsDisplayCapability::Unsupported2DOnly => 0,
        };
        let dp_rank = u8::from(display.external_usb_c_dp);
        let candidate = XrealDisplayMatch {
            display_index: index,
            model,
            width: display.width,
            height: display.height,
            refresh_hz: display.refresh_hz,
            external_usb_c_dp: display.external_usb_c_dp,
            sbs_capability,
        };

        let is_better = match best {
            None => true,
            Some((best_cap, best_dp, best_hz, best_idx, _)) => {
                (cap_rank, dp_rank, display.refresh_hz) > (best_cap, best_dp, best_hz)
                    || ((cap_rank, dp_rank, display.refresh_hz) == (best_cap, best_dp, best_hz)
                        && index < best_idx)
            }
        };
        if is_better {
            best = Some((cap_rank, dp_rank, display.refresh_hz, index, candidate));
        }
    }

    best.map(|(_, _, _, _, matched)| matched)
}

/// Requested stereoscopic Side-by-Side (SBS) presentation mode.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum StereoSbsMode {
    /// Disabled: standard 2D presentation.
    #[default]
    Off,
    /// Automatically activates Full SBS (desktop) or Half SBS (Android) when XREAL glasses are present.
    Auto,
    /// Requests Full Side-by-Side (`3840x1080`).
    FullSbs,
    /// Requests Half Side-by-Side (`1920x1080`).
    HalfSbs,
}

impl StereoSbsMode {
    /// Returns the canonical lowercase environment token for this requested mode.
    #[must_use]
    pub const fn as_env_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::FullSbs => "full_sbs",
            Self::HalfSbs => "half_sbs",
        }
    }

    /// Parses a CLI or environment token (`off`, `auto`, `full-sbs`/`full_sbs`, `half-sbs`/`half_sbs`).
    #[must_use]
    pub fn parse_token(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "2d" | "0" => Some(Self::Off),
            "auto" => Some(Self::Auto),
            "full-sbs" | "full_sbs" | "full" => Some(Self::FullSbs),
            "half-sbs" | "half_sbs" | "half" => Some(Self::HalfSbs),
            _ => None,
        }
    }
}

/// Active resolved presentation mode returned by [`resolve_stereo_mode`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ResolvedStereoMode {
    /// Standard 2D presentation.
    #[default]
    Off2D,
    /// Full Side-by-Side (`3840x1080`, `1920x1080` per eye, horizontal aspect scale `1.0`).
    FullSbs,
    /// Half Side-by-Side (`1920x1080`, `960x1080` per eye, horizontal aspect scale `0.5`).
    HalfSbs,
}

impl ResolvedStereoMode {
    /// Returns `true` when stereoscopic 3D SBS presentation is active.
    #[must_use]
    pub const fn is_stereo(self) -> bool {
        matches!(self, Self::FullSbs | Self::HalfSbs)
    }

    /// Returns the canonical lowercase environment token for this resolved mode.
    #[must_use]
    pub const fn as_env_str(self) -> &'static str {
        match self {
            Self::Off2D => "off",
            Self::FullSbs => "full_sbs",
            Self::HalfSbs => "half_sbs",
        }
    }

    /// Returns the nominal `(width, height)` target dimensions for this resolved mode, or `None` for 2D.
    #[must_use]
    pub const fn nominal_dimensions(self) -> Option<(u32, u32)> {
        match self {
            Self::Off2D => None,
            Self::FullSbs => Some((FULL_SBS_WIDTH, FULL_SBS_HEIGHT)),
            Self::HalfSbs => Some((HALF_SBS_WIDTH, HALF_SBS_HEIGHT)),
        }
    }
}

/// Target platform family used to enforce Full SBS vs Half SBS hardware/thermal policy.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StereoTargetPlatform {
    /// Windows desktop/handheld PC (`Auto` -> Full SBS `3840x1080`).
    Windows,
    /// Linux / SteamOS desktop & handheld (`Auto` -> Full SBS `3840x1080`).
    LinuxSteamOs,
    /// High-end Android device over USB-C DP (`Auto` -> Half SBS `1920x1080` with thermal gate).
    AndroidHighEnd,
    /// macOS desktop/laptop (`Auto` -> Full SBS `3840x1080`).
    MacOs,
}

/// Structured policy note explaining why [`resolve_stereo_mode`] fell back or clamped.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StereoPolicyNote {
    /// No XREAL display is connected; fell back cleanly to 2D.
    DisconnectedFallback2D,
    /// Connected XREAL display reported non-SBS dimensions; fell back cleanly to 2D.
    DisplayUnsupportedForSbsFallback2D,
    /// Connected desktop XREAL display is strictly in `1920x1080` Half SBS mode.
    DisplayHalfSbsOnlyFallback,
    /// Android thermal headroom is throttled; fell back cleanly to 2D.
    AndroidThermalThrottleFallback2D,
    /// Explicit `FullSbs` was requested on Android and clamped to `HalfSbs` (`1920x1080`) for mobile bandwidth/thermal safety.
    AndroidFullSbsClampedToHalfSbs,
    /// Explicit SBS mode was forced even though no XREAL display was detected.
    ExplicitWithoutXrealDisplay,
}

impl fmt::Display for StereoPolicyNote {
    /// Formats a plain-language explanation of the stereo policy adjustment.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DisconnectedFallback2D => {
                f.write_str("no XREAL display detected; falling back to 2D")
            }
            Self::DisplayUnsupportedForSbsFallback2D => f.write_str(
                "attached XREAL display is not in a supported SBS mode; falling back to 2D",
            ),
            Self::DisplayHalfSbsOnlyFallback => {
                f.write_str("attached XREAL display is strictly 1920x1080 Half SBS; using Half SBS")
            }
            Self::AndroidThermalThrottleFallback2D => {
                f.write_str("Android thermal headroom throttled; falling back to 2D")
            }
            Self::AndroidFullSbsClampedToHalfSbs => {
                f.write_str("Full SBS clamped to Half SBS (1920x1080) on Android")
            }
            Self::ExplicitWithoutXrealDisplay => {
                f.write_str("explicit stereo SBS mode active without detected XREAL display")
            }
        }
    }
}

/// Complete output of [`resolve_stereo_mode`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct StereoModeResolution {
    /// Effective resolved presentation mode (`Off2D`, `FullSbs`, or `HalfSbs`).
    pub mode: ResolvedStereoMode,
    /// Nominal target framebuffer width when stereo is active, or `None` in 2D.
    pub target_width: Option<u32>,
    /// Nominal target framebuffer height when stereo is active, or `None` in 2D.
    pub target_height: Option<u32>,
    /// Optional structured policy note when a fallback, clamp, or override occurred.
    pub note: Option<StereoPolicyNote>,
}

impl StereoModeResolution {
    /// Constructs a resolution with nominal dimensions derived from `mode`.
    #[must_use]
    const fn new(mode: ResolvedStereoMode, note: Option<StereoPolicyNote>) -> Self {
        let (target_width, target_height) = match mode.nominal_dimensions() {
            Some((w, h)) => (Some(w), Some(h)),
            None => (None, None),
        };
        Self {
            mode,
            target_width,
            target_height,
            note,
        }
    }

    /// Returns `true` when stereoscopic 3D SBS presentation is active.
    #[must_use]
    pub const fn is_stereo(&self) -> bool {
        self.mode.is_stereo()
    }
}

/// Resolves the active stereo SBS presentation mode for `platform`.
///
/// Policy rules:
/// - `StereoSbsMode::Off` always resolves to [`ResolvedStereoMode::Off2D`].
/// - On `Windows`, `LinuxSteamOs`, and `MacOs`:
///   - `Auto` activates **Full SBS** (`3840x1080`) when an XREAL display is detected in Full SBS
///     mode, activates **Half SBS** (`1920x1080`) only if the attached XREAL display is strictly
///     `1920x1080` Half SBS, and falls back to **2D** (`Off2D`) when disconnected or non-SBS.
///   - Explicit `FullSbs` and `HalfSbs` activate the requested mode (noting when no XREAL display
///     is detected).
/// - On `AndroidHighEnd`:
///   - Any thermal throttling (`!android_thermal_ok`) falls back safely to **2D** (`Off2D`) with
///     [`StereoPolicyNote::AndroidThermalThrottleFallback2D`].
///   - `Auto` activates **Half SBS** (`1920x1080`) when an XREAL display with SBS capability is
///     connected and `android_thermal_ok` is `true`, and falls back to **2D** when disconnected.
///   - Explicit `FullSbs` clamps cleanly to **Half SBS** (`1920x1080`) with
///     [`StereoPolicyNote::AndroidFullSbsClampedToHalfSbs`] when `android_thermal_ok` is `true`,
///     avoiding unsustainable dual-1080p mobile bandwidth while preserving 3D output.
#[must_use]
pub fn resolve_stereo_mode(
    requested: StereoSbsMode,
    platform: StereoTargetPlatform,
    xreal_match: Option<XrealDisplayMatch>,
    android_thermal_ok: bool,
) -> StereoModeResolution {
    if requested == StereoSbsMode::Off {
        return StereoModeResolution::new(ResolvedStereoMode::Off2D, None);
    }

    match platform {
        StereoTargetPlatform::Windows
        | StereoTargetPlatform::LinuxSteamOs
        | StereoTargetPlatform::MacOs => match requested {
            StereoSbsMode::Off => StereoModeResolution::new(ResolvedStereoMode::Off2D, None),
            StereoSbsMode::Auto => match xreal_match {
                None => StereoModeResolution::new(
                    ResolvedStereoMode::Off2D,
                    Some(StereoPolicyNote::DisconnectedFallback2D),
                ),
                Some(matched) => match matched.sbs_capability {
                    SbsDisplayCapability::FullSbs3840x1080 => {
                        StereoModeResolution::new(ResolvedStereoMode::FullSbs, None)
                    }
                    SbsDisplayCapability::HalfSbs1920x1080 => StereoModeResolution::new(
                        ResolvedStereoMode::HalfSbs,
                        Some(StereoPolicyNote::DisplayHalfSbsOnlyFallback),
                    ),
                    SbsDisplayCapability::Unsupported2DOnly => StereoModeResolution::new(
                        ResolvedStereoMode::Off2D,
                        Some(StereoPolicyNote::DisplayUnsupportedForSbsFallback2D),
                    ),
                },
            },
            StereoSbsMode::FullSbs => {
                let note = if xreal_match.is_none() {
                    Some(StereoPolicyNote::ExplicitWithoutXrealDisplay)
                } else {
                    None
                };
                StereoModeResolution::new(ResolvedStereoMode::FullSbs, note)
            }
            StereoSbsMode::HalfSbs => {
                let note = if xreal_match.is_none() {
                    Some(StereoPolicyNote::ExplicitWithoutXrealDisplay)
                } else {
                    None
                };
                StereoModeResolution::new(ResolvedStereoMode::HalfSbs, note)
            }
        },
        StereoTargetPlatform::AndroidHighEnd => {
            if !android_thermal_ok {
                return StereoModeResolution::new(
                    ResolvedStereoMode::Off2D,
                    Some(StereoPolicyNote::AndroidThermalThrottleFallback2D),
                );
            }
            match requested {
                StereoSbsMode::Off => StereoModeResolution::new(ResolvedStereoMode::Off2D, None),
                StereoSbsMode::Auto => match xreal_match {
                    None => StereoModeResolution::new(
                        ResolvedStereoMode::Off2D,
                        Some(StereoPolicyNote::DisconnectedFallback2D),
                    ),
                    Some(matched) if matched.sbs_capability.supports_any_sbs() => {
                        StereoModeResolution::new(ResolvedStereoMode::HalfSbs, None)
                    }
                    Some(_) => StereoModeResolution::new(
                        ResolvedStereoMode::Off2D,
                        Some(StereoPolicyNote::DisplayUnsupportedForSbsFallback2D),
                    ),
                },
                StereoSbsMode::FullSbs => StereoModeResolution::new(
                    ResolvedStereoMode::HalfSbs,
                    Some(StereoPolicyNote::AndroidFullSbsClampedToHalfSbs),
                ),
                StereoSbsMode::HalfSbs => {
                    let note = if xreal_match.is_none() {
                        Some(StereoPolicyNote::ExplicitWithoutXrealDisplay)
                    } else {
                        None
                    };
                    StereoModeResolution::new(ResolvedStereoMode::HalfSbs, note)
                }
            }
        }
    }
}

/// Integer pixel rectangle for one eye inside a Side-by-Side framebuffer.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct StereoEyeRect {
    /// Horizontal origin in pixels.
    pub x: u32,
    /// Vertical origin in pixels.
    pub y: u32,
    /// Viewport width in pixels.
    pub width: u32,
    /// Viewport height in pixels.
    pub height: u32,
}

/// Computed per-eye Side-by-Side viewport rectangles and horizontal aspect scale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StereoEyeLayout {
    /// Active stereo mode (`FullSbs` or `HalfSbs`).
    pub mode: ResolvedStereoMode,
    /// Full framebuffer width in pixels (`left.width + right.width`).
    pub frame_width: u32,
    /// Full framebuffer height in pixels.
    pub frame_height: u32,
    /// Left-eye viewport rectangle (`x = 0`).
    pub left: StereoEyeRect,
    /// Right-eye viewport rectangle (`x = frame_width / 2`).
    pub right: StereoEyeRect,
    /// Per-eye horizontal aspect scale (`1.0` for Full SBS, `0.5` for Half SBS).
    pub horizontal_aspect_scale: f32,
}

impl StereoEyeLayout {
    /// Returns the effective per-eye projection aspect ratio after compensating for
    /// [`Self::horizontal_aspect_scale`] (for example, `16.0 / 9.0` for both `3840x1080`
    /// Full SBS and `1920x1080` Half SBS), or `0.0` if any dimension or scale is zero,
    /// negative, or non-finite.
    #[must_use]
    pub fn effective_eye_aspect_ratio(&self) -> f32 {
        if self.left.width == 0
            || self.left.height == 0
            || !self.horizontal_aspect_scale.is_finite()
            || self.horizontal_aspect_scale <= 0.0
        {
            return 0.0;
        }
        let ratio =
            (self.left.width as f32 / self.horizontal_aspect_scale) / (self.left.height as f32);
        if ratio.is_finite() && ratio > 0.0 {
            ratio
        } else {
            0.0
        }
    }
}

/// Errors returned by [`compute_sbs_eye_viewports`] for invalid modes or framebuffer dimensions.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StereoLayoutError {
    /// Stereo mode is `Off2D`, so Side-by-Side per-eye viewports do not apply.
    StereoInactive,
    /// Framebuffer width or height is zero.
    ZeroDimension {
        /// Supplied width.
        width: u32,
        /// Supplied height.
        height: u32,
    },
    /// Framebuffer width is odd and cannot be split evenly between left and right eyes.
    OddWidth(u32),
    /// Framebuffer dimensions exceed [`MAX_STEREO_FRAME_DIM`] or overflow pixel area calculation.
    DimensionOverflow {
        /// Supplied width.
        width: u32,
        /// Supplied height.
        height: u32,
    },
}

impl fmt::Display for StereoLayoutError {
    /// Formats a plain-language diagnostic for invalid stereo SBS viewport parameters.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StereoInactive => {
                f.write_str("cannot compute SBS eye viewports when stereo mode is Off2D")
            }
            Self::ZeroDimension { width, height } => {
                write!(
                    f,
                    "SBS framebuffer dimensions must be non-zero (got {width}x{height})"
                )
            }
            Self::OddWidth(width) => {
                write!(
                    f,
                    "SBS framebuffer width must be even so left and right eyes split cleanly (got {width})"
                )
            }
            Self::DimensionOverflow { width, height } => {
                write!(
                    f,
                    "SBS framebuffer dimensions {width}x{height} exceed safe maximum {MAX_STEREO_FRAME_DIM}"
                )
            }
        }
    }
}

impl std::error::Error for StereoLayoutError {}

/// Computes left/right eye viewports and horizontal projection aspect scale for an active SBS mode.
///
/// Rejects `Off2D`, zero dimensions, odd widths, and dimensions exceeding [`MAX_STEREO_FRAME_DIM`]
/// or overflowing pixel area arithmetic.
pub fn compute_sbs_eye_viewports(
    width: u32,
    height: u32,
    resolved_mode: ResolvedStereoMode,
) -> Result<StereoEyeLayout, StereoLayoutError> {
    if !resolved_mode.is_stereo() {
        return Err(StereoLayoutError::StereoInactive);
    }
    if width == 0 || height == 0 {
        return Err(StereoLayoutError::ZeroDimension { width, height });
    }
    if width > MAX_STEREO_FRAME_DIM
        || height > MAX_STEREO_FRAME_DIM
        || width.checked_mul(height).is_none()
    {
        return Err(StereoLayoutError::DimensionOverflow { width, height });
    }
    if !width.is_multiple_of(2) {
        return Err(StereoLayoutError::OddWidth(width));
    }

    let eye_width = width / 2;
    let horizontal_aspect_scale = match resolved_mode {
        ResolvedStereoMode::FullSbs => 1.0,
        ResolvedStereoMode::HalfSbs => 0.5,
        ResolvedStereoMode::Off2D => return Err(StereoLayoutError::StereoInactive),
    };

    Ok(StereoEyeLayout {
        mode: resolved_mode,
        frame_width: width,
        frame_height: height,
        left: StereoEyeRect {
            x: 0,
            y: 0,
            width: eye_width,
            height,
        },
        right: StereoEyeRect {
            x: eye_width,
            y: 0,
            width: eye_width,
            height,
        },
        horizontal_aspect_scale,
    })
}
