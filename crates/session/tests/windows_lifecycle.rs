// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! Cross-platform integration tests for `oot_session::windows_lifecycle`.
//!
//! Uses `harness = false` so `std::env::current_exe()` acts directly as the
//! authored fake runtime executable when spawned with `image.bin --romfs ... --user ...`
//! on both `ubuntu-latest` and `windows-latest` without external shell tools.

/// No-op entrypoint on non-Linux/non-Windows targets when built with `--all-targets`.
#[cfg(not(any(target_os = "linux", windows)))]
fn main() {}

#[cfg(any(target_os = "linux", windows))]
fn main() {
    desktop_tests::entry();
}

#[cfg(any(target_os = "linux", windows))]
mod desktop_tests {
    use oot_contracts::continue_session::{
        ContinueSession, Event, Exit, SessionError as FlowError, State,
    };
    use oot_contracts::relink_invocation::RuntimeInvocation;
    use oot_contracts::{RuntimeLaunchConfig, SaveSyncStatus};
    use oot_platform_support::windows_fossilize::{
        FossilizeCallerPolicy, NvidiaCacheObservation, ENV_DISABLE_FOSSILIZE, ENV_ENABLE_FOSSILIZE,
        ENV_NV_APP_NAME, ENV_NV_CACHE_PATH, ENV_STEAM_DISABLE_PRECACHE, WARM_STEAM_GLCACHE_BYTES,
    };
    use oot_platform_support::windows_paths::resolve_windows_layout;
    use oot_saves::{
        fingerprint, read_receipt, read_session_state, restore, BackupLimits, LocalOnlyBackend,
        LockError, PostExitOutcome, PreLaunchOutcome, RelayBackend, RelaySessionState, RemoteState,
        SaveRootLock, TransferMode, TransferResult, DEFAULT_KEEP_NEWEST,
    };
    use oot_session::windows_lifecycle::{
        run_windows_continue_with_env, WindowsExitClass, WindowsRunError, WindowsSessionLayout,
        WindowsSessionLayoutError, WindowsSessionReport, WindowsSessionRequest,
    };
    use std::collections::BTreeMap;
    use std::ffi::OsString;
    use std::fs;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static NEXT_ID: AtomicU64 = AtomicU64::new(0);

    /// Dispatches either fake-runtime subprocess mode (`argv[1] == "image.bin"`) or the test runner.
    pub fn entry() {
        let args: Vec<OsString> = std::env::args_os().skip(1).collect();
        if args.first().and_then(|a| a.to_str()) == Some("image.bin") {
            std::process::exit(fake_runtime_main(&args));
        }
        run_test_harness(&args);
    }

    /// Executes the authored fake runtime inside `invocation.cwd`, recording received argv/env,
    /// checking lock contention when requested, writing save data, and exiting with the planned code.
    fn fake_runtime_main(args: &[OsString]) -> i32 {
        let cwd = std::env::current_dir().expect("cwd available");
        let plan_text = fs::read_to_string(cwd.join("fake_plan.txt")).unwrap_or_default();
        let mut exit_code: i32 = 0;
        let mut save_entry: Option<(String, String)> = None;
        let mut check_lock_path: Option<PathBuf> = None;

        for line in plan_text.lines() {
            if let Some(code_str) = line.strip_prefix("exit=") {
                exit_code = code_str.trim().parse::<i32>().unwrap_or(1);
            } else if let Some(spec) = line.strip_prefix("write_save=") {
                if let Some((file, body)) = spec.split_once(':') {
                    save_entry = Some((file.to_owned(), body.to_owned()));
                }
            } else if let Some(lock_str) = line.strip_prefix("assert_lock_busy=") {
                check_lock_path = Some(PathBuf::from(lock_str));
            }
        }

        let rendered_args: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        fs::write(cwd.join("observed_args.txt"), rendered_args.join("\n")).expect("write args");

        let mut env_lines: Vec<String> = std::env::vars_os()
            .filter_map(|(k, v)| Some(format!("{}={}", k.to_str()?, v.to_str()?)))
            .collect();
        env_lines.sort();
        fs::write(cwd.join("observed_env.txt"), env_lines.join("\n")).expect("write env");

        let user_dir = args
            .windows(2)
            .find(|pair| pair[0] == "--user")
            .map(|pair| PathBuf::from(&pair[1]));

        if let (Some(lock_file), Some(saves_dir)) = (&check_lock_path, &user_dir) {
            let lock_status = match SaveRootLock::acquire(lock_file, saves_dir) {
                Err(LockError::Busy) => "busy",
                Ok(_guard) => "unexpectedly_acquired",
                Err(_) => "other_error",
            };
            fs::write(cwd.join("observed_lock.txt"), lock_status).expect("write lock observation");
        }

        if let (Some((file, body)), Some(saves_dir)) = (save_entry, user_dir) {
            fs::write(saves_dir.join(file), body.as_bytes()).expect("write save file");
        }

        exit_code
    }

