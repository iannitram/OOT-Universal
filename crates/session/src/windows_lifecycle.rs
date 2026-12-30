// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! One Continue session on Windows x86_64: validate layout, hold the save lock
//! across the runtime's lifetime, sync saves, sanitize Steam Fossilize launch
//! environment overrides, spawn and wait on the runtime, classify exit, and
//! run post-exit sync and backup pruning.
//!
//! ## Remaining / Implementation Guide
//!
//! - **Implemented today**: Windows x86_64 Continue lifecycle (`run_windows_continue`),
//!   `SaveRootLock` across runtime lifetime, Steam Fossilize launch-env sanitization
//!   (`build_sanitized_child_env`), validated Windows Vulkan FSR upscaling and
//!   frame-pacing env propagation (`U13` / `M13`), `RELINK_NO_UPDATE_CHECK=1` (`R11`),
//!   `R14` backup pruning, and `M10` host-path redaction.
//! - **Missing (`U13` / `M13` / `M15`)**: Upscaler shader-cache validation and
//!   physical Windows 11 / RTX 3090 Ti hardware verification.
//! - **Implementation contract (`U13`)**:
//!   1. Thread validated FSR settings from `RuntimeInvocation` / `WindowsSessionRequest`
//!      through `build_sanitized_child_env` so Fossilize scrubbing does not strip
//!      required Vulkan FSR upscaler variables while rejecting non-Windows MetalFX
//!      and malformed `RX_VK_*` tokens.
//!   2. Keep `RELINK_NO_UPDATE_CHECK=1` (`R11`) forced last, keep `SaveRootLock` held
//!      through `finish_session` and `R14` pruning, preserve `#![forbid(unsafe_code)]`,
//!      `#![deny(missing_docs)]`, and `M10` path redaction.

pub use crate::common::ENV_RELINK_NO_UPDATE_CHECK;
use crate::common::{
    best_effort_prune_backups as prune_backups_best_effort, enforce_no_update_check,
    is_managed_stereo_env_key, validated_stereo_env_from_invocation,
};
use oot_contracts::continue_session::{
    ContinueSession, Effect, Event, Exit, OperationId, PullResult, SessionError as FlowError,
};
use oot_contracts::relink_invocation::RuntimeInvocation;
use oot_contracts::{
    Architecture, RuntimeLaunchConfig, SaveSyncFailure, SaveSyncStatus, SettingsError,
    TargetPlatform, TargetProfile, ENV_OOT_METALFX_MODE, ENV_OOT_METALFX_QUALITY,
    ENV_OOT_METALFX_SHARPNESS, ENV_RX_VK_FRAME_PACING, ENV_RX_VK_FSR_QUALITY,
    ENV_RX_VK_FSR_SHARPNESS, ENV_RX_VK_UPSCALE, MANAGED_UPSCALING_ENV_KEYS, MAX_UPSCALER_SHARPNESS,
};
use oot_platform_support::windows_fossilize::{
    compute_fossilize_overlay, sanitize_windows_launch_env, FossilizeCallerPolicy,
    FossilizeSanitizedOverlay, NvidiaCacheObservation,
};
use oot_platform_support::windows_paths::{WindowsAppLayout, WindowsPathError};
use oot_saves::{
    BackupLimits, LockError, PersistedSaveRelaySession, PersistedSessionError, PostExitOutcome,
    PreLaunchOutcome, RelayBackend, RetryOutcome, SaveRootLock, SessionError, SessionStoreError,
};
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};

/// Canonical filename for persisted save-relay session state inside `state_dir`.
pub const SESSION_STATE_FILE_NAME: &str = "save-session.json";

/// Canonical filename for the cross-process save lock inside `state_dir`.
pub const SAVE_LOCK_FILE_NAME: &str = "save.lock";

/// Validation and filesystem creation errors for [`WindowsSessionLayout`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsSessionLayoutError {
    /// Failed to resolve `%LOCALAPPDATA%` / `%APPDATA%` from the environment.
    Path(WindowsPathError),
    /// One of the supplied layout roots was empty.
    EmptyPath,
    /// One of the supplied layout roots contained a NUL or line-break control byte.
    ControlByte,
    /// One of the supplied layout roots was not an absolute path.
    RelativePath,
    /// One of the supplied layout roots named a bare drive or filesystem root.
    FilesystemRoot,
    /// One of the supplied layout roots contained `.` or `..` traversal components.
    Traversal,
    /// `saves` overlapped `backups` or `state_dir` (or `backups` overlapped `state_dir`).
    OverlappingRoots,
    /// `session_state` or `lock` did not point to `<state_dir>/save-session.json` and `<state_dir>/save.lock`.
    InvalidStateFiles,
    /// A directory or state file along the layout was a symlink or Win32 reparse point.
    SymlinkOrReparse(PathBuf),
    /// An entry along a required directory path was not a real directory.
    NotDirectory(PathBuf),
    /// An existing state or lock path was not a regular file.
    NotRegularFile(PathBuf),
    /// A filesystem metadata or directory-creation operation failed.
    Io {
        /// Path that experienced the I/O failure.
        path: PathBuf,
        /// Underlying OS error category.
        kind: io::ErrorKind,
    },
}

impl fmt::Display for WindowsSessionLayoutError {
    /// Formats a plain-language diagnostic for Windows session layout failures.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Path(err) => write!(f, "{err}"),
            Self::EmptyPath => f.write_str("Windows session layout root must not be empty"),
            Self::ControlByte => {
                f.write_str("Windows session layout root contains control or NUL bytes")
            }
            Self::RelativePath => f.write_str("Windows session layout root must be absolute"),
            Self::FilesystemRoot => {
                f.write_str("Windows session layout root must be below the drive or root directory")
            }
            Self::Traversal => {
                f.write_str("Windows session layout root must not contain `.` or `..` traversal")
            }
            Self::OverlappingRoots => {
                f.write_str("Windows saves, backups, and state directories must not overlap")
            }
            Self::InvalidStateFiles => {
                f.write_str("Windows session state or lock path does not match state directory")
            }
            Self::SymlinkOrReparse(path) => {
                write!(f, "{} is a symlink or reparse point", path.display())
            }
            Self::NotDirectory(path) => write!(f, "{} is not a directory", path.display()),
            Self::NotRegularFile(path) => write!(f, "{} is not a regular file", path.display()),
            Self::Io { path, kind } => write!(f, "{}: {kind}", path.display()),
        }
    }
}

