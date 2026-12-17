// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! One Continue session on iOS / iPadOS: validate the app-sandbox container layout
//! (derived from [`oot_platform_support::macos_paths::IosContainerLayout`]), hold the
//! save lock across the runtime's lifetime, sync saves, scrub `DYLD_*`/`LD_*`
//! environment variables, export `OOT_METAL_CACHE_DIR` and `RELINK_NO_UPDATE_CHECK=1`
//! (`R11`), run and wait on the runtime, classify exit, and run post-exit sync and
//! `R14` backup pruning with `M10` host-path redaction.
//!
//! ## Physical Device Gate (`M17`)
//! Host-side tests run this lifecycle cross-platform using a stub runtime executable to
//! verify locking, sync, backup pruning (`R14`), env scrubbing, and `M10` redaction.
//! Physical iPhone/iPad builds forbid arbitrary `Command::spawn` and require an in-process
//! Metal/UIKit runtime handoff plus `applicationWillResignActive` /
//! `applicationDidEnterBackground` dirty-session hooks, which remain gated on `M17`
//! physical hardware verification.

use oot_contracts::continue_session::{
    ContinueSession, Effect, Event, Exit, OperationId, PullResult, SessionError as FlowError,
};
use oot_contracts::relink_invocation::RuntimeInvocation;
use oot_contracts::{SaveSyncFailure, SaveSyncStatus};
use oot_platform_support::macos_paths::{
    resolve_ios_container_layout, IosContainerLayout, MacosPathError,
};
use oot_saves::{
    prune_backups, BackupLimits, LockError, PersistedSaveRelaySession, PersistedSessionError,
    PostExitOutcome, PreLaunchOutcome, RelayBackend, RetentionPolicy, RetryOutcome, SaveRootLock,
    SessionError, SessionStoreError,
};
use std::fmt;
use std::fs::DirBuilder;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// Canonical filename for persisted settings inside the iOS Application Support directory.
pub const SETTINGS_FILE_NAME: &str = "settings.json";

/// Canonical filename for persisted save-relay session state on iOS.
pub const SESSION_STATE_FILE_NAME: &str = "relay-session.json";

/// Canonical filename for the save lock on iOS.
pub const SAVE_LOCK_FILE_NAME: &str = "save.lock";

/// Environment variable overriding the iOS app-sandbox container root.
pub const ENV_IOS_CONTAINER_ROOT: &str = "OOT_IOS_CONTAINER_ROOT";

/// Environment variable set when a Metal shader cache directory is configured.
pub const ENV_METAL_CACHE_DIR: &str = "OOT_METAL_CACHE_DIR";

/// Environment variable always forced to `"1"` on runtime launch (`R11`).
pub const ENV_RELINK_NO_UPDATE_CHECK: &str = "RELINK_NO_UPDATE_CHECK";

/// Returns `true` when `text` contains path separators, `~`, control bytes, or drive prefixes.
fn contains_host_path_syntax(text: &str) -> bool {
    if text
        .chars()
        .any(|c| matches!(c, '/' | '\\' | '~' | '\0' | '\r' | '\n'))
    {
        return true;
    }
    text.split_whitespace().any(|word| {
        let trimmed = word.trim_matches(|c: char| matches!(c, '\'' | '"' | '`' | '(' | ')'));
        let b = trimmed.as_bytes();
        b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
    })
}

/// Redacts any host filesystem paths from `raw` while preserving path-free diagnostic prefixes (`M10`).
pub fn redact_host_paths(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if !contains_host_path_syntax(trimmed) {
        return trimmed.to_owned();
    }
    let mut safe_prefixes = Vec::new();
    for segment in trimmed.split(": ") {
        if contains_host_path_syntax(segment) || segment.len() > 96 {
            break;
        }
        safe_prefixes.push(segment);
    }
    if safe_prefixes.is_empty() {
        "<redacted path>".to_owned()
    } else {
        format!("{}: <redacted path>", safe_prefixes.join(": "))
    }
}

