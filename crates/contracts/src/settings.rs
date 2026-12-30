//! Dependency-free in-memory settings contract (`SETTINGS_SCHEMA_VERSION = 2`).
//!
//! ## Remaining / Implementation Guide (`U02`, `U13`, `M8`, `M13`, `R29`)
//! - **Implemented today:** Schema v2 `Settings` covering `Resolution`, `FrameCap`
//!   (`30`/`60` FPS), backward-compatible `Upscaler` (`Off`/`PlatformDefault`/`High`, `R10`),
//!   `extras_enabled` (default `false`), and `U13` `UpscalingConfig` (`UpscalerMode` for
//!   FSR-Vulkan and MetalFX spatial/temporal, `UpscalerQuality`, `sharpness` `0..=100`,
//!   `FramePacingMode`) plus `Settings::validate_for_target`.
//! - **Missing:**
//!   1. **Controller mapping contract (`M8`, `R29`):** Add a portable, dependency-free
//!      controller mapping / button-layout override contract covering Steam Deck, Xbox,
//!      PlayStation, and MFi controllers so launcher settings apply uniformly on every device.
//! - **Invariants to preserve:** Keep `oot-contracts` dependency-free, reject frame caps
//!   above 60 FPS (1.0 Won't), keep optional base extras off by default (`M8`), and maintain
//!   explicit schema versioning with clean v1 -> v2 migration.

use std::fmt;
use std::num::NonZeroU32;

use crate::target::{TargetPlatform, TargetProfile, UpscalerCapability};

/// Previous settings schema version accepted for seamless v1 -> v2 migration.
pub const SETTINGS_SCHEMA_VERSION_V1: u32 = 1;

/// Version of the in-memory settings contract.
pub const SETTINGS_SCHEMA_VERSION: u32 = 2;

/// Maximum valid upscaler sharpening strength (`0..=100`).
pub const MAX_UPSCALER_SHARPNESS: u8 = 100;

/// Default upscaler sharpening strength (`50`).
pub const DEFAULT_UPSCALER_SHARPNESS: u8 = 50;

/// Resolution requested by the user. Explicit dimensions cannot be zero.
/// The renderer will check the requested size against device capabilities.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Resolution {
    Native,
    Explicit {
        width: NonZeroU32,
        height: NonZeroU32,
    },
}

/// Supported frame rate caps.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum FrameCap {
    Fps30,
    Fps60,
}

impl FrameCap {
    /// Returns the numeric frame-rate limit in frames per second (`30` or `60`).
    pub const fn fps(self) -> u32 {
        match self {
            Self::Fps30 => 30,
            Self::Fps60 => 60,
        }
    }
}

/// Portable upscaler setting (0..=2 tiers, provisional R10).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Upscaler {
    Off,
    PlatformDefault,
    /// Provisional (R10): higher upscaling filter tier (`upscaling=2`).
    High,
}

/// Platform-native upscaler backend selection (`U13`).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum UpscalerMode {
    /// Uses the base `Upscaler` tier without forcing a platform-native U13 backend.
    #[default]
    Auto,
    /// AMD FidelityFX Super Resolution 1 (FSR-Vulkan) on Linux/Windows/Android.
    FsrVulkan,
    /// Apple MetalFX spatial upscaling on macOS.
    MetalFxSpatial,
    /// Apple MetalFX temporal upscaling on macOS.
    MetalFxTemporal,
}

impl UpscalerMode {
    /// Returns the required [`UpscalerCapability`] for explicit native modes, or `None` for `Auto`.
    pub const fn required_capability(self) -> Option<UpscalerCapability> {
        match self {
            Self::Auto => None,
            Self::FsrVulkan => Some(UpscalerCapability::FsrVulkan),
            Self::MetalFxSpatial => Some(UpscalerCapability::MetalFxSpatial),
            Self::MetalFxTemporal => Some(UpscalerCapability::MetalFxTemporal),
        }
    }
}

