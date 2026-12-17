// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! Cross-OS iOS headless launcher tests: runtime executable resolution priority and
//! fail-closed symlink rejection, `oot-settings-codec::ios_store` + `SettingsService`
//! round-trip, `IosSessionLayout` + `run_ios_continue_with_env` integration (with
//! `DYLD_*`/`LD_*` scrubbing, `OOT_METAL_CACHE_DIR`, and `R11`), and iOS container
//! host-path redaction (`M10`).
//!
//! Physical iPhone/iPad Metal/UIKit runtime execution, `AppGroup` entitlement access,
//! and 7-day sideload re-sign on hardware remain gated on `M17`.

use std::fs;
use std::io::ErrorKind;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use oot_contracts::{FrameCap, Resolution, Settings, Upscaler};
use oot_launcher::headless::{
    redact_host_paths, resolve_generation_runtime_executable, resolve_ios_game_executable,
    resolve_ios_generation_runtime_executable,
};
use oot_launcher::services::{SettingsService, SettingsStore};
use oot_settings_codec::ios_path::ios_settings_path;
use oot_settings_codec::ios_store::{load_from_container, save_to_container};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        #[cfg(windows)]
        let base = std::env::temp_dir();
        #[cfg(not(windows))]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let dir = base.join(format!(
            "oot-headless-ios-{prefix}-{}-{}-{seq}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn ios_game_executable_resolver_prioritizes_candidates_and_fails_closed() {
    let dir = TempDir::new("gen-bin");
    let gen_dir = dir.0.join("generation-01");
    let bin_dir = gen_dir.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();

    // Missing all candidates: raw resolver returns NotFound; runtime helper defaults to `OOT-Universal`.
    assert_eq!(
        resolve_ios_game_executable(&gen_dir).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    assert_eq!(
        resolve_ios_generation_runtime_executable(&gen_dir),
        gen_dir.join("OOT-Universal")
    );

    let bundle_bin = gen_dir.join("OOT-Universal");
    let direct = gen_dir.join("relink-game");
    let in_bin = bin_dir.join("relink-game");
    let legacy = gen_dir.join("relink");
    fs::write(&bundle_bin, b"\xcf\xfa\xed\xfe-bundle").unwrap();
    fs::write(&direct, b"\xcf\xfa\xed\xfe-direct").unwrap();
    fs::write(&in_bin, b"\xcf\xfa\xed\xfe-bin").unwrap();
    fs::write(&legacy, b"\xcf\xfa\xed\xfe-legacy").unwrap();

    // 1. `<gen>/OOT-Universal` has top priority.
    assert_eq!(resolve_ios_game_executable(&gen_dir).unwrap(), bundle_bin);
    assert_eq!(
        resolve_ios_generation_runtime_executable(&gen_dir),
        bundle_bin
    );

    // 2. `<gen>/relink-game` is second priority.
    fs::remove_file(&bundle_bin).unwrap();
    assert_eq!(resolve_ios_game_executable(&gen_dir).unwrap(), direct);
    assert_eq!(resolve_ios_generation_runtime_executable(&gen_dir), direct);

    // 3. `<gen>/bin/relink-game` is third priority.
    fs::remove_file(&direct).unwrap();
    assert_eq!(resolve_ios_game_executable(&gen_dir).unwrap(), in_bin);
    assert_eq!(resolve_ios_generation_runtime_executable(&gen_dir), in_bin);

    // 4. `<gen>/relink` is fourth priority.
    fs::remove_file(&in_bin).unwrap();
    assert_eq!(resolve_ios_game_executable(&gen_dir).unwrap(), legacy);
    assert_eq!(resolve_ios_generation_runtime_executable(&gen_dir), legacy);

    // 5. Platform-dispatched helper routes to iOS executable on iOS targets.
    #[cfg(target_os = "ios")]
    assert_eq!(resolve_generation_runtime_executable(&gen_dir), legacy);
    #[cfg(not(target_os = "ios"))]
    let _ = resolve_generation_runtime_executable(&gen_dir);

    // 6. Reject traversal and empty generation directory paths.
    assert_eq!(
        resolve_ios_game_executable(std::path::Path::new(""))
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        resolve_ios_game_executable(&gen_dir.join("..").join("generation-01"))
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );

    // 7. Poisoned directory in place of candidate must NOT fall through to `relink`.
    fs::create_dir(&in_bin).unwrap();
    assert_eq!(
        resolve_ios_game_executable(&gen_dir).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        resolve_ios_generation_runtime_executable(&gen_dir),
        bundle_bin
    );
    fs::remove_dir(&in_bin).unwrap();

    // 8. Poisoned symlink in `bin/relink-game` must fail closed and NOT fall through.
    #[cfg(unix)]
    {
        let outside = dir.0.join("outside-bin");
        fs::write(&outside, b"\xcf\xfa\xed\xfe-outside").unwrap();
        std::os::unix::fs::symlink(&outside, &in_bin).unwrap();
        assert_eq!(
            resolve_ios_game_executable(&gen_dir).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            resolve_ios_generation_runtime_executable(&gen_dir),
            bundle_bin
        );
    }
}

