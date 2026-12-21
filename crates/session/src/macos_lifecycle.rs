// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! One Continue session on macOS: validate Application Support layout, hold the
//! save lock across the runtime's lifetime, sync saves, scrub dynamic-loader
//! environment variables and configure optional Metal shader cache paths, spawn
//! and wait on the runtime, classify exit, and run post-exit sync and `R14`
//! backup pruning with `M10` host-path redaction.
//!
//! ## Remaining / Implementation Guide
//!
//! - **Implemented today**: Application Support layout validation, `SaveRootLock`,
//!   `PersistedSaveRelaySession`, `DYLD_*`/`LD_*` scrubbing, optional
//!   `OOT_METAL_CACHE_DIR` export, validated macOS MetalFX upscaling and frame-pacing
//!   env propagation (`U13` / `M13`), `RELINK_NO_UPDATE_CHECK=1` (`R11`), subprocess
//!   spawn/wait, `R14` backup pruning, and `M10` host-path redaction.
//! - **Missing (`U07` / `M12` / `M16`)**: Full Metal backend runtime configuration
//!   beyond `OOT_METAL_CACHE_DIR` — specifically Metal device/backend selection env,
//!   shader library / pipeline cache key canonicalization (using `#325` Apple helpers
//!   in `oot-platform-support`), and `.app` bundle runtime resolution when launched
//!   inside a packaged macOS bundle.
//! - **Implementation contract (`U07`, `U13`, `M16`)**:
//!   1. Extend `MacosContinueConfig` and `build_scrubbed_child_env` to validate and
//!      export the Metal backend and MetalFX env vars after scrubbing `DYLD_*`/`LD_*`.
//!   2. Always force `RELINK_NO_UPDATE_CHECK=1` (`R11`) after user/invocation env,
//!      keep `SaveRootLock` held across the full launch + `finish_session` + `R14`
//!      pruning window, and redact any host paths (`M10`) in error/outcome strings.
//!   3. Preserve `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, and Linux-host
//!      cross-target compilation (`#[cfg(any(target_os = "linux", target_os = "macos"))]`).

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
use oot_saves::{
    prune_backups, BackupLimits, LockError, PersistedSaveRelaySession, PersistedSessionError,
    PostExitOutcome, PreLaunchOutcome, RelayBackend, RetentionPolicy, RetryOutcome, SaveRootLock,
    SessionError, SessionStoreError,
};
use std::fmt;
use std::fs::DirBuilder;
use std::io;
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// Canonical filename for persisted settings inside the macOS Application Support directory.
pub const SETTINGS_FILE_NAME: &str = "settings.json";

/// Canonical filename for persisted save-relay session state on macOS.
pub const SESSION_STATE_FILE_NAME: &str = "relay-session.json";

/// Canonical filename for the cross-process save lock on macOS.
pub const SAVE_LOCK_FILE_NAME: &str = "save.lock";

/// Environment variable set when a Metal shader cache directory is configured.
pub const ENV_METAL_CACHE_DIR: &str = "OOT_METAL_CACHE_DIR";

/// Environment variable always forced to `"1"` on runtime launch (R11).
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

/// Validation and filesystem creation errors for [`MacosSessionLayout`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacosSessionLayoutError {
    /// `HOME` environment variable was absent or empty.
    MissingHome,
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
    /// `session_state` or `lock` did not point to `<state_dir>/relay-session.json` and `<state_dir>/save.lock`.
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

impl fmt::Display for MacosSessionLayoutError {
    /// Formats a path-redacted plain-language diagnostic for macOS session layout failures (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingHome => f.write_str("HOME is not set for macOS session layout"),
            Self::EmptyPath => f.write_str("macOS session layout root must not be empty"),
            Self::ControlByte => {
                f.write_str("macOS session layout root contains control or NUL bytes")
            }
            Self::RelativePath => f.write_str("macOS session layout root must be absolute"),
            Self::FilesystemRoot => {
                f.write_str("macOS session layout root must be below the filesystem root")
            }
            Self::Traversal => {
                f.write_str("macOS session layout root must not contain `.` or `..` traversal")
            }
            Self::OverlappingRoots => {
                f.write_str("macOS saves and backups directories must not overlap")
            }
            Self::InvalidStateFiles => f.write_str(
                "macOS session state or lock path does not match Application Support directory",
            ),
            Self::Symlink(_) => f.write_str("refused symlink in macOS session layout"),
            Self::NotDirectory(_) => f.write_str("macOS session layout entry is not a directory"),
            Self::NotRegularFile(_) => {
                f.write_str("macOS session layout state entry is not a regular file")
            }
            Self::Io { kind, .. } => write!(f, "macOS session layout I/O error ({kind})"),
        }
    }
}

impl std::error::Error for MacosSessionLayoutError {}

/// Launcher-owned macOS Application Support save, backup, settings, and state paths for one Continue session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosSessionLayout {
    /// `<home>/Library/Application Support/OOT-Universal` (or overridden state directory).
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
}