/// Validation and filesystem creation errors for [`IosSessionLayout`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IosSessionLayoutError {
    /// Neither `OOT_IOS_CONTAINER_ROOT` nor `HOME` was set.
    MissingContainerRoot,
    /// Underlying [`resolve_ios_container_layout`] failed (`M10` path-free).
    ContainerPath(MacosPathError),
    /// One of the supplied layout roots was empty.
    EmptyPath,
    /// One of the supplied layout roots contained a NUL or line-break control byte.
    ControlByte,
    /// One of the supplied layout roots was not an absolute path.
    RelativePath,
    /// One of the supplied layout roots named the bare filesystem root.
    FilesystemRoot,
    /// One of the supplied layout roots contained `.` or `..` traversal components.
    Traversal,
    /// `saves` overlapped `backups` or state files/directories.
    OverlappingRoots,
    /// `session_state` or `lock` did not match `<app_support>/{relay-session.json,save.lock}`.
    InvalidStateFiles,
    /// A directory or file along the layout was a symbolic link.
    Symlink(PathBuf),
    /// An entry along a required directory path was not a real directory.
    NotDirectory(PathBuf),
    /// An existing state, settings, or lock path was not a regular file.
    NotRegularFile(PathBuf),
    /// A filesystem metadata or directory-creation operation failed.
    Io {
        /// Path that experienced the I/O failure.
        path: PathBuf,
        /// Underlying OS error category.
        kind: io::ErrorKind,
    },
}

impl fmt::Display for IosSessionLayoutError {
    /// Formats a path-redacted plain-language diagnostic for iOS session layout failures (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingContainerRoot => {
                f.write_str("iOS container root environment variable is not set")
            }
            Self::ContainerPath(err) => write!(f, "{err}"),
            Self::EmptyPath => f.write_str("iOS session layout root must not be empty"),
            Self::ControlByte => {
                f.write_str("iOS session layout root contains control or NUL bytes")
            }
            Self::RelativePath => f.write_str("iOS session layout root must be absolute"),
            Self::FilesystemRoot => {
                f.write_str("iOS session layout root must be below the filesystem root")
            }
            Self::Traversal => {
                f.write_str("iOS session layout root must not contain `.` or `..` traversal")
            }
            Self::OverlappingRoots => {
                f.write_str("iOS saves and backups directories must not overlap")
            }
            Self::InvalidStateFiles => f.write_str(
                "iOS session state or lock path does not match Application Support directory",
            ),
            Self::Symlink(_) => f.write_str("refused symlink in iOS session layout"),
            Self::NotDirectory(_) => f.write_str("iOS session layout entry is not a directory"),
            Self::NotRegularFile(_) => {
                f.write_str("iOS session layout state entry is not a regular file")
            }
            Self::Io { kind, .. } => write!(f, "iOS session layout I/O error ({kind})"),
        }
    }
}

impl std::error::Error for IosSessionLayoutError {}

impl From<MacosPathError> for IosSessionLayoutError {
    /// Converts a [`MacosPathError`] into [`IosSessionLayoutError::ContainerPath`].
    fn from(err: MacosPathError) -> Self {
        Self::ContainerPath(err)
    }
}

/// Launcher-owned iOS app-sandbox save, backup, settings, Metal cache, and state paths
/// for one Continue session (derived from [`IosContainerLayout`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IosSessionLayout {
    /// `<AppContainer>/Library/Application Support/OOT-Universal` (or overridden state dir).
    pub app_support: PathBuf,
    /// Active save folder passed to the runtime via `--user`.
    pub saves: PathBuf,
    /// Verified save-backup root outside `saves`.
    pub backups: PathBuf,
    /// `<app_support>/settings.json`.
    pub settings: PathBuf,
    /// `<app_support>/relay-session.json`.
    pub session_state: PathBuf,
    /// `<app_support>/save.lock`.
    pub lock: PathBuf,
    /// Default Metal shader cache directory (`Library/Caches/OOT-Universal/metal-shader-cache`).
    pub metal_cache: PathBuf,
    /// Optional validated `AppGroup` shared container root.
    pub app_group_root: Option<PathBuf>,
}

impl IosSessionLayout {
    /// Converts a validated [`IosContainerLayout`] into an [`IosSessionLayout`].
    pub fn from_container_layout(container: &IosContainerLayout) -> Self {
        Self {
            app_support: container.app_support.clone(),
            saves: container.saves.clone(),
            backups: container.backups.clone(),
            settings: container.settings_file(),
            session_state: container.session_state.clone(),
            lock: container.lock_file.clone(),
            metal_cache: container.metal_cache.clone(),
            app_group_root: container.app_group_root.clone(),
        }
    }

    /// Resolves an [`IosSessionLayout`] from an explicit iOS app container root
    /// (and optional `AppGroup` root) via [`resolve_ios_container_layout`].
    pub fn resolve_from_container(
        container_root: &Path,
        app_group_root: Option<&Path>,
    ) -> Result<Self, IosSessionLayoutError> {
        let container = resolve_ios_container_layout(container_root, app_group_root)?;
        Ok(Self::from_container_layout(&container))
    }