    /// Runs registered tests, supporting optional Cargo filter substrings while ignoring harness flags.
    fn run_test_harness(args: &[OsString]) {
        let mut filter: Option<String> = None;
        let mut skip_next = false;
        for arg in args {
            if skip_next {
                skip_next = false;
                continue;
            }
            let s = arg.to_string_lossy();
            if s == "--test-threads" || s == "--skip" || s == "--format" || s == "--color" {
                skip_next = true;
                continue;
            }
            if s.starts_with('-') {
                continue;
            }
            filter = Some(s.into_owned());
        }

        let tests: &[(&str, fn())] = &[
            (
                "clean_launch_sanitizes_steam_fossilize_env_writes_config_and_reaches_synced_idle",
                clean_launch_sanitizes_steam_fossilize_env_writes_config_and_reaches_synced_idle,
            ),
            (
                "warm_nvidia_cache_and_explicit_fossilize_opt_in_policies_are_respected",
                warm_nvidia_cache_and_explicit_fossilize_opt_in_policies_are_respected,
            ),
            (
                "nonzero_exit_code_7_is_crash_never_pushes_and_takes_crash_backup_on_next_launch",
                nonzero_exit_code_7_is_crash_never_pushes_and_takes_crash_backup_on_next_launch,
            ),
            (
                "lock_contention_save_folder_mismatch_and_layout_validation",
                lock_contention_save_folder_mismatch_and_layout_validation,
            ),
            (
                "cancellation_before_launch_emits_launch_failed_and_clears_dirty_flag",
                cancellation_before_launch_emits_launch_failed_and_clears_dirty_flag,
            ),
            (
                "r14_prune_backups_retains_five_newest_verified_backups",
                r14_prune_backups_retains_five_newest_verified_backups,
            ),
        ];

        let selected: Vec<&(&str, fn())> = tests
            .iter()
            .filter(|(name, _)| filter.as_ref().is_none_or(|f| name.contains(f.as_str())))
            .collect();

        println!("\nrunning {} tests", selected.len());
        let mut failed = Vec::new();
        for (name, func) in &selected {
            match catch_unwind(AssertUnwindSafe(func)) {
                Ok(()) => println!("test {name} ... ok"),
                Err(_) => {
                    println!("test {name} ... FAILED");
                    failed.push(*name);
                }
            }
        }
        if !failed.is_empty() {
            println!(
                "\ntest result: FAILED. {} passed; {} failed\n",
                selected.len() - failed.len(),
                failed.len()
            );
            std::process::exit(101);
        }
        println!(
            "\ntest result: ok. {} passed; 0 failed; 0 ignored\n",
            selected.len()
        );
    }

    /// Isolated temporary Windows-shaped session layout and fake runtime fixture.
    struct WindowsFixture {
        root: PathBuf,
        layout: WindowsSessionLayout,
        runtime: PathBuf,
    }

    impl WindowsFixture {
        /// Creates a fresh temp directory with non-overlapping `saves`, `save-backups`, `state`, and `game`.
        fn new() -> Self {
            #[cfg(windows)]
            let temp_base = std::env::temp_dir();
            #[cfg(not(windows))]
            let temp_base =
                fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());

