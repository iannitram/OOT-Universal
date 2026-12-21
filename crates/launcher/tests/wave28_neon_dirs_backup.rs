// SPDX-License-Identifier: GPL-3.0-only
//! Wave 28.1 (`#479`) integration tests for canonical `app_dirs`, section-safe
//! `settings.ini` round-tripping, `R14`/`M19` staged save backups, and fleet
//! drift warnings.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fs;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use oot_contracts::{
    FrameCap, FramePacingMode, Resolution, Settings, Upscaler, UpscalerMode, UpscalerQuality,
    UpscalingConfig, SETTINGS_SCHEMA_VERSION,
};
use oot_launcher::headless::{
    resolve_app_dirs_for_config, resolve_backups_dir_for_config, resolve_logs_dir_for_config,
    restore_latest_staged_backup, run_save_mutation_with_staged_backup, HeadlessConfig,
};
use oot_launcher::services::app_dirs_settings::{
    resolve_canonical_app_dirs_with, IniSettingsBridge, StagedSaveBackupGuard,
    ENV_RELINK_NO_UPDATE_CHECK, RELINK_NO_UPDATE_CHECK_VALUE,
};
use oot_platform_support::app_dirs::AppOs;
use oot_platform_support::atomic_io::{ActiveOs, DeviceRecord, Drift};
use oot_platform_support::staged_backup::KEEP;

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII temporary directory under `std::env::temp_dir()` removed on drop.
struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("oot-w28-dirs-{label}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn canonical_app_dirs_resolve_linux_windows_macos_and_reject_android_env() {
    let linux = resolve_canonical_app_dirs_with(AppOs::Linux, |k| match k {
        "HOME" => Some("/home/tester".to_owned()),
        "XDG_CONFIG_HOME" => Some("/home/tester/cfg".to_owned()),
        "OOT_DATA_DIR" => Some("/home/tester/data-override".to_owned()),
        _ => None,
    })
    .expect("linux dirs");
    assert_eq!(
        linux.config,
        PathBuf::from("/home/tester/cfg/oot-universal")
    );
    assert_eq!(
        linux.data,
        PathBuf::from("/home/tester/data-override/oot-universal")
    );
    assert_eq!(linux.settings_ini(), linux.config.join("settings.ini"));
    assert_eq!(linux.logs(), linux.data.join("logs"));
    assert_eq!(linux.backups(), linux.data.join("save-backups"));

    let mac = resolve_canonical_app_dirs_with(AppOs::Macos, |k| match k {
        "HOME" => Some("/Users/tester".to_owned()),
        _ => None,
    })
    .expect("macos dirs");
    assert!(mac.config.ends_with("OOT-Universal"));
    assert!(mac.data.ends_with("OOT-Universal"));

    let win = resolve_canonical_app_dirs_with(AppOs::Windows, |k| match k {
        "USERPROFILE" => Some("C:\\Users\\tester".to_owned()),
        "APPDATA" => Some("C:\\Users\\tester\\AppData\\Roaming".to_owned()),
        "LOCALAPPDATA" => Some("C:\\Users\\tester\\AppData\\Local".to_owned()),
        _ => None,
    })
    .expect("windows dirs");
    assert!(win.config.to_string_lossy().contains("oot-universal"));
    assert!(win.data.to_string_lossy().contains("oot-universal"));

    let android = resolve_canonical_app_dirs_with(AppOs::Android, |_| None);
    assert!(android.is_err());
}

#[test]
fn ini_settings_bridge_round_trips_and_enforces_r11_no_update_check() {
    let tmp = TempDirGuard::new("ini");
    let ini_path = tmp.path().join("settings.ini");

    let upscaling = UpscalingConfig::new(
        UpscalerMode::FsrVulkan,
        UpscalerQuality::Balanced,
        75,
        FramePacingMode::Smooth,
    )
    .expect("valid upscaling");
    let original = Settings::new(
        SETTINGS_SCHEMA_VERSION,
        Resolution::Explicit {
            width: NonZeroU32::new(1920).expect("non-zero"),
            height: NonZeroU32::new(1080).expect("non-zero"),
        },
        FrameCap::Fps60,
        Upscaler::PlatformDefault,
        false,
    )
    .expect("valid settings")
    .with_upscaling_config(upscaling);

    let mut bridge = IniSettingsBridge::new(ini_path.clone());
    bridge.apply_settings(&original).expect("apply settings");
    bridge.save().expect("save settings.ini");

    let mut reloaded = IniSettingsBridge::new(ini_path);
    reloaded.load();
    let parsed = reloaded.to_settings().expect("parse settings");
    assert_eq!(parsed.resolution(), original.resolution());
    assert_eq!(parsed.frame_cap(), original.frame_cap());
    assert_eq!(parsed.upscaling_config(), original.upscaling_config());
    assert!(!reloaded.needs_restart());

    let env_pairs = reloaded.env_plan_pairs(|_| None);
    assert!(env_pairs
        .iter()
        .any(|(k, v)| k == ENV_RELINK_NO_UPDATE_CHECK && v == RELINK_NO_UPDATE_CHECK_VALUE));

    let changed = Settings::new(
        SETTINGS_SCHEMA_VERSION,
        Resolution::Native,
        FrameCap::Fps30,
        Upscaler::PlatformDefault,
        false,
    )
    .expect("valid changed");
    reloaded.apply_settings(&changed).expect("apply changed");
    assert!(reloaded.needs_restart());
}

