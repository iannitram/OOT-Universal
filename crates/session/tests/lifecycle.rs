//! Session runner tests against authored fake runtime executables.
#![cfg(target_os = "linux")]

use oot_contracts::continue_session::SessionError as FlowError;
use oot_contracts::continue_session::{ContinueSession, Event, Exit, State};
use oot_contracts::relink_invocation::RuntimeInvocation;
use oot_contracts::{RuntimeLaunchConfig, SaveSyncFailure, SaveSyncStatus};
use oot_platform_support::linux_launch::{DirectReason, LaunchRoute, ScopeOptions};
use oot_platform_support::linux_paths::{resolve_linux_save_layout, LinuxSaveLayout};
use oot_saves::{
    read_receipt, read_session_state, restore, BackupLimits, LocalOnlyBackend, LockError,
    PostExitOutcome, PreLaunchOutcome, RelayBackend, RelaySessionState, RemoteState, RetryOutcome,
    SaveRootLock, TransferMode, TransferResult, DEFAULT_KEEP_NEWEST,
};
use oot_session::{
    classify_exit, run_continue, ExitClass, RunError, SessionReport, SessionRequest,
};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

static NEXT: AtomicU64 = AtomicU64::new(0);
// Writing an executable fixture while another test forks can make the exec fail
// with ETXTBSY, so every test runs alone.
static SERIAL: Mutex<()> = Mutex::new(());

struct Fixture {
    _guard: MutexGuard<'static, ()>,
    root: PathBuf,
    layout: LinuxSaveLayout,
    runtime: PathBuf,
}

impl Fixture {
    /// `script` is the body of the fake runtime, run by `/bin/sh` in the game folder.
    fn new(script: &str) -> Self {
        let guard = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!(
            "oot-session-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let data = root.join("data");
        let state = root.join("state");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&state).unwrap();
        let layout = resolve_linux_save_layout(
            Some(data.as_os_str()),
            Some(state.as_os_str()),
            Some(root.as_os_str()),
        )
        .unwrap();
        layout.ensure_layout().unwrap();
        let game = root.join("game");
        fs::create_dir_all(&game).unwrap();
        let runtime = game.join("fake-runtime");
        fs::write(&runtime, format!("#!/bin/sh\n{script}\n")).unwrap();
        fs::set_permissions(&runtime, fs::Permissions::from_mode(0o755)).unwrap();
        Self {
            _guard: guard,
            root,
            layout,
            runtime,
        }
    }

    fn game(&self) -> PathBuf {
        self.root.join("game")
    }

    fn write_save(&self, bytes: &[u8]) {
        fs::write(self.layout.saves.join("slot.bin"), bytes).unwrap();
    }

    fn invocation(&self) -> RuntimeInvocation {
        RuntimeInvocation::new(
            &RuntimeLaunchConfig::default(),
            &self.runtime,
            &self.layout.saves,
        )
        .unwrap()
    }

    fn run_with<B: RelayBackend>(
        &self,
        invocation: &RuntimeInvocation,
        cancelled: bool,
        backend: &mut B,
        flow: &mut ContinueSession,
    ) -> SessionReport {
        let cancel = AtomicBool::new(cancelled);
        run_continue(
            &SessionRequest {
                layout: &self.layout,
                invocation,
                scope: &ScopeOptions::default(),
                limits: BackupLimits::default(),
                cancel: &cancel,
            },
            backend,
            flow,
        )
    }

    fn run<B: RelayBackend>(&self, backend: &mut B) -> (SessionReport, ContinueSession) {
        let mut flow = ContinueSession::new();
        let report = self.run_with(&self.invocation(), false, backend, &mut flow);
        (report, flow)
    }