            let root = temp_base.join(format!(
                "oot-win-session-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            let roaming = root.join("Roaming").join("OOT-Universal");
            let local = root.join("Local").join("OOT-Universal");
            let layout = WindowsSessionLayout::from_roots(
                roaming.join("saves"),
                roaming.join("save-backups"),
                local.join("state"),
            )
            .expect("valid layout roots");
            layout.ensure_layout().expect("create layout");

            let game = root.join("game");
            fs::create_dir_all(game.join("romfs")).expect("create game/romfs");
            let exe_name = if cfg!(windows) {
                "relink.exe"
            } else {
                "relink"
            };
            let runtime = game.join(exe_name);
            let current_exe = std::env::current_exe().expect("current test executable");
            fs::hard_link(&current_exe, &runtime)
                .or_else(|_| fs::copy(&current_exe, &runtime).map(|_| ()))
                .expect("stage fake runtime binary");

            Self {
                root,
                layout,
                runtime,
            }
        }

        /// Returns the `<root>/game` working directory.
        fn game(&self) -> PathBuf {
            self.root.join("game")
        }

        /// Writes `fake_plan.txt` controlling the next fake-runtime execution.
        fn set_plan(&self, plan: &str) {
            fs::write(self.game().join("fake_plan.txt"), plan).expect("write fake plan");
        }

        /// Builds a default [`RuntimeInvocation`] targeting `self.runtime` and `self.layout.saves`.
        fn invocation(&self) -> RuntimeInvocation {
            RuntimeInvocation::new(
                &RuntimeLaunchConfig::default(),
                &self.runtime,
                &self.layout.saves,
            )
            .expect("build invocation")
        }

        /// Reads the persisted [`RelaySessionState`] from `save-session.json`.
        fn durable(&self) -> RelaySessionState {
            read_session_state(&self.layout.session_state).expect("read session state")
        }

        /// Parses `<game>/observed_env.txt` into a `KEY -> VALUE` map.
        fn observed_env(&self) -> BTreeMap<String, String> {
            let raw = fs::read_to_string(self.game().join("observed_env.txt"))
                .expect("read observed env");
            raw.lines()
                .filter_map(|line| {
                    let (k, v) = line.split_once('=')?;
                    Some((k.to_owned(), v.to_owned()))
                })
                .collect()
        }
    }

    impl Drop for WindowsFixture {
        /// Cleans up the temporary fixture directory tree on drop.
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    /// In-memory online relay backend computing real local fingerprints and recording pushes.
    struct OnlineMemoryBackend {
        remote_revision: Option<String>,
        pushes: usize,
    }

    impl OnlineMemoryBackend {
        /// Constructs an empty online relay backend with no remote revision yet.
        fn new() -> Self {
            Self {
                remote_revision: None,
                pushes: 0,
            }
        }
    }

    impl RelayBackend for OnlineMemoryBackend {
        type Error = String;

        /// Computes a deterministic save-folder fingerprint when at least one regular file exists.
        fn observe_local(&mut self, save_dir: &Path) -> Result<Option<String>, Self::Error> {
            fingerprint(save_dir, &BackupLimits::default()).map_err(|e| e.to_string())
        }

        /// Reports the current online remote state.
        fn observe_remote(&mut self) -> Result<RemoteState, Self::Error> {
            Ok(RemoteState {
                online: true,
                revision: self.remote_revision.clone(),
                held: None,
            })
        }

        /// Pulls remote data (unused in local-origin push tests).
        fn pull(&mut self, _: &Path, _: TransferMode) -> Result<TransferResult, Self::Error> {
            Err("unexpected pull".to_owned())
        }

        /// Records a push of the local save directory and updates `remote_revision`.
        fn push(
            &mut self,
            save_dir: &Path,
            _: TransferMode,
        ) -> Result<TransferResult, Self::Error> {
            self.pushes += 1;
            let rev = self
                .observe_local(save_dir)?
                .unwrap_or_else(|| format!("pushed-{}", self.pushes));
            self.remote_revision = Some(rev.clone());
            Ok(TransferResult {
                revision: rev,
                backup: None,
            })
        }
    }