/// Upscaler quality preset controlling internal render scale (`U13`).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum UpscalerQuality {
    UltraQuality,
    #[default]
    Quality,
    Balanced,
    Performance,
}

impl UpscalerQuality {
    /// Returns the canonical lowercase environment variable token for this preset.
    pub const fn as_env_str(self) -> &'static str {
        match self {
            Self::UltraQuality => "ultra_quality",
            Self::Quality => "quality",
            Self::Balanced => "balanced",
            Self::Performance => "performance",
        }
    }
}

/// Presentation frame-pacing mode (`U13`).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum FramePacingMode {
    #[default]
    Auto,
    LowLatency,
    Smooth,
}

impl FramePacingMode {
    /// Returns the canonical lowercase environment variable token for this mode.
    pub const fn as_env_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::LowLatency => "low_latency",
            Self::Smooth => "smooth",
        }
    }
}

/// Extended upscaling and frame-pacing configuration (`SETTINGS_SCHEMA_VERSION = 2`, `U13`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct UpscalingConfig {
    mode: UpscalerMode,
    quality: UpscalerQuality,
    sharpness: u8,
    frame_pacing: FramePacingMode,
}

impl UpscalingConfig {
    /// Validates and constructs an [`UpscalingConfig`], rejecting `sharpness > 100`.
    pub fn new(
        mode: UpscalerMode,
        quality: UpscalerQuality,
        sharpness: u8,
        frame_pacing: FramePacingMode,
    ) -> Result<Self, SettingsError> {
        if sharpness > MAX_UPSCALER_SHARPNESS {
            return Err(SettingsError::SharpnessOutOfRange(sharpness));
        }
        Ok(Self {
            mode,
            quality,
            sharpness,
            frame_pacing,
        })
    }

    /// Returns the requested platform-native upscaler mode.
    pub const fn mode(self) -> UpscalerMode {
        self.mode
    }

    /// Returns the requested upscaler quality preset.
    pub const fn quality(self) -> UpscalerQuality {
        self.quality
    }

    /// Returns the requested sharpening strength (`0..=100`).
    pub const fn sharpness(self) -> u8 {
        self.sharpness
    }

    /// Returns the requested frame-pacing mode.
    pub const fn frame_pacing(self) -> FramePacingMode {
        self.frame_pacing
    }
}

impl Default for UpscalingConfig {
    // Defaults to Auto mode, Quality preset, 50% sharpness, and Auto frame pacing.
    fn default() -> Self {
        Self {
            mode: UpscalerMode::Auto,
            quality: UpscalerQuality::Quality,
            sharpness: DEFAULT_UPSCALER_SHARPNESS,
            frame_pacing: FramePacingMode::Auto,
        }
    }
}

/// Controller button-prompt display mode (`host/prompts.c` and `relink_options.ini`).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum ButtonPromptsMode {
    /// Automatically adapts prompts to the connected controller (default).
    #[default]
    Auto,
    /// Forces Nintendo Switch button glyphs (`button_prompts=0`).
    Nintendo,
    /// Forces Xbox / Steam Deck button glyphs (`button_prompts=1`).
    Xbox,
    /// Forces PlayStation button glyphs (`button_prompts=2`).
    PlayStation,
}