#[test]
fn staged_save_backup_guard_prunes_to_five_rolls_back_and_detects_drift() {
    let tmp = TempDirGuard::new("guard");
    let saves = tmp.path().join("saves");
    let backups = tmp.path().join("backups");
    let ledger = tmp.path().join("fleet.tsv");
    fs::create_dir_all(&saves).expect("mkdir saves");
    fs::write(saves.join("slot1.sav"), b"v1-original").expect("write save");

    let guard = StagedSaveBackupGuard::new(saves.clone(), backups.clone()).with_ledger_path(ledger);
    assert_eq!(StagedSaveBackupGuard::RETENTION_KEEP, KEEP);
    assert_eq!(KEEP, 5);

    for i in 0..7u64 {
        fs::write(saves.join("slot1.sav"), format!("v{i}")).expect("write version");
        guard
            .backup_pruned(1_700_000_000 + i * 10)
            .expect("backup pruned");
    }
    assert_eq!(guard.list_backups().expect("list").len(), 5);

    fs::write(saves.join("slot1.sav"), b"clean-before-fail").expect("write clean");
    let err = guard
        .run_with_backup(1_700_001_000, |dir| {
            fs::write(dir.join("slot1.sav"), b"corrupted").expect("corrupt");
            Err::<(), &str>("simulated write failure")
        })
        .expect_err("expected rollback error");
    assert!(err.to_string().contains("rolled back"));
    assert_eq!(
        fs::read(saves.join("slot1.sav")).expect("read restored"),
        b"clean-before-fail"
    );

    let local = DeviceRecord {
        device: "deck-a".to_owned(),
        os: ActiveOs::Linux,
        build_id: "build-2".to_owned(),
        patch_level: 3,
        last_sync_unix: 100,
        free_bytes: 1024,
    };
    let peer = DeviceRecord {
        device: "laptop-b".to_owned(),
        os: ActiveOs::Mac,
        build_id: "build-1".to_owned(),
        patch_level: 3,
        last_sync_unix: 90,
        free_bytes: 2048,
    };
    let _ = guard
        .record_device_and_check_drift(peer)
        .expect("record peer");
    let warnings = guard
        .record_device_and_check_drift(local)
        .expect("record local");
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].0, "laptop-b");
    assert_eq!(warnings[0].1, Drift::BuildChanged);
}

#[test]
fn headless_layout_and_saves_helpers_round_trip_with_overrides() {
    let tmp = TempDirGuard::new("headless");
    let cfg_home = tmp.path().join("cfg");
    let data_home = tmp.path().join("data");
    let state_home = tmp.path().join("state");
    fs::create_dir_all(&cfg_home).expect("mkdir cfg");
    fs::create_dir_all(&data_home).expect("mkdir data");
    fs::create_dir_all(&state_home).expect("mkdir state");

    let cfg = HeadlessConfig {
        config_home: Some(cfg_home.clone()),
        data_home: Some(data_home.clone()),
        state_home: Some(state_home.clone()),
        ..HeadlessConfig::default()
    };
    let dirs = resolve_app_dirs_for_config(&cfg).expect("resolve dirs");
    assert_eq!(dirs.config, cfg_home.join("oot-universal"));
    assert_eq!(dirs.data, data_home.join("oot-universal"));
    assert_eq!(
        resolve_logs_dir_for_config(&cfg).expect("logs dir"),
        data_home.join("oot-universal").join("logs")
    );
    assert_eq!(
        resolve_backups_dir_for_config(&cfg).expect("backups dir"),
        data_home.join("oot-universal").join("save-backups")
    );

    let saves = tmp.path().join("saves");
    let backups = tmp.path().join("backups");
    fs::create_dir_all(&saves).expect("mkdir saves");
    fs::write(saves.join("file.sav"), b"good").expect("write good");

    let res = run_save_mutation_with_staged_backup(&saves, &backups, 1_700_002_000, |dir| {
        fs::write(dir.join("file.sav"), b"bad").expect("write bad");
        Err::<(), oot_launcher::headless::HeadlessError>(
            oot_launcher::headless::HeadlessError::Saves("boom".to_owned()),
        )
    });
    assert!(res.is_err());
    assert_eq!(fs::read(saves.join("file.sav")).expect("read"), b"good");

    // Create a second newer snapshot and ensure restore_latest_staged_backup picks the newest.
    fs::write(saves.join("file.sav"), b"v2-newer").expect("write v2");
    let guard = StagedSaveBackupGuard::new(saves.clone(), backups.clone());
    guard.backup_pruned(1_700_002_005).expect("backup v2");
    fs::write(saves.join("file.sav"), b"corrupt-after-v2").expect("corrupt");

    let restored =
        restore_latest_staged_backup(&saves, &backups, 1_700_002_010).expect("restore latest");
    assert!(restored.is_some());
    assert_eq!(
        fs::read(saves.join("file.sav")).expect("read restored latest"),
        b"v2-newer"
    );
}