impl std::error::Error for WindowsSessionLayoutError {}

/// Launcher-owned Windows save, backup, and state paths for one Continue session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsSessionLayout {
    /// Active save folder passed to the runtime via `--user`.
    pub saves: PathBuf,
    /// Verified save-backup root outside `saves`.
    pub backups: PathBuf,
    /// Launcher state directory holding `save-session.json` and `save.lock`.
    pub state_dir: PathBuf,
    /// `<state_dir>/save-session.json`.
    pub session_state: PathBuf,
    /// `<state_dir>/save.lock`.
    pub lock: PathBuf,
}

impl WindowsSessionLayout {
    /// Maps a resolved [`WindowsAppLayout`] into the session runner's directory layout.
    pub fn from_windows_app_layout(app: &WindowsAppLayout) -> Self {
        let saves = PathBuf::from(&app.saves);
        let backups = PathBuf::from(&app.save_backups);
        let state_dir = PathBuf::from(&app.local_root).join("state");
        let session_state = state_dir.join(SESSION_STATE_FILE_NAME);
        let lock = state_dir.join(SAVE_LOCK_FILE_NAME);
        Self {
            saves,
            backups,
            state_dir,
            session_state,
            lock,
        }
    }

    /// Constructs a [`WindowsSessionLayout`] from explicit `saves`, `backups`, and `state_dir`
    /// roots after validating non-empty absolute non-traversing non-overlapping paths.
    pub fn from_roots(
        saves: PathBuf,
        backups: PathBuf,
        state_dir: PathBuf,
    ) -> Result<Self, WindowsSessionLayoutError> {
        validate_layout_root(&saves)?;
        validate_layout_root(&backups)?;
        validate_layout_root(&state_dir)?;
        if paths_overlap(&saves, &backups)
            || paths_overlap(&saves, &state_dir)
            || paths_overlap(&backups, &state_dir)
        {
            return Err(WindowsSessionLayoutError::OverlappingRoots);
        }
        let session_state = state_dir.join(SESSION_STATE_FILE_NAME);
        let lock = state_dir.join(SAVE_LOCK_FILE_NAME);
        Ok(Self {
            saves,
            backups,
            state_dir,
            session_state,
            lock,
        })
    }

    /// Resolves `%LOCALAPPDATA%` and `%APPDATA%` from the current process environment
    /// and maps them into a [`WindowsSessionLayout`].
    pub fn resolve_from_env() -> Result<Self, WindowsSessionLayoutError> {
        let app = WindowsAppLayout::resolve_from_env().map_err(WindowsSessionLayoutError::Path)?;
        Ok(Self::from_windows_app_layout(&app))
    }

    /// Creates `saves`, `backups`, and `state_dir` (and any missing parents) while
    /// rejecting symlinks or Win32 reparse attributes along those paths or on
    /// existing `session_state` and `lock` files.
    pub fn ensure_layout(&self) -> Result<(), WindowsSessionLayoutError> {
        validate_layout_root(&self.saves)?;
        validate_layout_root(&self.backups)?;
        validate_layout_root(&self.state_dir)?;
        if paths_overlap(&self.saves, &self.backups)
            || paths_overlap(&self.saves, &self.state_dir)
            || paths_overlap(&self.backups, &self.state_dir)
        {
            return Err(WindowsSessionLayoutError::OverlappingRoots);
        }
        if self.session_state != self.state_dir.join(SESSION_STATE_FILE_NAME)
            || self.lock != self.state_dir.join(SAVE_LOCK_FILE_NAME)
        {
            return Err(WindowsSessionLayoutError::InvalidStateFiles);
        }

        for dir in [&self.saves, &self.backups, &self.state_dir] {
            ensure_dir_no_reparse(dir)?;
        }

        for file in [&self.session_state, &self.lock] {
            match std::fs::symlink_metadata(file) {
                Ok(meta) => {
                    if is_symlink_or_reparse(&meta) {
                        return Err(WindowsSessionLayoutError::SymlinkOrReparse(file.clone()));
                    }
                    if !meta.is_file() {
                        return Err(WindowsSessionLayoutError::NotRegularFile(file.clone()));
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(WindowsSessionLayoutError::Io {
                        path: file.clone(),
                        kind: err.kind(),
                    });
                }
            }
        }
        Ok(())
    }
}

/// Classification of how a Windows runtime process exited.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowsExitClass {
    /// Exit status `0`, the sole clean exit.
    Clean,
    /// Non-zero exit code (including Win32 / NTSTATUS failure codes).
    Code(i32),
    /// Terminated without an exit code (for example, by signal on Unix test runs).
    Terminated,
    /// Waiting on the child handle failed, leaving exit status unknown.
    Unknown,
}

impl WindowsExitClass {
    /// Returns `true` only when the runtime exited cleanly with status `0`.
    pub const fn is_clean(self) -> bool {
        matches!(self, Self::Clean)
    }
}

/// Classifies an [`ExitStatus`] into a [`WindowsExitClass`] (`0` is clean; everything else is a crash).
pub fn classify_windows_exit(status: ExitStatus) -> WindowsExitClass {
    match status.code() {
        Some(0) => WindowsExitClass::Clean,
        Some(code) => WindowsExitClass::Code(code),
        None => WindowsExitClass::Terminated,
    }
}

