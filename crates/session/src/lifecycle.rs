//! One Continue session on Linux/SteamOS: lock, sync, run the runtime, classify
//! its exit, then sync again.
//!
//! The order is fixed. Resolve and create the layout, take the [`SaveRootLock`],
//! open the persisted save session under that lock, retry any pending push,
//! run `pre_launch`, write the runtime's settings files, spawn the invocation,
//! wait, classify the exit, then run `finish_session`. A clean exit is exactly
//! status 0; any other status or a signal is a crash and never pushes.
//!
//! The lock must cover the game's whole life, not only this function. The two
//! lock descriptors are therefore handed to the runtime across exec (the lock
//! belongs to the open file description), so a game that outlives its launcher
//! (launcher killed, or the scope handoff left the launcher's service) keeps
//! the save folder locked until it exits. The persisted dirty flag was written
//! before launch, so the next session takes a crash backup.
//!
//! The base runtime may re-launch itself; that is inferred from its host
//! sources and not observed here. An `execvp` keeps the process id and open
//! descriptors, so waiting on the spawned child and the lock both still cover
//! it. A re-launch that forks and lets the first process exit would end the
//! wait early; that variant has no authored evidence yet.
//!
//! ## Remaining / Implementation Guide
//!
//! - **Implemented today**: Fixed-order Linux/SteamOS Continue lifecycle (`run_continue`)
//!   with inherited `SaveRootLock` FDs across `exec`, `PersistedSaveRelaySession`
//!   pull/push, `R14` best-effort backup pruning, `RELINK_NO_UPDATE_CHECK=1` (`R11`),
//!   and `spawn_cancellable` via `oot-platform-support`.
//! - **Missing (`U13` / `M13`)**: Vulkan FSR upscaling runtime environment/flags,
//!   upscaler shader/pipeline cache validation, and frame-pacing hooks beyond base
//!   `options.ini` `upscaling_filter` (`0..=2`). When `U13` contracts land in
//!   `oot-contracts`, project the validated Vulkan FSR mode/sharpness into
//!   `RuntimeInvocation` env/args before `spawn_cancellable` without weakening
//!   `R11` (`RELINK_NO_UPDATE_CHECK=1`) or `M10` host-path redaction.
//! - **Missing (`D12` / `D13` / `M2` / `U08`)**: `run_continue` is already generic over
//!   `RelayBackend`, but all launcher callers currently pass `LocalOnlyBackend`. Once
//!   live `SaveRelayCli` is wired in `oot-launcher`, preserve the `SaveRootLock`
//!   ownership window and clean-exit-only push invariant (`Exit::Clean` only).
//! - **Hardware verification (`U08`)**: Confirm on real Linux/SteamOS hardware whether
//!   the base runtime re-launches via `execvp` (safe) or fork-and-exit (would require
//!   cgroup/subreaper waiting via `systemd-run --scope`).

use oot_contracts::continue_session::{
    ContinueSession, Effect, Event, Exit, OperationId, PullResult, SessionError as FlowError,
};
use oot_contracts::relink_invocation::RuntimeInvocation;
use oot_contracts::{SaveSyncFailure, SaveSyncStatus};
use oot_platform_support::linux_launch::{
    spawn_cancellable, LaunchError, LaunchRoute, LaunchSpec, ScopeOptions,
};
use oot_platform_support::linux_paths::{LinuxLayoutError, LinuxSaveLayout};
use oot_saves::{
    prune_backups, BackupLimits, LockError, PersistedSaveRelaySession, PersistedSessionError,
    PostExitOutcome, PreLaunchOutcome, RelayBackend, RetentionPolicy, RetryOutcome, SaveRootLock,
    SessionError, SessionStoreError,
};
use std::ffi::OsString;
use std::fmt;
use std::io;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// How the runtime ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ExitClass {
    /// Exit status 0, the only clean exit.
    Clean,
    /// Non-zero exit status.
    Code(i32),
    /// Ended by a signal (a crash, a kill or an abort).
    Signal(i32),
    /// The wait itself failed, so the end of the runtime is unknown.
    Unknown,
}

impl ExitClass {
    /// Returns `true` only when the runtime exited cleanly with status `0`.
    pub const fn is_clean(self) -> bool {
        matches!(self, Self::Clean)
    }
}