    fn durable(&self) -> RelaySessionState {
        read_session_state(&self.layout.session_state).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn local() -> LocalOnlyBackend {
    LocalOnlyBackend::new(BackupLimits::default())
}

fn kinds(events: &[Event]) -> Vec<&'static str> {
    events
        .iter()
        .map(|event| match event {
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

#[test]
fn exit_status_zero_is_clean_and_everything_else_is_a_crash() {
    assert_eq!(classify_exit(ExitStatus::from_raw(0)), ExitClass::Clean);
    // from_raw takes a wait status: code << 8, or the bare signal number.
    assert_eq!(
        classify_exit(ExitStatus::from_raw(1 << 8)),
        ExitClass::Code(1)
    );
    assert_eq!(classify_exit(ExitStatus::from_raw(9)), ExitClass::Signal(9));
    assert!(!ExitClass::Code(2).is_clean());
    assert!(!ExitClass::Signal(11).is_clean());
    assert!(ExitClass::Clean.is_clean());
}

#[test]
fn clean_exit_runs_every_step_and_clears_the_dirty_flag() {
    let fx = Fixture::new("printf '%s\\n' \"$@\" > args.txt\nexit 0");
    fx.write_save(b"one");
    let (report, flow) = fx.run(&mut local());

    assert!(report.error.is_none(), "{:?}", report.error);
    assert_eq!(
        kinds(&report.events),
        ["pull-ok", "launch-ok", "exit-clean", "push-ok"]
    );
    assert_eq!(flow.state(), State::Idle);
    assert_eq!(report.exit, Some(ExitClass::Clean));
    assert_eq!(
        report.route,
        Some(LaunchRoute::Direct(DirectReason::NoRunner))
    );
    assert!(matches!(
        report.pre_launch,
        Some(PreLaunchOutcome::LaunchOffline {
            local_present: true,
            ..
        })
    ));
    assert_eq!(report.post_exit, Some(PostExitOutcome::DeferredOffline));
    assert_eq!(report.sync_status, SaveSyncStatus::OfflineDeferred);
    let state = fx.durable();
    assert!(!state.dirty_session);
    assert!(state.pending_push);

    // The runtime got the pinned argv, with the launcher-owned save folder.
    let args = fs::read_to_string(fx.game().join("args.txt")).unwrap();
    let lines: Vec<&str> = args.lines().collect();
    assert_eq!(lines[0], "image.bin");
    assert_eq!(lines[3], "--user");
    assert_eq!(Path::new(lines[4]), fx.layout.saves);
    // Settings were written before the start.
    assert!(fx.game().join("relink_options.ini").is_file());
}

#[test]
fn nonzero_exit_is_a_crash_that_keeps_a_backup_and_never_pushes() {
    let fx = Fixture::new("exit 3");
    fx.write_save(b"progress");
    let (report, flow) = fx.run(&mut local());

    assert_eq!(report.exit, Some(ExitClass::Code(3)));
    assert_eq!(
        kinds(&report.events),
        ["pull-ok", "launch-ok", "exit-crashed"]
    );
    assert_eq!(
        flow.state(),
        State::Failed {
            error: FlowError::Crashed
        }
    );
    match &report.post_exit {
        Some(PostExitOutcome::CrashPreserved { backup: Some(_) }) => {}
        other => panic!("expected a crash backup, got {other:?}"),
    }
    assert_eq!(report.sync_status, SaveSyncStatus::PendingPush);
    assert!(fx.durable().dirty_session);
}

#[test]
fn a_runtime_that_kills_itself_is_a_crash_by_signal() {
    let fx = Fixture::new("kill -9 $$");
    fx.write_save(b"progress");
    let (report, _flow) = fx.run(&mut local());
    assert_eq!(report.exit, Some(ExitClass::Signal(9)));
    assert!(matches!(
        report.post_exit,
        Some(PostExitOutcome::CrashPreserved { backup: Some(_) })
    ));
}

#[test]
fn a_dirty_session_found_at_the_next_open_takes_a_crash_backup() {
    let fx = Fixture::new("exit 1");
    fx.write_save(b"progress");
    let (first, _) = fx.run(&mut local());
    assert_eq!(first.exit, Some(ExitClass::Code(1)));
    let (second, _) = fx.run(&mut local());
    match second.pre_launch {
        Some(PreLaunchOutcome::LaunchOffline {
            crash_backup: Some(_),
            ..
        }) => {}
        other => panic!("expected a crash backup before launch, got {other:?}"),
    }
}

#[test]
fn pending_push_is_retried_before_the_pre_launch_step() {
    let fx = Fixture::new("exit 0");
    fx.write_save(b"one");
    let (first, _) = fx.run(&mut local());
    assert!(first.error.is_none());
    assert!(fx.durable().pending_push);
    let (second, _) = fx.run(&mut local());
    assert_eq!(second.retry, Some(RetryOutcome::StillOffline));
    assert!(second.pre_launch.is_some());
}

#[test]
fn a_held_lock_blocks_the_whole_session_before_anything_runs() {
    let fx = Fixture::new("touch ran.txt");
    let held = SaveRootLock::acquire(&fx.layout.lock, &fx.layout.saves).unwrap();
    let (report, flow) = fx.run(&mut local());
    assert!(matches!(
        report.error,
        Some(RunError::Lock(LockError::Busy))
    ));
    assert_eq!(kinds(&report.events), ["pull-failed"]);
    assert_eq!(
        flow.state(),
        State::Failed {
            error: FlowError::PullFailed
        }
    );
    assert!(!fx.game().join("ran.txt").exists());
    drop(held);
    let (report, _) = fx.run(&mut local());
    assert!(report.error.is_none());
    assert!(fx.game().join("ran.txt").exists());
}

#[test]
fn lock_is_released_after_the_session() {
    let fx = Fixture::new("exit 0");
    let _ = fx.run(&mut local());
    SaveRootLock::acquire(&fx.layout.lock, &fx.layout.saves).expect("lock released");
}

#[test]
fn a_missing_runtime_is_a_launch_failure_that_clears_the_dirty_flag() {
    let fx = Fixture::new("exit 0");
    fs::remove_file(&fx.runtime).unwrap();
    let (report, flow) = fx.run(&mut local());
    assert!(matches!(report.error, Some(RunError::Launch(_))));
    assert_eq!(kinds(&report.events), ["pull-ok", "launch-failed"]);
    assert_eq!(
        flow.state(),
        State::Failed {
            error: FlowError::LaunchFailed
        }
    );
    // The game never touched the saves, so nothing is left dirty.
    assert!(!fx.durable().dirty_session);
    assert!(report.exit.is_none());
}

#[test]
fn a_cancelled_launch_never_starts_the_runtime() {
    let fx = Fixture::new("touch ran.txt");
    let mut flow = ContinueSession::new();
    let report = fx.run_with(&fx.invocation(), true, &mut local(), &mut flow);
    assert!(matches!(report.error, Some(RunError::Launch(_))));
    assert!(!fx.game().join("ran.txt").exists());
}

#[test]
fn an_invocation_for_another_save_folder_is_refused() {
    let fx = Fixture::new("touch ran.txt");
    let other = fx.root.join("elsewhere");
    fs::create_dir_all(&other).unwrap();
    let invocation =
        RuntimeInvocation::new(&RuntimeLaunchConfig::default(), &fx.runtime, &other).unwrap();
    let mut flow = ContinueSession::new();
    let report = fx.run_with(&invocation, false, &mut local(), &mut flow);
    assert!(matches!(report.error, Some(RunError::SaveFolderMismatch)));
    assert!(!fx.game().join("ran.txt").exists());
}

#[test]
fn inherited_variables_the_invocation_removes_do_not_reach_the_runtime() {
    let fx = Fixture::new("printf '%s' \"${CARGO_MANIFEST_DIR-unset}\" > env.txt");
    // Cargo sets this for every test process, so the removal is observable.
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    let mut invocation = fx.invocation();
    invocation.env_remove.push("CARGO_MANIFEST_DIR".to_owned());
    let mut flow = ContinueSession::new();
    let report = fx.run_with(&invocation, false, &mut local(), &mut flow);
    assert!(report.error.is_none());
    assert_eq!(
        fs::read_to_string(fx.game().join("env.txt")).unwrap(),
        "unset"
    );
}

/// Scripted backend: a remote with its own revision, or one that fails.
struct Scripted {
    local: Option<String>,
    remote: Result<RemoteState, &'static str>,
}

impl RelayBackend for Scripted {
    type Error = &'static str;
    fn observe_local(&mut self, _: &Path) -> Result<Option<String>, Self::Error> {
        Ok(self.local.clone())
    }
    fn observe_remote(&mut self) -> Result<RemoteState, Self::Error> {
        self.remote.clone()
    }
    fn pull(&mut self, _: &Path, _: TransferMode) -> Result<TransferResult, Self::Error> {
        Err("no pull")
    }
    fn push(&mut self, _: &Path, _: TransferMode) -> Result<TransferResult, Self::Error> {
        Err("no push")
    }
}

#[test]
fn a_conflict_stops_before_launch_and_reports_conflict() {
    let fx = Fixture::new("touch ran.txt");
    fx.write_save(b"mine");
    let mut backend = Scripted {
        local: Some("L".into()),
        remote: Ok(RemoteState {
            online: true,
            revision: Some("R".into()),
            held: None,
        }),
    };
    let (report, flow) = fx.run(&mut backend);
    assert!(matches!(
        report.pre_launch,
        Some(PreLaunchOutcome::Conflict { .. })
    ));
    assert_eq!(report.sync_status, SaveSyncStatus::Conflict);
    assert_eq!(kinds(&report.events), ["pull-ok"]);
    assert_eq!(
        flow.state(),
        State::Failed {
            error: FlowError::PullUnusable
        }
    );
    assert!(report.route.is_none());
    assert!(!fx.game().join("ran.txt").exists());
}

#[test]
fn a_backend_failure_before_launch_is_a_pull_failure_and_launches_nothing() {
    let fx = Fixture::new("touch ran.txt");
    let mut backend = Scripted {
        local: None,
        remote: Err("relay down"),
    };
    let (report, flow) = fx.run(&mut backend);
    assert!(matches!(report.error, Some(RunError::Relay(_))));
    assert_eq!(
        report.sync_status,
        SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable)
    );
    assert_eq!(kinds(&report.events), ["pull-failed"]);
    assert_eq!(
        flow.state(),
        State::Failed {
            error: FlowError::PullFailed
        }
    );
    assert!(!fx.game().join("ran.txt").exists());
}

#[test]
fn a_flow_that_is_not_idle_is_refused_without_touching_anything() {
    let fx = Fixture::new("touch ran.txt");
    let mut flow = ContinueSession::new();
    flow.start().unwrap();
    let report = fx.run_with(&fx.invocation(), false, &mut local(), &mut flow);
    assert!(matches!(
        report.error,
        Some(RunError::Flow(FlowError::Busy))
    ));
    assert!(!fx.game().join("ran.txt").exists());
}

/// Backend whose observations follow a script (the last entry repeats) and that
/// counts and optionally fails pushes.
struct Sequenced {
    local: Vec<&'static str>,
    remote: Vec<&'static str>,
    local_seen: usize,
    remote_seen: usize,
    push_ok: bool,
    pushes: usize,
}

impl Sequenced {
    fn new(local: &[&'static str], remote: &[&'static str], push_ok: bool) -> Self {
        Self {
            local: local.to_vec(),
            remote: remote.to_vec(),
            local_seen: 0,
            remote_seen: 0,
            push_ok,
            pushes: 0,
        }
    }
}

fn nth(items: &[&'static str], seen: &mut usize) -> String {
    let value = items[(*seen).min(items.len() - 1)];
    *seen += 1;
    value.to_owned()
}

impl RelayBackend for Sequenced {
    type Error = &'static str;
    fn observe_local(&mut self, _: &Path) -> Result<Option<String>, Self::Error> {
        Ok(Some(nth(&self.local, &mut self.local_seen)))
    }
    fn observe_remote(&mut self) -> Result<RemoteState, Self::Error> {
        Ok(RemoteState {
            online: true,
            revision: Some(nth(&self.remote, &mut self.remote_seen)),
            held: None,
        })
    }
    fn pull(&mut self, _: &Path, _: TransferMode) -> Result<TransferResult, Self::Error> {
        Err("no pull")
    }
    fn push(&mut self, _: &Path, _: TransferMode) -> Result<TransferResult, Self::Error> {
        self.pushes += 1;
        if self.push_ok {
            Ok(TransferResult {
                revision: "pushed".to_owned(),
                backup: None,
            })
        } else {
            Err("relay down")
        }
    }
}

#[test]
fn a_launch_failure_never_pushes_and_keeps_the_launch_error_status() {
    let fx = Fixture::new("exit 0");
    // The first run agrees with the relay and records the baseline.
    let (first, _) = fx.run(&mut Sequenced::new(&["A"], &["A"], true));
    assert!(first.error.is_none(), "{:?}", first.error);
    fs::remove_file(&fx.runtime).unwrap();

    // The local save changed since: the pre-launch push fails and stays pending.
    let mut backend = Sequenced::new(&["B"], &["A"], false);
    let (report, flow) = fx.run(&mut backend);
    assert!(matches!(
        report.pre_launch,
        Some(PreLaunchOutcome::LaunchWithPendingPush { .. })
    ));
    assert!(matches!(report.error, Some(RunError::Launch(_))));
    assert_eq!(kinds(&report.events), ["pull-ok", "launch-failed"]);
    assert_eq!(
        flow.state(),
        State::Failed {
            error: FlowError::LaunchFailed
        }
    );
    // Only the pre-launch push ran; the failed launch is not a clean exit.
    assert_eq!(backend.pushes, 1);
    assert!(report.post_exit.is_none());
    assert_eq!(
        report.sync_status,
        SaveSyncStatus::Failed(SaveSyncFailure::StorageError)
    );
    let state = fx.durable();
    assert!(!state.dirty_session);
    assert!(state.pending_push);
}

#[test]
fn a_failed_post_exit_push_is_a_push_failure() {
    let fx = Fixture::new("exit 0");
    let (first, _) = fx.run(&mut Sequenced::new(&["A"], &["A"], true));
    assert!(first.error.is_none(), "{:?}", first.error);

    // Agreed before launch; the game changed the save; the push then fails.
    let mut backend = Sequenced::new(&["A", "B"], &["A"], false);
    let (report, flow) = fx.run(&mut backend);
    assert_eq!(report.post_exit, Some(PostExitOutcome::PushFailedDeferred));
    assert_eq!(
        kinds(&report.events),
        ["pull-ok", "launch-ok", "exit-clean", "push-failed"]
    );
    assert_eq!(
        report.sync_status,
        SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable)
    );
    assert_eq!(
        flow.state(),
        State::Failed {
            error: FlowError::PushFailed
        }
    );
    assert_eq!(backend.pushes, 1);
    assert!(fx.durable().pending_push);
}

#[test]
fn a_post_exit_conflict_is_a_push_failure_and_reports_conflict() {
    let fx = Fixture::new("exit 0");
    let (first, _) = fx.run(&mut Sequenced::new(&["A"], &["A"], true));
    assert!(first.error.is_none(), "{:?}", first.error);

    // The relay moved while the game ran and the local save changed too.
    let mut backend = Sequenced::new(&["A", "B"], &["A", "C"], true);
    let (report, flow) = fx.run(&mut backend);
    assert!(matches!(
        report.post_exit,
        Some(PostExitOutcome::Conflict { .. })
    ));
    assert_eq!(
        kinds(&report.events),
        ["pull-ok", "launch-ok", "exit-clean", "push-failed"]
    );
    assert_eq!(report.sync_status, SaveSyncStatus::Conflict);
    assert_eq!(
        flow.state(),
        State::Failed {
            error: FlowError::PushFailed
        }
    );
    assert_eq!(backend.pushes, 0);
}

fn update_backup_dirs(backups_root: &Path) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = fs::read_dir(backups_root)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("update-"))
        })
        .collect();
    dirs.sort();
    dirs
}