/// Reason a Windows Continue session stopped early or recorded an error.
#[derive(Debug)]
pub enum WindowsRunError {
    /// `ContinueSession` was not idle or rejected an event transition.
    Flow(FlowError),
    /// The invocation's `--user` argument did not match `layout.saves`.
    SaveFolderMismatch,
    /// The Windows session layout failed validation or directory creation.
    Layout(WindowsSessionLayoutError),
    /// Another process or session holds the save directory lock.
    Lock(LockError),
    /// Opening or persisting `save-session.json` failed.
    Store(SessionStoreError),
    /// The relay backend returned an error.
    Relay(String),
    /// A local save backup, scope, or recovery operation failed.
    Save(String),
    /// The caller set the cancellation flag before the runtime launched.
    Cancelled,
    /// The runtime executable or working directory was missing, a symlink/reparse point, or invalid.
    InvalidRuntime(&'static str),
    /// Writing `relink_options.ini` or `relink_env.txt` failed.
    Config(io::Error),
    /// Spawning the runtime process failed.
    Spawn(io::Error),
    /// Waiting on the spawned runtime child failed; treated as a crash.
    Wait(io::Error),
}

impl fmt::Display for WindowsRunError {
    /// Formats a plain-language summary of the failed Windows session step.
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
            Self::Cancelled => f.write_str("launch cancelled before runtime start"),
            Self::InvalidRuntime(reason) => write!(f, "invalid runtime launch target: {reason}"),
            Self::Config(error) => write!(f, "could not write runtime settings: {error}"),
            Self::Spawn(error) => write!(f, "could not start runtime process: {error}"),
            Self::Wait(error) => write!(f, "could not wait for the runtime: {error}"),
        }
    }
}

impl std::error::Error for WindowsRunError {}

impl<E: fmt::Debug> From<PersistedSessionError<E>> for WindowsRunError {
    /// Maps a [`PersistedSessionError`] into store, relay, or local save variants.
    fn from(error: PersistedSessionError<E>) -> Self {
        match error {
            PersistedSessionError::Store(error) => Self::Store(error),
            PersistedSessionError::Session(
                SessionError::Backend(error) | SessionError::PullFailed { error, .. },
            ) => Self::Relay(format!("{error:?}")),
            other => Self::Save(other.to_string()),
        }
    }
}

impl WindowsRunError {
    /// Maps this error to the coarse [`SaveSyncFailure`] category surfaced on the Saves page.
    fn failure(&self) -> SaveSyncFailure {
        match self {
            Self::Relay(_) => SaveSyncFailure::RelayUnavailable,
            _ => SaveSyncFailure::StorageError,
        }
    }
}

/// Inputs for a single Windows Continue session execution.
pub struct WindowsSessionRequest<'a> {
    /// Resolved Windows save, backup, and state layout.
    pub layout: &'a WindowsSessionLayout,
    /// Prepared runtime invocation built with `layout.saves` as its `--user` folder.
    pub invocation: &'a RuntimeInvocation,
    /// Bounding limits for save backup snapshots and receipts.
    pub limits: BackupLimits,
    /// Caller policy controlling Steam Fossilize / shader-precache suppression.
    pub fossilize_policy: FossilizeCallerPolicy,
    /// Observed NVIDIA `GLCache` state used when deciding whether to keep Steam NVIDIA overrides.
    pub nvidia_cache: NvidiaCacheObservation,
    /// Cancellation flag checked before writing runtime files or spawning the process.
    pub cancel: &'a AtomicBool,
}

/// Step-by-step outcome of running one Windows Continue session.
#[derive(Debug)]
pub struct WindowsSessionReport {
    /// Outcome of retrying any pending push before `pre_launch`.
    pub retry: Option<RetryOutcome>,
    /// Outcome of the pre-launch sync and crash-recovery step.
    pub pre_launch: Option<PreLaunchOutcome>,
    /// Computed Steam Fossilize / shader-precache sanitization overlay applied at launch.
    pub fossilize_overlay: Option<FossilizeSanitizedOverlay>,
    /// Exit classification of the spawned runtime child, if launched.
    pub exit: Option<WindowsExitClass>,
    /// Outcome of the post-exit save sync or crash-preservation step.
    pub post_exit: Option<PostExitOutcome>,
    /// Resulting [`SaveSyncStatus`] for the Continue and Saves views.
    pub sync_status: SaveSyncStatus,
    /// Ordered [`Event`] sequence applied to [`ContinueSession`].
    pub events: Vec<Event>,
    /// First error encountered during the session, if any.
    pub error: Option<WindowsRunError>,
}

/// Internal accumulator pairing the caller's [`ContinueSession`] with its [`WindowsSessionReport`].
struct WindowsRun<'a> {
    flow: &'a mut ContinueSession,
    report: WindowsSessionReport,
}

impl WindowsRun<'_> {
    /// Appends `event` to the report trace and advances `flow`, recording any state-machine error.
    fn apply(&mut self, event: Event) -> Option<Effect> {
        self.report.events.push(event);
        match self.flow.apply(event) {
            Ok(effect) => effect,
            Err(error) => {
                self.fail(WindowsRunError::Flow(error));
                None
            }
        }
    }

    /// Records the first [`WindowsRunError`] and updates `sync_status` accordingly.
    fn fail(&mut self, error: WindowsRunError) {
        if self.report.error.is_none() {
            self.report.sync_status = SaveSyncStatus::Failed(error.failure());
            self.report.error = Some(error);
        }
    }

    /// Records `error` and emits [`Event::PullFailed`] for `operation`.
    fn pull_failed(&mut self, operation: OperationId, error: WindowsRunError) {
        self.fail(error);
        self.apply(Event::PullFailed { operation });
    }
}

/// Runs one Windows Continue session using the current process's UTF-8 environment pairs.
pub fn run_windows_continue<B: RelayBackend>(
    request: &WindowsSessionRequest<'_>,
    backend: &mut B,
    flow: &mut ContinueSession,
) -> WindowsSessionReport {
    let inherited_env = collect_current_env();
    run_windows_continue_with_env(request, &inherited_env, backend, flow)
}

/// Runs one Windows Continue session against an explicit inherited `(key, value)` environment slice,
/// allowing deterministic tests to verify Steam Fossilize sanitization without mutating global env.
pub fn run_windows_continue_with_env<B, K, V>(
    request: &WindowsSessionRequest<'_>,
    inherited_env: &[(K, V)],
    backend: &mut B,
    flow: &mut ContinueSession,
) -> WindowsSessionReport
where
    B: RelayBackend,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut run = WindowsRun {
        flow,
        report: WindowsSessionReport {
            retry: None,
            pre_launch: None,
            fossilize_overlay: None,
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
            run.fail(WindowsRunError::Flow(FlowError::UnexpectedCompletion));
            return run.report;
        }
        Err(error) => {
            run.fail(WindowsRunError::Flow(error));
            return run.report;
        }
    };
    windows_session(request, inherited_env, backend, &mut run, pull);
    run.report
}