/// Classifies a wait status: status 0 is clean, anything else is a crash.
pub fn classify_exit(status: ExitStatus) -> ExitClass {
    if status.success() {
        ExitClass::Clean
    } else if let Some(signal) = status.signal() {
        ExitClass::Signal(signal)
    } else {
        ExitClass::Code(status.code().unwrap_or(-1))
    }
}

/// Why a session stopped early or a step failed. The session keeps going where
/// the saves allow it; see [`SessionReport::error`].
#[derive(Debug)]
pub enum RunError {
    /// The flow was not idle, so nothing was started.
    Flow(FlowError),
    /// The invocation's `--user` folder is not the layout's saves folder.
    SaveFolderMismatch,
    Layout(LinuxLayoutError),
    /// Another session holds the save folder.
    Lock(LockError),
    /// The session state file could not be opened or kept.
    Store(SessionStoreError),
    /// The save backend failed (debug text of its error).
    Relay(String),
    /// A save scope, backup or recovery step failed (debug text).
    Save(String),
    /// The runtime's settings files could not be written.
    Config(io::Error),
    /// The runtime was not started.
    Launch(LaunchError),
    /// Waiting for the runtime failed; it is treated as a crash.
    Wait(io::Error),
}

impl fmt::Display for RunError {
    // Formats a plain-language summary of the session failure step.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Flow(error) => write!(f, "continue flow not ready: {error:?}"),
            Self::SaveFolderMismatch => {
                f.write_str("the invocation's save folder is not the launcher saves folder")
            }
            Self::Layout(error) => write!(f, "{error}"),
            Self::Lock(error) => write!(f, "{error}"),
            Self::Store(error) => write!(f, "{error}"),
            Self::Relay(error) => write!(f, "save relay failed: {error}"),
            Self::Save(error) => write!(f, "save step failed: {error}"),
            Self::Config(error) => write!(f, "could not write runtime settings: {error}"),
            Self::Launch(error) => write!(f, "{error}"),
            Self::Wait(error) => write!(f, "could not wait for the runtime: {error}"),
        }
    }
}

impl std::error::Error for RunError {}

impl<E: fmt::Debug> From<PersistedSessionError<E>> for RunError {
    // Maps persisted save-session errors into store, relay, or local save variants.
    fn from(error: PersistedSessionError<E>) -> Self {
        match error {
            PersistedSessionError::Store(error) => Self::Store(error),
            PersistedSessionError::Session(
                oot_saves::SessionError::Backend(error)
                | oot_saves::SessionError::PullFailed { error, .. },
            ) => Self::Relay(format!("{error:?}")),
            other => Self::Save(other.to_string()),
        }
    }
}

impl RunError {
    /// Maps this `RunError` to the coarse [`SaveSyncFailure`] reported on the Saves page.
    fn failure(&self) -> SaveSyncFailure {
        match self {
            Self::Relay(_) => SaveSyncFailure::RelayUnavailable,
            _ => SaveSyncFailure::StorageError,
        }
    }
}

/// Everything one session needs. Nothing here is touched until
/// [`run_continue`] runs.
pub struct SessionRequest<'a> {
    pub layout: &'a LinuxSaveLayout,
    /// Built with `layout.saves` as its `--user` folder.
    pub invocation: &'a RuntimeInvocation,
    pub scope: &'a ScopeOptions,
    pub limits: BackupLimits,
    /// Checked before the runtime is allowed to start; once it runs, stopping
    /// it belongs to the caller.
    pub cancel: &'a AtomicBool,
}

/// What happened, step by step.
#[derive(Debug)]
pub struct SessionReport {
    /// The pending-push retry that ran before the pre-launch step.
    pub retry: Option<RetryOutcome>,
    pub pre_launch: Option<PreLaunchOutcome>,
    pub route: Option<LaunchRoute>,
    pub exit: Option<ExitClass>,
    pub post_exit: Option<PostExitOutcome>,
    /// The Saves page status after this session.
    pub sync_status: SaveSyncStatus,
    /// The events fed to the flow, in order.
    pub events: Vec<Event>,
    /// The first step that failed, if any.
    pub error: Option<RunError>,
}

struct Run<'a> {
    flow: &'a mut ContinueSession,
    report: SessionReport,
}

