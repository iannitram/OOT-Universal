// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! Cross-OS Android headless launcher tests: shared-library resolution priority and
//! fail-closed symlink rejection, `SettingsStore::AndroidFilesDir` round-trip via
//! `SettingsService`, and Android host-path redaction.

use std::fs;
use std::io::ErrorKind;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use oot_contracts::{FrameCap, Resolution, Settings, Upscaler};
use oot_launcher::headless::{
    redact_host_paths, resolve_android_game_library, resolve_android_generation_runtime_executable,
    resolve_generation_runtime_executable,
};
use oot_launcher::services::{SettingsService, SettingsStore};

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
            "oot-headless-android-{prefix}-{}-{}-{seq}",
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
fn android_game_library_resolver_prioritizes_candidates_and_fails_closed() {
    let dir = TempDir::new("gen-lib");
    let gen_dir = dir.0.join("generation-01");
    let abi_dir = gen_dir.join("lib").join("arm64-v8a");
    fs::create_dir_all(&abi_dir).unwrap();

    // Missing all candidates: raw resolver returns NotFound; runtime helper defaults to `librelink_game.so`.
    assert_eq!(
        resolve_android_game_library(&gen_dir).unwrap_err().kind(),
        ErrorKind::NotFound
    );
    assert_eq!(
        resolve_android_generation_runtime_executable(&gen_dir),
        gen_dir.join("librelink_game.so")
    );

    let direct = gen_dir.join("librelink_game.so");
    let in_abi = abi_dir.join("librelink_game.so");
    let legacy = gen_dir.join("librelink.so");
    fs::write(&direct, b"\x7fELF-direct").unwrap();
    fs::write(&in_abi, b"\x7fELF-arm64").unwrap();
    fs::write(&legacy, b"\x7fELF-legacy").unwrap();

    // 1. `<gen>/librelink_game.so` has top priority.
    assert_eq!(resolve_android_game_library(&gen_dir).unwrap(), direct);
    assert_eq!(
        resolve_android_generation_runtime_executable(&gen_dir),
        direct
    );

    // 2. `<gen>/lib/arm64-v8a/librelink_game.so` is second priority.
    fs::remove_file(&direct).unwrap();
    assert_eq!(resolve_android_game_library(&gen_dir).unwrap(), in_abi);
    assert_eq!(
        resolve_android_generation_runtime_executable(&gen_dir),
        in_abi
    );

    // 3. `<gen>/librelink.so` is third priority.
    fs::remove_file(&in_abi).unwrap();
    assert_eq!(resolve_android_game_library(&gen_dir).unwrap(), legacy);
    assert_eq!(
        resolve_android_generation_runtime_executable(&gen_dir),
        legacy
    );

    // 4. Platform-dispatched helper routes to Android library on Android targets.
    #[cfg(target_os = "android")]
    assert_eq!(resolve_generation_runtime_executable(&gen_dir), legacy);
    #[cfg(not(target_os = "android"))]
    let _ = resolve_generation_runtime_executable(&gen_dir);

    // 5. Reject traversal and empty generation directory paths.
    assert_eq!(
        resolve_android_game_library(std::path::Path::new(""))
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        resolve_android_game_library(&gen_dir.join("..").join("generation-01"))
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );

    // 6. Poisoned directory in place of candidate must NOT fall through to `librelink.so`.
    fs::create_dir(&in_abi).unwrap();
    assert_eq!(
        resolve_android_game_library(&gen_dir).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        resolve_android_generation_runtime_executable(&gen_dir),
        direct
    );
    fs::remove_dir(&in_abi).unwrap();

    // 7. Poisoned symlink in `lib/arm64-v8a/librelink_game.so` must fail closed and NOT fall through.
    #[cfg(unix)]
    {
        let outside = dir.0.join("outside.so");
        fs::write(&outside, b"\x7fELF-outside").unwrap();
        std::os::unix::fs::symlink(&outside, &in_abi).unwrap();
        assert_eq!(
            resolve_android_game_library(&gen_dir).unwrap_err().kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            resolve_android_generation_runtime_executable(&gen_dir),
            direct
        );
    }
}

#[test]
fn settings_service_round_trips_android_files_dir_store() {
    let dir = TempDir::new("settings");
    let files_dir = dir.0.join("files");
    let saves_dir = files_dir.join("oot-universal").join("saves");
    let runtime_lib = dir.0.join("librelink_game.so");
    fs::create_dir_all(&saves_dir).unwrap();
    fs::write(&runtime_lib, b"\x7fELF").unwrap();

    let mut svc = SettingsService::start(
        SettingsStore::AndroidFilesDir(files_dir.clone()),
        runtime_lib.clone(),
        saves_dir.clone(),
    )
    .unwrap();
    assert_eq!(svc.current(), Settings::default());

    let updated = Settings::new(
        1,
        Resolution::Explicit {
            width: NonZeroU32::new(1280).unwrap(),
            height: NonZeroU32::new(720).unwrap(),
        },
        FrameCap::Fps30,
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
        "expected RELINK_NO_UPDATE_CHECK=1 in Android invocation env"
    );
    assert!(files_dir
        .join("oot-universal")
        .join("settings.json")
        .is_file());

    let reloaded = SettingsService::start(
        SettingsStore::AndroidFilesDir(files_dir),
        runtime_lib,
        saves_dir,
    )
    .unwrap();
    assert_eq!(reloaded.current(), updated);
}

#[test]
fn android_host_paths_are_redacted_from_diagnostics() {
    assert_eq!(
        redact_host_paths(
            "save layout failed: /data/user/0/org.ootuniversal.app/files/oot-universal/saves"
        ),
        "save layout failed: <redacted path>"
    );
    assert_eq!(
        redact_host_paths("/data/user/0/org.ootuniversal.app/no_backup/oot-universal/save-backups"),
        "<redacted path>"
    );
    assert_eq!(redact_host_paths("save lock busy"), "save lock busy");
}
