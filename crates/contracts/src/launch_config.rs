//! Pure runtime launch configuration derived from validated [`Settings`].
//!
//! This module translates in-memory launcher settings into typed launch
//! parameters and deterministic CLI-style flags without performing any process
//! spawning, filesystem access, or platform probing.

use std::fmt;
use std::num::NonZeroU32;

use crate::settings::SETTINGS_SCHEMA_VERSION;
use crate::{FrameCap, Resolution, Settings, Upscaler};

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
}

impl RuntimeLaunchConfig {
    /// Translates validated [`Settings`] into typed runtime launch parameters.
    ///
    /// Returns `UnsupportedSchemaVersion` if `settings.schema_version()` does not
    /// match `SETTINGS_SCHEMA_VERSION`.
    pub fn from_settings(settings: &Settings) -> Result<Self, LaunchConfigError> {
        // Reject unknown schema versions before translating any individual field.
        if settings.schema_version() != SETTINGS_SCHEMA_VERSION {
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
        })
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
}