impl ButtonPromptsMode {
    /// Returns the canonical lowercase token used in CLI flags and `HOS_BUTTON_PROMPTS`.
    pub const fn as_env_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Nintendo => "nintendo",
            Self::Xbox => "xbox",
            Self::PlayStation => "playstation",
        }
    }

    /// Returns the `relink_options.ini` `button_prompts` integer value (`0..=3`).
    pub const fn ini_value(self) -> &'static str {
        match self {
            Self::Nintendo => "0",
            Self::Xbox => "1",
            Self::PlayStation => "2",
            Self::Auto => "3",
        }
    }

    /// Returns the full user-facing label for settings UI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Auto => "Auto (Connected Controller)",
            Self::Nintendo => "Nintendo Switch",
            Self::Xbox => "Xbox",
            Self::PlayStation => "PlayStation",
        }
    }

    /// Returns the concise user-facing label for compact controls.
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Auto => "Auto",
            Self::Nintendo => "Nintendo",
            Self::Xbox => "Xbox",
            Self::PlayStation => "PlayStation",
        }
    }

    /// Cycles through `Auto -> Nintendo -> Xbox -> PlayStation -> Auto`.
    pub const fn cycle_next(self) -> Self {
        match self {
            Self::Auto => Self::Nintendo,
            Self::Nintendo => Self::Xbox,
            Self::Xbox => Self::PlayStation,
            Self::PlayStation => Self::Auto,
        }
    }

    /// Parses a CLI or environment token (`auto`/`3`, `nintendo`/`switch`/`0`, `xbox`/`1`,
    /// `playstation`/`ps`/`2`) case-insensitively.
    pub fn parse_token(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" | "3" => Some(Self::Auto),
            "nintendo" | "switch" | "0" => Some(Self::Nintendo),
            "xbox" | "1" => Some(Self::Xbox),
            "playstation" | "ps" | "2" => Some(Self::PlayStation),
            _ => None,
        }
    }
}

/// Stereoscopic 3D Side-by-Side (SBS) presentation mode for XREAL AR glasses.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum StereoMode {
    /// Standard 2D presentation (default).
    #[default]
    Off,
    /// Automatically activates Full SBS (desktop) or Half SBS (Android) when XREAL glasses are detected.
    Auto,
    /// Forces Full Side-by-Side (`3840x1080`) presentation.
    FullSbs,
    /// Forces Half Side-by-Side (`1920x1080`) presentation.
    HalfSbs,
}

impl StereoMode {
    /// Returns the canonical lowercase token used in `OOT_STEREO_MODE` and `--print-state`.
    pub const fn as_env_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::FullSbs => "full_sbs",
            Self::HalfSbs => "half_sbs",
        }
    }

    /// Returns the canonical hyphenated CLI flag token (`off`, `auto`, `full-sbs`, `half-sbs`).
    pub const fn cli_token(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Auto => "auto",
            Self::FullSbs => "full-sbs",
            Self::HalfSbs => "half-sbs",
        }
    }

    /// Returns the full user-facing label for settings UI.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off (2D)",
            Self::Auto => "Auto (XREAL Glasses)",
            Self::FullSbs => "Full SBS (3840x1080)",
            Self::HalfSbs => "Half SBS (1920x1080)",
        }
    }

    /// Returns the concise user-facing label for compact controls.
    pub const fn short_label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::Auto => "Auto",
            Self::FullSbs => "Full SBS",
            Self::HalfSbs => "Half SBS",
        }
    }

    /// Cycles through `Off -> Auto -> FullSbs -> HalfSbs -> Off`.
    pub const fn cycle_next(self) -> Self {
        match self {
            Self::Off => Self::Auto,
            Self::Auto => Self::FullSbs,
            Self::FullSbs => Self::HalfSbs,
            Self::HalfSbs => Self::Off,
        }
    }

    /// Parses a CLI or environment token (`off`/`2d`/`0`, `auto`, `full-sbs`/`full_sbs`,
    /// `half-sbs`/`half_sbs`) case-insensitively.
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

/// In-memory settings values for the current schema.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Settings {
    schema_version: u32,
    resolution: Resolution,
    frame_cap: FrameCap,
    upscaler: Upscaler,
    extras_enabled: bool,
    upscaling_config: UpscalingConfig,
    button_prompts: ButtonPromptsMode,
    stereo_mode: StereoMode,
    sbs_video_swap: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingsError {
    UnsupportedSchemaVersion(u32),
    SharpnessOutOfRange(u8),
    IncompatibleUpscaler {
        mode: UpscalerMode,
        platform: TargetPlatform,
    },
}