    /// Resolves the iOS container layout from `OOT_IOS_CONTAINER_ROOT` (falling back to `HOME`).
    pub fn resolve_from_env() -> Result<Self, IosSessionLayoutError> {
        let root = std::env::var_os(ENV_IOS_CONTAINER_ROOT)
            .or_else(|| std::env::var_os("HOME"))
            .filter(|v| !v.is_empty())
            .ok_or(IosSessionLayoutError::MissingContainerRoot)?;
        Self::resolve_from_container(Path::new(&root), None)
    }

    /// Constructs an [`IosSessionLayout`] from explicit `saves`, `backups`, and `state_dir` roots.
    pub fn from_roots(
        saves: PathBuf,
        backups: PathBuf,
        state_dir: PathBuf,
    ) -> Result<Self, IosSessionLayoutError> {
        validate_layout_root(&saves)?;
        validate_layout_root(&backups)?;
        validate_layout_root(&state_dir)?;
        if paths_overlap(&saves, &backups) || saves == state_dir || backups == state_dir {
            return Err(IosSessionLayoutError::OverlappingRoots);
        }
        let settings = state_dir.join(SETTINGS_FILE_NAME);
        let session_state = state_dir.join(SESSION_STATE_FILE_NAME);
        let lock = state_dir.join(SAVE_LOCK_FILE_NAME);
        let metal_cache = state_dir.join("metal-shader-cache");
        Ok(Self {
            app_support: state_dir,
            saves,
            backups,
            settings,
            session_state,
            lock,
            metal_cache,
            app_group_root: None,
        })
    }

    /// Creates `app_support`, `saves`, `backups`, and `metal_cache` (with mode `0o700` on Unix)
    /// while rejecting symlinks along those paths or on existing state files.
    pub fn ensure_layout(&self) -> Result<(), IosSessionLayoutError> {
        validate_layout_root(&self.app_support)?;
        validate_layout_root(&self.saves)?;
        validate_layout_root(&self.backups)?;
        validate_layout_root(&self.metal_cache)?;
        if paths_overlap(&self.saves, &self.backups)
            || self.saves == self.app_support
            || self.backups == self.app_support
        {
            return Err(IosSessionLayoutError::OverlappingRoots);
        }
        if self.session_state != self.app_support.join(SESSION_STATE_FILE_NAME)
            || self.lock != self.app_support.join(SAVE_LOCK_FILE_NAME)
        {
            return Err(IosSessionLayoutError::InvalidStateFiles);
        }

        for dir in [
            &self.app_support,
            &self.saves,
            &self.backups,
            &self.metal_cache,
        ] {
            ensure_dir_no_symlink(dir)?;
        }

        for file in [&self.settings, &self.session_state, &self.lock] {
            check_existing_file_no_symlink(file)?;
        }
        Ok(())
    }
}

/// Classification of how an iOS runtime session exited.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IosRuntimeExit {
    /// Exit status `0`, the sole clean exit.
    Clean,
    /// Non-zero exit code.
    Code(i32),
    /// Terminated by a Unix signal (crash, abort, Jetsam/OOM, or kill).
    Signal(i32),
    /// Waiting on the runtime failed, leaving exit status unknown.
    Unknown,
}

impl IosRuntimeExit {
    /// Returns `true` only when the runtime exited cleanly with status `0`.
    pub const fn is_clean(self) -> bool {
        matches!(self, Self::Clean)
    }
}

/// Classifies an [`ExitStatus`] into an [`IosRuntimeExit`] (`0` is clean; everything else is a crash).
pub fn classify_ios_exit(status: ExitStatus) -> IosRuntimeExit {
    if status.success() {
        return IosRuntimeExit::Clean;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return IosRuntimeExit::Signal(signal);
        }
    }
    IosRuntimeExit::Code(status.code().unwrap_or(-1))
}

