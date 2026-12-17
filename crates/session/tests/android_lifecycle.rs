// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! Cross-OS Unix integration tests for `oot_session::android_lifecycle`.
//!
//! Runs on Linux CI and Android using authored `/bin/sh` fake runtime scripts
//! (zero game bytes), and compiles cleanly with zero warnings on macOS/Windows.

#[cfg(any(target_os = "linux", target_os = "android"))]
mod android_tests {
    use oot_contracts::continue_session::{ContinueSession, Event, Exit, State};
    use oot_contracts::relink_invocation::RuntimeInvocation;
    use oot_contracts::{RuntimeLaunchConfig, SaveSyncStatus};
    use oot_saves::{
        fingerprint, run_after_verified_backup, write_session_state_atomic, BackupLimits,
        LocalOnlyBackend, LockError, PostExitOutcome, PreLaunchOutcome, RelayBackend,
        RelaySessionState, RemoteState, SaveRootLock, TransferMode, TransferResult,
        DEFAULT_KEEP_NEWEST,
    };
    use oot_session::android_lifecycle::{
        redact_host_paths, run_android_continue_with_env, AndroidContinueConfig, AndroidRunError,
        AndroidRuntimeExit, AndroidSessionLayout, AndroidSessionLayoutError,
        ENV_RELINK_NO_UPDATE_CHECK, ENV_VULKAN_SHADER_CACHE_DIR,
    };
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(label: &str) -> Self {
            let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
            let base =
                fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
            let path = base.join(format!(
                "oot-android-session-{label}-{}-{}-{seq}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// Writes an executable `/bin/sh` fake runtime script in `dir`.
    fn write_fake_runtime(dir: &Path, body: &str) -> PathBuf {
        let script_path = dir.join("librelink_game.so");
        let content = format!("#!/bin/sh\nset -eu\n{body}\n");
        fs::write(&script_path, content).unwrap();
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();
        script_path
    }

    /// In-memory relay backend that tracks pull/push calls and supports remote save snapshots.
    struct MemoryRelayBackend {
        limits: BackupLimits,
        remote_rev: Option<String>,
        remote_files: BTreeMap<String, Vec<u8>>,
        push_calls: usize,
        pull_calls: usize,
    }

    impl MemoryRelayBackend {
        fn new(limits: BackupLimits) -> Self {
            Self {
                limits,
                remote_rev: None,
                remote_files: BTreeMap::new(),
                push_calls: 0,
                pull_calls: 0,
            }
        }

        fn seed_remote(&mut self, rev: &str, files: &[(&str, &[u8])]) {
            self.remote_rev = Some(rev.to_owned());
            self.remote_files.clear();
            for (name, data) in files {
                self.remote_files.insert((*name).to_owned(), data.to_vec());
            }
        }
    }

    impl RelayBackend for MemoryRelayBackend {
        type Error = String;

        fn observe_local(&mut self, save_dir: &Path) -> Result<Option<String>, Self::Error> {
            fingerprint(save_dir, &self.limits).map_err(|e| e.to_string())
        }

        fn observe_remote(&mut self) -> Result<RemoteState, Self::Error> {
            Ok(RemoteState {
                online: true,
                revision: self.remote_rev.clone(),
                held: None,
            })
        }

        fn pull(
            &mut self,
            into: &Path,
            _mode: TransferMode,
        ) -> Result<TransferResult, Self::Error> {
            self.pull_calls += 1;
            fs::create_dir_all(into).map_err(|e| e.to_string())?;
            for (name, data) in &self.remote_files {
                let target = into.join(name);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                fs::write(&target, data).map_err(|e| e.to_string())?;
            }
            let rev = self
                .remote_rev
                .clone()
                .unwrap_or_else(|| "rev-1".to_owned());
            Ok(TransferResult {
                revision: rev,
                backup: None,
            })
        }

        fn push(
            &mut self,
            from: &Path,
            _mode: TransferMode,
        ) -> Result<TransferResult, Self::Error> {
            self.push_calls += 1;
            let rev = self
                .observe_local(from)?
                .unwrap_or_else(|| format!("rev-{}", self.push_calls + 1));
            self.remote_files.clear();
            if let Ok(entries) = fs::read_dir(from) {
                for entry in entries.flatten() {
                    if entry.file_type().is_ok_and(|t| t.is_file()) {
                        let name = entry.file_name().to_string_lossy().into_owned();
                        let data = fs::read(entry.path()).map_err(|e| e.to_string())?;
                        self.remote_files.insert(name, data);
                    }
                }
            }
            self.remote_rev = Some(rev.clone());
            Ok(TransferResult {
                revision: rev,
                backup: None,
            })
        }
    }

    #[test]
    fn resolves_layout_from_context_dirs_enforces_0700_and_rejects_symlinks() {
        let root = TestDir::new("layout");
        let files_dir = root.0.join("files");
        let no_backup_dir = root.0.join("no_backup");
        let cache_dir = root.0.join("cache");
        fs::create_dir(&files_dir).unwrap();
        fs::create_dir(&no_backup_dir).unwrap();
        fs::create_dir(&cache_dir).unwrap();

        let layout =
            AndroidSessionLayout::resolve_from_context_dirs(&files_dir, &no_backup_dir, &cache_dir)
                .unwrap();
        assert_eq!(layout.state_dir, files_dir.join("oot-universal"));
        assert_eq!(layout.saves, files_dir.join("oot-universal").join("saves"));
        assert_eq!(
            layout.backups,
            no_backup_dir.join("oot-universal").join("save-backups")
        );
        assert_eq!(
            layout.settings,
            files_dir.join("oot-universal").join("settings.json")
        );
        assert_eq!(
            layout.session_state,
            files_dir.join("oot-universal").join("relay-session.json")
        );
        assert_eq!(
            layout.lock,
            files_dir.join("oot-universal").join("save.lock")
        );
        assert_eq!(
            layout.shader_cache,
            cache_dir.join("oot-universal").join("vulkan-shader-cache")
        );

        layout.ensure_layout().unwrap();
        for dir in [
            &layout.state_dir,
            &layout.saves,
            &layout.backups,
            &layout.shader_cache,
        ] {
            let mode = fs::symlink_metadata(dir).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700, "expected 0700 permissions on {dir:?}");
        }

        // Symlink ancestor must be rejected without leaking host paths.
        let outside = TestDir::new("outside");
        let bad_files = root.0.join("bad_files");
        fs::create_dir(&bad_files).unwrap();
        symlink(&outside.0, bad_files.join("oot-universal")).unwrap();
        let err =
            AndroidSessionLayout::resolve_from_context_dirs(&bad_files, &no_backup_dir, &cache_dir)
                .unwrap_err();
        assert!(matches!(err, AndroidSessionLayoutError::Symlink(_)));
        assert!(!err.to_string().contains(root.0.to_string_lossy().as_ref()));
    }

    #[test]
    fn happy_path_continue_pulls_scrubs_env_pushes_and_prunes_r14_backups() {
        let root = TestDir::new("happy");
        let files_dir = root.0.join("files");
        let no_backup_dir = root.0.join("no_backup");
        let cache_dir = root.0.join("cache");
        let runtime_dir = root.0.join("runtime");
        for d in [&files_dir, &no_backup_dir, &cache_dir, &runtime_dir] {
            fs::create_dir(d).unwrap();
        }

        let layout =
            AndroidSessionLayout::resolve_from_context_dirs(&files_dir, &no_backup_dir, &cache_dir)
                .unwrap();
        layout.ensure_layout().unwrap();

        // Seed 6 existing verified backups inside layout.backups and match baseline to local saves
        // so `pre_launch` pulls remote cleanly, creates a 7th pre-pull backup, and invokes R14
        // pruning down to DEFAULT_KEEP_NEWEST (5).
        let limits = BackupLimits::default();
        fs::write(layout.saves.join("seed.sav"), b"seed-v0").unwrap();
        for _ in 0..6 {
            run_after_verified_backup(&layout.saves, &layout.backups, &limits, || Ok::<(), ()>(()))
                .unwrap();
        }
        let local_fp = fingerprint(&layout.saves, &limits).unwrap();
        write_session_state_atomic(
            &layout.session_state,
            &RelaySessionState {
                baseline: local_fp,
                pending_push: false,
                dirty_session: false,
            },
        )
        .unwrap();

        let script = write_fake_runtime(
            &runtime_dir,
            r#"
env | sort > observed_env.txt
printf '%s\n' "$@" > observed_args.txt
user_dir=""
while [ $# -gt 0 ]; do
    if [ "$1" = "--user" ]; then
        shift
        user_dir="$1"
    fi
    shift || true
done
printf 'post-session-android-save' > "$user_dir/slot1.sav"
exit 0
"#,
        );

        let launch_cfg = RuntimeLaunchConfig::from_settings(&Default::default()).unwrap();
        let invocation = RuntimeInvocation::new(&launch_cfg, &script, &layout.saves).unwrap();

        let mut backend = MemoryRelayBackend::new(limits);
        backend.seed_remote("rev-remote-1", &[("remote.sav", b"from-remote")]);

        let cancel = AtomicBool::new(false);
        let mut flow = ContinueSession::new();
        let inherited = vec![
            ("PATH", "/usr/bin:/bin"),
            ("LD_PRELOAD", "/data/local/tmp/evil.so"),
            ("LD_LIBRARY_PATH", "/data/local/tmp/libs"),
            ("DYLD_INSERT_LIBRARIES", "/tmp/evil.dylib"),
            ("RELINK_NO_UPDATE_CHECK", "0"),
            ("KEEP_ME", "yes"),
        ];

        let outcome = run_android_continue_with_env(
            &AndroidContinueConfig {
                layout: &layout,
                invocation: &invocation,
                limits,
                shader_cache_dir: None,
                cancel: &cancel,
            },
            &inherited,
            &mut backend,
            &mut flow,
        );

        assert!(
            outcome.error.is_none(),
            "unexpected error: {:?}",
            outcome.error
        );
        assert_eq!(outcome.exit, Some(AndroidRuntimeExit::Clean));
        assert!(matches!(
            outcome.pre_launch,
            Some(PreLaunchOutcome::PulledAndLaunch { .. })
        ));
        assert!(matches!(
            outcome.post_exit,
            Some(PostExitOutcome::Pushed { .. })
        ));
        assert_eq!(outcome.sync_status, SaveSyncStatus::Synced);
        assert_eq!(flow.state(), State::Idle);
        assert_eq!(backend.pull_calls, 1);
        assert_eq!(backend.push_calls, 1);
        assert_eq!(
            backend.remote_files.get("slot1.sav").map(Vec::as_slice),
            Some(b"post-session-android-save".as_slice())
        );

        // Verify env scrubbing, R11 flag, and Vulkan shader cache dir.
        let observed_env = fs::read_to_string(runtime_dir.join("observed_env.txt")).unwrap();
        assert!(!observed_env.contains("LD_PRELOAD="));
        assert!(!observed_env.contains("LD_LIBRARY_PATH="));
        assert!(!observed_env.contains("DYLD_INSERT_LIBRARIES="));
        assert!(observed_env.contains(&format!("{ENV_RELINK_NO_UPDATE_CHECK}=1")));
        assert!(observed_env.contains(&format!(
            "{ENV_VULKAN_SHADER_CACHE_DIR}={}",
            layout.shader_cache.display()
        )));
        assert!(observed_env.contains("KEEP_ME=yes"));

        // Verify R14 backup pruning ran during pre_launch (kept exactly DEFAULT_KEEP_NEWEST verified backups).
        let remaining_backups = fs::read_dir(&layout.backups)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .count();
        assert_eq!(
            remaining_backups, DEFAULT_KEEP_NEWEST,
            "expected exactly {DEFAULT_KEEP_NEWEST} backups after R14 prune, got {remaining_backups}"
        );
    }

    #[test]
    fn nonzero_exit_is_crash_and_skips_push() {
        let root = TestDir::new("crash");
        let files_dir = root.0.join("files");
        let no_backup_dir = root.0.join("no_backup");
        let cache_dir = root.0.join("cache");
        let runtime_dir = root.0.join("runtime");
        for d in [&files_dir, &no_backup_dir, &cache_dir, &runtime_dir] {
            fs::create_dir(d).unwrap();
        }

        let layout =
            AndroidSessionLayout::resolve_from_context_dirs(&files_dir, &no_backup_dir, &cache_dir)
                .unwrap();
        let script = write_fake_runtime(&runtime_dir, "exit 9");
        let launch_cfg = RuntimeLaunchConfig::from_settings(&Default::default()).unwrap();
        let invocation = RuntimeInvocation::new(&launch_cfg, &script, &layout.saves).unwrap();

        let limits = BackupLimits::default();
        let mut backend = MemoryRelayBackend::new(limits);
        let cancel = AtomicBool::new(false);
        let mut flow = ContinueSession::new();
        let inherited = vec![("PATH", "/usr/bin:/bin")];

        let outcome = run_android_continue_with_env(
            &AndroidContinueConfig {
                layout: &layout,
                invocation: &invocation,
                limits,
                shader_cache_dir: None,
                cancel: &cancel,
            },
            &inherited,
            &mut backend,
            &mut flow,
        );

        assert!(
            outcome.error.is_none(),
            "unexpected error: {:?}",
            outcome.error
        );
        assert_eq!(outcome.exit, Some(AndroidRuntimeExit::Code(9)));
        assert_eq!(backend.push_calls, 0, "crash exit must never push");
        assert!(matches!(
            outcome.post_exit,
            Some(PostExitOutcome::CrashPreserved { .. })
        ));
        assert_eq!(outcome.sync_status, SaveSyncStatus::PendingPush);
        assert!(outcome.events.iter().any(|e| matches!(
            e,
            Event::Exited {
                outcome: Exit::Crashed,
                ..
            }
        )));
    }

    #[test]
    fn lock_held_elsewhere_returns_held_elsewhere_status() {
        let root = TestDir::new("lock-busy");
        let files_dir = root.0.join("files");
        let no_backup_dir = root.0.join("no_backup");
        let cache_dir = root.0.join("cache");
        let runtime_dir = root.0.join("runtime");
        for d in [&files_dir, &no_backup_dir, &cache_dir, &runtime_dir] {
            fs::create_dir(d).unwrap();
        }

        let layout =
            AndroidSessionLayout::resolve_from_context_dirs(&files_dir, &no_backup_dir, &cache_dir)
                .unwrap();
        layout.ensure_layout().unwrap();

        let _held_lock = SaveRootLock::acquire(&layout.lock, &layout.saves).unwrap();

        let script = write_fake_runtime(&runtime_dir, "exit 0");
        let launch_cfg = RuntimeLaunchConfig::from_settings(&Default::default()).unwrap();
        let invocation = RuntimeInvocation::new(&launch_cfg, &script, &layout.saves).unwrap();

        let limits = BackupLimits::default();
        let mut backend = LocalOnlyBackend::new(limits);
        let cancel = AtomicBool::new(false);
        let mut flow = ContinueSession::new();
        let inherited = vec![("PATH", "/usr/bin:/bin")];

        let outcome = run_android_continue_with_env(
            &AndroidContinueConfig {
                layout: &layout,
                invocation: &invocation,
                limits,
                shader_cache_dir: None,
                cancel: &cancel,
            },
            &inherited,
            &mut backend,
            &mut flow,
        );

        assert!(matches!(
            outcome.error,
            Some(AndroidRunError::Lock(LockError::Busy))
        ));
        assert_eq!(outcome.sync_status, SaveSyncStatus::HeldElsewhere);
        assert!(outcome.exit.is_none());
    }

    #[test]
    fn m10_redacts_android_host_paths_from_diagnostics() {
        assert_eq!(
            redact_host_paths(
                "relay failed: /data/user/0/org.ootuniversal.app/files/oot-universal/saves"
            ),
            "relay failed: <redacted path>"
        );
        assert_eq!(
            redact_host_paths("/data/user/0/org.ootuniversal.app/cache/vulkan"),
            "<redacted path>"
        );
        assert_eq!(
            redact_host_paths("plain diagnostic message"),
            "plain diagnostic message"
        );

        let err = AndroidRunError::Relay(
            "failed reading /data/user/0/org.ootuniversal.app/files/oot-universal/relay-session.json"
                .to_owned(),
        );
        let rendered = err.to_string();
        assert!(!rendered.contains("/data/user/0"));
        assert!(rendered.contains("<redacted path>"));
    }
}
