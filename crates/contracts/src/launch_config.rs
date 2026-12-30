//! Pure runtime launch configuration derived from validated [`Settings`].
//!
//! This module translates in-memory launcher settings into typed launch
//! parameters, deterministic CLI-style flags, and U13 upscaling / frame-pacing
//! environment bindings without performing any process spawning, filesystem
//! access, or platform probing.

use std::fmt;
use std::num::NonZeroU32;

use crate::settings::{SETTINGS_SCHEMA_VERSION, SETTINGS_SCHEMA_VERSION_V1};
use crate::{
    ButtonPromptsMode, FrameCap, FramePacingMode, Resolution, Settings, StereoMode, Upscaler,
    UpscalerMode, UpscalerQuality, UpscalingConfig,
};

/// Environment variable overriding the controller button-prompt mode in `host/prompts.c`.
pub const ENV_HOS_BUTTON_PROMPTS: &str = "HOS_BUTTON_PROMPTS";

/// Environment variable selecting the Vulkan upscaler path (`U13`).
pub const ENV_RX_VK_UPSCALE: &str = "RX_VK_UPSCALE";
/// Environment variable selecting the FSR-Vulkan quality preset (`U13`).
pub const ENV_RX_VK_FSR_QUALITY: &str = "RX_VK_FSR_QUALITY";
/// Environment variable selecting the FSR-Vulkan sharpening strength `0..=100` (`U13`).
pub const ENV_RX_VK_FSR_SHARPNESS: &str = "RX_VK_FSR_SHARPNESS";
/// Environment variable selecting the Vulkan frame-pacing strategy (`U13`).
pub const ENV_RX_VK_FRAME_PACING: &str = "RX_VK_FRAME_PACING";
/// Environment variable selecting the Apple MetalFX upscaling mode (`U13`).
pub const ENV_OOT_METALFX_MODE: &str = "OOT_METALFX_MODE";
/// Environment variable selecting the Apple MetalFX quality preset (`U13`).
pub const ENV_OOT_METALFX_QUALITY: &str = "OOT_METALFX_QUALITY";
/// Environment variable selecting the Apple MetalFX sharpening strength `0..=100` (`U13`).
pub const ENV_OOT_METALFX_SHARPNESS: &str = "OOT_METALFX_SHARPNESS";

/// All U13 upscaling and frame-pacing environment variables managed by launch config.
pub const MANAGED_UPSCALING_ENV_KEYS: [&str; 7] = [
    ENV_OOT_METALFX_MODE,
    ENV_OOT_METALFX_QUALITY,
    ENV_OOT_METALFX_SHARPNESS,
    ENV_RX_VK_FRAME_PACING,
    ENV_RX_VK_FSR_QUALITY,
    ENV_RX_VK_FSR_SHARPNESS,
    ENV_RX_VK_UPSCALE,
];

/// Launch-time resolution target.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum LaunchResolution {
    Native,
    Explicit {
        width: NonZeroU32,
        height: NonZeroU32,
    },
}

/// Launch-time frame rate cap.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum LaunchFrameCap {
    Fps30,
    Fps60,
}

impl LaunchFrameCap {
    /// Numeric FPS cap value.
    pub const fn fps(self) -> u32 {
        match self {
            Self::Fps30 => 30,
            Self::Fps60 => 60,
        }
    }
}

/// Launch-time upscaler mode (0..=2 tiers, provisional R10).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum LaunchUpscaler {
    Off,
    PlatformDefault,
    High,
}

/// Typed launch parameter emitted by [`RuntimeLaunchConfig`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum LaunchFlag {
    ResolutionNative,
    ResolutionExplicit {
        width: NonZeroU32,
        height: NonZeroU32,
    },
    FrameCap(LaunchFrameCap),
    UpscalerOff,
    UpscalerPlatformDefault,
    UpscalerHigh,
    BaseExtrasDisabled,
    BaseExtrasEnabled,
}