impl Run<'_> {
    /// Records `event` in the report trace and advances `flow`, capturing any
    /// state-machine error as the first session failure.
    fn apply(&mut self, event: Event) -> Option<Effect> {
        self.report.events.push(event);
        match self.flow.apply(event) {
            Ok(effect) => effect,
            Err(error) => {
                self.fail(RunError::Flow(error));
                None
            }
        }
    }

    /// Records the first error and the matching status.
    fn fail(&mut self, error: RunError) {
        if self.report.error.is_none() {
            self.report.sync_status = SaveSyncStatus::Failed(error.failure());
            self.report.error = Some(error);
        }
    }

    /// Records `error` and emits `Event::PullFailed` for `operation`.
    fn pull_failed(&mut self, operation: OperationId, error: RunError) {
        self.fail(error);
        self.apply(Event::PullFailed { operation });
    }
}

/// Runs one Continue session to its end, driving `flow` with the real effects.
/// `flow` must be idle. The report is always returned; check
/// [`SessionReport::error`] and `flow.state()`.
pub fn run_continue<B: RelayBackend>(
    request: &SessionRequest<'_>,
    backend: &mut B,
    flow: &mut ContinueSession,
) -> SessionReport {
    let mut run = Run {
        flow,
        report: SessionReport {
            retry: None,
            pre_launch: None,
            route: None,
            exit: None,
            post_exit: None,
            sync_status: SaveSyncStatus::Syncing,
            events: Vec::new(),
            error: None,
        },
    };
    let pull = match run.flow.start() {
        Ok(Effect::Pull { operation }) => operation,
        Ok(_) => {
            run.fail(RunError::Flow(FlowError::UnexpectedCompletion));
            return run.report;
        }
        Err(error) => {
            run.fail(RunError::Flow(error));
            return run.report;
        }
    };
    session(request, backend, &mut run, pull);
    run.report
}