/// Reason an iOS Continue session stopped early or recorded an error.
#[derive(Debug)]
pub enum IosRunError {
    /// `ContinueSession` was not idle or rejected an event transition.
    Flow(FlowError),
    /// The invocation's `--user` argument did not match `layout.saves`.
    SaveFolderMismatch,
    /// The iOS session layout failed validation or directory creation.
    Layout(IosSessionLayoutError),
    /// Another process or session holds the save directory lock.
    Lock(LockError),
    /// Opening or persisting `relay-session.json` failed.
    Store(SessionStoreError),
    /// The relay backend returned an error (path-redacted).
    Relay(String),
    /// A local save backup, scope, or recovery operation failed (path-redacted).
    Save(String),
    /// The caller set the cancellation flag before the runtime launched.
    Cancelled,
    /// The runtime executable or working directory was missing, a symlink, or invalid.
    InvalidRuntime(&'static str),
    /// The Metal shader cache directory was invalid or contained a symlink.
    InvalidMetalCacheDir(&'static str),
    /// Writing `relink_options.ini` or `relink_env.txt` failed.
    Config(io::Error),
    /// Spawning the runtime process failed.
    Spawn(io::Error),
    /// Waiting on the spawned runtime child failed; treated as a crash.
    Wait(io::Error),
}

impl fmt::Display for IosRunError {
    /// Formats a path-redacted plain-language summary of the failed iOS session step (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Flow(error) => write!(f, "continue flow not ready: {error:?}"),
            Self::SaveFolderMismatch => {
                f.write_str("the invocation's save folder is not the launcher saves folder")
            }
            Self::Layout(error) => write!(f, "{error}"),
            Self::Lock(LockError::Busy) => {
                f.write_str("save directory is locked by another running session")
            }
            Self::Lock(error) => {
                write!(
                    f,
                    "save lock failed: {}",
                    redact_host_paths(&error.to_string())
                )
            }
            Self::Store(error) => write!(
                f,
                "session store failed: {}",
                redact_host_paths(&error.to_string())
            ),
            Self::Relay(error) => write!(f, "save relay failed: {}", redact_host_paths(error)),
            Self::Save(error) => write!(f, "save step failed: {}", redact_host_paths(error)),
            Self::Cancelled => f.write_str("launch cancelled before runtime start"),
            Self::InvalidRuntime(reason) => write!(f, "invalid runtime launch target: {reason}"),
            Self::InvalidMetalCacheDir(reason) => {
                write!(f, "invalid Metal cache directory: {reason}")
            }
            Self::Config(error) => write!(f, "could not write runtime settings ({})", error.kind()),
            Self::Spawn(error) => write!(f, "could not start runtime process ({})", error.kind()),
            Self::Wait(error) => write!(f, "could not wait for the runtime ({})", error.kind()),
        }
    }
}

impl std::error::Error for IosRunError {}

impl<E: fmt::Debug> From<PersistedSessionError<E>> for IosRunError {
    /// Maps a [`PersistedSessionError`] into store, relay, or local save variants with path redaction.
    fn from(error: PersistedSessionError<E>) -> Self {
        match error {
            PersistedSessionError::Store(error) => Self::Store(error),
            PersistedSessionError::Session(
                SessionError::Backend(error) | SessionError::PullFailed { error, .. },
            ) => Self::Relay(redact_host_paths(&format!("{error:?}"))),
            other => Self::Save(redact_host_paths(&other.to_string())),
        }
    }
}

impl IosRunError {
    /// Maps this error to the [`SaveSyncStatus`] surfaced on the Continue and Saves views.
    fn sync_status(&self) -> SaveSyncStatus {
        match self {
            Self::Lock(LockError::Busy) => SaveSyncStatus::HeldElsewhere,
            Self::Relay(_) => SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable),
            _ => SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
        }
    }
}

/// Inputs for a single iOS Continue session execution.
pub struct IosContinueConfig<'a> {
    /// Resolved iOS container save, backup, settings, Metal cache, and state layout.
    pub layout: &'a IosSessionLayout,
    /// Prepared runtime invocation built with `layout.saves` as its `--user` folder.
    pub invocation: &'a RuntimeInvocation,
    /// Bounding limits for save backup snapshots and receipts.
    pub limits: BackupLimits,
    /// Optional Metal shader cache directory override (defaults to `layout.metal_cache`).
    pub metal_cache_dir: Option<&'a Path>,
    /// Cancellation flag checked before writing runtime files or starting the runtime.
    pub cancel: &'a AtomicBool,
}

/// Step-by-step outcome of running one iOS Continue session.
#[derive(Debug)]
pub struct IosContinueOutcome {
    /// Outcome of retrying any pending push before `pre_launch`.
    pub retry: Option<RetryOutcome>,
    /// Outcome of the pre-launch sync and crash-recovery step.
    pub pre_launch: Option<PreLaunchOutcome>,
    /// Exit classification of the runtime, if launched.
    pub exit: Option<IosRuntimeExit>,
    /// Outcome of the post-exit save sync or crash-preservation step.
    pub post_exit: Option<PostExitOutcome>,
    /// Resulting [`SaveSyncStatus`] for the Continue and Saves views.
    pub sync_status: SaveSyncStatus,
    /// Ordered [`Event`] sequence applied to [`ContinueSession`].
    pub events: Vec<Event>,
    /// First error encountered during the session, if any.
    pub error: Option<IosRunError>,
}

