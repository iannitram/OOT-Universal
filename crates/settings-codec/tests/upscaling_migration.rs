use std::fs;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use oot_contracts::{
    FrameCap, FramePacingMode, Resolution, Settings, SettingsError, Upscaler, UpscalerMode,
    UpscalerQuality, UpscalingConfig, SETTINGS_SCHEMA_VERSION,
};
use oot_settings_codec::{decode, encode, file, CodecError, MAX_SETTINGS_BYTES};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "oot-codec-u13-{label}-{}-{nanos}-{n}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn atomic_file_migrates_legacy_v1_json_and_persists_v2_upscaling_config() {
    let dir = temp_dir("v1-to-v2");
    let path = dir.join("settings.json");

    let legacy_v1 = br#"{"schema_version":1,"resolution":{"kind":"explicit","width":1920,"height":1080},"frame_cap":60,"upscaler":"platform_default","extras_enabled":false}"#;
    fs::write(&path, legacy_v1).unwrap();

    let migrated = file::read(&path).unwrap();
    assert_eq!(migrated.schema_version(), SETTINGS_SCHEMA_VERSION);
    assert_eq!(
        migrated.resolution(),
        Resolution::Explicit {
            width: NonZeroU32::new(1920).unwrap(),
            height: NonZeroU32::new(1080).unwrap(),
        }
    );
    assert_eq!(migrated.upscaler(), Upscaler::PlatformDefault);
    assert_eq!(migrated.upscaling_config(), UpscalingConfig::default());

    let updated = migrated.with_upscaling_config(
        UpscalingConfig::new(
            UpscalerMode::FsrVulkan,
            UpscalerQuality::Balanced,
            65,
            FramePacingMode::LowLatency,
        )
        .unwrap(),
    );
    file::write_atomic(&path, &updated).unwrap();

    let reloaded = file::read(&path).unwrap();
    assert_eq!(reloaded, updated);
    let raw = fs::read(&path).unwrap();
    assert!(raw.len() <= MAX_SETTINGS_BYTES);
    let text = std::str::from_utf8(&raw).unwrap();
    assert!(text.contains("\"schema_version\":2"));
    assert!(text.contains("\"mode\":\"fsr_vulkan\""));
    assert!(text.contains("\"sharpness\":65"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_unknown_fields_and_invalid_sharpness_while_preserving_size_cap() {
    let bad_sharpness = br#"{"schema_version":2,"resolution":{"kind":"native"},"frame_cap":30,"upscaler":"high","extras_enabled":false,"upscaling_config":{"mode":"metalfx_spatial","quality":"quality","sharpness":120,"frame_pacing":"smooth"}}"#;
    // Note: serde uses snake_case `metal_fx_spatial`, so test valid enum name with bad sharpness too.
    assert!(decode(bad_sharpness).is_err());

    let bad_sharpness_valid_mode = br#"{"schema_version":2,"resolution":{"kind":"native"},"frame_cap":30,"upscaler":"high","extras_enabled":false,"upscaling_config":{"mode":"metal_fx_spatial","quality":"quality","sharpness":120,"frame_pacing":"smooth"}}"#;
    assert!(matches!(
        decode(bad_sharpness_valid_mode),
        Err(CodecError::Settings(SettingsError::SharpnessOutOfRange(
            120
        )))
    ));

    let unknown_nested = br#"{"schema_version":2,"resolution":{"kind":"native"},"frame_cap":60,"upscaler":"off","extras_enabled":false,"upscaling_config":{"mode":"auto","quality":"quality","sharpness":50,"frame_pacing":"auto","unexpected":true}}"#;
    assert!(matches!(decode(unknown_nested), Err(CodecError::Json(_))));

    let valid = Settings::new(
        SETTINGS_SCHEMA_VERSION,
        Resolution::Native,
        FrameCap::Fps60,
        Upscaler::PlatformDefault,
        false,
    )
    .unwrap()
    .with_upscaling_config(
        UpscalingConfig::new(
            UpscalerMode::MetalFxTemporal,
            UpscalerQuality::Performance,
            100,
            FramePacingMode::Smooth,
        )
        .unwrap(),
    );
    let encoded = encode(&valid).unwrap();
    assert!(encoded.len() <= MAX_SETTINGS_BYTES);
    assert_eq!(decode(&encoded).unwrap(), valid);
}