/// Executes the fixed locked Continue pipeline: validate layout, acquire
/// [`SaveRootLock`], retry pending push, run `pre_launch`, launch runtime with
/// inherited lock FDs, wait and classify exit, then run `finish_session`.
fn session<B: RelayBackend>(
    request: &SessionRequest<'_>,
    backend: &mut B,
    run: &mut Run<'_>,
    pull: OperationId,
) {
    let layout = request.layout;
    // Refuse to launch if the invocation points `--user` outside the locked layout saves dir.
    if !user_folder_is(request.invocation, layout) {
        return run.pull_failed(pull, RunError::SaveFolderMismatch);
    }
    if let Err(error) = layout.ensure_layout() {
        return run.pull_failed(pull, RunError::Layout(error));
    }
    let lock = match SaveRootLock::acquire(&layout.lock, &layout.saves) {
        Ok(lock) => lock,
        Err(error) => return run.pull_failed(pull, RunError::Lock(error)),
    };
    let lock_fds = lock.raw_fds();
    // The session owns the lock from here and releases it last, on drop.
    let mut saves = match PersistedSaveRelaySession::open_locked(
        lock,
        layout.saves.clone(),
        layout.backups.clone(),
        layout.session_state.clone(),
        request.limits,
    ) {
        Ok(saves) => saves,
        Err(error) => return run.pull_failed(pull, RunError::Store(error)),
    };

    match saves.retry_pending_push(backend) {
        Ok(outcome) => {
            if let Some(backup) = retry_backup(&outcome) {
                prune_backups_best_effort(
                    &saves,
                    &layout.backups,
                    Some(backup),
                    &[],
                    &request.limits,
                );
            }
            run.report.retry = Some(outcome);
        }
        Err(error) => return run.pull_failed(pull, error.into()),
    }
    let launch = match saves.pre_launch(backend) {
        Ok(outcome) => {
            match pre_launch_backups(&outcome) {
                [Some(primary), Some(secondary)] => {
                    prune_backups_best_effort(
                        &saves,
                        &layout.backups,
                        Some(primary),
                        &[secondary.to_path_buf()],
                        &request.limits,
                    );
                }
                [Some(only), None] | [None, Some(only)] => {
                    prune_backups_best_effort(
                        &saves,
                        &layout.backups,
                        Some(only),
                        &[],
                        &request.limits,
                    );
                }
                [None, None] => {}
            }
            let usable = !matches!(outcome, PreLaunchOutcome::Conflict { .. });
            run.report.pre_launch = Some(outcome);
            // A relay conflict leaves local saves untouched and stops before launching.
            if !usable {
                run.report.sync_status = SaveSyncStatus::Conflict;
                run.apply(Event::PullCompleted {
                    operation: pull,
                    result: PullResult::Unusable,
                });
                return;
            }
            run.apply(Event::PullCompleted {
                operation: pull,
                result: PullResult::Usable,
            })
        }
        Err(error) => {
            if let PersistedSessionError::Session(SessionError::PullFailed {
                recovery: Some(recovery),
                ..
            }) = &error
            {
                prune_backups_best_effort(
                    &saves,
                    &layout.backups,
                    Some(&recovery.backup_root),
                    &[],
                    &request.limits,
                );
            }
            return run.pull_failed(pull, error.into());
        }
    };
    let Some(Effect::Launch { operation: launch }) = launch else {
        return;
    };

    let launched = start_runtime(request, &lock_fds);
    let mut launched = match launched {
        Ok(launched) => launched,
        Err(error) => {
            run.fail(error);
            run.apply(Event::LaunchFailed { operation: launch });
            // The game never ran, so the saves are as the pre-launch step left
            // them. This is not a clean exit: clear the dirty flag, push nothing,
            // and leave the launch error as the status.
            if let Err(error) = saves.abandon_launch::<B::Error>() {
                run.fail(error.into());
            }
            return;
        }
    };
    run.report.route = Some(launched.route);
    run.apply(Event::LaunchCompleted { operation: launch });

    let exit = match launched.child.wait() {
        Ok(status) => classify_exit(status),
        Err(error) => {
            run.fail(RunError::Wait(error));
            ExitClass::Unknown
        }
    };
    run.report.exit = Some(exit);
    let outcome = if exit.is_clean() {
        Exit::Clean
    } else {
        Exit::Crashed
    };
    let effect = run.apply(Event::Exited {
        operation: launch,
        outcome,
    });
    let push = match effect {
        Some(Effect::Push { operation }) => Some(operation),
        _ => None,
    };

    // Only a clean exit yields `Effect::Push`; crashes preserve local state for next-session recovery.
    match saves.finish_session(backend, exit.is_clean()) {
        Ok(outcome) => {
            if let Some(backup) = post_exit_backup(&outcome) {
                prune_backups_best_effort(
                    &saves,
                    &layout.backups,
                    Some(backup),
                    &[],
                    &request.limits,
                );
            }
            if let Some(operation) = push {
                run.report.sync_status = status_after(&outcome);
                let event = match outcome {
                    PostExitOutcome::PushFailedDeferred | PostExitOutcome::Conflict { .. } => {
                        Event::PushFailed { operation }
                    }
                    _ => Event::PushCompleted { operation },
                };
                run.report.post_exit = Some(outcome);
                run.apply(event);
            } else {
                run.report.sync_status = status_after(&outcome);
                run.report.post_exit = Some(outcome);
            }
        }
        Err(error) => {
            run.fail(error.into());
            if let Some(operation) = push {
                run.apply(Event::PushFailed { operation });
            }
        }
    }
}

/// Extracts any local backup directory created during a pending-push retry conflict.
fn retry_backup(outcome: &RetryOutcome) -> Option<&Path> {
    match outcome {
        RetryOutcome::Conflict { local_backup, .. } => {
            local_backup.as_ref().map(|r| r.backup_root.as_path())
        }
        _ => None,
    }
}

/// Extracts all backup directories created during [`PersistedSaveRelaySession::pre_launch`].
fn pre_launch_backups(outcome: &PreLaunchOutcome) -> [Option<&Path>; 2] {
    match outcome {
        PreLaunchOutcome::PulledAndLaunch {
            pre_pull_backup,
            crash_backup,
            ..
        } => [
            pre_pull_backup.as_ref().map(|r| r.backup_root.as_path()),
            crash_backup.as_ref().map(|r| r.backup_root.as_path()),
        ],
        PreLaunchOutcome::Conflict {
            local_backup,
            crash_backup,
            ..
        } => [
            local_backup.as_ref().map(|r| r.backup_root.as_path()),
            crash_backup.as_ref().map(|r| r.backup_root.as_path()),
        ],
        PreLaunchOutcome::LaunchClean { crash_backup, .. }
        | PreLaunchOutcome::LaunchOffline { crash_backup, .. }
        | PreLaunchOutcome::PushedLocalAndLaunch { crash_backup, .. }
        | PreLaunchOutcome::LaunchWithPendingPush { crash_backup }
        | PreLaunchOutcome::HeldElsewhere { crash_backup, .. } => {
            [crash_backup.as_ref().map(|r| r.backup_root.as_path()), None]
        }
    }
}