impl MacosSessionLayout {
    /// Resolves `<home>/Library/Application Support/OOT-Universal/{saves,save-backups,settings.json,relay-session.json}`
    /// (plus `save.lock`) with symlink-safe ancestor checks.
    pub fn resolve_from_home(home: &Path) -> Result<Self, MacosSessionLayoutError> {
        validate_layout_root(home)?;
        let app_support = home
            .join("Library")
            .join("Application Support")
            .join("OOT-Universal");
        let saves = app_support.join("saves");
        let backups = app_support.join("save-backups");
        let settings = app_support.join(SETTINGS_FILE_NAME);
        let session_state = app_support.join(SESSION_STATE_FILE_NAME);
        let lock = app_support.join(SAVE_LOCK_FILE_NAME);

        // Verify no existing ancestor along `app_support`, `saves`, or `backups` is a symlink.
        check_existing_dir_chain_no_symlink(&app_support)?;
        check_existing_dir_chain_no_symlink(&saves)?;
        check_existing_dir_chain_no_symlink(&backups)?;
        for file in [&settings, &session_state, &lock] {
            check_existing_file_no_symlink(file)?;
        }

        Ok(Self {
            app_support,
            saves,
            backups,
            settings,
            session_state,
            lock,
        })
    }

    /// Resolves the macOS Application Support layout from the current process `HOME` variable.
    pub fn resolve_from_env() -> Result<Self, MacosSessionLayoutError> {
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .ok_or(MacosSessionLayoutError::MissingHome)?;
        Self::resolve_from_home(Path::new(&home))
    }

    /// Constructs a [`MacosSessionLayout`] from explicit `saves`, `backups`, and `state_dir` roots.
    ///
    /// Note that `saves` and `backups` may reside inside `state_dir` (as in the standard
    /// `Application Support/OOT-Universal` layout), provided `saves` and `backups` do not
    /// overlap each other and neither equals `state_dir`.
    pub fn from_roots(
        saves: PathBuf,
        backups: PathBuf,
        state_dir: PathBuf,
    ) -> Result<Self, MacosSessionLayoutError> {
        validate_layout_root(&saves)?;
        validate_layout_root(&backups)?;
        validate_layout_root(&state_dir)?;
        if paths_overlap(&saves, &backups) || saves == state_dir || backups == state_dir {
            return Err(MacosSessionLayoutError::OverlappingRoots);
        }
        let settings = state_dir.join(SETTINGS_FILE_NAME);
        let session_state = state_dir.join(SESSION_STATE_FILE_NAME);
        let lock = state_dir.join(SAVE_LOCK_FILE_NAME);
        Ok(Self {
            app_support: state_dir,
            saves,
            backups,
            settings,
            session_state,
            lock,
        })
    }

    /// Creates `app_support`, `saves`, and `backups` (and any missing parents) with mode `0o700`
    /// while rejecting symlinks along those paths or on existing `settings`, `session_state`, or `lock` files.
    pub fn ensure_layout(&self) -> Result<(), MacosSessionLayoutError> {
        validate_layout_root(&self.app_support)?;
        validate_layout_root(&self.saves)?;
        validate_layout_root(&self.backups)?;
        if paths_overlap(&self.saves, &self.backups)
            || self.saves == self.app_support
            || self.backups == self.app_support
        {
            return Err(MacosSessionLayoutError::OverlappingRoots);
        }
        if self.session_state != self.app_support.join(SESSION_STATE_FILE_NAME)
            || self.lock != self.app_support.join(SAVE_LOCK_FILE_NAME)
        {
            return Err(MacosSessionLayoutError::InvalidStateFiles);
        }

        for dir in [&self.app_support, &self.saves, &self.backups] {
            ensure_dir_no_symlink(dir)?;
        }

        for file in [&self.settings, &self.session_state, &self.lock] {
            check_existing_file_no_symlink(file)?;
        }
        Ok(())
    }
}

/// Classification of how a macOS runtime process exited.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MacosRuntimeExit {
    /// Exit status `0`, the sole clean exit.
    Clean,
    /// Non-zero exit code.
    Code(i32),
    /// Terminated by a Unix signal (crash, abort, or kill).
    Signal(i32),
    /// Waiting on the child process failed, leaving exit status unknown.
    Unknown,
}

impl MacosRuntimeExit {
    /// Returns `true` only when the runtime exited cleanly with status `0`.
    pub const fn is_clean(self) -> bool {
        matches!(self, Self::Clean)
    }
}

/// Classifies an [`ExitStatus`] into a [`MacosRuntimeExit`] (`0` is clean; everything else is a crash).
pub fn classify_macos_exit(status: ExitStatus) -> MacosRuntimeExit {
    if status.success() {
        MacosRuntimeExit::Clean
    } else if let Some(signal) = status.signal() {
        MacosRuntimeExit::Signal(signal)
    } else {
        MacosRuntimeExit::Code(status.code().unwrap_or(-1))
    }
}