/// Internal accumulator pairing the caller's [`ContinueSession`] with its [`IosContinueOutcome`].
struct IosRun<'a> {
    flow: &'a mut ContinueSession,
    outcome: IosContinueOutcome,
}

impl IosRun<'_> {
    /// Appends `event` to the outcome trace and advances `flow`, recording any state-machine error.
    fn apply(&mut self, event: Event) -> Option<Effect> {
        self.outcome.events.push(event);
        match self.flow.apply(event) {
            Ok(effect) => effect,
            Err(error) => {
                self.fail(IosRunError::Flow(error));
                None
            }
        }
    }

    /// Records the first [`IosRunError`] and updates `sync_status` accordingly.
    fn fail(&mut self, error: IosRunError) {
        if self.outcome.error.is_none() {
            self.outcome.sync_status = error.sync_status();
            self.outcome.error = Some(error);
        }
    }

    /// Records `error` and emits [`Event::PullFailed`] for `operation`.
    fn pull_failed(&mut self, operation: OperationId, error: IosRunError) {
        self.fail(error);
        self.apply(Event::PullFailed { operation });
    }
}

/// Runs one iOS Continue session using the current process's UTF-8 environment pairs.
pub fn run_ios_continue<B: RelayBackend>(
    config: &IosContinueConfig<'_>,
    backend: &mut B,
    flow: &mut ContinueSession,
) -> IosContinueOutcome {
    let inherited_env = collect_current_env();
    run_ios_continue_with_env(config, &inherited_env, backend, flow)
}

/// Runs one iOS Continue session against an explicit inherited `(key, value)` environment slice,
/// allowing deterministic cross-platform tests to verify `DYLD_*`/`LD_*` scrubbing,
/// `OOT_METAL_CACHE_DIR` export, and `RELINK_NO_UPDATE_CHECK=1` (`R11`).
pub fn run_ios_continue_with_env<B, K, V>(
    config: &IosContinueConfig<'_>,
    inherited_env: &[(K, V)],
    backend: &mut B,
    flow: &mut ContinueSession,
) -> IosContinueOutcome
where
    B: RelayBackend,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut run = IosRun {
        flow,
        outcome: IosContinueOutcome {
            retry: None,
            pre_launch: None,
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
            run.fail(IosRunError::Flow(FlowError::UnexpectedCompletion));
            return run.outcome;
        }
        Err(error) => {
            run.fail(IosRunError::Flow(error));
            return run.outcome;
        }
    };
    ios_session(config, inherited_env, backend, &mut run, pull);
    run.outcome
}

/// Collects valid UTF-8 environment pairs from the current process without panicking on non-UTF-8 entries.
fn collect_current_env() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

