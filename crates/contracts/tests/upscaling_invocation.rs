use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use oot_contracts::options_ini::IniEdit;
use oot_contracts::relink_invocation::RuntimeInvocation;
use oot_contracts::{
    FrameCap, FramePacingMode, Resolution, RuntimeLaunchConfig, Settings, Upscaler, UpscalerMode,
    UpscalerQuality, UpscalingConfig, ENV_OOT_METALFX_MODE, ENV_OOT_METALFX_QUALITY,
    ENV_OOT_METALFX_SHARPNESS, ENV_RX_VK_FRAME_PACING, ENV_RX_VK_FSR_QUALITY,
    ENV_RX_VK_FSR_SHARPNESS, ENV_RX_VK_UPSCALE, SETTINGS_SCHEMA_VERSION,
};

#[cfg(not(windows))]
const EXE: &str = "/opt/game/bin/relink";
#[cfg(not(windows))]
const USER: &str = "/data/oot-universal/saves";
#[cfg(windows)]
const EXE: &str = r"C:\opt\game\bin\relink";
#[cfg(windows)]
const USER: &str = r"C:\data\oot-universal\saves";

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn scratch_dir(label: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "oot-u13-inv-{label}-{}-{nanos}-{n}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn env_value<'a>(inv: &'a RuntimeInvocation, key: &str) -> Option<&'a str> {
    inv.env
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

#[test]
fn fsr_vulkan_propagates_to_invocation_and_scrubs_metalfx_vars() {
    let settings = Settings::new(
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
            70,
            FramePacingMode::LowLatency,
        )
        .unwrap(),
    );

    let cfg = RuntimeLaunchConfig::from_settings(&settings).unwrap();
    let inv = RuntimeInvocation::new(&cfg, Path::new(EXE), Path::new(USER)).unwrap();

    assert_eq!(env_value(&inv, ENV_RX_VK_UPSCALE), Some("fsr1"));
    assert_eq!(env_value(&inv, ENV_RX_VK_FSR_QUALITY), Some("balanced"));
    assert_eq!(env_value(&inv, ENV_RX_VK_FSR_SHARPNESS), Some("70"));
    assert_eq!(env_value(&inv, ENV_RX_VK_FRAME_PACING), Some("low_latency"));
    assert_eq!(env_value(&inv, "RELINK_NO_UPDATE_CHECK"), Some("1"));

    for removed in [
        ENV_OOT_METALFX_MODE,
        ENV_OOT_METALFX_QUALITY,
        ENV_OOT_METALFX_SHARPNESS,
        "HOS_ENV_FILE",
    ] {
        assert!(inv.env_remove.contains(&removed.to_owned()), "{removed}");
        assert_eq!(env_value(&inv, removed), None);
    }
    assert!(inv
        .env_file_edits
        .contains(&IniEdit::set(ENV_RX_VK_UPSCALE, "fsr1")));
    assert!(inv
        .env_file_edits
        .contains(&IniEdit::remove(ENV_OOT_METALFX_MODE)));
}

#[test]
fn metalfx_spatial_and_temporal_propagate_and_scrub_fsr_vars() {
    for (mode, expected) in [
        (UpscalerMode::MetalFxSpatial, "spatial"),
        (UpscalerMode::MetalFxTemporal, "temporal"),
    ] {
        let settings = Settings::new(
            SETTINGS_SCHEMA_VERSION,
            Resolution::Native,
            FrameCap::Fps60,
            Upscaler::High,
            false,
        )
        .unwrap()
        .with_upscaling_config(
            UpscalingConfig::new(
                mode,
                UpscalerQuality::UltraQuality,
                25,
                FramePacingMode::Smooth,
            )
            .unwrap(),
        );
        let cfg = RuntimeLaunchConfig::from_settings(&settings).unwrap();
        let inv = RuntimeInvocation::new(&cfg, Path::new(EXE), Path::new(USER)).unwrap();

        assert_eq!(env_value(&inv, ENV_OOT_METALFX_MODE), Some(expected));
        assert_eq!(
            env_value(&inv, ENV_OOT_METALFX_QUALITY),
            Some("ultra_quality")
        );
        assert_eq!(env_value(&inv, ENV_OOT_METALFX_SHARPNESS), Some("25"));
        assert_eq!(env_value(&inv, ENV_RX_VK_FRAME_PACING), Some("smooth"));
        assert_eq!(env_value(&inv, "RELINK_NO_UPDATE_CHECK"), Some("1"));

        for removed in [
            ENV_RX_VK_UPSCALE,
            ENV_RX_VK_FSR_QUALITY,
            ENV_RX_VK_FSR_SHARPNESS,
        ] {
            assert!(inv.env_remove.contains(&removed.to_owned()), "{removed}");
            assert_eq!(env_value(&inv, removed), None);
        }
    }
}

#[test]
fn turning_upscaler_off_scrubs_stale_u13_lines_from_relink_env_file() {
    let dir = scratch_dir("scrub");
    let exe = dir.join("relink");
    let env_file = dir.join("relink_env.txt");
    fs::write(
        &env_file,
        "RX_VK_UPSCALE=fsr1\nRX_VK_FSR_QUALITY=performance\nRX_VK_FSR_SHARPNESS=90\n\
         RX_VK_FRAME_PACING=low_latency\nOOT_METALFX_MODE=temporal\n\
         OOT_METALFX_QUALITY=quality\nOOT_METALFX_SHARPNESS=50\nKEEP_ME=1\n",
    )
    .unwrap();

    // Even if upscaling_config has a native mode, Upscaler::Off must scrub all upscaler vars.
    let off_settings = Settings::default().with_upscaling_config(
        UpscalingConfig::new(
            UpscalerMode::FsrVulkan,
            UpscalerQuality::Performance,
            90,
            FramePacingMode::Auto,
        )
        .unwrap(),
    );
    let cfg = RuntimeLaunchConfig::from_settings(&off_settings).unwrap();
    let inv = RuntimeInvocation::new(&cfg, &exe, Path::new(USER)).unwrap();
    inv.write_files().unwrap();

    let text = fs::read_to_string(&env_file).unwrap();
    for key in [
        ENV_RX_VK_UPSCALE,
        ENV_RX_VK_FSR_QUALITY,
        ENV_RX_VK_FSR_SHARPNESS,
        ENV_RX_VK_FRAME_PACING,
        ENV_OOT_METALFX_MODE,
        ENV_OOT_METALFX_QUALITY,
        ENV_OOT_METALFX_SHARPNESS,
    ] {
        assert!(!text.contains(key), "{key} leaked in {text:?}");
        assert!(inv.env_remove.contains(&key.to_owned()), "{key}");
    }
    assert!(text.contains("KEEP_ME=1\n"));
    assert!(text.contains("RELINK_NO_UPDATE_CHECK=1\n"));

    let _ = fs::remove_dir_all(&dir);
}