/// Reason a macOS Continue session stopped early or recorded an error.
#[derive(Debug)]
pub enum MacosRunError {
    /// `ContinueSession` was not idle or rejected an event transition.
    Flow(FlowError),
    /// The invocation's `--user` argument did not match `layout.saves`.
    SaveFolderMismatch,
    /// The macOS session layout failed validation or directory creation.
    Layout(MacosSessionLayoutError),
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
    /// The optional Metal shader cache directory was invalid or contained a symlink.
    InvalidMetalCacheDir(&'static str),
    /// Writing `relink_options.ini` or `relink_env.txt` failed.
    Config(io::Error),
    /// Spawning the runtime process failed.
    Spawn(io::Error),
    /// Waiting on the spawned runtime child failed; treated as a crash.
    Wait(io::Error),
}

impl fmt::Display for MacosRunError {
    /// Formats a path-redacted plain-language summary of the failed macOS session step (`M10`).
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

impl std::error::Error for MacosRunError {}

impl<E: fmt::Debug> From<PersistedSessionError<E>> for MacosRunError {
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

impl MacosRunError {
    /// Maps this error to the [`SaveSyncStatus`] surfaced on the Continue and Saves views.
    fn sync_status(&self) -> SaveSyncStatus {
        match self {
            Self::Lock(LockError::Busy) => SaveSyncStatus::HeldElsewhere,
            Self::Relay(_) => SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable),
            _ => SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
        }
    }
}

/// Inputs for a single macOS Continue session execution.
pub struct MacosContinueConfig<'a> {
    /// Resolved macOS Application Support save, backup, settings, and state layout.
    pub layout: &'a MacosSessionLayout,
    /// Prepared runtime invocation built with `layout.saves` as its `--user` folder.
    pub invocation: &'a RuntimeInvocation,
    /// Bounding limits for save backup snapshots and receipts.
    pub limits: BackupLimits,
    /// Optional Metal shader cache directory exported as `OOT_METAL_CACHE_DIR` to the runtime.
    pub metal_cache_dir: Option<&'a Path>,
    /// Cancellation flag checked before writing runtime files or spawning the process.
    pub cancel: &'a AtomicBool,
}

/// Step-by-step outcome of running one macOS Continue session.
#[derive(Debug)]
pub struct MacosContinueOutcome {
    /// Outcome of retrying any pending push before `pre_launch`.
    pub retry: Option<RetryOutcome>,
    /// Outcome of the pre-launch sync and crash-recovery step.
    pub pre_launch: Option<PreLaunchOutcome>,
    /// Exit classification of the spawned runtime child, if launched.
    pub exit: Option<MacosRuntimeExit>,
    /// Outcome of the post-exit save sync or crash-preservation step.
    pub post_exit: Option<PostExitOutcome>,
    /// Resulting [`SaveSyncStatus`] for the Continue and Saves views.
    pub sync_status: SaveSyncStatus,
    /// Ordered [`Event`] sequence applied to [`ContinueSession`].
    pub events: Vec<Event>,
    /// First error encountered during the session, if any.
    pub error: Option<MacosRunError>,
}

/// Internal accumulator pairing the caller's [`ContinueSession`] with its [`MacosContinueOutcome`].
struct MacosRun<'a> {
    flow: &'a mut ContinueSession,
    outcome: MacosContinueOutcome,
}

impl MacosRun<'_> {
    /// Appends `event` to the outcome trace and advances `flow`, recording any state-machine error.
    fn apply(&mut self, event: Event) -> Option<Effect> {
        self.outcome.events.push(event);
        match self.flow.apply(event) {
            Ok(effect) => effect,
            Err(error) => {
                self.fail(MacosRunError::Flow(error));
                None
            }
        }
    }

    /// Records the first [`MacosRunError`] and updates `sync_status` accordingly.
    fn fail(&mut self, error: MacosRunError) {
        if self.outcome.error.is_none() {
            self.outcome.sync_status = error.sync_status();
            self.outcome.error = Some(error);
        }
    }

    /// Records `error` and emits [`Event::PullFailed`] for `operation`.
    fn pull_failed(&mut self, operation: OperationId, error: MacosRunError) {
        self.fail(error);
        self.apply(Event::PullFailed { operation });
    }
}

/// Runs one macOS Continue session using the current process's UTF-8 environment pairs.
pub fn run_macos_continue<B: RelayBackend>(
    config: &MacosContinueConfig<'_>,
    backend: &mut B,
    flow: &mut ContinueSession,
) -> MacosContinueOutcome {
    let inherited_env = collect_current_env();
    run_macos_continue_with_env(config, &inherited_env, backend, flow)
}

/// Runs one macOS Continue session against an explicit inherited `(key, value)` environment slice,
/// allowing deterministic tests to verify environment scrubbing without mutating global env.
pub fn run_macos_continue_with_env<B, K, V>(
    config: &MacosContinueConfig<'_>,
    inherited_env: &[(K, V)],
    backend: &mut B,
    flow: &mut ContinueSession,
) -> MacosContinueOutcome
where
    B: RelayBackend,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut run = MacosRun {
        flow,
        outcome: MacosContinueOutcome {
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
            run.fail(MacosRunError::Flow(FlowError::UnexpectedCompletion));
            return run.outcome;
        }
        Err(error) => {
            run.fail(MacosRunError::Flow(error));
            return run.outcome;
        }
    };
    macos_session(config, inherited_env, backend, &mut run, pull);
    run.outcome
}

/// Collects valid UTF-8 environment pairs from the current process without panicking on non-UTF-8 entries.
fn collect_current_env() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