impl fmt::Display for SettingsError {
    // Formats a plain-language settings validation error message.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedSchemaVersion(version) => {
                write!(f, "unsupported settings schema version: {version}")
            }
            Self::SharpnessOutOfRange(sharpness) => {
                write!(
                    f,
                    "upscaler sharpness {sharpness} exceeds maximum {MAX_UPSCALER_SHARPNESS}"
                )
            }
            Self::IncompatibleUpscaler { mode, platform } => {
                write!(
                    f,
                    "upscaler mode {mode:?} is not supported on target platform {platform:?}"
                )
            }
        }
    }
}

impl std::error::Error for SettingsError {}

impl Settings {
    /// Validates a versioned set of values against the supported schema.
    ///
    /// Accepts both schema v1 (`SETTINGS_SCHEMA_VERSION_V1`) and v2 (`SETTINGS_SCHEMA_VERSION`),
    /// upgrading v1 inputs to v2 with default [`UpscalingConfig`] so existing callers stay
    /// backward-compatible.
    pub fn new(
        schema_version: u32,
        resolution: Resolution,
        frame_cap: FrameCap,
        upscaler: Upscaler,
        extras_enabled: bool,
    ) -> Result<Self, SettingsError> {
        if !matches!(
            schema_version,
            SETTINGS_SCHEMA_VERSION_V1 | SETTINGS_SCHEMA_VERSION
        ) {
            return Err(SettingsError::UnsupportedSchemaVersion(schema_version));
        }
        Ok(Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            resolution,
            frame_cap,
            upscaler,
            extras_enabled,
            upscaling_config: UpscalingConfig::default(),
            button_prompts: ButtonPromptsMode::Auto,
            stereo_mode: StereoMode::Off,
            sbs_video_swap: true,
        })
    }

    /// Attaches a validated [`UpscalingConfig`] (`U13`) to this [`Settings`] value.
    pub const fn with_upscaling_config(mut self, upscaling_config: UpscalingConfig) -> Self {
        self.upscaling_config = upscaling_config;
        self
    }

    /// Sets the controller button-prompt display mode (`Auto` by default).
    pub const fn with_button_prompts(mut self, mode: ButtonPromptsMode) -> Self {
        self.button_prompts = mode;
        self
    }

    /// Updates the controller button-prompt display mode in place.
    pub fn set_button_prompts(&mut self, mode: ButtonPromptsMode) {
        self.button_prompts = mode;
    }

    /// Sets the stereoscopic 3D SBS presentation mode (`Off` by default).
    pub const fn with_stereo_mode(mut self, mode: StereoMode) -> Self {
        self.stereo_mode = mode;
        self
    }

    /// Updates the stereoscopic 3D SBS presentation mode in place.
    pub fn set_stereo_mode(&mut self, mode: StereoMode) {
        self.stereo_mode = mode;
    }

    /// Sets whether converted 3D SBS game videos automatically swap in when stereo mode is active (`true` by default).
    pub const fn with_sbs_video_swap(mut self, enabled: bool) -> Self {
        self.sbs_video_swap = enabled;
        self
    }

    /// Updates the automatic 3D SBS video swap flag in place.
    pub fn set_sbs_video_swap(&mut self, enabled: bool) {
        self.sbs_video_swap = enabled;
    }

    /// Validates that the configured native upscaler mode is supported on `target`.
    pub fn validate_for_target(&self, target: TargetProfile) -> Result<(), SettingsError> {
        if let Some(required) = self.upscaling_config.mode().required_capability() {
            if !target.supports_upscaler(required) {
                return Err(SettingsError::IncompatibleUpscaler {
                    mode: self.upscaling_config.mode(),
                    platform: target.platform(),
                });
            }
        }
        Ok(())
    }

    /// Returns the settings schema version (`SETTINGS_SCHEMA_VERSION`).
    pub const fn schema_version(self) -> u32 {
        self.schema_version
    }

    /// Returns the requested render/window resolution.
    pub const fn resolution(self) -> Resolution {
        self.resolution
    }

    /// Returns the requested frame rate cap.
    pub const fn frame_cap(self) -> FrameCap {
        self.frame_cap
    }

    /// Returns the requested upscaler tier.
    pub const fn upscaler(self) -> Upscaler {
        self.upscaler
    }

    /// Returns whether optional base runtime extras are enabled.
    pub const fn extras_enabled(self) -> bool {
        self.extras_enabled
    }

    /// Returns the extended U13 upscaling and frame-pacing configuration.
    pub const fn upscaling_config(self) -> UpscalingConfig {
        self.upscaling_config
    }

    /// Returns the requested platform-native upscaler mode.
    pub const fn upscaler_mode(self) -> UpscalerMode {
        self.upscaling_config.mode()
    }

    /// Returns the requested upscaler quality preset.
    pub const fn upscaler_quality(self) -> UpscalerQuality {
        self.upscaling_config.quality()
    }

    /// Returns the requested upscaler sharpening strength (`0..=100`).
    pub const fn upscaler_sharpness(self) -> u8 {
        self.upscaling_config.sharpness()
    }

    /// Returns the requested frame-pacing mode.
    pub const fn frame_pacing(self) -> FramePacingMode {
        self.upscaling_config.frame_pacing()
    }

    /// Returns the configured controller button-prompt display mode.
    pub const fn button_prompts(self) -> ButtonPromptsMode {
        self.button_prompts
    }

    /// Returns the configured stereoscopic 3D SBS presentation mode (`Off` by default).
    pub const fn stereo_mode(self) -> StereoMode {
        self.stereo_mode
    }

    /// Returns whether automatic 2D/3D SBS video asset swapping is enabled (`true` by default).
    pub const fn sbs_video_swap(self) -> bool {
        self.sbs_video_swap
    }
}