impl LaunchFlag {
    /// Formats a single deterministic flag string.
    pub fn as_arg(self) -> String {
        match self {
            Self::ResolutionNative => "--resolution=native".to_owned(),
            Self::ResolutionExplicit { width, height } => {
                format!("--resolution={}x{}", width.get(), height.get())
            }
            Self::FrameCap(cap) => format!("--fps-cap={}", cap.fps()),
            Self::UpscalerOff => "--upscaler=off".to_owned(),
            Self::UpscalerPlatformDefault => "--upscaler=platform-default".to_owned(),
            Self::UpscalerHigh => "--upscaler=high".to_owned(),
            Self::BaseExtrasDisabled => "--base-extras=off".to_owned(),
            Self::BaseExtrasEnabled => "--base-extras=on".to_owned(),
        }
    }
}

/// Validation error returned when building [`RuntimeLaunchConfig`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchConfigError {
    UnsupportedSchemaVersion(u32),
}

impl fmt::Display for LaunchConfigError {
    // Formats the schema mismatch error for display.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedSchemaVersion(version) => {
                write!(f, "unsupported settings schema version: {version}")
            }
        }
    }
}

impl std::error::Error for LaunchConfigError {}

/// Typed runtime launch parameters translated from validated [`Settings`].
///
/// Optional base extras are explicitly `false` by default.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RuntimeLaunchConfig {
    resolution: LaunchResolution,
    frame_cap: LaunchFrameCap,
    upscaler: LaunchUpscaler,
    base_extras: bool,
    upscaling_config: UpscalingConfig,
    button_prompts: ButtonPromptsMode,
    stereo_mode: StereoMode,
    sbs_video_swap: bool,
}

impl RuntimeLaunchConfig {
    /// Translates validated [`Settings`] into typed runtime launch parameters.
    ///
    /// Returns `UnsupportedSchemaVersion` if `settings.schema_version()` is not a
    /// supported schema version (`1` or `2`).
    pub fn from_settings(settings: &Settings) -> Result<Self, LaunchConfigError> {
        // Reject unknown schema versions before translating any individual field.
        if !matches!(
            settings.schema_version(),
            SETTINGS_SCHEMA_VERSION_V1 | SETTINGS_SCHEMA_VERSION
        ) {
            return Err(LaunchConfigError::UnsupportedSchemaVersion(
                settings.schema_version(),
            ));
        }

        let resolution = match settings.resolution() {
            Resolution::Native => LaunchResolution::Native,
            Resolution::Explicit { width, height } => LaunchResolution::Explicit { width, height },
        };

        let frame_cap = match settings.frame_cap() {
            FrameCap::Fps30 => LaunchFrameCap::Fps30,
            FrameCap::Fps60 => LaunchFrameCap::Fps60,
        };

        let upscaler = match settings.upscaler() {
            Upscaler::Off => LaunchUpscaler::Off,
            Upscaler::PlatformDefault => LaunchUpscaler::PlatformDefault,
            Upscaler::High => LaunchUpscaler::High,
        };

        Ok(Self {
            resolution,
            frame_cap,
            upscaler,
            base_extras: settings.extras_enabled(),
            upscaling_config: settings.upscaling_config(),
            button_prompts: settings.button_prompts(),
            stereo_mode: settings.stereo_mode(),
            sbs_video_swap: settings.sbs_video_swap(),
        })
    }

    /// Returns the controller button-prompt display mode (`Auto` by default).
    pub const fn button_prompts(self) -> ButtonPromptsMode {
        self.button_prompts
    }

    /// Overrides the controller button-prompt display mode on this launch config.
    pub const fn with_button_prompts(mut self, mode: ButtonPromptsMode) -> Self {
        self.button_prompts = mode;
        self
    }

    /// Returns the stereoscopic 3D SBS presentation mode (`Off` by default).
    pub const fn stereo_mode(self) -> StereoMode {
        self.stereo_mode
    }

    /// Overrides the stereoscopic 3D SBS presentation mode on this launch config.
    pub const fn with_stereo_mode(mut self, mode: StereoMode) -> Self {
        self.stereo_mode = mode;
        self
    }

    /// Returns whether automatic 2D/3D SBS video swapping is enabled (`true` by default).
    pub const fn sbs_video_swap(self) -> bool {
        self.sbs_video_swap
    }

    /// Overrides the automatic 2D/3D SBS video swap flag on this launch config.
    pub const fn with_sbs_video_swap(mut self, enabled: bool) -> Self {
        self.sbs_video_swap = enabled;
        self
    }