/// Collects valid UTF-8 environment pairs from the current process without panicking on non-UTF-8 entries.
fn collect_current_env() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

/// Executes the fixed locked Windows Continue session pipeline while holding [`SaveRootLock`]
/// alive across child spawn, wait, post-exit sync, and backup pruning.
fn windows_session<B, K, V>(
    request: &WindowsSessionRequest<'_>,
    inherited_env: &[(K, V)],
    backend: &mut B,
    run: &mut WindowsRun<'_>,
    pull: OperationId,
) where
    B: RelayBackend,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let layout = request.layout;
    // 1. Refuse to launch if `--user` does not target `layout.saves`.
    if !user_folder_is(request.invocation, layout) {
        return run.pull_failed(pull, WindowsRunError::SaveFolderMismatch);
    }
    // 2. Ensure save, backup, and state directories exist without symlinks or Win32 reparse points.
    if let Err(error) = layout.ensure_layout() {
        return run.pull_failed(pull, WindowsRunError::Layout(error));
    }
    // 3. Acquire `SaveRootLock` and keep `saves` (which owns `lock`) alive for the entire function.
    let lock = match SaveRootLock::acquire(&layout.lock, &layout.saves) {
        Ok(lock) => lock,
        Err(error) => return run.pull_failed(pull, WindowsRunError::Lock(error)),
    };
    let mut saves = match PersistedSaveRelaySession::open_locked(
        lock,
        layout.saves.clone(),
        layout.backups.clone(),
        layout.session_state.clone(),
        request.limits,
    ) {
        Ok(saves) => saves,
        Err(error) => return run.pull_failed(pull, WindowsRunError::Store(error)),
    };

    // 4. Retry any pending push and run best-effort R14 backup pruning.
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

    // 5. Run `pre_launch` and stop before spawning on a relay conflict.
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

    // 6. Check cancellation BEFORE writing settings files or spawning the runtime.
    if request.cancel.load(Ordering::Relaxed) {
        return abort_before_spawn::<B>(&mut saves, run, launch, WindowsRunError::Cancelled);
    }

    // 7. Validate runtime executable and working directory, then write `relink_options.ini` and `relink_env.txt`.
    let invocation = request.invocation;
    if let Err(err) = validate_runtime_target(&invocation.executable, &invocation.cwd) {
        return abort_before_spawn::<B>(&mut saves, run, launch, err);
    }
    if let Err(err) = invocation.write_files() {
        return abort_before_spawn::<B>(&mut saves, run, launch, WindowsRunError::Config(err));
    }
    if request.cancel.load(Ordering::Relaxed) {
        return abort_before_spawn::<B>(&mut saves, run, launch, WindowsRunError::Cancelled);
    }

    // 8. Compute Fossilize overlay and build sanitized child environment.
    let (overlay, child_env) = build_sanitized_child_env(
        inherited_env,
        request.fossilize_policy,
        request.nvidia_cache,
        invocation,
    );
    run.report.fossilize_overlay = Some(overlay);

    let mut command = Command::new(&invocation.executable);
    command
        .args(&invocation.args)
        .current_dir(&invocation.cwd)
        .env_clear()
        .envs(child_env);

    // 9. Spawn child, wait while holding `saves` (and its `SaveRootLock`), classify exit, and finish session.
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            return abort_before_spawn::<B>(&mut saves, run, launch, WindowsRunError::Spawn(err));
        }
    };
    run.apply(Event::LaunchCompleted { operation: launch });

    let exit = match child.wait() {
        Ok(status) => classify_windows_exit(status),
        Err(error) => {
            run.fail(WindowsRunError::Wait(error));
            WindowsExitClass::Unknown
        }
    };
    run.report.exit = Some(exit);
    let outcome = if exit.is_clean() {
        Exit::Clean
    } else {
        Exit::Crashed
    };
    if let Some(mut logger) = crate::session_diagnostics::SessionRunLogger::open_now(
        &request.layout.state_dir.join("logs"),
        "oot-session",
    ) {
        logger.log_line(&format!(
            "windows session exit={exit:?} outcome={outcome:?}"
        ));
        if !exit.is_clean() {
            logger.record_crash(&format!("windows session exited uncleanly: {exit:?}"));
        }
        logger.finish();
    }
    let effect = run.apply(Event::Exited {
        operation: launch,
        outcome,
    });
    let push = match effect {
        Some(Effect::Push { operation }) => Some(operation),
        _ => None,
    };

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

/// Records a pre-spawn failure, emits [`Event::LaunchFailed`], and clears the dirty session flag.
fn abort_before_spawn<B: RelayBackend>(
    saves: &mut PersistedSaveRelaySession,
    run: &mut WindowsRun<'_>,
    launch: OperationId,
    error: WindowsRunError,
) {
    run.fail(error);
    run.apply(Event::LaunchFailed { operation: launch });
    if let Err(err) = saves.abandon_launch::<B::Error>() {
        run.fail(err.into());
    }
}

/// Computes validated Windows Vulkan FSR upscaling and frame-pacing `(env_set, env_remove)`
/// bindings from [`RuntimeLaunchConfig`], rejecting non-Windows modes such as Apple MetalFX.
pub fn windows_vulkan_upscaling_env(
    config: &RuntimeLaunchConfig,
) -> Result<crate::UpscalingEnvOverlay, SettingsError> {
    if let Some(required) = config.upscaler_mode().required_capability() {
        let supported = TargetProfile::new(Architecture::X86_64, TargetPlatform::Windows)
            .is_ok_and(|target| target.supports_upscaler(required));
        if !supported {
            return Err(SettingsError::IncompatibleUpscaler {
                mode: config.upscaler_mode(),
                platform: TargetPlatform::Windows,
            });
        }
    }
    Ok(config.upscaling_env_bindings())
}