impl Default for Settings {
    // Defaults to native resolution, 60 FPS cap, upscaler off, extras disabled, default U13 config,
    // automatic controller button prompts, stereo SBS off, and SBS video auto-swap enabled.
    fn default() -> Self {
        Self {
            schema_version: SETTINGS_SCHEMA_VERSION,
            resolution: Resolution::Native,
            frame_cap: FrameCap::Fps60,
            upscaler: Upscaler::Off,
            extras_enabled: false,
            upscaling_config: UpscalingConfig::default(),
            button_prompts: ButtonPromptsMode::Auto,
            stereo_mode: StereoMode::Off,
            sbs_video_swap: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target::Architecture;

    #[test]
    fn defaults_are_native_sixty_fps_and_feature_off() {
        let settings = Settings::default();
        assert_eq!(settings.schema_version(), SETTINGS_SCHEMA_VERSION);
        assert_eq!(settings.resolution(), Resolution::Native);
        assert_eq!(settings.frame_cap(), FrameCap::Fps60);
        assert_eq!(settings.upscaler(), Upscaler::Off);
        assert!(!settings.extras_enabled());
        assert_eq!(settings.upscaling_config(), UpscalingConfig::default());
        assert_eq!(settings.upscaler_mode(), UpscalerMode::Auto);
        assert_eq!(settings.upscaler_quality(), UpscalerQuality::Quality);
        assert_eq!(settings.upscaler_sharpness(), DEFAULT_UPSCALER_SHARPNESS);
        assert_eq!(settings.frame_pacing(), FramePacingMode::Auto);
        assert_eq!(settings.button_prompts(), ButtonPromptsMode::Auto);
        assert_eq!(settings.stereo_mode(), StereoMode::Off);
        assert!(settings.sbs_video_swap());
    }

    #[test]
    fn stereo_mode_tokens_labels_and_cycle() {
        assert_eq!(StereoMode::parse_token("off"), Some(StereoMode::Off));
        assert_eq!(StereoMode::parse_token("2D"), Some(StereoMode::Off));
        assert_eq!(StereoMode::parse_token("0"), Some(StereoMode::Off));
        assert_eq!(StereoMode::parse_token("auto"), Some(StereoMode::Auto));
        assert_eq!(
            StereoMode::parse_token("full-sbs"),
            Some(StereoMode::FullSbs)
        );
        assert_eq!(
            StereoMode::parse_token("FULL_SBS"),
            Some(StereoMode::FullSbs)
        );
        assert_eq!(
            StereoMode::parse_token("half-sbs"),
            Some(StereoMode::HalfSbs)
        );
        assert_eq!(
            StereoMode::parse_token("half_sbs"),
            Some(StereoMode::HalfSbs)
        );
        assert_eq!(StereoMode::parse_token("anaglyph"), None);

        assert_eq!(StereoMode::Off.as_env_str(), "off");
        assert_eq!(StereoMode::Auto.as_env_str(), "auto");
        assert_eq!(StereoMode::FullSbs.as_env_str(), "full_sbs");
        assert_eq!(StereoMode::HalfSbs.as_env_str(), "half_sbs");

        let mut mode = StereoMode::Off;
        mode = mode.cycle_next();
        assert_eq!(mode, StereoMode::Auto);
        mode = mode.cycle_next();
        assert_eq!(mode, StereoMode::FullSbs);
        mode = mode.cycle_next();
        assert_eq!(mode, StereoMode::HalfSbs);
        mode = mode.cycle_next();
        assert_eq!(mode, StereoMode::Off);
    }

    #[test]
    fn button_prompts_mode_tokens_ini_values_and_cycle() {
        assert_eq!(
            ButtonPromptsMode::parse_token("auto"),
            Some(ButtonPromptsMode::Auto)
        );
        assert_eq!(
            ButtonPromptsMode::parse_token("3"),
            Some(ButtonPromptsMode::Auto)
        );
        assert_eq!(
            ButtonPromptsMode::parse_token("Nintendo"),
            Some(ButtonPromptsMode::Nintendo)
        );
        assert_eq!(
            ButtonPromptsMode::parse_token("switch"),
            Some(ButtonPromptsMode::Nintendo)
        );
        assert_eq!(
            ButtonPromptsMode::parse_token("0"),
            Some(ButtonPromptsMode::Nintendo)
        );
        assert_eq!(
            ButtonPromptsMode::parse_token("XBOX"),
            Some(ButtonPromptsMode::Xbox)
        );
        assert_eq!(
            ButtonPromptsMode::parse_token("1"),
            Some(ButtonPromptsMode::Xbox)
        );
        assert_eq!(
            ButtonPromptsMode::parse_token("PlayStation"),
            Some(ButtonPromptsMode::PlayStation)
        );
        assert_eq!(
            ButtonPromptsMode::parse_token("ps"),
            Some(ButtonPromptsMode::PlayStation)
        );
        assert_eq!(
            ButtonPromptsMode::parse_token("2"),
            Some(ButtonPromptsMode::PlayStation)
        );
        assert_eq!(ButtonPromptsMode::parse_token("unknown"), None);

        assert_eq!(ButtonPromptsMode::Auto.ini_value(), "3");
        assert_eq!(ButtonPromptsMode::Nintendo.ini_value(), "0");
        assert_eq!(ButtonPromptsMode::Xbox.ini_value(), "1");
        assert_eq!(ButtonPromptsMode::PlayStation.ini_value(), "2");

        let mut mode = ButtonPromptsMode::Auto;
        mode = mode.cycle_next();
        assert_eq!(mode, ButtonPromptsMode::Nintendo);
        mode = mode.cycle_next();
        assert_eq!(mode, ButtonPromptsMode::Xbox);
        mode = mode.cycle_next();
        assert_eq!(mode, ButtonPromptsMode::PlayStation);
        mode = mode.cycle_next();
        assert_eq!(mode, ButtonPromptsMode::Auto);
    }

    #[test]
    fn supports_only_the_fixed_frame_caps_and_nonzero_dimensions() {
        assert_eq!(FrameCap::Fps30.fps(), 30);
        assert_eq!(FrameCap::Fps60.fps(), 60);
        let resolution = Resolution::Explicit {
            width: NonZeroU32::new(1).unwrap(),
            height: NonZeroU32::new(u32::MAX).unwrap(),
        };
        let migrated = Settings::new(
            1,
            resolution,
            FrameCap::Fps30,
            Upscaler::PlatformDefault,
            true,
        )
        .unwrap();
        assert_eq!(migrated.resolution(), resolution);
        assert_eq!(migrated.schema_version(), SETTINGS_SCHEMA_VERSION);
        assert_eq!(NonZeroU32::new(0), None);
    }

    #[test]
    fn rejects_unknown_schema_versions() {
        for invalid in [0, 3, 99] {
            assert_eq!(
                Settings::new(
                    invalid,
                    Resolution::Native,
                    FrameCap::Fps60,
                    Upscaler::Off,
                    false
                ),
                Err(SettingsError::UnsupportedSchemaVersion(invalid))
            );
        }
    }

    #[test]
    fn rejects_out_of_range_sharpness() {
        assert_eq!(
            UpscalingConfig::new(
                UpscalerMode::FsrVulkan,
                UpscalerQuality::Balanced,
                101,
                FramePacingMode::LowLatency,
            ),
            Err(SettingsError::SharpnessOutOfRange(101))
        );
        let max = UpscalingConfig::new(
            UpscalerMode::FsrVulkan,
            UpscalerQuality::UltraQuality,
            100,
            FramePacingMode::Smooth,
        )
        .unwrap();
        assert_eq!(max.sharpness(), 100);
    }

    #[test]
    fn validates_platform_upscaler_compatibility() {
        let linux = TargetProfile::new(Architecture::X86_64, TargetPlatform::Linux).unwrap();
        let windows = TargetProfile::new(Architecture::X86_64, TargetPlatform::Windows).unwrap();
        let android = TargetProfile::new(Architecture::Aarch64, TargetPlatform::Android).unwrap();
        let macos = TargetProfile::new(Architecture::Aarch64, TargetPlatform::MacOS).unwrap();

        let fsr = Settings::default().with_upscaling_config(
            UpscalingConfig::new(
                UpscalerMode::FsrVulkan,
                UpscalerQuality::Quality,
                65,
                FramePacingMode::LowLatency,
            )
            .unwrap(),
        );
        assert!(fsr.validate_for_target(linux).is_ok());
        assert!(fsr.validate_for_target(windows).is_ok());
        assert!(fsr.validate_for_target(android).is_ok());
        assert_eq!(
            fsr.validate_for_target(macos),
            Err(SettingsError::IncompatibleUpscaler {
                mode: UpscalerMode::FsrVulkan,
                platform: TargetPlatform::MacOS,
            })
        );

        let metalfx = Settings::default().with_upscaling_config(
            UpscalingConfig::new(
                UpscalerMode::MetalFxTemporal,
                UpscalerQuality::Balanced,
                40,
                FramePacingMode::Smooth,
            )
            .unwrap(),
        );
        assert!(metalfx.validate_for_target(macos).is_ok());
        assert_eq!(
            metalfx.validate_for_target(linux),
            Err(SettingsError::IncompatibleUpscaler {
                mode: UpscalerMode::MetalFxTemporal,
                platform: TargetPlatform::Linux,
            })
        );
        assert_eq!(
            metalfx.validate_for_target(windows),
            Err(SettingsError::IncompatibleUpscaler {
                mode: UpscalerMode::MetalFxTemporal,
                platform: TargetPlatform::Windows,
            })
        );
        assert_eq!(
            metalfx.validate_for_target(android),
            Err(SettingsError::IncompatibleUpscaler {
                mode: UpscalerMode::MetalFxTemporal,
                platform: TargetPlatform::Android,
            })
        );
    }
}