#[test]
fn run_continue_prunes_backups_to_five_newest_across_crashes_and_keeps_active_saves() {
    let fx = Fixture::new("exit 3");
    fx.write_save(b"save-v1");

    // 7 crashing sessions produce >5 backups (each crash exit creates one, and
    // each subsequent dirty open creates a pre-launch crash backup).
    let mut last_backup = None;
    for round in 0..7u8 {
        fx.write_save(format!("save-round-{round}").as_bytes());
        let (report, _) = fx.run(&mut local());
        assert_eq!(report.exit, Some(ExitClass::Code(3)));
        if let Some(PostExitOutcome::CrashPreserved {
            backup: Some(recovery),
        }) = report.post_exit
        {
            last_backup = Some(recovery.backup_root);
        }
    }

    let kept = update_backup_dirs(&fx.layout.backups);
    assert_eq!(kept.len(), DEFAULT_KEEP_NEWEST);
    assert_eq!(DEFAULT_KEEP_NEWEST, 5);
    let newest = last_backup.expect("last crash backup recorded");
    assert!(kept.contains(&newest), "newest backup must be kept");

    // Active save is untouched and the newest backup is restorable & valid.
    assert_eq!(
        fs::read(fx.layout.saves.join("slot.bin")).unwrap(),
        b"save-round-6"
    );
    read_receipt(&newest, &BackupLimits::default()).unwrap();
    let restore_dir = fx.root.join("restored");
    fs::create_dir(&restore_dir).unwrap();
    restore(&newest, &restore_dir, &BackupLimits::default()).unwrap();
    assert_eq!(
        fs::read(restore_dir.join("slot.bin")).unwrap(),
        b"save-round-6"
    );
}