/// Returns `true` when `key` matches any managed upscaling or frame-pacing variable
/// case-insensitively (matching Windows environment-variable semantics).
fn is_managed_upscaling_env_key(key: &str) -> bool {
    MANAGED_UPSCALING_ENV_KEYS
        .iter()
        .any(|managed| managed.eq_ignore_ascii_case(key))
}

/// Returns `true` for Apple MetalFX environment keys that are never valid on Windows Vulkan
/// (matched case-insensitively).
fn is_non_windows_upscaling_var(key: &str) -> bool {
    key.eq_ignore_ascii_case(ENV_OOT_METALFX_MODE)
        || key.eq_ignore_ascii_case(ENV_OOT_METALFX_QUALITY)
        || key.eq_ignore_ascii_case(ENV_OOT_METALFX_SHARPNESS)
}

/// Returns `true` when `(key, value)` is a validated Windows Vulkan FSR upscaling or
/// frame-pacing binding (`U13` / `M13`), or when `key` is not a managed upscaling variable.
fn is_valid_windows_upscaling_binding(key: &str, value: &str) -> bool {
    if is_non_windows_upscaling_var(key) {
        return false;
    }
    if key.eq_ignore_ascii_case(ENV_RX_VK_UPSCALE) {
        value == "fsr1"
    } else if key.eq_ignore_ascii_case(ENV_RX_VK_FSR_QUALITY) {
        matches!(
            value,
            "ultra_quality" | "quality" | "balanced" | "performance"
        )
    } else if key.eq_ignore_ascii_case(ENV_RX_VK_FSR_SHARPNESS) {
        !value.is_empty()
            && value.bytes().all(|b| b.is_ascii_digit())
            && value
                .parse::<u8>()
                .is_ok_and(|sharpness| sharpness <= MAX_UPSCALER_SHARPNESS)
    } else if key.eq_ignore_ascii_case(ENV_RX_VK_FRAME_PACING) {
        matches!(value, "low_latency" | "smooth")
    } else {
        true
    }
}

/// Builds the [`FossilizeSanitizedOverlay`] and final child `(key, value)` environment pairs,
/// applying `sanitize_windows_launch_env`, scrubbing stale managed upscaling variables and
/// `invocation.env_remove` case-insensitively, propagating validated Windows Vulkan FSR /
/// frame-pacing overrides (`U13` / `M13`), and unconditionally forcing `RELINK_NO_UPDATE_CHECK=1`
/// (`R11`) last.
fn build_sanitized_child_env<K, V>(
    inherited_env: &[(K, V)],
    fossilize_policy: FossilizeCallerPolicy,
    nvidia_cache: NvidiaCacheObservation,
    invocation: &RuntimeInvocation,
) -> (FossilizeSanitizedOverlay, Vec<(String, String)>)
where
    K: AsRef<str>,
    V: AsRef<str>,
{
    let overlay = compute_fossilize_overlay(inherited_env, fossilize_policy, nvidia_cache);
    let sanitized = sanitize_windows_launch_env(inherited_env, fossilize_policy, nvidia_cache);

    let mut env_pairs: Vec<(String, String)> =
        Vec::with_capacity(sanitized.len() + invocation.env.len() + 1);
    for (key, value) in sanitized {
        if is_managed_upscaling_env_key(&key)
            || is_managed_stereo_env_key(&key, true)
            || key.eq_ignore_ascii_case(ENV_RELINK_NO_UPDATE_CHECK)
        {
            continue;
        }
        let removed_by_invocation = invocation
            .env_remove
            .iter()
            .any(|rem| rem.eq_ignore_ascii_case(&key));
        let overridden_by_invocation = invocation
            .env
            .iter()
            .any(|(ov_k, _)| ov_k.eq_ignore_ascii_case(&key));
        if removed_by_invocation || overridden_by_invocation {
            continue;
        }
        if let Some(existing) = env_pairs
            .iter_mut()
            .find(|(ek, _)| ek.eq_ignore_ascii_case(&key))
        {
            *existing = (key, value);
        } else {
            env_pairs.push((key, value));
        }
    }
    for (key, value) in &invocation.env {
        if !is_valid_windows_upscaling_binding(key, value) || is_managed_stereo_env_key(key, true) {
            continue;
        }
        if let Some(existing) = env_pairs
            .iter_mut()
            .find(|(ek, _)| ek.eq_ignore_ascii_case(key))
        {
            *existing = (key.clone(), value.clone());
        } else {
            env_pairs.push((key.clone(), value.clone()));
        }
    }
    for (stereo_key, stereo_val) in validated_stereo_env_from_invocation(invocation, true) {
        env_pairs.push((stereo_key.to_owned(), stereo_val));
    }

    // Always enforce R11 (`RELINK_NO_UPDATE_CHECK=1`) last so neither inherited nor invocation
    // environment entries (in any ASCII case) can disable it.
    enforce_no_update_check(&mut env_pairs, true);

    (overlay, env_pairs)
}

/// Validates that `executable` is an existing regular non-symlink/non-reparse file
/// and `cwd` is an existing real non-symlink/non-reparse directory.
fn validate_runtime_target(executable: &Path, cwd: &Path) -> Result<(), WindowsRunError> {
    if cwd.as_os_str().is_empty() || !cwd.is_absolute() {
        return Err(WindowsRunError::InvalidRuntime(
            "working directory must be an absolute path",
        ));
    }
    if executable.as_os_str().is_empty() || !executable.is_absolute() {
        return Err(WindowsRunError::InvalidRuntime(
            "runtime executable must be an absolute path",
        ));
    }
    verify_existing_dir_chain(cwd)?;
    if let Some(exec_parent) = executable.parent() {
        if !exec_parent.as_os_str().is_empty() {
            verify_existing_dir_chain(exec_parent)?;
        }
    }
    let exec_meta = std::fs::symlink_metadata(executable).map_err(|_| {
        WindowsRunError::InvalidRuntime("runtime executable does not exist or cannot be inspected")
    })?;
    if is_symlink_or_reparse(&exec_meta) {
        return Err(WindowsRunError::InvalidRuntime(
            "runtime executable must not be a symlink or reparse point",
        ));
    }
    if !exec_meta.is_file() {
        return Err(WindowsRunError::InvalidRuntime(
            "runtime executable must be a regular file",
        ));
    }
    Ok(())
}