    /// Appends `SystemRoot` on Windows so spawned test subprocesses always have Win32 CRT roots.
    fn with_platform_base_env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        #[allow(unused_mut)]
        let mut out: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        #[cfg(windows)]
        if let Ok(sys_root) = std::env::var("SystemRoot") {
            if !out
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("SystemRoot"))
            {
                out.push(("SystemRoot".to_owned(), sys_root));
            }
        }
        out
    }

    /// Maps session [`Event`] items into short assertion labels.
    fn event_labels(events: &[Event]) -> Vec<&'static str> {
        events
            .iter()
            .map(|ev| match ev {
                Event::PullCompleted { .. } => "pull-ok",
                Event::PullFailed { .. } => "pull-failed",
                Event::LaunchCompleted { .. } => "launch-ok",
                Event::LaunchFailed { .. } => "launch-failed",
                Event::Exited {
                    outcome: Exit::Clean,
                    ..
                } => "exit-clean",
                Event::Exited {
                    outcome: Exit::Crashed,
                    ..
                } => "exit-crashed",
                Event::PushCompleted { .. } => "push-ok",
                Event::PushFailed { .. } => "push-failed",
            })
            .collect()
    }

    /// Verifies Steam + NVIDIA Fossilize suppression, lock lifetime during gameplay, settings file
    /// creation, and clean post-exit sync to `Idle` + `SaveSyncStatus::Synced`.
    fn clean_launch_sanitizes_steam_fossilize_env_writes_config_and_reaches_synced_idle() {
        let fx = WindowsFixture::new();
        fx.set_plan(&format!(
            "exit=0\nwrite_save=slot1.sav:master-sword\nassert_lock_busy={}\n",
            fx.layout.lock.display()
        ));

        let injected = with_platform_base_env(&[
            ("SteamAppId", "12345"),
            (ENV_ENABLE_FOSSILIZE, "1"),
            (ENV_NV_CACHE_PATH, r"C:\Steam\shadercache"),
            (ENV_NV_APP_NAME, "steamapp_12345"),
            ("HOS_DYNRES", "1"),
            ("hos_env_file", "C:\\bad\\override.txt"),
            ("relInK_no_update_check", "0"),
        ]);

        let cancel = AtomicBool::new(false);
        let invocation = fx.invocation();
        let mut backend = OnlineMemoryBackend::new();
        let mut flow = ContinueSession::new();
        let report: WindowsSessionReport = run_windows_continue_with_env(
            &WindowsSessionRequest {
                layout: &fx.layout,
                invocation: &invocation,
                limits: BackupLimits::default(),
                fossilize_policy: FossilizeCallerPolicy::SuppressUnderSteam,
                nvidia_cache: NvidiaCacheObservation::ColdOrAbsent,
                cancel: &cancel,
            },
            &injected,
            &mut backend,
            &mut flow,
        );

        assert!(
            report.error.is_none(),
            "unexpected error: {:?}",
            report.error
        );
        assert_eq!(report.exit, Some(WindowsExitClass::Clean));
        assert_eq!(flow.state(), State::Idle);
        assert_eq!(report.sync_status, SaveSyncStatus::Synced);
        assert_eq!(
            event_labels(&report.events),
            ["pull-ok", "launch-ok", "exit-clean", "push-ok"]
        );
        assert_eq!(backend.pushes, 1);
        assert!(!fx.durable().dirty_session);
        assert!(!fx.durable().pending_push);

        // Lock was actively held while child runtime executed, and released after return.
        assert_eq!(
            fs::read_to_string(fx.game().join("observed_lock.txt")).unwrap(),
            "busy"
        );
        SaveRootLock::acquire(&fx.layout.lock, &fx.layout.saves)
            .expect("lock released after session completed");

        // Overlay recorded in report.
        let overlay = report
            .fossilize_overlay
            .expect("fossilize overlay recorded");
        assert!(overlay.classification.launched_under_steam);
        assert!(overlay.classification.drop_fossilize);
        assert!(overlay.classification.drop_nv_path);
        assert!(overlay.classification.drop_nv_app_name);

        // Child environment saw Fossilize suppression, NVIDIA removal, and invocation overrides.
        let env = fx.observed_env();
        assert_eq!(env.get(ENV_ENABLE_FOSSILIZE).map(String::as_str), Some("0"));
        assert_eq!(
            env.get(ENV_STEAM_DISABLE_PRECACHE).map(String::as_str),
            Some("1")
        );
        assert_eq!(
            env.get(ENV_DISABLE_FOSSILIZE).map(String::as_str),
            Some("1")
        );
        assert!(
            !env.keys().any(|k| k.eq_ignore_ascii_case(ENV_NV_APP_NAME)),
            "expected {ENV_NV_APP_NAME} removed, got {env:?}"
        );
        assert!(
            !env.keys()
                .any(|k| k.eq_ignore_ascii_case(ENV_NV_CACHE_PATH)),
            "expected {ENV_NV_CACHE_PATH} removed, got {env:?}"
        );
        assert!(!env.keys().any(|k| k.eq_ignore_ascii_case("HOS_DYNRES")));
        assert!(!env.keys().any(|k| k.eq_ignore_ascii_case("HOS_ENV_FILE")));
        assert_eq!(
            env.get("RELINK_NO_UPDATE_CHECK").map(String::as_str),
            Some("1")
        );
        assert_eq!(
            env.keys()
                .filter(|k| k.eq_ignore_ascii_case("RELINK_NO_UPDATE_CHECK"))
                .count(),
            1
        );

        // Runtime config files and save file were written.
        assert!(fx.game().join("relink_options.ini").is_file());
        assert!(fx.game().join("relink_env.txt").is_file());
        assert_eq!(
            fs::read(fx.layout.saves.join("slot1.sav")).unwrap(),
            b"master-sword"
        );
    }

    /// Verifies warm NVIDIA cache preservation and explicit caller opt-in policies.
    fn warm_nvidia_cache_and_explicit_fossilize_opt_in_policies_are_respected() {
        let fx = WindowsFixture::new();
        fx.set_plan("exit=0\n");

        let injected = with_platform_base_env(&[
            ("SteamAppId", "12345"),
            (ENV_ENABLE_FOSSILIZE, "1"),
            (ENV_NV_CACHE_PATH, r"C:\Steam\shadercache"),
            (ENV_NV_APP_NAME, "steamapp_12345"),
        ]);

        // 1. Warm NVIDIA GLCache (>= 512 MiB) preserves NVIDIA vars while suppressing Fossilize.
        let cancel = AtomicBool::new(false);
        let invocation = fx.invocation();
        let mut flow = ContinueSession::new();
        let mut local_backend = LocalOnlyBackend::new(BackupLimits::default());
        let warm_report = run_windows_continue_with_env(
            &WindowsSessionRequest {
                layout: &fx.layout,
                invocation: &invocation,
                limits: BackupLimits::default(),
                fossilize_policy: FossilizeCallerPolicy::SuppressUnderSteam,
                nvidia_cache: NvidiaCacheObservation::SteamCacheBytes(WARM_STEAM_GLCACHE_BYTES),
                cancel: &cancel,
            },
            &injected,
            &mut local_backend,
            &mut flow,
        );
        assert!(warm_report.error.is_none());
        assert_eq!(flow.state(), State::Idle);
        assert_eq!(warm_report.sync_status, SaveSyncStatus::OfflineDeferred);
        let warm_env = fx.observed_env();
        assert_eq!(
            warm_env.get(ENV_ENABLE_FOSSILIZE).map(String::as_str),
            Some("0")
        );
        assert_eq!(
            warm_env.get(ENV_NV_CACHE_PATH).map(String::as_str),
            Some(r"C:\Steam\shadercache")
        );
        assert_eq!(
            warm_env.get(ENV_NV_APP_NAME).map(String::as_str),
            Some("steamapp_12345")
        );

        // 2. ExplicitOptIn leaves inherited `ENABLE_VK_LAYER_VALVE_steam_fossilize_1=1` intact.
        let mut opt_in_flow = ContinueSession::new();
        let opt_in_report = run_windows_continue_with_env(
            &WindowsSessionRequest {
                layout: &fx.layout,
                invocation: &invocation,
                limits: BackupLimits::default(),
                fossilize_policy: FossilizeCallerPolicy::ExplicitOptIn,
                nvidia_cache: NvidiaCacheObservation::ColdOrAbsent,
                cancel: &cancel,
            },
            &injected,
            &mut local_backend,
            &mut opt_in_flow,
        );
        assert!(opt_in_report.error.is_none());
        assert!(opt_in_report.fossilize_overlay.unwrap().caller_opted_in);
        let opt_in_env = fx.observed_env();
        assert_eq!(
            opt_in_env.get(ENV_ENABLE_FOSSILIZE).map(String::as_str),
            Some("1")
        );
    }

    /// Verifies non-zero exit (`Code(7)`) is treated as a crash, never pushes, and takes a crash backup on next launch.
    fn nonzero_exit_code_7_is_crash_never_pushes_and_takes_crash_backup_on_next_launch() {
        let fx = WindowsFixture::new();
        fx.set_plan("exit=7\nwrite_save=slot1.sav:partial-dirty-progress\n");

        let env = with_platform_base_env(&[]);
        let cancel = AtomicBool::new(false);
        let invocation = fx.invocation();
        let mut backend = OnlineMemoryBackend::new();
        let mut flow = ContinueSession::new();

        let crash_report = run_windows_continue_with_env(
            &WindowsSessionRequest {
                layout: &fx.layout,
                invocation: &invocation,
                limits: BackupLimits::default(),
                fossilize_policy: FossilizeCallerPolicy::default(),
                nvidia_cache: NvidiaCacheObservation::default(),
                cancel: &cancel,
            },
            &env,
            &mut backend,
            &mut flow,
        );

        assert_eq!(crash_report.exit, Some(WindowsExitClass::Code(7)));
        assert_eq!(
            event_labels(&crash_report.events),
            ["pull-ok", "launch-ok", "exit-crashed"]
        );
        assert_eq!(
            flow.state(),
            State::Failed {
                error: FlowError::Crashed
            }
        );
        assert!(matches!(
            crash_report.post_exit,
            Some(PostExitOutcome::CrashPreserved { backup: Some(_) })
        ));
        assert_eq!(crash_report.sync_status, SaveSyncStatus::PendingPush);
        assert_eq!(backend.pushes, 0, "crashed session must never push");
        assert!(fx.durable().dirty_session);

        // Next clean launch detects the dirty session and takes a pre-launch crash backup.
        fx.set_plan("exit=0\n");
        let mut next_flow = ContinueSession::new();
        let next_report = run_windows_continue_with_env(
            &WindowsSessionRequest {
                layout: &fx.layout,
                invocation: &invocation,
                limits: BackupLimits::default(),
                fossilize_policy: FossilizeCallerPolicy::default(),
                nvidia_cache: NvidiaCacheObservation::default(),
                cancel: &cancel,
            },
            &env,
            &mut backend,
            &mut next_flow,
        );
        assert!(next_report.error.is_none(), "{:?}", next_report.error);
        assert_eq!(next_report.exit, Some(WindowsExitClass::Clean));
        assert_eq!(next_flow.state(), State::Idle);
        let took_crash_backup = match &next_report.pre_launch {
            Some(
                PreLaunchOutcome::PushedLocalAndLaunch { crash_backup, .. }
                | PreLaunchOutcome::LaunchClean { crash_backup, .. }
                | PreLaunchOutcome::LaunchOffline { crash_backup, .. },
            ) => crash_backup.is_some(),
            _ => false,
        };
        assert!(
            took_crash_backup,
            "expected pre-launch crash_backup.is_some(), got {:?}",
            next_report.pre_launch
        );
        assert!(!fx.durable().dirty_session);
    }

    /// Verifies concurrent `SaveRootLock` contention, `--user` folder mismatch, and layout root checks.
    fn lock_contention_save_folder_mismatch_and_layout_validation() {
        let fx = WindowsFixture::new();
        fx.set_plan("exit=0\n");
        let env = with_platform_base_env(&[]);
        let cancel = AtomicBool::new(false);

        // 1. Held lock fails closed with `LockError::Busy` -> `PullFailed` before spawning.
        let held = SaveRootLock::acquire(&fx.layout.lock, &fx.layout.saves).expect("hold lock");
        let mut locked_flow = ContinueSession::new();
        let locked_report = run_windows_continue_with_env(
            &WindowsSessionRequest {
                layout: &fx.layout,
                invocation: &fx.invocation(),
                limits: BackupLimits::default(),
                fossilize_policy: FossilizeCallerPolicy::default(),
                nvidia_cache: NvidiaCacheObservation::default(),
                cancel: &cancel,
            },
            &env,
            &mut LocalOnlyBackend::new(BackupLimits::default()),
            &mut locked_flow,
        );
        assert!(matches!(
            locked_report.error,
            Some(WindowsRunError::Lock(LockError::Busy))
        ));
        assert_eq!(event_labels(&locked_report.events), ["pull-failed"]);
        assert_eq!(
            locked_flow.state(),
            State::Failed {
                error: FlowError::PullFailed
            }
        );
        assert!(!fx.game().join("observed_args.txt").exists());
        drop(held);

        // 2. `--user` folder mismatch fails closed with `SaveFolderMismatch`.
        let other_saves = fx.root.join("other-saves");
        fs::create_dir_all(&other_saves).unwrap();
        let mismatched_inv =
            RuntimeInvocation::new(&RuntimeLaunchConfig::default(), &fx.runtime, &other_saves)
                .unwrap();
        let mut mismatch_flow = ContinueSession::new();
        let mismatch_report = run_windows_continue_with_env(
            &WindowsSessionRequest {
                layout: &fx.layout,
                invocation: &mismatched_inv,
                limits: BackupLimits::default(),
                fossilize_policy: FossilizeCallerPolicy::default(),
                nvidia_cache: NvidiaCacheObservation::default(),
                cancel: &cancel,
            },
            &env,
            &mut LocalOnlyBackend::new(BackupLimits::default()),
            &mut mismatch_flow,
        );
        assert!(matches!(
            mismatch_report.error,
            Some(WindowsRunError::SaveFolderMismatch)
        ));
        assert_eq!(event_labels(&mismatch_report.events), ["pull-failed"]);
        assert!(!fx.game().join("observed_args.txt").exists());

        // 3. Layout mapping and root validation (`from_windows_app_layout`, `from_roots`, symlinks).
        let app_layout = resolve_windows_layout(
            Some(r"C:\Users\Player\AppData\Local"),
            Some(r"C:\Users\Player\AppData\Roaming"),
        )
        .unwrap();
        let mapped = WindowsSessionLayout::from_windows_app_layout(&app_layout);
        assert_eq!(
            mapped.saves,
            PathBuf::from(r"C:\Users\Player\AppData\Roaming\OOT-Universal\saves")
        );
        assert_eq!(
            mapped.backups,
            PathBuf::from(r"C:\Users\Player\AppData\Roaming\OOT-Universal\save-backups")
        );
        assert_eq!(
            mapped.state_dir,
            PathBuf::from(r"C:\Users\Player\AppData\Local\OOT-Universal").join("state")
        );
        assert_eq!(
            mapped.session_state,
            mapped.state_dir.join("save-session.json")
        );
        assert_eq!(mapped.lock, mapped.state_dir.join("save.lock"));

        assert_eq!(
            WindowsSessionLayout::from_roots(
                PathBuf::from("relative/saves"),
                fx.layout.backups.clone(),
                fx.layout.state_dir.clone(),
            ),
            Err(WindowsSessionLayoutError::RelativePath)
        );
        assert_eq!(
            WindowsSessionLayout::from_roots(
                fx.root.join("saves").join("..").join("escaped"),
                fx.layout.backups.clone(),
                fx.layout.state_dir.clone(),
            ),
            Err(WindowsSessionLayoutError::Traversal)
        );
        assert_eq!(
            WindowsSessionLayout::from_roots(
                fx.root.join("shared"),
                fx.root.join("shared").join("nested-backups"),
                fx.layout.state_dir.clone(),
            ),
            Err(WindowsSessionLayoutError::OverlappingRoots)
        );

        #[cfg(unix)]
        {
            let real_dir = fx.root.join("real-saves");
            let link_dir = fx.root.join("link-saves");
            fs::create_dir_all(&real_dir).unwrap();
            std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();
            let link_layout = WindowsSessionLayout::from_roots(
                link_dir,
                fx.root.join("distinct-backups"),
                fx.root.join("distinct-state"),
            )
            .unwrap();
            assert!(matches!(
                link_layout.ensure_layout(),
                Err(WindowsSessionLayoutError::SymlinkOrReparse(_))
            ));
        }
    }

    /// Verifies cancellation before launch emits `LaunchFailed` and clears `dirty_session` without writing files.
    fn cancellation_before_launch_emits_launch_failed_and_clears_dirty_flag() {
        let fx = WindowsFixture::new();
        fx.set_plan("exit=0\nwrite_save=slot1.sav:should-not-run\n");
        let env = with_platform_base_env(&[]);
        let cancel = AtomicBool::new(true);
        let invocation = fx.invocation();
        let mut flow = ContinueSession::new();

        let report = run_windows_continue_with_env(
            &WindowsSessionRequest {
                layout: &fx.layout,
                invocation: &invocation,
                limits: BackupLimits::default(),
                fossilize_policy: FossilizeCallerPolicy::default(),
                nvidia_cache: NvidiaCacheObservation::default(),
                cancel: &cancel,
            },
            &env,
            &mut LocalOnlyBackend::new(BackupLimits::default()),
            &mut flow,
        );

        assert!(matches!(report.error, Some(WindowsRunError::Cancelled)));
        assert_eq!(event_labels(&report.events), ["pull-ok", "launch-failed"]);
        assert_eq!(
            flow.state(),
            State::Failed {
                error: FlowError::LaunchFailed
            }
        );
        assert!(!fx.durable().dirty_session);
        assert!(report.exit.is_none());
        assert!(!fx.game().join("relink_options.ini").exists());
        assert!(!fx.game().join("observed_args.txt").exists());
        assert!(!fx.layout.saves.join("slot1.sav").exists());
    }

    /// Verifies R14 `prune_backups` retention keeps the 5 newest verified backups under `WindowsSessionLayout`.
    fn r14_prune_backups_retains_five_newest_verified_backups() {
        let fx = WindowsFixture::new();
        let env = with_platform_base_env(&[]);
        let cancel = AtomicBool::new(false);
        let invocation = fx.invocation();
        let mut backend = LocalOnlyBackend::new(BackupLimits::default());

        let mut last_backup = None;
        for round in 0..7u8 {
            fx.set_plan(&format!("exit=7\nwrite_save=slot.bin:round-{round}\n"));
            let mut flow = ContinueSession::new();
            let report = run_windows_continue_with_env(
                &WindowsSessionRequest {
                    layout: &fx.layout,
                    invocation: &invocation,
                    limits: BackupLimits::default(),
                    fossilize_policy: FossilizeCallerPolicy::default(),
                    nvidia_cache: NvidiaCacheObservation::default(),
                    cancel: &cancel,
                },
                &env,
                &mut backend,
                &mut flow,
            );
            assert_eq!(report.exit, Some(WindowsExitClass::Code(7)));
            if let Some(PostExitOutcome::CrashPreserved {
                backup: Some(recovery),
            }) = report.post_exit
            {
                last_backup = Some(recovery.backup_root);
            }
        }

        let mut kept: Vec<PathBuf> = fs::read_dir(&fx.layout.backups)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("update-"))
            })
            .collect();
        kept.sort();
        assert_eq!(kept.len(), DEFAULT_KEEP_NEWEST);
        assert_eq!(DEFAULT_KEEP_NEWEST, 5);
        let newest = last_backup.expect("recorded newest crash backup");
        assert!(kept.contains(&newest), "newest backup must be retained");

        assert_eq!(
            fs::read(fx.layout.saves.join("slot.bin")).unwrap(),
            b"round-6"
        );
        read_receipt(&newest, &BackupLimits::default()).expect("valid newest receipt");
        let restored = fx.root.join("restored");
        fs::create_dir_all(&restored).unwrap();
        restore(&newest, &restored, &BackupLimits::default()).expect("restore newest backup");
        assert_eq!(fs::read(restored.join("slot.bin")).unwrap(), b"round-6");
    }
}