#[test]
fn run_continue_prunes_backups_to_five_after_pre_launch_pull_and_conflict() {
    struct PullBackend {
        pulled_bytes: &'static [u8],
    }
    impl RelayBackend for PullBackend {
        type Error = &'static str;
        fn observe_local(&mut self, _: &Path) -> Result<Option<String>, Self::Error> {
            Ok(Some("L".into()))
        }
        fn observe_remote(&mut self) -> Result<RemoteState, Self::Error> {
            Ok(RemoteState {
                online: true,
                revision: Some("R".into()),
                held: None,
            })
        }
        fn pull(
            &mut self,
            save_dir: &Path,
            _: TransferMode,
        ) -> Result<TransferResult, Self::Error> {
            fs::write(save_dir.join("slot.bin"), self.pulled_bytes).unwrap();
            Ok(TransferResult {
                revision: "R".into(),
                backup: None,
            })
        }
        fn push(&mut self, _: &Path, _: TransferMode) -> Result<TransferResult, Self::Error> {
            Err("no push")
        }
    }

    let fx = Fixture::new("exit 0");
    // Baseline "L" so remote "R" triggers a pre-launch pull.
    oot_saves::write_session_state_atomic(
        &fx.layout.session_state,
        &RelaySessionState {
            baseline: Some("L".into()),
            pending_push: false,
            dirty_session: false,
        },
    )
    .unwrap();
    fx.write_save(b"local-before-pull");

    // Pre-seed 6 verified backups before running `run_continue`.
    for i in 0..6u8 {
        oot_saves::run_after_verified_backup(
            &fx.layout.saves,
            &fx.layout.backups,
            &BackupLimits::default(),
            || Ok::<(), ()>(()),
        )
        .unwrap();
        let _ = i;
    }
    assert_eq!(update_backup_dirs(&fx.layout.backups).len(), 6);

    let (pull_report, _) = fx.run(&mut PullBackend {
        pulled_bytes: b"remote-pulled",
    });
    assert!(pull_report.error.is_none(), "{:?}", pull_report.error);
    let pre_pull_backup = match pull_report.pre_launch {
        Some(PreLaunchOutcome::PulledAndLaunch {
            pre_pull_backup: Some(b),
            ..
        }) => b.backup_root,
        other => panic!("expected PulledAndLaunch with backup, got {other:?}"),
    };
    let after_pull = update_backup_dirs(&fx.layout.backups);
    assert_eq!(after_pull.len(), 5);
    assert!(after_pull.contains(&pre_pull_backup));
    assert_eq!(
        fs::read(fx.layout.saves.join("slot.bin")).unwrap(),
        b"remote-pulled"
    );

    // Seed 2 more backups (7 total) and trigger a pre-launch conflict; must prune back to 5.
    for _ in 0..2 {
        oot_saves::run_after_verified_backup(
            &fx.layout.saves,
            &fx.layout.backups,
            &BackupLimits::default(),
            || Ok::<(), ()>(()),
        )
        .unwrap();
    }
    assert_eq!(update_backup_dirs(&fx.layout.backups).len(), 7);
    let mut conflict_backend = Scripted {
        local: Some("L2".into()),
        remote: Ok(RemoteState {
            online: true,
            revision: Some("R2".into()),
            held: None,
        }),
    };
    let (conflict_report, _) = fx.run(&mut conflict_backend);
    let conflict_backup = match conflict_report.pre_launch {
        Some(PreLaunchOutcome::Conflict {
            local_backup: Some(b),
            ..
        }) => b.backup_root,
        other => panic!("expected Conflict with backup, got {other:?}"),
    };
    let after_conflict = update_backup_dirs(&fx.layout.backups);
    assert_eq!(after_conflict.len(), 5);
    assert!(after_conflict.contains(&conflict_backup));
    assert_eq!(
        fs::read(fx.layout.saves.join("slot.bin")).unwrap(),
        b"remote-pulled"
    );
}