/// Executes the fixed locked iOS Continue session pipeline while holding [`SaveRootLock`]
/// alive across runtime execution, post-exit sync, and `R14` backup pruning.
fn ios_session<B, K, V>(
    config: &IosContinueConfig<'_>,
    inherited_env: &[(K, V)],
    backend: &mut B,
    run: &mut IosRun<'_>,
    pull: OperationId,
) where
    B: RelayBackend,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let layout = config.layout;
    // 1. Refuse to launch if `--user` does not target `layout.saves`.
    if !user_folder_is(config.invocation, layout) {
        return run.pull_failed(pull, IosRunError::SaveFolderMismatch);
    }
    // 2. Ensure container Application Support, saves, backups, and Metal cache dirs exist without symlinks.
    if let Err(error) = layout.ensure_layout() {
        return run.pull_failed(pull, IosRunError::Layout(error));
    }
    // 3. Acquire `SaveRootLock` and keep `saves` (which owns `lock`) alive for the entire function.
    let lock = match SaveRootLock::acquire(&layout.lock, &layout.saves) {
        Ok(lock) => lock,
        Err(error) => return run.pull_failed(pull, IosRunError::Lock(error)),
    };
    let mut saves = match PersistedSaveRelaySession::open_locked(
        lock,
        layout.saves.clone(),
        layout.backups.clone(),
        layout.session_state.clone(),
        config.limits,
    ) {
        Ok(saves) => saves,
        Err(error) => return run.pull_failed(pull, IosRunError::Store(error)),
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
                    &config.limits,
                );
            }
            run.outcome.retry = Some(outcome);
        }
        Err(error) => return run.pull_failed(pull, error.into()),
    }

    // 5. Run `pre_launch` and stop before launching on a relay conflict.
    let launch = match saves.pre_launch(backend) {
        Ok(outcome) => {
            match pre_launch_backups(&outcome) {
                [Some(primary), Some(secondary)] => {
                    prune_backups_best_effort(
                        &saves,
                        &layout.backups,
                        Some(primary),
                        &[secondary.to_path_buf()],
                        &config.limits,
                    );
                }
                [Some(only), None] | [None, Some(only)] => {
                    prune_backups_best_effort(
                        &saves,
                        &layout.backups,
                        Some(only),
                        &[],
                        &config.limits,
                    );
                }
                [None, None] => {}
            }
            let usable = !matches!(outcome, PreLaunchOutcome::Conflict { .. });
            run.outcome.pre_launch = Some(outcome);
            if !usable {
                run.outcome.sync_status = SaveSyncStatus::Conflict;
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
                    &config.limits,
                );
            }
            return run.pull_failed(pull, error.into());
        }
    };
    let Some(Effect::Launch { operation: launch }) = launch else {
        return;
    };

    // 6. Check cancellation BEFORE writing settings files or launching the runtime.
    if config.cancel.load(Ordering::Relaxed) {
        return abort_before_spawn::<B>(&mut saves, run, launch, IosRunError::Cancelled);
    }

    // 7. Validate runtime target and Metal cache dir, then write `relink_options.ini` and `relink_env.txt`.
    let invocation = config.invocation;
    if let Err(err) = validate_runtime_target(&invocation.executable, &invocation.cwd) {
        return abort_before_spawn::<B>(&mut saves, run, launch, err);
    }
    let effective_metal_cache = config.metal_cache_dir.unwrap_or(&layout.metal_cache);
    if let Err(err) = validate_metal_cache_dir(effective_metal_cache) {
        return abort_before_spawn::<B>(&mut saves, run, launch, err);
    }
    if let Err(err) = invocation.write_files() {
        return abort_before_spawn::<B>(&mut saves, run, launch, IosRunError::Config(err));
    }
    if config.cancel.load(Ordering::Relaxed) {
        return abort_before_spawn::<B>(&mut saves, run, launch, IosRunError::Cancelled);
    }

    // 8. Build scrubbed environment (removing DYLD_*/LD_* and invocation.env_remove,
    //    exporting OOT_METAL_CACHE_DIR, and enforcing RELINK_NO_UPDATE_CHECK=1).
    let child_env = build_scrubbed_child_env(inherited_env, effective_metal_cache, invocation);

    let mut command = Command::new(&invocation.executable);
    command
        .args(&invocation.args)
        .current_dir(&invocation.cwd)
        .env_clear()
        .envs(child_env);

    // 9. Execute runtime while holding `saves` (and its `SaveRootLock`), classify exit, and finish session.
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(err) => {
            return abort_before_spawn::<B>(&mut saves, run, launch, IosRunError::Spawn(err));
        }
    };
    run.apply(Event::LaunchCompleted { operation: launch });

    let exit = match child.wait() {
        Ok(status) => classify_ios_exit(status),
        Err(error) => {
            run.fail(IosRunError::Wait(error));
            IosRuntimeExit::Unknown
        }
    };
    run.outcome.exit = Some(exit);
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

    match saves.finish_session(backend, exit.is_clean()) {
        Ok(outcome) => {
            if let Some(backup) = post_exit_backup(&outcome) {
                prune_backups_best_effort(
                    &saves,
                    &layout.backups,
                    Some(backup),
                    &[],
                    &config.limits,
                );
            }
            if let Some(operation) = push {
                run.outcome.sync_status = status_after(&outcome);
                let event = match outcome {
                    PostExitOutcome::PushFailedDeferred | PostExitOutcome::Conflict { .. } => {
                        Event::PushFailed { operation }
                    }
                    _ => Event::PushCompleted { operation },
                };
                run.outcome.post_exit = Some(outcome);
                run.apply(event);
            } else {
                run.outcome.sync_status = status_after(&outcome);
                run.outcome.post_exit = Some(outcome);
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
    run: &mut IosRun<'_>,
    launch: OperationId,
    error: IosRunError,
) {
    run.fail(error);
    run.apply(Event::LaunchFailed { operation: launch });
    if let Err(err) = saves.abandon_launch::<B::Error>() {
        run.fail(err.into());
    }
}

/// Returns `true` for dynamic-linker / loader environment variables that must be scrubbed before launch.
fn is_scrubbed_loader_var(key: &str) -> bool {
    key.starts_with("DYLD_") || key.starts_with("LD_")
}

/// Builds the final scrubbed `(key, value)` environment pairs for an iOS runtime launch.
fn build_scrubbed_child_env<K, V>(
    inherited_env: &[(K, V)],
    metal_cache_dir: &Path,
    invocation: &RuntimeInvocation,
) -> Vec<(String, String)>
where
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut env_pairs: Vec<(String, String)> =
        Vec::with_capacity(inherited_env.len() + invocation.env.len() + 2);

    for (k, v) in inherited_env {
        let key = k.as_ref();
        if is_scrubbed_loader_var(key) {
            continue;
        }
        if invocation.env_remove.iter().any(|rem| rem == key) {
            continue;
        }
        if invocation.env.iter().any(|(ov_k, _)| ov_k == key) {
            continue;
        }
        if key == ENV_METAL_CACHE_DIR || key == ENV_RELINK_NO_UPDATE_CHECK {
            continue;
        }
        if let Some(existing) = env_pairs.iter_mut().find(|(ek, _)| ek == key) {
            *existing = (key.to_owned(), v.as_ref().to_owned());
        } else {
            env_pairs.push((key.to_owned(), v.as_ref().to_owned()));
        }
    }

    env_pairs.push((
        ENV_METAL_CACHE_DIR.to_owned(),
        metal_cache_dir.to_string_lossy().into_owned(),
    ));

    for (key, value) in &invocation.env {
        if let Some(existing) = env_pairs.iter_mut().find(|(ek, _)| ek == key) {
            *existing = (key.clone(), value.clone());
        } else {
            env_pairs.push((key.clone(), value.clone()));
        }
    }

    // Always enforce R11 (`RELINK_NO_UPDATE_CHECK=1`).
    if let Some(existing) = env_pairs
        .iter_mut()
        .find(|(ek, _)| ek == ENV_RELINK_NO_UPDATE_CHECK)
    {
        existing.1 = "1".to_owned();
    } else {
        env_pairs.push((ENV_RELINK_NO_UPDATE_CHECK.to_owned(), "1".to_owned()));
    }

    env_pairs
}

/// Validates the Metal shader cache directory (absolute, no traversal/control bytes, no symlinks).
fn validate_metal_cache_dir(cache_dir: &Path) -> Result<(), IosRunError> {
    let raw = cache_dir.as_os_str();
    if raw.is_empty() || !cache_dir.is_absolute() {
        return Err(IosRunError::InvalidMetalCacheDir(
            "Metal cache directory must be an absolute path",
        ));
    }
    if raw
        .as_encoded_bytes()
        .iter()
        .any(|b| matches!(b, 0 | b'\r' | b'\n'))
    {
        return Err(IosRunError::InvalidMetalCacheDir(
            "Metal cache directory contains control or NUL bytes",
        ));
    }
    if cache_dir.components().any(|c| {
        matches!(c, Component::ParentDir)
            || matches!(c, Component::Normal(s) if s == ".." || s == ".")
    }) {
        return Err(IosRunError::InvalidMetalCacheDir(
            "Metal cache directory must not contain `.` or `..` traversal",
        ));
    }
    let mut cursor = PathBuf::new();
    for comp in cache_dir.components() {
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
                return Err(IosRunError::InvalidMetalCacheDir(
                    "Metal cache directory must not contain `..` traversal",
                ));
            }
            Component::Normal(seg) => cursor.push(seg),
        }
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(IosRunError::InvalidMetalCacheDir(
                        "Metal cache directory must not contain symlinks",
                    ));
                }
                if !meta.is_dir() {
                    return Err(IosRunError::InvalidMetalCacheDir(
                        "Metal cache directory component is not a directory",
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(_) => {
                return Err(IosRunError::InvalidMetalCacheDir(
                    "Metal cache directory could not be inspected",
                ));
            }
        }
    }
    Ok(())
}