    /// Returns the resolved launch-time display resolution target.
    pub const fn resolution(self) -> LaunchResolution {
        self.resolution
    }

    /// Returns the resolved launch-time frame rate cap.
    pub const fn frame_cap(self) -> LaunchFrameCap {
        self.frame_cap
    }

    /// Returns the resolved launch-time upscaler mode.
    pub const fn upscaler(self) -> LaunchUpscaler {
        self.upscaler
    }

    /// Returns whether optional base extras are enabled (`false` by default).
    pub const fn base_extras(self) -> bool {
        self.base_extras
    }

    /// Returns the extended U13 upscaling and frame-pacing configuration.
    pub const fn upscaling_config(self) -> UpscalingConfig {
        self.upscaling_config
    }

    /// Returns the requested platform-native upscaler backend mode.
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

    /// Returns the requested presentation frame-pacing mode.
    pub const fn frame_pacing(self) -> FramePacingMode {
        self.upscaling_config.frame_pacing()
    }

    /// Computes `(env_set, env_remove)` for U13 FSR-Vulkan, MetalFX, and frame-pacing variables.
    ///
    /// Both returned vectors are sorted by key and strictly disjoint. When the base upscaler is
    /// `Off` or mode is `Auto`, all native upscaler variables are placed in `env_remove` so
    /// stale inherited or `relink_env.txt` entries never leak.
    pub fn upscaling_env_bindings(self) -> (Vec<(&'static str, String)>, Vec<&'static str>) {
        let mut set: Vec<(&'static str, String)> = Vec::new();
        let mut remove: Vec<&'static str> = Vec::new();

        let active_mode = match self.upscaler {
            LaunchUpscaler::Off => UpscalerMode::Auto,
            LaunchUpscaler::PlatformDefault | LaunchUpscaler::High => self.upscaling_config.mode(),
        };

        match active_mode {
            UpscalerMode::Auto => {
                remove.extend_from_slice(&[
                    ENV_RX_VK_UPSCALE,
                    ENV_RX_VK_FSR_QUALITY,
                    ENV_RX_VK_FSR_SHARPNESS,
                    ENV_OOT_METALFX_MODE,
                    ENV_OOT_METALFX_QUALITY,
                    ENV_OOT_METALFX_SHARPNESS,
                ]);
            }
            UpscalerMode::FsrVulkan => {
                set.push((ENV_RX_VK_UPSCALE, "fsr1".to_owned()));
                set.push((
                    ENV_RX_VK_FSR_QUALITY,
                    self.upscaling_config.quality().as_env_str().to_owned(),
                ));
                set.push((
                    ENV_RX_VK_FSR_SHARPNESS,
                    self.upscaling_config.sharpness().to_string(),
                ));
                remove.extend_from_slice(&[
                    ENV_OOT_METALFX_MODE,
                    ENV_OOT_METALFX_QUALITY,
                    ENV_OOT_METALFX_SHARPNESS,
                ]);
            }
            UpscalerMode::MetalFxSpatial => {
                set.push((ENV_OOT_METALFX_MODE, "spatial".to_owned()));
                set.push((
                    ENV_OOT_METALFX_QUALITY,
                    self.upscaling_config.quality().as_env_str().to_owned(),
                ));
                set.push((
                    ENV_OOT_METALFX_SHARPNESS,
                    self.upscaling_config.sharpness().to_string(),
                ));
                remove.extend_from_slice(&[
                    ENV_RX_VK_UPSCALE,
                    ENV_RX_VK_FSR_QUALITY,
                    ENV_RX_VK_FSR_SHARPNESS,
                ]);
            }
            UpscalerMode::MetalFxTemporal => {
                set.push((ENV_OOT_METALFX_MODE, "temporal".to_owned()));
                set.push((
                    ENV_OOT_METALFX_QUALITY,
                    self.upscaling_config.quality().as_env_str().to_owned(),
                ));
                set.push((
                    ENV_OOT_METALFX_SHARPNESS,
                    self.upscaling_config.sharpness().to_string(),
                ));
                remove.extend_from_slice(&[
                    ENV_RX_VK_UPSCALE,
                    ENV_RX_VK_FSR_QUALITY,
                    ENV_RX_VK_FSR_SHARPNESS,
                ]);
            }
        }

        match self.upscaling_config.frame_pacing() {
            FramePacingMode::Auto => remove.push(ENV_RX_VK_FRAME_PACING),
            mode @ (FramePacingMode::LowLatency | FramePacingMode::Smooth) => {
                set.push((ENV_RX_VK_FRAME_PACING, mode.as_env_str().to_owned()));
            }
        }

        set.sort_by(|a, b| a.0.cmp(b.0));
        remove.sort_unstable();
        (set, remove)
    }

    /// Returns the deterministic ordered array of typed launch flags.
    pub const fn flags(self) -> [LaunchFlag; 4] {
        let resolution_flag = match self.resolution {
            LaunchResolution::Native => LaunchFlag::ResolutionNative,
            LaunchResolution::Explicit { width, height } => {
                LaunchFlag::ResolutionExplicit { width, height }
            }
        };
        let upscaler_flag = match self.upscaler {
            LaunchUpscaler::Off => LaunchFlag::UpscalerOff,
            LaunchUpscaler::PlatformDefault => LaunchFlag::UpscalerPlatformDefault,
            LaunchUpscaler::High => LaunchFlag::UpscalerHigh,
        };
        let extras_flag = if self.base_extras {
            LaunchFlag::BaseExtrasEnabled
        } else {
            LaunchFlag::BaseExtrasDisabled
        };

        [
            resolution_flag,
            LaunchFlag::FrameCap(self.frame_cap),
            upscaler_flag,
            extras_flag,
        ]
    }

    /// Returns deterministic CLI-style launch arguments in fixed order.
    ///
    /// These flags are a display and test form only. The pinned runtime takes
    /// any unknown argv token as its image path, so they must never reach
    /// process argv; use [`crate::relink_invocation::RuntimeInvocation`].
    pub fn to_args(self) -> Vec<String> {
        self.flags().into_iter().map(LaunchFlag::as_arg).collect()
    }
}

impl Default for RuntimeLaunchConfig {
    // Mirrors `Settings::default()`: native resolution, 60 FPS cap, upscaler off, extras disabled.
    fn default() -> Self {
        Self {
            resolution: LaunchResolution::Native,
            frame_cap: LaunchFrameCap::Fps60,
            upscaler: LaunchUpscaler::Off,
            base_extras: false,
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

    #[test]
    fn default_settings_produce_native_sixty_fps_off_upscaler_and_extras_disabled() {
        let settings = Settings::default();
        let config = RuntimeLaunchConfig::from_settings(&settings).unwrap();
        assert_eq!(config, RuntimeLaunchConfig::default());
        assert_eq!(config.resolution(), LaunchResolution::Native);
        assert_eq!(config.frame_cap(), LaunchFrameCap::Fps60);
        assert_eq!(config.frame_cap().fps(), 60);
        assert_eq!(config.upscaler(), LaunchUpscaler::Off);
        assert!(!config.base_extras());
        assert_eq!(config.upscaling_config(), UpscalingConfig::default());
        assert_eq!(
            config.flags(),
            [
                LaunchFlag::ResolutionNative,
                LaunchFlag::FrameCap(LaunchFrameCap::Fps60),
                LaunchFlag::UpscalerOff,
                LaunchFlag::BaseExtrasDisabled,
            ]
        );
        assert_eq!(
            config.to_args(),
            vec![
                "--resolution=native",
                "--fps-cap=60",
                "--upscaler=off",
                "--base-extras=off",
            ]
        );
        let (set, remove) = config.upscaling_env_bindings();
        assert!(set.is_empty());
        assert_eq!(remove, MANAGED_UPSCALING_ENV_KEYS);
    }

    #[test]
    fn explicit_settings_translate_deterministically() {
        let settings = Settings::new(
            SETTINGS_SCHEMA_VERSION,
            Resolution::Explicit {
                width: NonZeroU32::new(1920).unwrap(),
                height: NonZeroU32::new(1080).unwrap(),
            },
            FrameCap::Fps30,
            Upscaler::PlatformDefault,
            true,
        )
        .unwrap();

        let config = RuntimeLaunchConfig::from_settings(&settings).unwrap();
        assert_eq!(
            config.resolution(),
            LaunchResolution::Explicit {
                width: NonZeroU32::new(1920).unwrap(),
                height: NonZeroU32::new(1080).unwrap(),
            }
        );
        assert_eq!(config.frame_cap(), LaunchFrameCap::Fps30);
        assert_eq!(config.frame_cap().fps(), 30);
        assert_eq!(config.upscaler(), LaunchUpscaler::PlatformDefault);
        assert!(config.base_extras());
        assert_eq!(
            config.flags(),
            [
                LaunchFlag::ResolutionExplicit {
                    width: NonZeroU32::new(1920).unwrap(),
                    height: NonZeroU32::new(1080).unwrap(),
                },
                LaunchFlag::FrameCap(LaunchFrameCap::Fps30),
                LaunchFlag::UpscalerPlatformDefault,
                LaunchFlag::BaseExtrasEnabled,
            ]
        );
        assert_eq!(
            config.to_args(),
            vec![
                "--resolution=1920x1080",
                "--fps-cap=30",
                "--upscaler=platform-default",
                "--base-extras=on",
            ]
        );
    }

    #[test]
    fn flag_order_and_output_are_deterministic_across_repeated_calls() {
        let settings = Settings::new(
            SETTINGS_SCHEMA_VERSION,
            Resolution::Explicit {
                width: NonZeroU32::new(1280).unwrap(),
                height: NonZeroU32::new(800).unwrap(),
            },
            FrameCap::Fps60,
            Upscaler::Off,
            false,
        )
        .unwrap();

        let first = RuntimeLaunchConfig::from_settings(&settings).unwrap();
        let second = RuntimeLaunchConfig::from_settings(&settings).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.flags(), second.flags());
        assert_eq!(first.to_args(), second.to_args());
    }

    #[test]
    fn fsr_vulkan_and_metalfx_env_bindings_are_disjoint_and_scrub_inactive_keys() {
        let fsr = Settings::new(
            SETTINGS_SCHEMA_VERSION,
            Resolution::Native,
            FrameCap::Fps60,
            Upscaler::PlatformDefault,
            false,
        )
        .unwrap()
        .with_upscaling_config(
            UpscalingConfig::new(
                UpscalerMode::FsrVulkan,
                UpscalerQuality::Balanced,
                75,
                FramePacingMode::LowLatency,
            )
            .unwrap(),
        );
        let fsr_cfg = RuntimeLaunchConfig::from_settings(&fsr).unwrap();
        let (set, remove) = fsr_cfg.upscaling_env_bindings();
        assert_eq!(
            set,
            vec![
                (ENV_RX_VK_FRAME_PACING, "low_latency".to_owned()),
                (ENV_RX_VK_FSR_QUALITY, "balanced".to_owned()),
                (ENV_RX_VK_FSR_SHARPNESS, "75".to_owned()),
                (ENV_RX_VK_UPSCALE, "fsr1".to_owned()),
            ]
        );
        assert_eq!(
            remove,
            vec![
                ENV_OOT_METALFX_MODE,
                ENV_OOT_METALFX_QUALITY,
                ENV_OOT_METALFX_SHARPNESS,
            ]
        );

        let metalfx = Settings::new(
            SETTINGS_SCHEMA_VERSION,
            Resolution::Native,
            FrameCap::Fps60,
            Upscaler::High,
            false,
        )
        .unwrap()
        .with_upscaling_config(
            UpscalingConfig::new(
                UpscalerMode::MetalFxTemporal,
                UpscalerQuality::UltraQuality,
                30,
                FramePacingMode::Smooth,
            )
            .unwrap(),
        );
        let metalfx_cfg = RuntimeLaunchConfig::from_settings(&metalfx).unwrap();
        let (set, remove) = metalfx_cfg.upscaling_env_bindings();
        assert_eq!(
            set,
            vec![
                (ENV_OOT_METALFX_MODE, "temporal".to_owned()),
                (ENV_OOT_METALFX_QUALITY, "ultra_quality".to_owned()),
                (ENV_OOT_METALFX_SHARPNESS, "30".to_owned()),
                (ENV_RX_VK_FRAME_PACING, "smooth".to_owned()),
            ]
        );
        assert_eq!(
            remove,
            vec![
                ENV_RX_VK_FSR_QUALITY,
                ENV_RX_VK_FSR_SHARPNESS,
                ENV_RX_VK_UPSCALE,
            ]
        );
    }
}
