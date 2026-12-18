use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use oot_contracts::{
    AboutSummary, Architecture, CopyIdentity, FrameCap, FramePacingMode, GraphicsBackend,
    LicenseInfo, Resolution, SaveSyncStatus, SavesViewModel, Settings, SettingsError,
    TargetPlatform, TargetProfile, Upscaler, UpscalerMode, UpscalerQuality, UpscalingConfig,
    ENV_OOT_METALFX_MODE, ENV_OOT_METALFX_QUALITY, ENV_OOT_METALFX_SHARPNESS,
    ENV_RX_VK_FRAME_PACING, ENV_RX_VK_FSR_QUALITY, ENV_RX_VK_FSR_SHARPNESS, ENV_RX_VK_UPSCALE,
    SETTINGS_SCHEMA_VERSION,
};
use oot_launcher::services::{SettingsService, SettingsServiceError, SettingsStore};
use oot_launcher::App;

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    #[cfg(unix)]
    let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    #[cfg(not(unix))]
    let base = std::env::temp_dir();
    let dir = base.join(format!(
        "oot-launcher-u13-{label}-{}-{nanos}-{n}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn env_value<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

#[test]
fn settings_service_propagates_u13_upscaling_and_validates_target_platform() {
    let dir = temp_dir("svc-u13");
    let store = SettingsStore::File(dir.join("settings.json"));
    let exe = dir.join("relink");
    let saves = dir.join("saves");

    let linux = TargetProfile::new(Architecture::X86_64, TargetPlatform::Linux).unwrap();
    let macos = TargetProfile::new(Architecture::Aarch64, TargetPlatform::MacOS).unwrap();

    let mut svc = SettingsService::start(store.clone(), exe.clone(), saves.clone()).unwrap();

    // Reject MetalFX on Linux before touching persistence or in-memory state.
    let metalfx_settings = Settings::new(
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
            UpscalerQuality::Quality,
            45,
            FramePacingMode::Smooth,
        )
        .unwrap(),
    );
    let err = svc.apply_for_target(metalfx_settings, linux).unwrap_err();
    assert!(matches!(
        err,
        SettingsServiceError::Settings(SettingsError::IncompatibleUpscaler {
            mode: UpscalerMode::MetalFxTemporal,
            platform: TargetPlatform::Linux,
        })
    ));
    assert_eq!(svc.current(), Settings::default());

    // Accept FSR-Vulkan on Linux and verify launch config + invocation env vars.
    let fsr_settings = Settings::new(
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
            80,
            FramePacingMode::LowLatency,
        )
        .unwrap(),
    );
    let inv = svc.apply_for_target(fsr_settings, linux).unwrap();
    assert_eq!(env_value(&inv.env, ENV_RX_VK_UPSCALE), Some("fsr1"));
    assert_eq!(env_value(&inv.env, ENV_RX_VK_FSR_QUALITY), Some("balanced"));
    assert_eq!(env_value(&inv.env, ENV_RX_VK_FSR_SHARPNESS), Some("80"));
    assert_eq!(
        env_value(&inv.env, ENV_RX_VK_FRAME_PACING),
        Some("low_latency")
    );
    assert_eq!(env_value(&inv.env, "RELINK_NO_UPDATE_CHECK"), Some("1"));
    assert!(inv.env_remove.contains(&ENV_OOT_METALFX_MODE.to_owned()));

    let launch_cfg = svc.launch_config().unwrap();
    assert_eq!(launch_cfg.upscaler_mode(), UpscalerMode::FsrVulkan);
    assert_eq!(launch_cfg.upscaler_quality(), UpscalerQuality::Balanced);
    assert_eq!(launch_cfg.upscaler_sharpness(), 80);
    assert_eq!(launch_cfg.frame_pacing(), FramePacingMode::LowLatency);

    // Reload from disk and verify v2 persistence is lossless.
    let reloaded = SettingsService::start(store, exe, saves).unwrap();
    assert_eq!(reloaded.current(), fsr_settings);

    // MetalFX succeeds when targeting macOS.
    let mut mac_svc = reloaded;
    let mac_inv = mac_svc.apply_for_target(metalfx_settings, macos).unwrap();
    assert_eq!(
        env_value(&mac_inv.env, ENV_OOT_METALFX_MODE),
        Some("temporal")
    );
    assert_eq!(
        env_value(&mac_inv.env, ENV_OOT_METALFX_QUALITY),
        Some("quality")
    );
    assert_eq!(
        env_value(&mac_inv.env, ENV_OOT_METALFX_SHARPNESS),
        Some("45")
    );
    assert!(mac_inv.env_remove.contains(&ENV_RX_VK_UPSCALE.to_owned()));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn snapshot_projects_platform_aware_upscaling_summary() {
    let linux = TargetProfile::new(Architecture::X86_64, TargetPlatform::Linux).unwrap();
    let macos = TargetProfile::new(Architecture::Aarch64, TargetPlatform::MacOS).unwrap();

    let fsr_settings = Settings::new(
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
            UpscalerQuality::UltraQuality,
            60,
            FramePacingMode::LowLatency,
        )
        .unwrap(),
    );
    let identity = CopyIdentity::new("0400486024DEC000", "v131072", "e0f3ccfa").unwrap();
    let app = App::new(
        fsr_settings,
        SavesViewModel::new(vec![], vec![], SaveSyncStatus::Synced),
        AboutSummary::new("0.1.0", identity, linux, LicenseInfo::gpl_v3_default()).unwrap(),
        true,
    );
    let snap = app.snapshot();

    let linux_summary = snap.upscaling_snapshot(Some(linux));
    assert_eq!(
        linux_summary.graphics_backend,
        Some(GraphicsBackend::Vulkan)
    );
    assert_eq!(linux_summary.mode, UpscalerMode::FsrVulkan);
    assert_eq!(linux_summary.mode_label, "FSR (Vulkan)");
    assert_eq!(linux_summary.quality_label, "Ultra Quality");
    assert_eq!(linux_summary.sharpness, 60);
    assert_eq!(linux_summary.frame_pacing_label, "Low Latency");
    assert!(linux_summary.compatible_with_target);

    let mac_summary = snap.upscaling_snapshot(Some(macos));
    assert_eq!(mac_summary.graphics_backend, Some(GraphicsBackend::Metal));
    assert!(!mac_summary.compatible_with_target);
}