/// Extracts any backup directory created during [`PersistedSaveRelaySession::finish_session`].
fn post_exit_backup(outcome: &PostExitOutcome) -> Option<&Path> {
    match outcome {
        PostExitOutcome::CrashPreserved { backup } => {
            backup.as_ref().map(|r| r.backup_root.as_path())
        }
        PostExitOutcome::Conflict { local_backup, .. } => {
            local_backup.as_ref().map(|r| r.backup_root.as_path())
        }
        _ => None,
    }
}

/// Best-effort R14 retention (keep 5 newest backups); never follows symlinks or hides save errors.
fn prune_backups_best_effort(
    saves: &PersistedSaveRelaySession,
    backups_root: &Path,
    just_created: Option<&Path>,
    protected: &[PathBuf],
    limits: &BackupLimits,
) {
    let Some(lock) = saves.lock() else {
        return;
    };
    let is_real_dir = std::fs::symlink_metadata(backups_root)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_dir());
    if !is_real_dir {
        return;
    }
    let policy = RetentionPolicy::default();
    let now = SystemTime::now();
    for _ in 0..8 {
        match prune_backups(
            lock,
            backups_root,
            just_created,
            protected,
            &policy,
            limits,
            now,
        ) {
            Ok(report) if report.truncated => continue,
            _ => break,
        }
    }
}

/// Maps the post-exit save sync outcome to the launcher's [`SaveSyncStatus`].
fn status_after(outcome: &PostExitOutcome) -> SaveSyncStatus {
    match outcome {
        PostExitOutcome::Pushed { .. } | PostExitOutcome::NoChanges { .. } => {
            SaveSyncStatus::Synced
        }
        PostExitOutcome::DeferredOffline => SaveSyncStatus::OfflineDeferred,
        PostExitOutcome::PushFailedDeferred => {
            SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable)
        }
        PostExitOutcome::CrashPreserved { .. } => SaveSyncStatus::PendingPush,
        PostExitOutcome::Conflict { .. } => SaveSyncStatus::Conflict,
    }
}

/// True when the invocation's `--user` argument is the layout's saves folder.
fn user_folder_is(invocation: &RuntimeInvocation, layout: &LinuxSaveLayout) -> bool {
    invocation
        .args
        .windows(2)
        .any(|pair| pair[0] == "--user" && pair[1] == layout.saves.as_os_str())
}

/// Writes the runtime's INI/env files, constructs a [`LaunchSpec`] carrying
/// environment removals, overrides, and inherited `lock_fds`, and spawns the
/// runtime via [`spawn_cancellable`].
fn start_runtime(
    request: &SessionRequest<'_>,
    lock_fds: &[std::os::fd::RawFd],
) -> Result<oot_platform_support::linux_launch::Launched, RunError> {
    let invocation = request.invocation;
    // Persist `relink_options.ini` and `relink_env.txt` atomically before spawning.
    invocation.write_files().map_err(RunError::Config)?;
    let spec = LaunchSpec::new(
        invocation.executable.clone(),
        invocation.args.iter().cloned(),
        invocation.cwd.clone(),
    )
    .and_then(|spec| {
        spec.with_removed_environment(invocation.env_remove.iter().map(OsString::from))
    })
    .and_then(|spec| {
        spec.with_environment(
            invocation
                .env
                .iter()
                .map(|(key, value)| (OsString::from(key), OsString::from(value))),
        )
    })
    // Pass open lock descriptors across exec so the lock outlives the launcher if killed.
    .and_then(|spec| spec.with_inherited_fds(lock_fds.iter().copied()))
    .map_err(RunError::Launch)?;
    spawn_cancellable(&spec, request.scope, || {
        request.cancel.load(Ordering::Relaxed)
    })
    .map_err(RunError::Launch)
}