/// Validates that `executable` is an existing regular non-symlink file and `cwd` is an existing real non-symlink directory.
fn validate_runtime_target(executable: &Path, cwd: &Path) -> Result<(), IosRunError> {
    if cwd.as_os_str().is_empty() || !cwd.is_absolute() {
        return Err(IosRunError::InvalidRuntime(
            "working directory must be an absolute path",
        ));
    }
    if executable.as_os_str().is_empty() || !executable.is_absolute() {
        return Err(IosRunError::InvalidRuntime(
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
        IosRunError::InvalidRuntime("runtime executable does not exist or cannot be inspected")
    })?;
    if exec_meta.file_type().is_symlink() {
        return Err(IosRunError::InvalidRuntime(
            "runtime executable must not be a symlink",
        ));
    }
    if !exec_meta.is_file() {
        return Err(IosRunError::InvalidRuntime(
            "runtime executable must be a regular file",
        ));
    }
    Ok(())
}

/// Walks every normal directory component of `dir` and verifies each is a real non-symlink directory.
fn verify_existing_dir_chain(dir: &Path) -> Result<(), IosRunError> {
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
                return Err(IosRunError::InvalidRuntime(
                    "path must not contain `..` traversal",
                ));
            }
            Component::Normal(seg) => {
                if seg == ".." || seg == "." {
                    return Err(IosRunError::InvalidRuntime(
                        "path must not contain `.` or `..` traversal",
                    ));
                }
                cursor.push(seg);
            }
        }
        let meta = std::fs::symlink_metadata(&cursor).map_err(|_| {
            IosRunError::InvalidRuntime("working directory does not exist or cannot be inspected")
        })?;
        if meta.file_type().is_symlink() {
            return Err(IosRunError::InvalidRuntime(
                "working directory path contains a symlink",
            ));
        }
        if !meta.is_dir() {
            return Err(IosRunError::InvalidRuntime(
                "working directory path is not a directory",
            ));
        }
    }
    let final_meta = std::fs::symlink_metadata(dir).map_err(|_| {
        IosRunError::InvalidRuntime("working directory does not exist or cannot be inspected")
    })?;
    if final_meta.file_type().is_symlink() || !final_meta.is_dir() {
        return Err(IosRunError::InvalidRuntime(
            "working directory must be a real non-symlink directory",
        ));
    }
    Ok(())
}