/// Walks every normal directory component of `dir` and verifies each is a real non-symlink/non-reparse directory.
fn verify_existing_dir_chain(dir: &Path) -> Result<(), WindowsRunError> {
    let mut cursor = PathBuf::new();
    for comp in dir.components() {
        match comp {
            Component::Prefix(prefix) => {
                cursor.push(prefix.as_os_str());
                continue;
            }
            Component::RootDir => {
                cursor.push(comp.as_os_str());
                continue;
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(WindowsRunError::InvalidRuntime(
                    "path must not contain `..` traversal",
                ));
            }
            Component::Normal(seg) => {
                if seg == ".." || seg == "." {
                    return Err(WindowsRunError::InvalidRuntime(
                        "path must not contain `.` or `..` traversal",
                    ));
                }
                cursor.push(seg);
            }
        }
        let meta = std::fs::symlink_metadata(&cursor).map_err(|_| {
            WindowsRunError::InvalidRuntime(
                "working directory does not exist or cannot be inspected",
            )
        })?;
        if is_symlink_or_reparse(&meta) {
            return Err(WindowsRunError::InvalidRuntime(
                "working directory path contains a symlink or reparse point",
            ));
        }
        if !meta.is_dir() {
            return Err(WindowsRunError::InvalidRuntime(
                "working directory path is not a directory",
            ));
        }
    }
    let final_meta = std::fs::symlink_metadata(dir).map_err(|_| {
        WindowsRunError::InvalidRuntime("working directory does not exist or cannot be inspected")
    })?;
    if is_symlink_or_reparse(&final_meta) || !final_meta.is_dir() {
        return Err(WindowsRunError::InvalidRuntime(
            "working directory must be a real non-symlink directory",
        ));
    }
    Ok(())
}

