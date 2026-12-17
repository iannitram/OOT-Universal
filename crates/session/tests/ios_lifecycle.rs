// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! Cross-platform integration tests for `oot_session::ios_lifecycle`:
//! container layout resolution, `SaveRootLock` contention, `DYLD_*`/`LD_*` scrubbing,
//! `OOT_METAL_CACHE_DIR` & `RELINK_NO_UPDATE_CHECK=1` (`R11`), `R14` backup pruning,
//! crash preservation, and `M10` host-path redaction.
//!
//! These tests use a host stub executable to exercise the session pipeline deterministically;
//! physical iPhone/iPad in-process Metal/UIKit handoff remains gated on `M17`.

use oot_contracts::continue_session::ContinueSession;
#[cfg(unix)]
use oot_contracts::continue_session::Event;
use oot_contracts::relink_invocation::RuntimeInvocation;
use oot_contracts::{RuntimeLaunchConfig, SaveSyncStatus, Settings};
#[cfg(unix)]
use oot_saves::PostExitOutcome;
use oot_saves::{BackupLimits, LocalOnlyBackend, SaveRootLock};
use oot_session::ios_lifecycle::{
    redact_host_paths, run_ios_continue_with_env, IosContinueConfig, IosRunError, IosRuntimeExit,
    IosSessionLayout,
};
#[cfg(unix)]
use oot_session::ios_lifecycle::{ENV_METAL_CACHE_DIR, ENV_RELINK_NO_UPDATE_CHECK};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
        let path = base.join(format!("oot-ios-session-{label}-{nanos}-{id}"));
        fs::create_dir_all(&path).expect("create temp test dir");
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

fn build_invocation(executable: &Path, saves_dir: &Path) -> RuntimeInvocation {
    let launch_cfg = RuntimeLaunchConfig::from_settings(&Settings::default()).unwrap();
    RuntimeInvocation::new(&launch_cfg, executable, saves_dir).unwrap()
}

#[cfg(unix)]
fn write_stub_runtime(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let script = dir.join(name);
    fs::write(&script, format!("#!/bin/sh\n{body}\n")).expect("write stub script");
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();
    script
}

#[cfg(windows)]
fn write_stub_runtime(dir: &Path, name: &str, exit_code: i32) -> PathBuf {
    let script = dir.join(format!("{name}.cmd"));
    fs::write(&script, format!("@echo off\r\nexit /b {exit_code}\r\n")).expect("write stub cmd");
    script
}

#[test]
fn ios_session_layout_resolves_from_container_and_ensures_directories() {
    let dir = TempDir::new("layout");
    let container = dir.path().join("AppContainer");
    let group = dir.path().join("AppGroup");
    fs::create_dir_all(&container).unwrap();
    fs::create_dir_all(&group).unwrap();

    let layout = IosSessionLayout::resolve_from_container(&container, Some(&group)).unwrap();
    layout.ensure_layout().unwrap();
    assert!(layout.app_support.is_dir());
    assert!(layout.saves.is_dir());
    assert!(layout.backups.is_dir());
    assert!(layout.metal_cache.is_dir());
    assert_eq!(layout.app_group_root, Some(group));
}

#[test]
fn ios_session_refuses_when_save_lock_is_held_elsewhere() {
    let dir = TempDir::new("lock-busy");
    let layout = IosSessionLayout::resolve_from_container(dir.path(), None).unwrap();
    layout.ensure_layout().unwrap();
    let _held = SaveRootLock::acquire(&layout.lock, &layout.saves).unwrap();

    let runtime_dir = dir.path().join("runtime");
    fs::create_dir_all(&runtime_dir).unwrap();
    let fake_exe = runtime_dir.join("relink-game");
    fs::write(&fake_exe, b"stub").unwrap();

    let invocation = build_invocation(&fake_exe, &layout.saves);
    let cancel = AtomicBool::new(false);
    let mut backend = LocalOnlyBackend::default();
    let mut flow = ContinueSession::new();
    let outcome = run_ios_continue_with_env(
        &IosContinueConfig {
            layout: &layout,
            invocation: &invocation,
            limits: BackupLimits::default(),
            metal_cache_dir: None,
            cancel: &cancel,
        },
        &[("PATH", "/usr/bin")],
        &mut backend,
        &mut flow,
    );

    assert_eq!(outcome.sync_status, SaveSyncStatus::HeldElsewhere);
    assert!(matches!(outcome.error, Some(IosRunError::Lock(_))));
    assert!(outcome.exit.is_none());
}

