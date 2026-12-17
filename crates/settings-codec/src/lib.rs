//! Bounded JSON settings codec and platform-specific atomic settings stores.
//!
//! ## Remaining / Implementation Guide (`U02`, `U13`, `M8`, `M13`, `M17`, `R29`)
//! - **Implemented today:** Schema v1 JSON codec (`encode`/`decode`, 4 KiB ceiling,
//!   `deny_unknown_fields`) and atomic symlink-safe stores for Linux (`xdg_store`), Windows
//!   (`windows_store`), macOS (`macos_store`), and Android (`android_store`).
//! - **Missing:**
//!   1. **iOS / iPadOS settings store (`M17`, `U02`):** Add `ios_path` and `ios_store`
//!      targeting the iOS app sandbox (`Library/Application Support/OOT-Universal/settings.json`
//!      or `AppGroup` shared container URL provided by the UIKit/SwiftUI host) with
//!      symlink-safe ancestor validation and atomic writes matching `macos_store`.
//!   2. **Upscaling (`U13`, `M13`) & controller mapping (`M8`, `R29`) schema evolution:**
//!      Extend `SettingsDocument` (and add v1 -> v2 migration in `decode`) when `oot-contracts`
//!      adds FSR-Vulkan / MetalFX quality/sharpness fields and per-device controller mapping
//!      overrides, keeping `MAX_SETTINGS_BYTES` bounded and unknown fields rejected.
//! - **Invariants to preserve:** Atomic write-and-rename, symlink/reparse-point refusal on
//!   parent directories, bounded reads (`MAX_SETTINGS_BYTES`), and `M10` host-path redaction.

use oot_contracts::{FrameCap, Resolution, Settings, SettingsError, Upscaler};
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

/// Encodes every setting explicitly to a bounded JSON byte vector.
pub fn encode(settings: &Settings) -> Result<Vec<u8>, CodecError> {
    let resolution = match settings.resolution() {
        Resolution::Native => ResolutionDocument::Native,
        Resolution::Explicit { width, height } => ResolutionDocument::Explicit {
            width: width.get(),
            height: height.get(),
        },
    };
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
pub fn decode(bytes: &[u8]) -> Result<Settings, CodecError> {
    // Reject oversized buffers before invoking the JSON parser.
    if bytes.len() > MAX_SETTINGS_BYTES {
        return Err(CodecError::TooLarge {
            actual: bytes.len(),
            maximum: MAX_SETTINGS_BYTES,
        });
    }
    let document: SettingsDocument = serde_json::from_slice(bytes)?;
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
    Settings::new(
        document.schema_version,
        resolution,
        frame_cap,
        upscaler,
        document.extras_enabled,
    )
    .map_err(CodecError::Settings)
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
        Settings::new(1, resolution, cap, upscaler, extras).unwrap()
    }

    #[test]
    fn default_values_are_all_stored_and_round_trip() {
        let defaults = Settings::default();
        let encoded = encode(&defaults).unwrap();
        let text = std::str::from_utf8(&encoded).unwrap();
        assert!(text.contains("\"resolution\":{\"kind\":\"native\"}"));
        assert!(text.contains("\"frame_cap\":60"));
        assert!(text.contains("\"upscaler\":\"off\""));
        assert!(text.contains("\"extras_enabled\":false"));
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
    fn distinguishes_version_and_size_errors() {
        let unsupported = br#"{"schema_version":2,"resolution":{"kind":"native"},"frame_cap":60,"upscaler":"off","extras_enabled":false}"#;
        assert!(matches!(
            decode(unsupported),
            Err(CodecError::Settings(
                SettingsError::UnsupportedSchemaVersion(2)
            ))
        ));
        let mut maximum = encode(&Settings::default()).unwrap();
        maximum.resize(MAX_SETTINGS_BYTES, b' ');
        assert_eq!(decode(&maximum).unwrap(), Settings::default());
    }

    #[test]
    fn rejects_oversized_input() {
        let input = vec![b' '; MAX_SETTINGS_BYTES + 1];
        assert!(matches!(decode(&input), Err(CodecError::TooLarge { .. })));
    }

    #[test]
    fn rejects_invalid_versions_values_unknown_fields_and_malformed_json() {
        for input in [
            br#"{"schema_version":2,"resolution":{"kind":"native"},"frame_cap":60,"upscaler":"off","extras_enabled":false}"#.as_slice(),
            br#"{"schema_version":1,"resolution":{"kind":"explicit","width":0,"height":10},"frame_cap":60,"upscaler":"off","extras_enabled":false}"#,
            br#"{"schema_version":1,"resolution":{"kind":"native"},"frame_cap":24,"upscaler":"off","extras_enabled":false}"#,
            br#"{"schema_version":1,"resolution":{"kind":"native"},"frame_cap":60,"upscaler":"future","extras_enabled":false}"#,
            br#"{"schema_version":1,"resolution":{"kind":"native"},"frame_cap":60,"upscaler":"off","extras_enabled":false,"future":true}"#,
            b"{",
        ] {
            assert!(decode(input).is_err(), "accepted {}", String::from_utf8_lossy(input));
        }
    }
}