/// Returns `true` when `invocation` passes `--user` equal to `layout.saves`.
fn user_folder_is(invocation: &RuntimeInvocation, layout: &WindowsSessionLayout) -> bool {
    invocation
        .args
        .windows(2)
        .any(|pair| pair[0] == "--user" && Path::new(&pair[1]) == layout.saves.as_path())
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

/// Extracts backup directories created during [`PersistedSaveRelaySession::pre_launch`].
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

/// Maps a [`PostExitOutcome`] to the launcher's [`SaveSyncStatus`].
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

/// Validates a layout root path (`saves`, `backups`, or `state_dir`) without touching disk.
fn validate_layout_root(path: &Path) -> Result<(), WindowsSessionLayoutError> {
    let raw = path.as_os_str();
    if raw.is_empty() {
        return Err(WindowsSessionLayoutError::EmptyPath);
    }
    if raw
        .as_encoded_bytes()
        .iter()
        .any(|b| matches!(b, 0 | b'\r' | b'\n'))
    {
        return Err(WindowsSessionLayoutError::ControlByte);
    }
    if path.components().any(|c| {
        matches!(c, Component::ParentDir)
            || matches!(c, Component::Normal(s) if s == ".." || s == ".")
    }) {
        return Err(WindowsSessionLayoutError::Traversal);
    }
    if !path.is_absolute() {
        return Err(WindowsSessionLayoutError::RelativePath);
    }
    if path.file_name().is_none()
        || path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .is_none()
    {
        return Err(WindowsSessionLayoutError::FilesystemRoot);
    }
    Ok(())
}

/// Normalizes path components for prefix-overlap checks (case-insensitive on Windows).
fn normalized_components(path: &Path) -> Vec<String> {
    path.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .map(|c| {
            let text = c.as_os_str().to_string_lossy();
            if cfg!(windows) {
                text.to_lowercase()
            } else {
                text.into_owned()
            }
        })
        .collect()
}

/// Returns `true` when `a` and `b` are equal or one is an ancestor prefix of the other.
fn paths_overlap(a: &Path, b: &Path) -> bool {
    let ac = normalized_components(a);
    let bc = normalized_components(b);
    !ac.is_empty() && !bc.is_empty() && (ac.starts_with(&bc) || bc.starts_with(&ac))
}

/// Returns `true` when `meta` is a symbolic link or carries Win32 `FILE_ATTRIBUTE_REPARSE_POINT`.
fn is_symlink_or_reparse(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use oot_platform_support::windows_paths::has_win32_reparse_attribute;
        use std::os::windows::fs::MetadataExt;
        if has_win32_reparse_attribute(meta.file_attributes()) {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Walks `target` component-by-component, creating missing directories while rejecting any
/// symlink, Win32 reparse point, or non-directory component along the chain.
fn ensure_dir_no_reparse(target: &Path) -> Result<(), WindowsSessionLayoutError> {
    let mut cursor = PathBuf::new();
    for comp in target.components() {
        match comp {
            Component::Prefix(prefix) => {
                cursor.push(prefix.as_os_str());
                continue;
            }
            Component::RootDir => {
                cursor.push(comp.as_os_str());
                continue;
            }
            Component::CurDir => continue,
            Component::ParentDir => return Err(WindowsSessionLayoutError::Traversal),
            Component::Normal(seg) => {
                if seg == ".." || seg == "." {
                    return Err(WindowsSessionLayoutError::Traversal);
                }
                cursor.push(seg);
            }
        }
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) {
                    return Err(WindowsSessionLayoutError::SymlinkOrReparse(cursor));
                }
                if !meta.is_dir() {
                    return Err(WindowsSessionLayoutError::NotDirectory(cursor));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                match std::fs::create_dir(&cursor) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => {
                        return Err(WindowsSessionLayoutError::Io {
                            path: cursor,
                            kind: e.kind(),
                        });
                    }
                }
                let created_meta = std::fs::symlink_metadata(&cursor).map_err(|e| {
                    WindowsSessionLayoutError::Io {
                        path: cursor.clone(),
                        kind: e.kind(),
                    }
                })?;
                if is_symlink_or_reparse(&created_meta) {
                    return Err(WindowsSessionLayoutError::SymlinkOrReparse(cursor));
                }
                if !created_meta.is_dir() {
                    return Err(WindowsSessionLayoutError::NotDirectory(cursor));
                }
            }
            Err(err) => {
                return Err(WindowsSessionLayoutError::Io {
                    path: cursor,
                    kind: err.kind(),
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use oot_contracts::{
        FrameCap, FramePacingMode, Resolution, Settings, Upscaler, UpscalerMode, UpscalerQuality,
        UpscalingConfig, SETTINGS_SCHEMA_VERSION,
    };
    use oot_platform_support::windows_fossilize::{
        ENV_DISABLE_FOSSILIZE, ENV_ENABLE_FOSSILIZE, ENV_STEAM_DISABLE_PRECACHE,
    };

    fn env_lookup<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
        env.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    fn test_paths() -> (&'static Path, &'static Path) {
        if cfg!(windows) {
            (
                Path::new(r"C:\OOT\relink-game.exe"),
                Path::new(r"C:\OOT\saves"),
            )
        } else {
            (Path::new("/oot/relink-game.exe"), Path::new("/oot/saves"))
        }
    }

    #[test]
    fn fsr_vulkan_and_frame_pacing_propagate_with_fossilize_sanitization_and_r11_last() {
        let settings = Settings::new(
            SETTINGS_SCHEMA_VERSION,
            Resolution::Native,
            FrameCap::Fps60,
            Upscaler::PlatformDefault,
            false,
        )
        .expect("valid settings")
        .with_upscaling_config(
            UpscalingConfig::new(
                UpscalerMode::FsrVulkan,
                UpscalerQuality::Balanced,
                75,
                FramePacingMode::LowLatency,
            )
            .expect("valid FSR-Vulkan upscaling config"),
        );
        let launch_cfg = RuntimeLaunchConfig::from_settings(&settings).expect("launch config");
        let (set, remove) =
            windows_vulkan_upscaling_env(&launch_cfg).expect("Windows supports FSR-Vulkan");
        assert!(set.contains(&(ENV_RX_VK_UPSCALE, "fsr1".to_owned())));
        assert!(set.contains(&(ENV_RX_VK_FSR_QUALITY, "balanced".to_owned())));
        assert!(set.contains(&(ENV_RX_VK_FSR_SHARPNESS, "75".to_owned())));
        assert!(set.contains(&(ENV_RX_VK_FRAME_PACING, "low_latency".to_owned())));
        assert!(remove.contains(&ENV_OOT_METALFX_MODE));

        let (exe, saves) = test_paths();
        let mut invocation =
            RuntimeInvocation::new(&launch_cfg, exe, saves).expect("runtime invocation");
        // Attempt to defeat R11 via mixed-case invocation.env; build_sanitized_child_env must override it.
        if let Some(entry) = invocation
            .env
            .iter_mut()
            .find(|(k, _)| k.eq_ignore_ascii_case(ENV_RELINK_NO_UPDATE_CHECK))
        {
            *entry = ("relink_no_update_check".to_owned(), "0".to_owned());
        }

        let inherited = [
            ("SteamAppId", "12345"),
            (ENV_ENABLE_FOSSILIZE, "1"),
            ("Oot_Metalfx_Mode", "temporal"),
            ("rx_vk_fsr_sharpness", "99"),
            ("relink_no_update_check", "0"),
            ("KEEP_ME", "yes"),
        ];
        let (_overlay, child_env) = build_sanitized_child_env(
            &inherited,
            FossilizeCallerPolicy::SuppressUnderSteam,
            NvidiaCacheObservation::ColdOrAbsent,
            &invocation,
        );

        assert_eq!(env_lookup(&child_env, ENV_ENABLE_FOSSILIZE), Some("0"));
        assert_eq!(env_lookup(&child_env, ENV_DISABLE_FOSSILIZE), Some("1"));
        assert_eq!(
            env_lookup(&child_env, ENV_STEAM_DISABLE_PRECACHE),
            Some("1")
        );
        assert_eq!(env_lookup(&child_env, ENV_RX_VK_UPSCALE), Some("fsr1"));
        assert_eq!(
            env_lookup(&child_env, ENV_RX_VK_FSR_QUALITY),
            Some("balanced")
        );
        assert_eq!(env_lookup(&child_env, ENV_RX_VK_FSR_SHARPNESS), Some("75"));
        assert_eq!(
            env_lookup(&child_env, ENV_RX_VK_FRAME_PACING),
            Some("low_latency")
        );
        assert_eq!(env_lookup(&child_env, "KEEP_ME"), Some("yes"));
        assert_eq!(env_lookup(&child_env, ENV_OOT_METALFX_MODE), None);

        let r11_entries: Vec<&(String, String)> = child_env
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(ENV_RELINK_NO_UPDATE_CHECK))
            .collect();
        assert_eq!(
            r11_entries,
            vec![&(ENV_RELINK_NO_UPDATE_CHECK.to_owned(), "1".to_owned())]
        );
    }

    #[test]
    fn upscaler_off_scrubs_stale_inherited_managed_upscaling_keys_case_insensitively() {
        let launch_cfg = RuntimeLaunchConfig::from_settings(&Settings::default()).expect("config");
        let (set, remove) =
            windows_vulkan_upscaling_env(&launch_cfg).expect("Windows accepts default Auto/Off");
        assert!(set.is_empty());
        for key in MANAGED_UPSCALING_ENV_KEYS {
            assert!(
                remove.contains(&key),
                "default config must mark managed upscaling key {key} for removal"
            );
        }

        let (exe, saves) = test_paths();
        let invocation = RuntimeInvocation::new(&launch_cfg, exe, saves).expect("invocation");

        let inherited = [
            ("rx_vk_upscale", "fsr1"),
            ("Rx_Vk_Fsr_Quality", "performance"),
            ("RX_VK_FSR_SHARPNESS", "80"),
            ("rx_vk_frame_pacing", "smooth"),
            ("Oot_Metalfx_Mode", "spatial"),
            ("oot_metalfx_quality", "quality"),
            ("OOT_METALFX_SHARPNESS", "50"),
            ("relink_no_update_check", "0"),
        ];
        let (_overlay, child_env) = build_sanitized_child_env(
            &inherited,
            FossilizeCallerPolicy::SuppressUnderSteam,
            NvidiaCacheObservation::ColdOrAbsent,
            &invocation,
        );

        for key in MANAGED_UPSCALING_ENV_KEYS {
            assert_eq!(
                env_lookup(&child_env, key),
                None,
                "stale managed upscaling key {key} must be scrubbed"
            );
        }
        assert_eq!(
            env_lookup(&child_env, ENV_RELINK_NO_UPDATE_CHECK),
            Some("1")
        );
    }

    #[test]
    fn non_windows_metalfx_and_malformed_fsr_tokens_are_rejected_or_stripped() {
        for mode in [UpscalerMode::MetalFxSpatial, UpscalerMode::MetalFxTemporal] {
            let metalfx_settings = Settings::new(
                SETTINGS_SCHEMA_VERSION,
                Resolution::Native,
                FrameCap::Fps60,
                Upscaler::High,
                false,
            )
            .expect("valid settings")
            .with_upscaling_config(
                UpscalingConfig::new(
                    mode,
                    UpscalerQuality::UltraQuality,
                    60,
                    FramePacingMode::Smooth,
                )
                .expect("valid MetalFX config"),
            );
            let metalfx_cfg =
                RuntimeLaunchConfig::from_settings(&metalfx_settings).expect("launch config");
            assert_eq!(
                windows_vulkan_upscaling_env(&metalfx_cfg),
                Err(SettingsError::IncompatibleUpscaler {
                    mode,
                    platform: TargetPlatform::Windows,
                })
            );
        }

        let metalfx_settings = Settings::new(
            SETTINGS_SCHEMA_VERSION,
            Resolution::Native,
            FrameCap::Fps60,
            Upscaler::High,
            false,
        )
        .expect("valid settings")
        .with_upscaling_config(
            UpscalingConfig::new(
                UpscalerMode::MetalFxTemporal,
                UpscalerQuality::UltraQuality,
                60,
                FramePacingMode::Smooth,
            )
            .expect("valid MetalFX config"),
        );
        let metalfx_cfg =
            RuntimeLaunchConfig::from_settings(&metalfx_settings).expect("launch config");

        let (exe, saves) = test_paths();
        let mut invocation = RuntimeInvocation::new(&metalfx_cfg, exe, saves).expect("invocation");
        // Inject malformed Vulkan FSR and mixed-case MetalFX values directly to verify defensive scrubbing.
        invocation
            .env
            .push(("rx_vk_upscale".to_owned(), "dlss".to_owned()));
        invocation
            .env
            .push(("Rx_Vk_Fsr_Quality".to_owned(), "bogus".to_owned()));
        invocation
            .env
            .push((ENV_RX_VK_FSR_SHARPNESS.to_owned(), "150".to_owned()));
        invocation
            .env
            .push(("Oot_Metalfx_Mode".to_owned(), "spatial".to_owned()));

        let (_overlay, child_env) = build_sanitized_child_env(
            &[("KEEP", "1")],
            FossilizeCallerPolicy::SuppressUnderSteam,
            NvidiaCacheObservation::ColdOrAbsent,
            &invocation,
        );

        assert_eq!(env_lookup(&child_env, ENV_OOT_METALFX_MODE), None);
        assert_eq!(env_lookup(&child_env, ENV_OOT_METALFX_QUALITY), None);
        assert_eq!(env_lookup(&child_env, ENV_OOT_METALFX_SHARPNESS), None);
        assert_eq!(env_lookup(&child_env, ENV_RX_VK_UPSCALE), None);
        assert_eq!(env_lookup(&child_env, ENV_RX_VK_FSR_QUALITY), None);
        assert_eq!(env_lookup(&child_env, ENV_RX_VK_FSR_SHARPNESS), None);
        // Valid frame pacing from the invocation still propagates, and R11 stays forced.
        assert_eq!(
            env_lookup(&child_env, ENV_RX_VK_FRAME_PACING),
            Some("smooth")
        );
        assert_eq!(
            env_lookup(&child_env, ENV_RELINK_NO_UPDATE_CHECK),
            Some("1")
        );
        assert_eq!(
            child_env.last(),
            Some(&(ENV_RELINK_NO_UPDATE_CHECK.to_owned(), "1".to_owned()))
        );
    }

    #[test]
    fn windows_child_env_scrubs_spoofed_xreal_and_stereo_keys_when_stereo_off_or_invalid() {
        use oot_contracts::{ENV_SBS_VIDEO_SWAP, ENV_STEREO_MODE, ENV_XREAL_DETECTED};

        let (exe, saves) = test_paths();
        let mut invocation =
            RuntimeInvocation::new(&RuntimeLaunchConfig::default(), exe, saves).unwrap();
        invocation.env_remove.clear();
        invocation
            .env
            .push(("oot_stereo_mode".to_owned(), "off".to_owned()));
        invocation
            .env
            .push((ENV_XREAL_DETECTED.to_owned(), "1".to_owned()));
        invocation
            .env
            .push((ENV_SBS_VIDEO_SWAP.to_owned(), "1".to_owned()));

        let inherited = [
            ("OOT_STEREO_MODE", "full_sbs"),
            ("OOT_XREAL_DETECTED", "1"),
            ("OOT_SBS_VIDEO_SWAP", "1"),
            ("relink_no_update_check", "0"),
        ];
        let (_overlay, child_env) = build_sanitized_child_env(
            &inherited,
            FossilizeCallerPolicy::SuppressUnderSteam,
            NvidiaCacheObservation::ColdOrAbsent,
            &invocation,
        );
        assert_eq!(env_lookup(&child_env, ENV_STEREO_MODE), None);
        assert_eq!(env_lookup(&child_env, ENV_XREAL_DETECTED), None);
        assert_eq!(env_lookup(&child_env, ENV_SBS_VIDEO_SWAP), None);
        assert_eq!(
            child_env.last(),
            Some(&(ENV_RELINK_NO_UPDATE_CHECK.to_owned(), "1".to_owned()))
        );
    }
}