/// Executes the fixed locked macOS Continue session pipeline while holding [`SaveRootLock`]
/// alive across child spawn, wait, post-exit sync, and `R14` backup pruning.
fn macos_session<B, K, V>(
    config: &MacosContinueConfig<'_>,
    inherited_env: &[(K, V)],
    backend: &mut B,
    run: &mut MacosRun<'_>,
    pull: OperationId,
) where
    B: RelayBackend,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let layout = config.layout;
    // 1. Refuse to launch if `--user` does not target `layout.saves`.
    if !user_folder_is(config.invocation, layout) {
        return run.pull_failed(pull, MacosRunError::SaveFolderMismatch);
    }
    // 2. Ensure Application Support, saves, and backups directories exist without symlinks.
    if let Err(error) = layout.ensure_layout() {
        return run.pull_failed(pull, MacosRunError::Layout(error));
    }
    // 3. Acquire `SaveRootLock` and keep `saves` (which owns `lock`) alive for the entire function.
    let lock = match SaveRootLock::acquire(&layout.lock, &layout.saves) {
        Ok(lock) => lock,
        Err(error) => return run.pull_failed(pull, MacosRunError::Lock(error)),
    };
    let mut saves = match PersistedSaveRelaySession::open_locked(
        lock,
        layout.saves.clone(),
        layout.backups.clone(),
        layout.session_state.clone(),
        config.limits,
    ) {
        Ok(saves) => saves,
        Err(error) => return run.pull_failed(pull, MacosRunError::Store(error)),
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

    // 6. Check cancellation BEFORE writing settings files or spawning the runtime.
    if config.cancel.load(Ordering::Relaxed) {
        return abort_before_spawn::<B>(&mut saves, run, launch, MacosRunError::Cancelled);
    }

    // 7. Validate runtime target and optional Metal cache dir, then write `relink_options.ini` and `relink_env.txt`.
    let invocation = config.invocation;
    if let Err(err) = validate_runtime_target(&invocation.executable, &invocation.cwd) {
        return abort_before_spawn::<B>(&mut saves, run, launch, err);
    }
    if let Some(cache_dir) = config.metal_cache_dir {
        if let Err(err) = validate_metal_cache_dir(cache_dir) {
            return abort_before_spawn::<B>(&mut saves, run, launch, err);
        }
    }
    if let Err(err) = invocation.write_files() {
        return abort_before_spawn::<B>(&mut saves, run, launch, MacosRunError::Config(err));
    }
    if config.cancel.load(Ordering::Relaxed) {
        return abort_before_spawn::<B>(&mut saves, run, launch, MacosRunError::Cancelled);
    }

    // 8. Build scrubbed child environment (removing DYLD_*/LD_*, stale managed upscaling vars,
    //    and invocation.env_remove, setting optional OOT_METAL_CACHE_DIR, propagating validated
    //    macOS MetalFX / frame-pacing vars, and enforcing RELINK_NO_UPDATE_CHECK=1).
    let child_env = build_scrubbed_child_env(inherited_env, config.metal_cache_dir, invocation);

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
            return abort_before_spawn::<B>(&mut saves, run, launch, MacosRunError::Spawn(err));
        }
    };
    run.apply(Event::LaunchCompleted { operation: launch });

    let exit = match child.wait() {
        Ok(status) => classify_macos_exit(status),
        Err(error) => {
            run.fail(MacosRunError::Wait(error));
            MacosRuntimeExit::Unknown
        }
    };
    run.outcome.exit = Some(exit);
    let outcome = if exit.is_clean() {
        Exit::Clean
    } else {
        Exit::Crashed
    };
    if let Some(mut logger) = crate::session_diagnostics::SessionRunLogger::open_now(
        &config.layout.app_support.join("logs"),
        "oot-session",
    ) {
        logger.log_line(&format!("macos session exit={exit:?} outcome={outcome:?}"));
        if !exit.is_clean() {
            logger.record_crash(&format!("macos session exited uncleanly: {exit:?}"));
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
    run: &mut MacosRun<'_>,
    launch: OperationId,
    error: MacosRunError,
) {
    run.fail(error);
    run.apply(Event::LaunchFailed { operation: launch });
    if let Err(err) = saves.abandon_launch::<B::Error>() {
        run.fail(err.into());
    }
}

/// Computes validated macOS MetalFX upscaling and frame-pacing `(env_set, env_remove)`
/// bindings from [`RuntimeLaunchConfig`], rejecting non-MetalFX modes such as Vulkan FSR.
pub fn macos_metalfx_upscaling_env(
    config: &RuntimeLaunchConfig,
) -> Result<crate::UpscalingEnvOverlay, SettingsError> {
    if let Some(required) = config.upscaler_mode().required_capability() {
        let supported = TargetProfile::new(Architecture::Aarch64, TargetPlatform::MacOS)
            .is_ok_and(|target| target.supports_upscaler(required));
        if !supported {
            return Err(SettingsError::IncompatibleUpscaler {
                mode: config.upscaler_mode(),
                platform: TargetPlatform::MacOS,
            });
        }
    }
    Ok(config.upscaling_env_bindings())
}

/// Returns `true` for dynamic-linker / loader environment variables that must be scrubbed before launch.
fn is_scrubbed_loader_var(key: &str) -> bool {
    key.starts_with("DYLD_") || key.starts_with("LD_")
}

/// Returns `true` for Vulkan FSR environment keys that are never valid on macOS MetalFX.
fn is_non_macos_upscaling_var(key: &str) -> bool {
    matches!(
        key,
        ENV_RX_VK_UPSCALE | ENV_RX_VK_FSR_QUALITY | ENV_RX_VK_FSR_SHARPNESS
    )
}

/// Returns `true` when `(key, value)` is a validated macOS MetalFX upscaling or
/// frame-pacing binding (`U13` / `M13`), or when `key` is not a managed upscaling variable.
fn is_valid_macos_upscaling_binding(key: &str, value: &str) -> bool {
    if is_non_macos_upscaling_var(key) {
        return false;
    }
    match key {
        ENV_OOT_METALFX_MODE => matches!(value, "spatial" | "temporal"),
        ENV_OOT_METALFX_QUALITY => {
            matches!(
                value,
                "ultra_quality" | "quality" | "balanced" | "performance"
            )
        }
        ENV_OOT_METALFX_SHARPNESS => {
            !value.is_empty()
                && value.bytes().all(|b| b.is_ascii_digit())
                && value
                    .parse::<u8>()
                    .is_ok_and(|sharpness| sharpness <= MAX_UPSCALER_SHARPNESS)
        }
        ENV_RX_VK_FRAME_PACING => matches!(value, "low_latency" | "smooth"),
        _ => true,
    }
}

/// Builds the final scrubbed child `(key, value)` environment pairs for a macOS runtime launch.
fn build_scrubbed_child_env<K, V>(
    inherited_env: &[(K, V)],
    metal_cache_dir: Option<&Path>,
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
        if MANAGED_UPSCALING_ENV_KEYS.contains(&key) {
            continue;
        }
        if invocation.env_remove.iter().any(|rem| rem == key) {
            continue;
        }
        if invocation.env.iter().any(|(ov_k, _)| ov_k == key) {
            continue;
        }
        if metal_cache_dir.is_some() && key == ENV_METAL_CACHE_DIR {
            continue;
        }
        if key == ENV_RELINK_NO_UPDATE_CHECK {
            continue;
        }
        if let Some(existing) = env_pairs.iter_mut().find(|(ek, _)| ek == key) {
            *existing = (key.to_owned(), v.as_ref().to_owned());
        } else {
            env_pairs.push((key.to_owned(), v.as_ref().to_owned()));
        }
    }

    if let Some(cache_dir) = metal_cache_dir {
        env_pairs.push((
            ENV_METAL_CACHE_DIR.to_owned(),
            cache_dir.to_string_lossy().into_owned(),
        ));
    }

    for (key, value) in &invocation.env {
        if !is_valid_macos_upscaling_binding(key, value) {
            continue;
        }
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

/// Validates an optional Metal shader cache directory (absolute, no traversal/control bytes, no symlinks).
fn validate_metal_cache_dir(cache_dir: &Path) -> Result<(), MacosRunError> {
    let raw = cache_dir.as_os_str();
    if raw.is_empty() || !cache_dir.is_absolute() {
        return Err(MacosRunError::InvalidMetalCacheDir(
            "Metal cache directory must be an absolute path",
        ));
    }
    if raw
        .as_encoded_bytes()
        .iter()
        .any(|b| matches!(b, 0 | b'\r' | b'\n'))
    {
        return Err(MacosRunError::InvalidMetalCacheDir(
            "Metal cache directory contains control or NUL bytes",
        ));
    }
    if cache_dir.components().any(|c| {
        matches!(c, Component::ParentDir)
            || matches!(c, Component::Normal(s) if s == ".." || s == ".")
    }) {
        return Err(MacosRunError::InvalidMetalCacheDir(
            "Metal cache directory must not contain `.` or `..` traversal",
        ));
    }
    let mut cursor = PathBuf::new();
    for comp in cache_dir.components() {
        match comp {
            Component::RootDir => {
                cursor.push(comp.as_os_str());
                continue;
            }
            Component::CurDir => continue,
            Component::ParentDir | Component::Prefix(_) => {
                return Err(MacosRunError::InvalidMetalCacheDir(
                    "Metal cache directory has unsupported path components",
                ));
            }
            Component::Normal(seg) => cursor.push(seg),
        }
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(MacosRunError::InvalidMetalCacheDir(
                        "Metal cache directory must not contain symlinks",
                    ));
                }
                if !meta.is_dir() {
                    return Err(MacosRunError::InvalidMetalCacheDir(
                        "Metal cache directory component is not a directory",
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(_) => {
                return Err(MacosRunError::InvalidMetalCacheDir(
                    "Metal cache directory could not be inspected",
                ));
            }
        }
    }
    Ok(())
}

/// Validates that `executable` is an existing regular non-symlink file and `cwd` is an existing real non-symlink directory.
fn validate_runtime_target(executable: &Path, cwd: &Path) -> Result<(), MacosRunError> {
    if cwd.as_os_str().is_empty() || !cwd.is_absolute() {
        return Err(MacosRunError::InvalidRuntime(
            "working directory must be an absolute path",
        ));
    }
    if executable.as_os_str().is_empty() || !executable.is_absolute() {
        return Err(MacosRunError::InvalidRuntime(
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
        MacosRunError::InvalidRuntime("runtime executable does not exist or cannot be inspected")
    })?;
    if exec_meta.file_type().is_symlink() {
        return Err(MacosRunError::InvalidRuntime(
            "runtime executable must not be a symlink",
        ));
    }
    if !exec_meta.is_file() {
        return Err(MacosRunError::InvalidRuntime(
            "runtime executable must be a regular file",
        ));
    }
    Ok(())
}

/// Walks every normal directory component of `dir` and verifies each is a real non-symlink directory.
fn verify_existing_dir_chain(dir: &Path) -> Result<(), MacosRunError> {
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
                return Err(MacosRunError::InvalidRuntime(
                    "path must not contain `..` traversal",
                ));
            }
            Component::Normal(seg) => {
                if seg == ".." || seg == "." {
                    return Err(MacosRunError::InvalidRuntime(
                        "path must not contain `.` or `..` traversal",
                    ));
                }
                cursor.push(seg);
            }
        }
        let meta = std::fs::symlink_metadata(&cursor).map_err(|_| {
            MacosRunError::InvalidRuntime("working directory does not exist or cannot be inspected")
        })?;
        if meta.file_type().is_symlink() {
            return Err(MacosRunError::InvalidRuntime(
                "working directory path contains a symlink",
            ));
        }
        if !meta.is_dir() {
            return Err(MacosRunError::InvalidRuntime(
                "working directory path is not a directory",
            ));
        }
    }
    let final_meta = std::fs::symlink_metadata(dir).map_err(|_| {
        MacosRunError::InvalidRuntime("working directory does not exist or cannot be inspected")
    })?;
    if final_meta.file_type().is_symlink() || !final_meta.is_dir() {
        return Err(MacosRunError::InvalidRuntime(
            "working directory must be a real non-symlink directory",
        ));
    }
    Ok(())
}

/// Returns `true` when `invocation` passes `--user` equal to `layout.saves`.
fn user_folder_is(invocation: &RuntimeInvocation, layout: &MacosSessionLayout) -> bool {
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

/// Validates a layout root path (`home`, `app_support`, `saves`, or `backups`) without mutating disk.
fn validate_layout_root(path: &Path) -> Result<(), MacosSessionLayoutError> {
    let raw = path.as_os_str();
    if raw.is_empty() {
        return Err(MacosSessionLayoutError::EmptyPath);
    }
    if raw
        .as_encoded_bytes()
        .iter()
        .any(|b| matches!(b, 0 | b'\r' | b'\n'))
    {
        return Err(MacosSessionLayoutError::ControlByte);
    }
    if path.components().any(|c| {
        matches!(c, Component::ParentDir)
            || matches!(c, Component::Normal(s) if s == ".." || s == ".")
    }) {
        return Err(MacosSessionLayoutError::Traversal);
    }
    if !path.is_absolute() {
        return Err(MacosSessionLayoutError::RelativePath);
    }
    if path.file_name().is_none()
        || path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .is_none()
    {
        return Err(MacosSessionLayoutError::FilesystemRoot);
    }
    Ok(())
}

/// Normalizes path components for prefix-overlap checks.
fn normalized_components(path: &Path) -> Vec<String> {
    path.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect()
}

/// Returns `true` when `a` and `b` are equal or one is an ancestor prefix of the other.
fn paths_overlap(a: &Path, b: &Path) -> bool {
    let ac = normalized_components(a);
    let bc = normalized_components(b);
    !ac.is_empty() && !bc.is_empty() && (ac.starts_with(&bc) || bc.starts_with(&ac))
}

/// Verifies every existing component along `dir` is a real non-symlink directory without creating anything.
fn check_existing_dir_chain_no_symlink(dir: &Path) -> Result<(), MacosSessionLayoutError> {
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
            Component::ParentDir => return Err(MacosSessionLayoutError::Traversal),
            Component::Normal(seg) => {
                if seg == ".." || seg == "." {
                    return Err(MacosSessionLayoutError::Traversal);
                }
                cursor.push(seg);
            }
        }
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(MacosSessionLayoutError::Symlink(cursor));
                }
                if !meta.is_dir() {
                    return Err(MacosSessionLayoutError::NotDirectory(cursor));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => {
                return Err(MacosSessionLayoutError::Io {
                    path: cursor,
                    kind: err.kind(),
                });
            }
        }
    }
    Ok(())
}

