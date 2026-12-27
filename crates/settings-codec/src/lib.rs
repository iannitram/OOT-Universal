//! Bounded JSON settings codec and platform-specific atomic settings stores.
//!
//! ## Remaining / Implementation Guide (`U02`, `U13`, `M8`, `M13`, `R29`)
//! - **Implemented today:** Schema v2 JSON codec (`encode`/`decode` with seamless v1 -> v2
//!   migration, 4 KiB ceiling, `deny_unknown_fields`, U13 `upscaling_config` validation) and
//!   atomic symlink-safe stores for Linux (`xdg_store`), Windows (`windows_store`), macOS
//!   (`macos_store`), and Android (`android_store`).
//! - **Missing:**
//!   1. **Controller mapping (`M8`, `R29`) schema evolution:** Extend `SettingsDocument` when
//!      `oot-contracts` adds per-device controller mapping overrides, keeping
//!      `MAX_SETTINGS_BYTES` bounded and unknown fields rejected.
//! - **Invariants to preserve:** Atomic write-and-rename, symlink/reparse-point refusal on
//!   parent directories, bounded reads (`MAX_SETTINGS_BYTES`), and `M10` host-path redaction.

use oot_contracts::{
    ButtonPromptsMode, FrameCap, FramePacingMode, Resolution, Settings, SettingsError, Upscaler,
    UpscalerMode, UpscalerQuality, UpscalingConfig, SETTINGS_SCHEMA_VERSION,
    SETTINGS_SCHEMA_VERSION_V1,
};
use serde::{Deserialize, Serialize};
use std::{fmt, num::NonZeroU32};

pub mod android_path;
pub mod android_store;
pub mod file;
pub mod macos_path;
pub mod macos_store;
#[cfg(windows)]
pub mod windows_path;
#[cfg(windows)]
pub mod windows_store;
#[cfg(target_os = "linux")]
pub mod xdg_path;
#[cfg(target_os = "linux")]
pub mod xdg_store;

/// Maximum accepted encoded settings size, in bytes.
pub const MAX_SETTINGS_BYTES: usize = 4096;

/// Failure returned when settings cannot be represented or decoded.
#[derive(Debug)]
pub enum CodecError {
    TooLarge { actual: usize, maximum: usize },
    Json(serde_json::Error),
    Settings(SettingsError),
    ZeroResolutionDimension,
    UnsupportedFrameCap(u32),
    InvalidPath(&'static str),
}

impl fmt::Display for CodecError {
    // Formats a plain-language settings codec or schema error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { actual, maximum } => {
                write!(f, "settings JSON is {actual} bytes; maximum is {maximum}")
            }
            Self::Json(error) => write!(f, "invalid settings JSON: {error}"),
            Self::Settings(error) => error.fmt(f),
            Self::ZeroResolutionDimension => {
                f.write_str("explicit resolution requires nonzero dimensions")
            }
            Self::UnsupportedFrameCap(cap) => write!(f, "unsupported settings frame cap: {cap}"),
            Self::InvalidPath(reason) => write!(f, "invalid settings path: {reason}"),
        }
    }
}

impl std::error::Error for CodecError {
    // Returns the underlying serde_json or settings validation error when present.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Json(error) => Some(error),
            Self::Settings(error) => Some(error),
            _ => None,
        }
    }
}