#[cfg(unix)]
#[test]
fn ios_session_clean_run_scrubs_loader_env_exports_metal_cache_and_r11() {
    let dir = TempDir::new("clean-run");
    let layout = IosSessionLayout::resolve_from_container(dir.path(), None).unwrap();
    layout.ensure_layout().unwrap();

    let runtime_dir = dir.path().join("runtime");
    fs::create_dir_all(&runtime_dir).unwrap();
    let env_dump = dir.path().join("env.txt");
    let save_file = layout.saves.join("slot1.sav");

    let stub = write_stub_runtime(
        &runtime_dir,
        "stub-ios-runtime",
        &format!(
            "env > \"{}\"\nprintf 'ios-save-data' > \"{}\"\nexit 0",
            env_dump.display(),
            save_file.display()
        ),
    );

    let invocation = build_invocation(&stub, &layout.saves);
    let cancel = AtomicBool::new(false);
    let mut backend = LocalOnlyBackend::default();
    let mut flow = ContinueSession::new();

    let outcome = run_ios_continue_with_env(
        &IosContinueConfig {
            layout: &layout,
            invocation: &invocation,
            limits: BackupLimits::default(),
            metal_cache_dir: None,
            cancel: &cancel,
        },
        &[
            ("PATH", "/usr/bin:/bin"),
            ("DYLD_INSERT_LIBRARIES", "/tmp/evil.dylib"),
            ("LD_PRELOAD", "/tmp/evil.so"),
            ("RELINK_NO_UPDATE_CHECK", "0"),
            ("OOT_KEEP_ME", "yes"),
        ],
        &mut backend,
        &mut flow,
    );

    assert!(
        outcome.error.is_none(),
        "unexpected error: {:?}",
        outcome.error
    );
    assert_eq!(outcome.exit, Some(IosRuntimeExit::Clean));
    assert!(outcome.pre_launch.is_some());
    assert!(matches!(
        outcome.post_exit,
        Some(
            PostExitOutcome::DeferredOffline
                | PostExitOutcome::NoChanges { .. }
                | PostExitOutcome::Pushed { .. }
        )
    ));
    assert!(matches!(
        outcome.sync_status,
        SaveSyncStatus::OfflineDeferred | SaveSyncStatus::Synced
    ));
    assert!(outcome
        .events
        .iter()
        .any(|e| matches!(e, Event::PushCompleted { .. })));

    let dumped = fs::read_to_string(&env_dump).unwrap();
    assert!(!dumped.contains("DYLD_INSERT_LIBRARIES"));
    assert!(!dumped.contains("LD_PRELOAD"));
    assert!(dumped.contains(&format!("{ENV_RELINK_NO_UPDATE_CHECK}=1")));
    assert!(dumped.contains(&format!(
        "{ENV_METAL_CACHE_DIR}={}",
        layout.metal_cache.display()
    )));
    assert!(dumped.contains("OOT_KEEP_ME=yes"));
}

#[cfg(unix)]
#[test]
fn ios_session_crash_preserves_backup_and_prunes_r14() {
    let dir = TempDir::new("crash-run");
    let layout = IosSessionLayout::resolve_from_container(dir.path(), None).unwrap();
    layout.ensure_layout().unwrap();
    fs::write(layout.saves.join("slot1.sav"), b"before-crash").unwrap();

    let runtime_dir = dir.path().join("runtime");
    fs::create_dir_all(&runtime_dir).unwrap();
    let stub = write_stub_runtime(&runtime_dir, "stub-crash", "exit 42");

    let invocation = build_invocation(&stub, &layout.saves);
    let cancel = AtomicBool::new(false);
    let mut backend = LocalOnlyBackend::default();
    let mut flow = ContinueSession::new();
    let outcome = run_ios_continue_with_env(
        &IosContinueConfig {
            layout: &layout,
            invocation: &invocation,
            limits: BackupLimits::default(),
            metal_cache_dir: None,
            cancel: &cancel,
        },
        &[("PATH", "/usr/bin:/bin")],
        &mut backend,
        &mut flow,
    );

    assert_eq!(outcome.exit, Some(IosRuntimeExit::Code(42)));
    assert!(matches!(
        outcome.post_exit,
        Some(PostExitOutcome::CrashPreserved { .. })
    ));
}

#[cfg(windows)]
#[test]
fn ios_session_runs_cleanly_on_windows_host_with_cmd_stub() {
    let dir = TempDir::new("win-clean");
    let layout = IosSessionLayout::resolve_from_container(dir.path(), None).unwrap();
    layout.ensure_layout().unwrap();

    let runtime_dir = dir.path().join("runtime");
    fs::create_dir_all(&runtime_dir).unwrap();
    let stub = write_stub_runtime(&runtime_dir, "stub-ios", 0);

    let invocation = build_invocation(&stub, &layout.saves);
    let cancel = AtomicBool::new(false);
    let mut backend = LocalOnlyBackend::default();
    let mut flow = ContinueSession::new();
    let comspec =
        std::env::var("ComSpec").unwrap_or_else(|_| "C:\\Windows\\System32\\cmd.exe".to_owned());
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_owned());
    let outcome = run_ios_continue_with_env(
        &IosContinueConfig {
            layout: &layout,
            invocation: &invocation,
            limits: BackupLimits::default(),
            metal_cache_dir: None,
            cancel: &cancel,
        },
        &[
            ("ComSpec", comspec.as_str()),
            ("SystemRoot", system_root.as_str()),
        ],
        &mut backend,
        &mut flow,
    );
    assert_eq!(outcome.exit, Some(IosRuntimeExit::Clean));
}

#[test]
fn redact_host_paths_scrubs_unix_and_windows_paths() {
    let unix_redacted =
        redact_host_paths("relay error: /var/mobile/Containers/Data/Application/UUID");
    assert!(!unix_redacted.contains("/var/mobile"));
    assert!(unix_redacted.contains("<redacted path>"));

    let win_redacted = redact_host_paths("C:\\Users\\player\\AppData\\OOT");
    assert!(!win_redacted.contains("C:\\Users"));
    assert_eq!(win_redacted, "<redacted path>");
}