/// Verifies that `file`, if it exists, is a regular non-symlink file.
fn check_existing_file_no_symlink(file: &Path) -> Result<(), MacosSessionLayoutError> {
    match std::fs::symlink_metadata(file) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(MacosSessionLayoutError::Symlink(file.to_path_buf()));
            }
            if !meta.is_file() {
                return Err(MacosSessionLayoutError::NotRegularFile(file.to_path_buf()));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(MacosSessionLayoutError::Io {
            path: file.to_path_buf(),
            kind: err.kind(),
        }),
    }
}

/// Walks `target` component-by-component, creating missing directories with mode `0o700`
/// while rejecting any symlink or non-directory component along the chain.
fn ensure_dir_no_symlink(target: &Path) -> Result<(), MacosSessionLayoutError> {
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
            Component::ParentDir => return Err(MacosSessionLayoutError::Traversal),
            Component::Normal(seg) => {
                if seg == ".." || seg == "." {
                    return Err(MacosSessionLayoutError::Traversal);
                }
                cursor.push(seg);
            }
        }
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(MacosSessionLayoutError::Symlink(cursor));
                }
                if !meta.is_dir() {
                    return Err(MacosSessionLayoutError::NotDirectory(cursor));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut builder = DirBuilder::new();
                builder.recursive(false).mode(0o700);
                match builder.create(&cursor) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => {
                        return Err(MacosSessionLayoutError::Io {
                            path: cursor,
                            kind: e.kind(),
                        });
                    }
                }
                let created_meta = std::fs::symlink_metadata(&cursor).map_err(|e| {
                    MacosSessionLayoutError::Io {
                        path: cursor.clone(),
                        kind: e.kind(),
                    }
                })?;
                if created_meta.file_type().is_symlink() {
                    return Err(MacosSessionLayoutError::Symlink(cursor));
                }
                if !created_meta.is_dir() {
                    return Err(MacosSessionLayoutError::NotDirectory(cursor));
                }
            }
            Err(err) => {
                return Err(MacosSessionLayoutError::Io {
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

    fn env_lookup<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
        env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    #[test]
    fn metalfx_spatial_and_frame_pacing_propagate_while_r11_stays_forced_last() {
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
                UpscalerMode::MetalFxSpatial,
                UpscalerQuality::Balanced,
                75,
                FramePacingMode::LowLatency,
            )
            .expect("valid MetalFX spatial upscaling config"),
        );
        let launch_cfg = RuntimeLaunchConfig::from_settings(&settings).expect("launch config");
        let (set, remove) =
            macos_metalfx_upscaling_env(&launch_cfg).expect("macOS supports MetalFX spatial");
        assert!(set.contains(&(ENV_OOT_METALFX_MODE, "spatial".to_owned())));
        assert!(set.contains(&(ENV_OOT_METALFX_QUALITY, "balanced".to_owned())));
        assert!(set.contains(&(ENV_OOT_METALFX_SHARPNESS, "75".to_owned())));
        assert!(set.contains(&(ENV_RX_VK_FRAME_PACING, "low_latency".to_owned())));
        assert!(remove.contains(&ENV_RX_VK_UPSCALE));
        assert!(remove.contains(&ENV_RX_VK_FSR_QUALITY));
        assert!(remove.contains(&ENV_RX_VK_FSR_SHARPNESS));

        let mut invocation = RuntimeInvocation::new(
            &launch_cfg,
            Path::new("/Applications/OOT-Universal.app/Contents/MacOS/relink-game"),
            Path::new("/Users/tester/Library/Application Support/OOT-Universal/saves"),
        )
        .expect("runtime invocation");
        // Attempt to defeat R11 via invocation.env; build_scrubbed_child_env must override it.
        if let Some(entry) = invocation
            .env
            .iter_mut()
            .find(|(k, _)| k == ENV_RELINK_NO_UPDATE_CHECK)
        {
            entry.1 = "0".to_owned();
        }

        let inherited = [
            ("DYLD_INSERT_LIBRARIES", "/tmp/evil.dylib"),
            ("LD_PRELOAD", "/tmp/evil.so"),
            (ENV_RX_VK_UPSCALE, "fsr1"),
            (ENV_OOT_METALFX_SHARPNESS, "99"),
            (ENV_RELINK_NO_UPDATE_CHECK, "0"),
            ("KEEP_ME", "yes"),
        ];
        let cache_dir = Path::new("/Users/tester/Library/Caches/OOT-Universal/metal");
        let child_env = build_scrubbed_child_env(&inherited, Some(cache_dir), &invocation);

        assert_eq!(
            env_lookup(&child_env, ENV_OOT_METALFX_MODE),
            Some("spatial")
        );
        assert_eq!(
            env_lookup(&child_env, ENV_OOT_METALFX_QUALITY),
            Some("balanced")
        );
        assert_eq!(
            env_lookup(&child_env, ENV_OOT_METALFX_SHARPNESS),
            Some("75")
        );
        assert_eq!(
            env_lookup(&child_env, ENV_RX_VK_FRAME_PACING),
            Some("low_latency")
        );
        assert_eq!(
            env_lookup(&child_env, ENV_RELINK_NO_UPDATE_CHECK),
            Some("1")
        );
        assert_eq!(
            env_lookup(&child_env, ENV_METAL_CACHE_DIR),
            Some("/Users/tester/Library/Caches/OOT-Universal/metal")
        );
        assert_eq!(env_lookup(&child_env, "KEEP_ME"), Some("yes"));
        assert_eq!(env_lookup(&child_env, "DYLD_INSERT_LIBRARIES"), None);
        assert_eq!(env_lookup(&child_env, "LD_PRELOAD"), None);
        assert_eq!(env_lookup(&child_env, ENV_RX_VK_UPSCALE), None);
    }

    #[test]
    fn metalfx_temporal_and_smooth_frame_pacing_propagate() {
        let settings = Settings::new(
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
                30,
                FramePacingMode::Smooth,
            )
            .expect("valid MetalFX temporal upscaling config"),
        );
        let launch_cfg = RuntimeLaunchConfig::from_settings(&settings).expect("launch config");
        let (set, remove) =
            macos_metalfx_upscaling_env(&launch_cfg).expect("macOS supports MetalFX temporal");
        assert!(set.contains(&(ENV_OOT_METALFX_MODE, "temporal".to_owned())));
        assert!(set.contains(&(ENV_OOT_METALFX_QUALITY, "ultra_quality".to_owned())));
        assert!(set.contains(&(ENV_OOT_METALFX_SHARPNESS, "30".to_owned())));
        assert!(set.contains(&(ENV_RX_VK_FRAME_PACING, "smooth".to_owned())));
        assert!(remove.contains(&ENV_RX_VK_UPSCALE));
        assert!(remove.contains(&ENV_RX_VK_FSR_QUALITY));
        assert!(remove.contains(&ENV_RX_VK_FSR_SHARPNESS));

        let invocation = RuntimeInvocation::new(
            &launch_cfg,
            Path::new("/Applications/OOT-Universal.app/Contents/MacOS/relink-game"),
            Path::new("/Users/tester/Library/Application Support/OOT-Universal/saves"),
        )
        .expect("runtime invocation");
        let child_env = build_scrubbed_child_env(&[("KEEP", "1")], None, &invocation);

        assert_eq!(
            env_lookup(&child_env, ENV_OOT_METALFX_MODE),
            Some("temporal")
        );
        assert_eq!(
            env_lookup(&child_env, ENV_OOT_METALFX_QUALITY),
            Some("ultra_quality")
        );
        assert_eq!(
            env_lookup(&child_env, ENV_OOT_METALFX_SHARPNESS),
            Some("30")
        );
        assert_eq!(
            env_lookup(&child_env, ENV_RX_VK_FRAME_PACING),
            Some("smooth")
        );
        assert_eq!(env_lookup(&child_env, ENV_METAL_CACHE_DIR), None);
        assert_eq!(
            env_lookup(&child_env, ENV_RELINK_NO_UPDATE_CHECK),
            Some("1")
        );
    }

    #[test]
    fn upscaler_off_scrubs_stale_inherited_upscaling_and_frame_pacing_env() {
        let launch_cfg = RuntimeLaunchConfig::from_settings(&Settings::default()).expect("config");
        let (set, remove) =
            macos_metalfx_upscaling_env(&launch_cfg).expect("macOS accepts default Auto/Off");
        assert!(set.is_empty());
        for key in MANAGED_UPSCALING_ENV_KEYS {
            assert!(
                remove.contains(&key),
                "default config must mark managed upscaling key {key} for removal"
            );
        }

        let invocation = RuntimeInvocation::new(
            &launch_cfg,
            Path::new("/Applications/OOT-Universal.app/Contents/MacOS/relink-game"),
            Path::new("/Users/tester/Library/Application Support/OOT-Universal/saves"),
        )
        .expect("invocation");

        let inherited = [
            (ENV_RX_VK_UPSCALE, "fsr1"),
            (ENV_RX_VK_FSR_QUALITY, "performance"),
            (ENV_RX_VK_FSR_SHARPNESS, "80"),
            (ENV_RX_VK_FRAME_PACING, "smooth"),
            (ENV_OOT_METALFX_MODE, "spatial"),
            (ENV_OOT_METALFX_QUALITY, "quality"),
            (ENV_OOT_METALFX_SHARPNESS, "50"),
            (ENV_RELINK_NO_UPDATE_CHECK, "0"),
        ];
        let child_env = build_scrubbed_child_env(&inherited, None, &invocation);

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
    fn non_macos_fsr_vulkan_and_invalid_metalfx_values_are_rejected_or_scrubbed() {
        let fsr_settings = Settings::new(
            SETTINGS_SCHEMA_VERSION,
            Resolution::Native,
            FrameCap::Fps60,
            Upscaler::High,
            false,
        )
        .expect("valid settings")
        .with_upscaling_config(
            UpscalingConfig::new(
                UpscalerMode::FsrVulkan,
                UpscalerQuality::Quality,
                60,
                FramePacingMode::Smooth,
            )
            .expect("valid FSR-Vulkan config"),
        );
        let fsr_cfg = RuntimeLaunchConfig::from_settings(&fsr_settings).expect("launch config");
        assert_eq!(
            macos_metalfx_upscaling_env(&fsr_cfg),
            Err(SettingsError::IncompatibleUpscaler {
                mode: UpscalerMode::FsrVulkan,
                platform: TargetPlatform::MacOS,
            })
        );

        let mut invocation = RuntimeInvocation::new(
            &fsr_cfg,
            Path::new("/Applications/OOT-Universal.app/Contents/MacOS/relink-game"),
            Path::new("/Users/tester/Library/Application Support/OOT-Universal/saves"),
        )
        .expect("invocation");
        // Inject malformed MetalFX values directly to verify defensive scrubbing.
        invocation
            .env
            .push((ENV_OOT_METALFX_MODE.to_owned(), "dlss".to_owned()));
        invocation
            .env
            .push((ENV_OOT_METALFX_QUALITY.to_owned(), "bogus".to_owned()));
        invocation
            .env
            .push((ENV_OOT_METALFX_SHARPNESS.to_owned(), "150".to_owned()));

        let child_env = build_scrubbed_child_env(&[("KEEP", "1")], None, &invocation);

        assert_eq!(env_lookup(&child_env, ENV_RX_VK_UPSCALE), None);
        assert_eq!(env_lookup(&child_env, ENV_RX_VK_FSR_QUALITY), None);
        assert_eq!(env_lookup(&child_env, ENV_RX_VK_FSR_SHARPNESS), None);
        assert_eq!(env_lookup(&child_env, ENV_OOT_METALFX_MODE), None);
        assert_eq!(env_lookup(&child_env, ENV_OOT_METALFX_QUALITY), None);
        assert_eq!(env_lookup(&child_env, ENV_OOT_METALFX_SHARPNESS), None);
        // Valid frame pacing from the invocation still propagates, and R11 stays forced.
        assert_eq!(
            env_lookup(&child_env, ENV_RX_VK_FRAME_PACING),
            Some("smooth")
        );
        assert_eq!(
            env_lookup(&child_env, ENV_RELINK_NO_UPDATE_CHECK),
            Some("1")
        );

        // Also verify an invalid frame-pacing token is rejected.
        let mut bad_pacing = invocation;
        bad_pacing.env.retain(|(k, _)| k != ENV_RX_VK_FRAME_PACING);
        bad_pacing
            .env
            .push((ENV_RX_VK_FRAME_PACING.to_owned(), "turbo".to_owned()));
        let bad_pacing_env = build_scrubbed_child_env(&[("KEEP", "1")], None, &bad_pacing);
        assert_eq!(env_lookup(&bad_pacing_env, ENV_RX_VK_FRAME_PACING), None);
        assert_eq!(
            env_lookup(&bad_pacing_env, ENV_RELINK_NO_UPDATE_CHECK),
            Some("1")
        );
    }
}