#[test]
fn settings_service_and_ios_store_round_trip_container_settings() {
    let dir = TempDir::new("settings");
    let container = dir.0.join("AppContainer");
    let saves_dir = container
        .join("Library")
        .join("Application Support")
        .join("OOT-Universal")
        .join("saves");
    let runtime_bin = dir.0.join("OOT-Universal");
    fs::create_dir_all(&saves_dir).unwrap();
    fs::write(&runtime_bin, b"\xcf\xfa\xed\xfe").unwrap();

    let settings_file = ios_settings_path(&container).unwrap();
    let mut svc = SettingsService::start(
        SettingsStore::File(settings_file.clone()),
        runtime_bin.clone(),
        saves_dir.clone(),
    )
    .unwrap();
    assert_eq!(svc.current(), Settings::default());

    let updated = Settings::new(
        1,
        Resolution::Explicit {
            width: NonZeroU32::new(1920).unwrap(),
            height: NonZeroU32::new(1080).unwrap(),
        },
        FrameCap::Fps60,
        Upscaler::PlatformDefault,
        true,
    )
    .unwrap();

    let inv = svc.apply(updated).unwrap();
    assert_eq!(svc.current(), updated);
    assert!(
        inv.env
            .iter()
            .any(|(k, v)| k == "RELINK_NO_UPDATE_CHECK" && v == "1"),
        "expected RELINK_NO_UPDATE_CHECK=1 in iOS invocation env"
    );
    assert!(settings_file.is_file());

    // Confirm `ios_store::load_from_container` reads the exact settings persisted by `SettingsService`.
    let loaded = load_from_container(&container).unwrap();
    assert_eq!(loaded, updated);

    // Confirm `ios_store::save_to_container` round-trips cleanly back into `SettingsService`.
    let reverted = Settings::default();
    save_to_container(&container, &reverted).unwrap();
    let reloaded =
        SettingsService::start(SettingsStore::File(settings_file), runtime_bin, saves_dir).unwrap();
    assert_eq!(reloaded.current(), reverted);
}