/// Returns `true` when `invocation` passes `--user` equal to `layout.saves`.
fn user_folder_is(invocation: &RuntimeInvocation, layout: &IosSessionLayout) -> bool {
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

/// Runs best-effort R14 retention (keep 5 newest verified backups) under the held [`SaveRootLock`].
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

/// Maps a [`PostExitOutcome`] into the surfaced [`SaveSyncStatus`].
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

/// Validates that `root` is non-empty, absolute, below filesystem root, without control bytes or traversal.
fn validate_layout_root(root: &Path) -> Result<(), IosSessionLayoutError> {
    let raw = root.as_os_str();
    if raw.is_empty() {
        return Err(IosSessionLayoutError::EmptyPath);
    }
    if raw
        .as_encoded_bytes()
        .iter()
        .any(|b| matches!(b, 0 | b'\r' | b'\n'))
    {
        return Err(IosSessionLayoutError::ControlByte);
    }
    if !root.is_absolute() {
        return Err(IosSessionLayoutError::RelativePath);
    }
    if root.components().any(|c| {
        matches!(c, Component::ParentDir | Component::CurDir)
            || matches!(c, Component::Normal(s) if s == ".." || s == ".")
    }) {
        return Err(IosSessionLayoutError::Traversal);
    }
    if root.file_name().is_none() {
        return Err(IosSessionLayoutError::FilesystemRoot);
    }
    Ok(())
}

/// Returns `true` when `a` and `b` are equal or one is a prefix of the other.
fn paths_overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Walks every component of `dir`, rejecting symlinks/non-directories and creating missing directories.
fn ensure_dir_no_symlink(dir: &Path) -> Result<(), IosSessionLayoutError> {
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
            Component::CurDir | Component::ParentDir => {
                return Err(IosSessionLayoutError::Traversal);
            }
            Component::Normal(seg) => cursor.push(seg),
        }
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(IosSessionLayoutError::Symlink(cursor));
                }
                if !meta.is_dir() {
                    return Err(IosSessionLayoutError::NotDirectory(cursor));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                #[cfg_attr(not(unix), allow(unused_mut))]
                let mut builder = DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    builder.mode(0o700);
                }
                builder
                    .create(&cursor)
                    .map_err(|io_err| IosSessionLayoutError::Io {
                        path: cursor.clone(),
                        kind: io_err.kind(),
                    })?;
            }
            Err(err) => {
                return Err(IosSessionLayoutError::Io {
                    path: cursor,
                    kind: err.kind(),
                });
            }
        }
    }
    Ok(())
}

/// Checks that an existing file at `path` is a real non-symlink regular file (or does not yet exist).
fn check_existing_file_no_symlink(path: &Path) -> Result<(), IosSessionLayoutError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                Err(IosSessionLayoutError::Symlink(path.to_path_buf()))
            } else if !meta.is_file() {
                Err(IosSessionLayoutError::NotRegularFile(path.to_path_buf()))
            } else {
                Ok(())
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(IosSessionLayoutError::Io {
            path: path.to_path_buf(),
            kind: err.kind(),
        }),
    }
}