impl From<serde_json::Error> for CodecError {
    // Wraps a JSON parse or serialization failure as `CodecError::Json`.
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsDocument {
    schema_version: u32,
    resolution: ResolutionDocument,
    frame_cap: u32,
    upscaler: UpscalerDocument,
    extras_enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    upscaling_config: Option<UpscalingConfigDocument>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    button_prompts: Option<ButtonPromptsModeDocument>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ButtonPromptsModeDocument {
    Auto,
    Nintendo,
    Xbox,
    PlayStation,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum ResolutionDocument {
    Native,
    Explicit { width: u32, height: u32 },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum UpscalerDocument {
    Off,
    PlatformDefault,
    High,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UpscalingConfigDocument {
    mode: UpscalerModeDocument,
    quality: UpscalerQualityDocument,
    sharpness: u8,
    frame_pacing: FramePacingModeDocument,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum UpscalerModeDocument {
    Auto,
    FsrVulkan,
    MetalFxSpatial,
    MetalFxTemporal,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum UpscalerQualityDocument {
    UltraQuality,
    Quality,
    Balanced,
    Performance,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FramePacingModeDocument {
    Auto,
    LowLatency,
    Smooth,
}

/// Encodes every setting explicitly to a bounded JSON byte vector (schema v2).
pub fn encode(settings: &Settings) -> Result<Vec<u8>, CodecError> {
    let resolution = match settings.resolution() {
        Resolution::Native => ResolutionDocument::Native,
        Resolution::Explicit { width, height } => ResolutionDocument::Explicit {
            width: width.get(),
            height: height.get(),
        },
    };
    let upscaling = settings.upscaling_config();
    let document = SettingsDocument {
        schema_version: settings.schema_version(),
        resolution,
        frame_cap: settings.frame_cap().fps(),
        upscaler: match settings.upscaler() {
            Upscaler::Off => UpscalerDocument::Off,
            Upscaler::PlatformDefault => UpscalerDocument::PlatformDefault,
            Upscaler::High => UpscalerDocument::High,
        },
        extras_enabled: settings.extras_enabled(),
        upscaling_config: Some(UpscalingConfigDocument {
            mode: match upscaling.mode() {
                UpscalerMode::Auto => UpscalerModeDocument::Auto,
                UpscalerMode::FsrVulkan => UpscalerModeDocument::FsrVulkan,
                UpscalerMode::MetalFxSpatial => UpscalerModeDocument::MetalFxSpatial,
                UpscalerMode::MetalFxTemporal => UpscalerModeDocument::MetalFxTemporal,
            },
            quality: match upscaling.quality() {
                UpscalerQuality::UltraQuality => UpscalerQualityDocument::UltraQuality,
                UpscalerQuality::Quality => UpscalerQualityDocument::Quality,
                UpscalerQuality::Balanced => UpscalerQualityDocument::Balanced,
                UpscalerQuality::Performance => UpscalerQualityDocument::Performance,
            },
            sharpness: upscaling.sharpness(),
            frame_pacing: match upscaling.frame_pacing() {
                FramePacingMode::Auto => FramePacingModeDocument::Auto,
                FramePacingMode::LowLatency => FramePacingModeDocument::LowLatency,
                FramePacingMode::Smooth => FramePacingModeDocument::Smooth,
            },
        }),
        button_prompts: match settings.button_prompts() {
            ButtonPromptsMode::Auto => None,
            ButtonPromptsMode::Nintendo => Some(ButtonPromptsModeDocument::Nintendo),
            ButtonPromptsMode::Xbox => Some(ButtonPromptsModeDocument::Xbox),
            ButtonPromptsMode::PlayStation => Some(ButtonPromptsModeDocument::PlayStation),
        },
    };
    let bytes = serde_json::to_vec(&document)?;
    // Enforce the encoded size ceiling so persisted files remain bounded.
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(CodecError::TooLarge {
            actual: bytes.len(),
            maximum: MAX_SETTINGS_BYTES,
        });
    }
    Ok(bytes)
}

/// Decodes bounded JSON into the dependency-free in-memory settings contract.
///
/// Accepts both schema v1 (seamlessly migrating to v2 with default [`UpscalingConfig`])
/// and schema v2, rejecting unknown fields, unsupported versions, and out-of-range values.
pub fn decode(bytes: &[u8]) -> Result<Settings, CodecError> {
    // Reject oversized buffers before invoking the JSON parser.
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(CodecError::TooLarge {
            actual: bytes.len(),
            maximum: MAX_SETTINGS_BYTES,
        });
    }
    let document: SettingsDocument = serde_json::from_slice(bytes)?;
    if !matches!(
        document.schema_version,
        SETTINGS_SCHEMA_VERSION_V1 | SETTINGS_SCHEMA_VERSION
    ) {
        return Err(CodecError::Settings(
            SettingsError::UnsupportedSchemaVersion(document.schema_version),
        ));
    }
    let resolution = match document.resolution {
        ResolutionDocument::Native => Resolution::Native,
        ResolutionDocument::Explicit { width, height } => Resolution::Explicit {
            width: NonZeroU32::new(width).ok_or(CodecError::ZeroResolutionDimension)?,
            height: NonZeroU32::new(height).ok_or(CodecError::ZeroResolutionDimension)?,
        },
    };
    let frame_cap = match document.frame_cap {
        30 => FrameCap::Fps30,
        60 => FrameCap::Fps60,
        cap => return Err(CodecError::UnsupportedFrameCap(cap)),
    };
    let upscaler = match document.upscaler {
        UpscalerDocument::Off => Upscaler::Off,
        UpscalerDocument::PlatformDefault => Upscaler::PlatformDefault,
        UpscalerDocument::High => Upscaler::High,
    };

    let upscaling_config = match (document.schema_version, document.upscaling_config) {
        (SETTINGS_SCHEMA_VERSION_V1, None) => UpscalingConfig::default(),
        (SETTINGS_SCHEMA_VERSION_V1, Some(_)) => {
            // Schema v1 documents must not carry v2-only fields.
            return Err(CodecError::Settings(
                SettingsError::UnsupportedSchemaVersion(SETTINGS_SCHEMA_VERSION_V1),
            ));
        }
        (SETTINGS_SCHEMA_VERSION, None) => UpscalingConfig::default(),
        (SETTINGS_SCHEMA_VERSION, Some(doc)) => {
            let mode = match doc.mode {
                UpscalerModeDocument::Auto => UpscalerMode::Auto,
                UpscalerModeDocument::FsrVulkan => UpscalerMode::FsrVulkan,
                UpscalerModeDocument::MetalFxSpatial => UpscalerMode::MetalFxSpatial,
                UpscalerModeDocument::MetalFxTemporal => UpscalerMode::MetalFxTemporal,
            };
            let quality = match doc.quality {
                UpscalerQualityDocument::UltraQuality => UpscalerQuality::UltraQuality,
                UpscalerQualityDocument::Quality => UpscalerQuality::Quality,
                UpscalerQualityDocument::Balanced => UpscalerQuality::Balanced,
                UpscalerQualityDocument::Performance => UpscalerQuality::Performance,
            };
            let frame_pacing = match doc.frame_pacing {
                FramePacingModeDocument::Auto => FramePacingMode::Auto,
                FramePacingModeDocument::LowLatency => FramePacingMode::LowLatency,
                FramePacingModeDocument::Smooth => FramePacingMode::Smooth,
            };
            UpscalingConfig::new(mode, quality, doc.sharpness, frame_pacing)
                .map_err(CodecError::Settings)?
        }
        (other, _) => {
            return Err(CodecError::Settings(
                SettingsError::UnsupportedSchemaVersion(other),
            ));
        }
    };

    let base = Settings::new(
        document.schema_version,
        resolution,
        frame_cap,
        upscaler,
        document.extras_enabled,
    )
    .map_err(CodecError::Settings)?;
    let button_prompts = match document.button_prompts {
        None | Some(ButtonPromptsModeDocument::Auto) => ButtonPromptsMode::Auto,
        Some(ButtonPromptsModeDocument::Nintendo) => ButtonPromptsMode::Nintendo,
        Some(ButtonPromptsModeDocument::Xbox) => ButtonPromptsMode::Xbox,
        Some(ButtonPromptsModeDocument::PlayStation) => ButtonPromptsMode::PlayStation,
    };
    Ok(base
        .with_upscaling_config(upscaling_config)
        .with_button_prompts(button_prompts))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(
        resolution: Resolution,
        cap: FrameCap,
        upscaler: Upscaler,
        extras: bool,
    ) -> Settings {
        Settings::new(SETTINGS_SCHEMA_VERSION, resolution, cap, upscaler, extras).unwrap()
    }

    #[test]
    fn default_values_are_all_stored_and_round_trip() {
        let defaults = Settings::default();
        let encoded = encode(&defaults).unwrap();
        let text = std::str::from_utf8(&encoded).unwrap();
        assert!(text.contains("\"schema_version\":2"));
        assert!(text.contains("\"resolution\":{\"kind\":\"native\"}"));
        assert!(text.contains("\"frame_cap\":60"));
        assert!(text.contains("\"upscaler\":\"off\""));
        assert!(text.contains("\"extras_enabled\":false"));
        assert!(text.contains("\"upscaling_config\":{"));
        assert_eq!(decode(&encoded).unwrap(), defaults);
    }

    #[test]
    fn round_trips_explicit_dimensions_both_caps_and_upscaler() {
        for cap in [FrameCap::Fps30, FrameCap::Fps60] {
            for upscaler in [Upscaler::Off, Upscaler::PlatformDefault, Upscaler::High] {
                let value = settings(
                    Resolution::Explicit {
                        width: NonZeroU32::new(u32::MAX).unwrap(),
                        height: NonZeroU32::new(720).unwrap(),
                    },
                    cap,
                    upscaler,
                    true,
                );
                assert_eq!(decode(&encode(&value).unwrap()).unwrap(), value);
            }
        }
    }

    #[test]
    fn migrates_legacy_schema_v1_to_v2_with_default_upscaling_config() {
        let legacy_v1 = br#"{"schema_version":1,"resolution":{"kind":"explicit","width":1280,"height":800},"frame_cap":30,"upscaler":"platform_default","extras_enabled":true}"#;
        let decoded = decode(legacy_v1).unwrap();
        assert_eq!(decoded.schema_version(), SETTINGS_SCHEMA_VERSION);
        assert_eq!(
            decoded.resolution(),
            Resolution::Explicit {
                width: NonZeroU32::new(1280).unwrap(),
                height: NonZeroU32::new(800).unwrap(),
            }
        );
        assert_eq!(decoded.frame_cap(), FrameCap::Fps30);
        assert_eq!(decoded.upscaler(), Upscaler::PlatformDefault);
        assert!(decoded.extras_enabled());
        assert_eq!(decoded.upscaling_config(), UpscalingConfig::default());
    }

    #[test]
    fn round_trips_v2_upscaling_config_modes_qualities_and_frame_pacing() {
        let cases = [
            (
                UpscalerMode::FsrVulkan,
                UpscalerQuality::UltraQuality,
                0,
                FramePacingMode::LowLatency,
            ),
            (
                UpscalerMode::MetalFxSpatial,
                UpscalerQuality::Balanced,
                55,
                FramePacingMode::Smooth,
            ),
            (
                UpscalerMode::MetalFxTemporal,
                UpscalerQuality::Performance,
                100,
                FramePacingMode::Auto,
            ),
        ];
        for (mode, quality, sharpness, pacing) in cases {
            let value = settings(Resolution::Native, FrameCap::Fps60, Upscaler::High, false)
                .with_upscaling_config(
                    UpscalingConfig::new(mode, quality, sharpness, pacing).unwrap(),
                );
            let encoded = encode(&value).unwrap();
            assert_eq!(decode(&encoded).unwrap(), value);
        }
    }

    #[test]
    fn distinguishes_version_and_size_errors() {
        let unsupported = br#"{"schema_version":3,"resolution":{"kind":"native"},"frame_cap":60,"upscaler":"off","extras_enabled":false}"#;
        assert!(matches!(
            decode(unsupported),
            Err(CodecError::Settings(
                SettingsError::UnsupportedSchemaVersion(3)
            ))
        ));
        let mut maximum = encode(&Settings::default()).unwrap();
        maximum.resize(MAX_SETTINGS_BYTES, b' ');
        assert_eq!(decode(&maximum).unwrap(), Settings::default());
    }

    #[test]
    fn round_trips_button_prompts_modes_and_omits_auto_default() {
        let auto_bytes = encode(&Settings::default()).unwrap();
        let auto_text = std::str::from_utf8(&auto_bytes).unwrap();
        assert!(!auto_text.contains("button_prompts"));
        assert_eq!(
            decode(&auto_bytes).unwrap().button_prompts(),
            ButtonPromptsMode::Auto
        );

        let explicit_auto = br#"{"schema_version":2,"resolution":{"kind":"native"},"frame_cap":60,"upscaler":"off","extras_enabled":false,"button_prompts":"auto"}"#;
        assert_eq!(
            decode(explicit_auto).unwrap().button_prompts(),
            ButtonPromptsMode::Auto
        );

        for mode in [
            ButtonPromptsMode::Nintendo,
            ButtonPromptsMode::Xbox,
            ButtonPromptsMode::PlayStation,
        ] {
            let value = Settings::default().with_button_prompts(mode);
            let encoded = encode(&value).unwrap();
            assert_eq!(decode(&encoded).unwrap(), value);
        }
    }

    #[test]
    fn rejects_out_of_range_sharpness() {
        let bad_sharpness = br#"{"schema_version":2,"resolution":{"kind":"native"},"frame_cap":60,"upscaler":"high","extras_enabled":false,"upscaling_config":{"mode":"fsr_vulkan","quality":"quality","sharpness":101,"frame_pacing":"auto"}}"#;
        assert!(matches!(
            decode(bad_sharpness),
            Err(CodecError::Settings(SettingsError::SharpnessOutOfRange(
                101
            )))
        ));
    }

    #[test]
    fn rejects_oversized_input() {
        let input = vec![b' '; MAX_SETTINGS_BYTES + 1];
        assert!(matches!(decode(&input), Err(CodecError::TooLarge { .. })));
    }

    #[test]
    fn rejects_invalid_versions_values_unknown_fields_and_malformed_json() {
        for input in [
            br#"{"schema_version":3,"resolution":{"kind":"native"},"frame_cap":60,"upscaler":"off","extras_enabled":false}"#.as_slice(),
            br#"{"schema_version":0,"resolution":{"kind":"native"},"frame_cap":60,"upscaler":"off","extras_enabled":false}"#,
            br#"{"schema_version":1,"resolution":{"kind":"explicit","width":0,"height":10},"frame_cap":60,"upscaler":"off","extras_enabled":false}"#,
            br#"{"schema_version":1,"resolution":{"kind":"native"},"frame_cap":24,"upscaler":"off","extras_enabled":false}"#,
            br#"{"schema_version":1,"resolution":{"kind":"native"},"frame_cap":60,"upscaler":"future","extras_enabled":false}"#,
            br#"{"schema_version":1,"resolution":{"kind":"native"},"frame_cap":60,"upscaler":"off","extras_enabled":false,"future":true}"#,
            br#"{"schema_version":2,"resolution":{"kind":"native"},"frame_cap":60,"upscaler":"off","extras_enabled":false,"upscaling_config":{"mode":"fsr_vulkan","quality":"quality","sharpness":50,"frame_pacing":"auto","extra":1}}"#,
            br#"{"schema_version":1,"resolution":{"kind":"native"},"frame_cap":60,"upscaler":"off","extras_enabled":false,"upscaling_config":{"mode":"auto","quality":"quality","sharpness":50,"frame_pacing":"auto"}}"#,
            b"{",
        ] {
            assert!(
                decode(input).is_err(),
                "accepted {}",
                String::from_utf8_lossy(input)
            );
        }
    }
}