#[cfg(all(unix, not(target_os = "android")))]
#[test]
fn ios_container_session_lifecycle_end_to_end_with_stub_runtime() {
    use oot_contracts::continue_session::ContinueSession;
    use oot_contracts::SaveSyncStatus;
    use oot_saves::{BackupLimits, LocalOnlyBackend};
    use oot_session::ios_lifecycle::{
        run_ios_continue_with_env, IosContinueConfig, IosRuntimeExit, IosSessionLayout,
    };
    use std::os::unix::fs::PermissionsExt;
    use std::sync::atomic::AtomicBool;

    let dir = TempDir::new("e2e-session");
    let container = dir.0.join("AppContainer");
    let layout = IosSessionLayout::resolve_from_container(&container, None).unwrap();
    layout.ensure_layout().unwrap();

    // Seed an existing save file so backup + post-exit sync exercise real data.
    fs::write(layout.saves.join("slot1.sav"), b"hyrule-ios-save-v1").unwrap();

    // Stub runtime records env variables and writes an updated save.
    let env_dump = dir.0.join("env.dump");
    let stub = dir.0.join("OOT-Universal");
    let script = format!(
        "#!/bin/sh\nset -eu\nprintf 'DYLD=%s\\nLD=%s\\nNO_UPDATE=%s\\nMETAL_CACHE=%s\\n' \"${{DYLD_INSERT_LIBRARIES:-}}\" \"${{LD_PRELOAD:-}}\" \"${{RELINK_NO_UPDATE_CHECK:-}}\" \"${{OOT_METAL_CACHE_DIR:-}}\" > \"{}\"\nprintf 'hyrule-ios-save-v2' > \"{}/slot1.sav\"\nexit 0\n",
        env_dump.display(),
        layout.saves.display(),
    );
    fs::write(&stub, script).unwrap();
    let mut perms = fs::metadata(&stub).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&stub, perms).unwrap();

    let settings_file = ios_settings_path(&container).unwrap();
    let svc = SettingsService::start(
        SettingsStore::File(settings_file),
        stub.clone(),
        layout.saves.clone(),
    )
    .unwrap();

    let cancel = AtomicBool::new(false);
    let mut backend = LocalOnlyBackend::default();
    let mut flow = ContinueSession::new();
    let inherited = vec![
        ("PATH", "/usr/bin:/bin"),
        ("DYLD_INSERT_LIBRARIES", "/tmp/evil.dylib"),
        ("LD_PRELOAD", "/tmp/evil.so"),
        ("RELINK_NO_UPDATE_CHECK", "0"),
    ];

    let outcome = run_ios_continue_with_env(
        &IosContinueConfig {
            layout: &layout,
            invocation: svc.invocation(),
            limits: BackupLimits::default(),
            metal_cache_dir: None,
            cancel: &cancel,
        },
        &inherited,
        &mut backend,
        &mut flow,
    );

    assert_eq!(outcome.exit, Some(IosRuntimeExit::Clean));
    assert!(outcome.error.is_none());
    assert!(matches!(
        outcome.sync_status,
        SaveSyncStatus::Synced | SaveSyncStatus::OfflineDeferred
    ));

    let dumped = fs::read_to_string(&env_dump).unwrap();
    assert!(dumped.contains("DYLD=\n"), "DYLD_* must be scrubbed");
    assert!(dumped.contains("LD=\n"), "LD_* must be scrubbed");
    assert!(
        dumped.contains("NO_UPDATE=1\n"),
        "R11 RELINK_NO_UPDATE_CHECK=1 must be enforced"
    );
    assert!(
        dumped.contains(&format!("METAL_CACHE={}\n", layout.metal_cache.display())),
        "OOT_METAL_CACHE_DIR must point to layout.metal_cache"
    );
    assert_eq!(
        fs::read(layout.saves.join("slot1.sav")).unwrap(),
        b"hyrule-ios-save-v2"
    );
}

#[test]
fn ios_host_paths_are_redacted_from_diagnostics() {
    assert_eq!(
        redact_host_paths(
            "save layout failed: /var/mobile/Containers/Data/Application/1234/Library/Application Support/OOT-Universal/saves"
        ),
        "save layout failed: <redacted path>"
    );
    assert_eq!(
        redact_host_paths(
            "/private/var/mobile/Containers/Shared/AppGroup/ABCD/OOT-Universal/save-backups"
        ),
        "<redacted path>"
    );
    assert_eq!(redact_host_paths("save lock busy"), "save lock busy");
}