#[test]
fn run_continue_pruning_is_best_effort_and_preserves_unverifiable_entries() {
    // Mark `dirty_session: true` after seeding 6 verified backups plus 1 corrupt `update-*`
    // directory so `pre_launch` creates a 7th verified crash backup and genuinely invokes
    // `prune_backups` under the save-root lock during a clean (`exit 0`) session.
    let fx = Fixture::new("exit 0");
    fx.write_save(b"active-save");
    oot_saves::write_session_state_atomic(
        &fx.layout.session_state,
        &RelaySessionState {
            baseline: None,
            pending_push: false,
            dirty_session: true,
        },
    )
    .unwrap();

    for _ in 0..6 {
        oot_saves::run_after_verified_backup(
            &fx.layout.saves,
            &fx.layout.backups,
            &BackupLimits::default(),
            || Ok::<(), ()>(()),
        )
        .unwrap();
    }
    let corrupt = fx.layout.backups.join("update-1-1-0");
    fs::create_dir(&corrupt).unwrap();
    fs::write(corrupt.join("receipt"), b"corrupt").unwrap();
    assert_eq!(update_backup_dirs(&fx.layout.backups).len(), 7);

    let (report, flow) = fx.run(&mut local());
    assert!(report.error.is_none(), "{:?}", report.error);
    assert_eq!(report.exit, Some(ExitClass::Clean));
    assert_eq!(flow.state(), State::Idle);

    // Pruning actually ran: the 7 verified backups were pruned to DEFAULT_KEEP_NEWEST (5),
    // while the 1 unverifiable `corrupt` directory was preserved untouched (total 6 `update-*`).
    let remaining = update_backup_dirs(&fx.layout.backups);
    assert!(
        corrupt.exists(),
        "unverifiable backup must never be deleted"
    );
    let verified_remaining: Vec<&PathBuf> = remaining.iter().filter(|p| *p != &corrupt).collect();
    assert_eq!(verified_remaining.len(), DEFAULT_KEEP_NEWEST);
    assert_eq!(
        fs::read(fx.layout.saves.join("slot.bin")).unwrap(),
        b"active-save"
    );
}
