// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! Integration tests for iOS settings path resolution and atomic persistence
//! (including schema v1 -> v2 `UpscalingConfig` migration, symlink refusal, and `M10` redaction).

use oot_contracts::{
    FrameCap, FramePacingMode, Resolution, Settings, Upscaler, UpscalerMode, UpscalerQuality,
    UpscalingConfig, SETTINGS_SCHEMA_VERSION,
};
use oot_settings_codec::{
    file::FileError,
    ios_path::{ios_settings_path, ios_settings_path_in_settings_dir},
    ios_store::{
        load_from_container, load_from_settings_dir, save_to_container, save_to_settings_dir,
        IosSettingsStore, StoreError,
    },
    CodecError, MAX_SETTINGS_BYTES,
};
use std::fs;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        #[cfg(windows)]
        let base = std::env::temp_dir();
        #[cfg(not(windows))]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let path = base.join(format!("oot-ios-settings-{label}-{nanos}-{id}"));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[test]
fn missing_file_returns_defaults_without_creating_directories() {
    let dir = TempDir::new("missing");
    let store = IosSettingsStore::from_container_root(dir.path());
    assert_eq!(store.load().unwrap(), Settings::default());
    assert!(!dir.path().join("Library").exists());
}

#[test]
fn atomic_round_trip_in_container_and_settings_dir() {
    let dir = TempDir::new("round-trip");
    let store = IosSettingsStore::from_container_root(dir.path());
    let custom = Settings::new(
        SETTINGS_SCHEMA_VERSION,
        Resolution::Explicit {
            width: NonZeroU32::new(2532).unwrap(),
            height: NonZeroU32::new(1170).unwrap(),
        },
        FrameCap::Fps60,
        Upscaler::High,
        true,
    )
    .unwrap()
    .with_upscaling_config(
        UpscalingConfig::new(
            UpscalerMode::MetalFxTemporal,
            UpscalerQuality::Quality,
            65,
            FramePacingMode::Smooth,
        )
        .unwrap(),
    );

    store.save(&custom).unwrap();
    let expected_path = dir
        .path()
        .join("Library")
        .join("Application Support")
        .join("OOT-Universal")
        .join("settings.json");
    assert_eq!(store.path().unwrap(), expected_path);
    assert!(expected_path.is_file());
    assert_eq!(store.load().unwrap(), custom);
    assert_eq!(load_from_container(dir.path()).unwrap(), custom);

    // Direct settings_dir helpers match the same location.
    let settings_dir = expected_path.parent().unwrap();
    assert_eq!(
        ios_settings_path_in_settings_dir(settings_dir).unwrap(),
        expected_path
    );
    assert_eq!(load_from_settings_dir(settings_dir).unwrap(), custom);

    let updated = Settings::default();
    save_to_settings_dir(settings_dir, &updated).unwrap();
    assert_eq!(store.load().unwrap(), updated);
}

#[test]
fn migrates_v1_settings_to_v2_with_default_upscaling_config() {
    let dir = TempDir::new("v1-migrate");
    let settings_path = ios_settings_path(dir.path()).unwrap();
    fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
    let v1_json = br#"{"schema_version":1,"resolution":{"kind":"explicit","width":1920,"height":1080},"frame_cap":30,"upscaler":"platform_default","extras_enabled":true}"#;
    fs::write(&settings_path, v1_json).unwrap();

    let loaded = load_from_container(dir.path()).unwrap();
    assert_eq!(loaded.schema_version(), SETTINGS_SCHEMA_VERSION);
    assert_eq!(loaded.frame_cap(), FrameCap::Fps30);
    assert_eq!(loaded.upscaler(), Upscaler::PlatformDefault);
    assert!(loaded.extras_enabled());
    assert_eq!(loaded.upscaling_config(), UpscalingConfig::default());
}

#[test]
fn rejects_oversized_settings_file() {
    let dir = TempDir::new("oversized");
    let settings_path = ios_settings_path(dir.path()).unwrap();
    fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
    fs::write(&settings_path, vec![b' '; MAX_SETTINGS_BYTES + 1]).unwrap();

    let err = load_from_container(dir.path()).unwrap_err();
    assert!(matches!(
        err,
        StoreError::File(FileError::Codec(CodecError::TooLarge { .. }))
    ));
}

#[test]
fn rejects_relative_and_traversal_paths_without_leaking_raw_path() {
    let rel = Path::new("relative/ios/sandbox");
    let err = ios_settings_path(rel).unwrap_err();
    assert!(matches!(err, CodecError::InvalidPath(_)));
    assert!(!err.to_string().contains("relative/ios/sandbox"));

    let dir = TempDir::new("traversal");
    let bad = dir.path().join("a").join("..").join("b");
    let err = save_to_container(&bad, &Settings::default()).unwrap_err();
    assert!(matches!(err, StoreError::Path(CodecError::InvalidPath(_))));
    assert!(!err.to_string().contains(&dir.path().display().to_string()));
}

#[cfg(unix)]
#[test]
fn refuses_symlink_ancestors_and_symlink_settings_file() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("symlink");
    let real_lib = dir.path().join("real-library");
    fs::create_dir_all(&real_lib).unwrap();
    let container = dir.path().join("container");
    fs::create_dir_all(&container).unwrap();
    symlink(&real_lib, container.join("Library")).unwrap();

    let err = load_from_container(&container).unwrap_err();
    assert!(matches!(err, StoreError::Path(CodecError::InvalidPath(_))));
    assert!(!err.to_string().contains("container"));

    // Symlink target file itself is also refused.
    let container2 = dir.path().join("container2");
    let app_support = container2
        .join("Library")
        .join("Application Support")
        .join("OOT-Universal");
    fs::create_dir_all(&app_support).unwrap();
    let decoy = dir.path().join("decoy.json");
    fs::write(&decoy, b"{}").unwrap();
    symlink(&decoy, app_support.join("settings.json")).unwrap();

    let err = save_to_container(&container2, &Settings::default()).unwrap_err();
    assert!(matches!(err, StoreError::Path(CodecError::InvalidPath(_))));
    assert!(!err.to_string().contains("container2"));
}
