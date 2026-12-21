// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! One Continue session on Android: validate app-private `filesDir` /
//! `noBackupFilesDir` / `cacheDir` layout, hold the save lock across the
//! runtime's lifetime, sync saves, scrub dynamic-loader environment variables
//! and configure the Vulkan shader cache directory, spawn and wait on the
//! runtime, classify exit, and run post-exit sync and `R14` backup pruning
//! with `M10` host-path redaction.
//!
//! ## Remaining / Implementation Guide
//!
//! - **Implemented today**: Android app-private layout validation (`OOT_ANDROID_FILES_DIR`,
//!   `OOT_ANDROID_NO_BACKUP_FILES_DIR`, `OOT_ANDROID_CACHE_DIR`), `SaveRootLock`,
//!   `PersistedSaveRelaySession`, `LD_*`/`DYLD_*` scrubbing, `OOT_VULKAN_SHADER_CACHE_DIR`,
//!   validated Android Vulkan FSR upscaling and frame-pacing env propagation (`U13` / `M13`),
//!   `RELINK_NO_UPDATE_CHECK=1` (`R11`), `R14` backup pruning, `M10` host-path redaction,
//!   and a POSIX `Command::new` subprocess runner (suitable for Linux host tests and
//!   non-sandboxed harness verification).
//! - **Missing (`M18` / `U12` / `#198`)**: Real Android `NativeActivity` / JNI in-process
//!   handoff. Android W^X and SELinux app-sandbox policies forbid `execve` of writable
//!   app-data binaries; production Android execution must load the app-local compiled
//!   `librelink_game.so` in-process (via JNI / `NativeActivity` + `dlopen` following
//!   `AndroidVulkanRuntimePlan` in `oot_platform_support::android_runtime`, wiring
//!   Adreno 830 layer-scratch, SPIR-V shuffle-XOR, SAF document URIs, `android_pad`,
//!   and `android_thread_name`).
//! - **Implementation contract (`M18`, `U12`, `U13`, `#198`)**:
//!   1. Abstract the runtime execution step (step 9 below) behind a host-testable runner
//!      trait or `#[cfg(target_os = "android")]` JNI bridge so Linux host unit tests
//!      continue to exercise `SaveRootLock`, `PersistedSaveRelaySession`, `R11`, `R14`,
//!      and `M10` redaction without `unsafe` in this module (isolate FFI/JNI inside a
//!      dedicated narrow bridge crate/module if `#![forbid(unsafe_code)]` is kept here).
//!   2. Hook Android `onPause` / `onStop` / `onDestroy` lifecycle callbacks so unexpected
//!      process termination leaves the persisted dirty flag set and triggers crash-backup
//!      recovery on next launch rather than pushing partial saves.
//!   3. Keep `RELINK_NO_UPDATE_CHECK=1` (`R11`), `SaveRootLock`, `R14` pruning, `M10`
//!      redaction, `#![deny(missing_docs)]`, and cross-target clippy cleanliness.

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
use oot_platform_support::android_paths::{resolve_android_build_root, AndroidBuildPathError};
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

/// Fixed application directory beneath Android app-private storage roots.
pub const ANDROID_APP_DIR_NAME: &str = "oot-universal";

/// Canonical filename for persisted settings inside Android `filesDir/oot-universal`.
pub const SETTINGS_FILE_NAME: &str = "settings.json";

/// Canonical filename for persisted save-relay session state on Android.
pub const SESSION_STATE_FILE_NAME: &str = "relay-session.json";

/// Canonical filename for the cross-process save lock on Android.
pub const SAVE_LOCK_FILE_NAME: &str = "save.lock";

/// Environment variable supplying Android's `Context.getFilesDir()` path.
pub const ENV_ANDROID_FILES_DIR: &str = "OOT_ANDROID_FILES_DIR";

/// Environment variable supplying Android's `Context.getNoBackupFilesDir()` path.
pub const ENV_ANDROID_NO_BACKUP_FILES_DIR: &str = "OOT_ANDROID_NO_BACKUP_FILES_DIR";

/// Environment variable supplying Android's `Context.getCacheDir()` path.
pub const ENV_ANDROID_CACHE_DIR: &str = "OOT_ANDROID_CACHE_DIR";

/// Environment variable set to the Vulkan shader cache directory on runtime launch.
pub const ENV_VULKAN_SHADER_CACHE_DIR: &str = "OOT_VULKAN_SHADER_CACHE_DIR";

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

/// Validation and filesystem creation errors for [`AndroidSessionLayout`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AndroidSessionLayoutError {
    /// `OOT_ANDROID_FILES_DIR` environment variable was absent or empty.
    MissingFilesDir,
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
    /// One of the supplied layout roots used an unsupported path prefix.
    UnsupportedPrefix,
    /// `saves`, `backups`, `state_dir`, or `shader_cache` overlapped illegally.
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

impl From<AndroidBuildPathError> for AndroidSessionLayoutError {
    /// Maps an [`AndroidBuildPathError`] from `oot_platform_support::android_paths` into a layout error.
    fn from(error: AndroidBuildPathError) -> Self {
        match error {
            AndroidBuildPathError::EmptyRoot => Self::EmptyPath,
            AndroidBuildPathError::RelativeRoot => Self::RelativePath,
            AndroidBuildPathError::FilesystemRoot => Self::FilesystemRoot,
            AndroidBuildPathError::UnsupportedPrefix => Self::UnsupportedPrefix,
            AndroidBuildPathError::Traversal => Self::Traversal,
            AndroidBuildPathError::NulByte => Self::ControlByte,
        }
    }
}

impl fmt::Display for AndroidSessionLayoutError {
    /// Formats a path-redacted plain-language diagnostic for Android session layout failures (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingFilesDir => {
                f.write_str("OOT_ANDROID_FILES_DIR is not set for Android session layout")
            }
            Self::EmptyPath => f.write_str("Android session layout root must not be empty"),
            Self::ControlByte => {
                f.write_str("Android session layout root contains control or NUL bytes")
            }
            Self::RelativePath => f.write_str("Android session layout root must be absolute"),
            Self::FilesystemRoot => {
                f.write_str("Android session layout root must be below the filesystem root")
            }
            Self::Traversal => {
                f.write_str("Android session layout root must not contain `.` or `..` traversal")
            }
            Self::UnsupportedPrefix => {
                f.write_str("Android session layout root uses an unsupported path prefix")
            }
            Self::OverlappingRoots => {
                f.write_str("Android saves, backups, and shader cache directories must not overlap")
            }
            Self::InvalidStateFiles => {
                f.write_str("Android session state or lock path does not match state directory")
            }
            Self::Symlink(_) => f.write_str("refused symlink in Android session layout"),
            Self::NotDirectory(_) => f.write_str("Android session layout entry is not a directory"),
            Self::NotRegularFile(_) => {
                f.write_str("Android session layout state entry is not a regular file")
            }
            Self::Io { kind, .. } => write!(f, "Android session layout I/O error ({kind})"),
        }
    }
}

impl std::error::Error for AndroidSessionLayoutError {}

/// Launcher-owned Android app-private save, backup, state, and Vulkan shader cache paths
/// derived from `Context.getFilesDir()`, `Context.getNoBackupFilesDir()`, and `Context.getCacheDir()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidSessionLayout {
    /// App-private state root (`<files_dir>/oot-universal` or overridden state directory).
    pub state_dir: PathBuf,
    /// Active save folder passed to the runtime via `--user`.
    pub saves: PathBuf,
    /// Verified save-backup root outside `saves` (under `no_backup_files_dir` by default).
    pub backups: PathBuf,
    /// `<state_dir>/settings.json`.
    pub settings: PathBuf,
    /// `<state_dir>/relay-session.json`.
    pub session_state: PathBuf,
    /// `<state_dir>/save.lock`.
    pub lock: PathBuf,
    /// Vulkan shader cache directory (`<cache_dir>/oot-universal/vulkan-shader-cache` by default).
    pub shader_cache: PathBuf,
}

impl AndroidSessionLayout {
    /// Resolves the Android session layout from `Context.getFilesDir()`,
    /// `Context.getNoBackupFilesDir()`, and `Context.getCacheDir()` with symlink-safe ancestor checks.
    pub fn resolve_from_context_dirs(
        files_dir: &Path,
        no_backup_files_dir: &Path,
        cache_dir: &Path,
    ) -> Result<Self, AndroidSessionLayoutError> {
        validate_layout_root(files_dir)?;
        validate_layout_root(no_backup_files_dir)?;
        validate_layout_root(cache_dir)?;
        // Validate `no_backup_files_dir` against the shared platform-support Android build path rules.
        let _build_root = resolve_android_build_root(no_backup_files_dir)?;

        let state_dir = files_dir.join(ANDROID_APP_DIR_NAME);
        let saves = state_dir.join("saves");
        let backups = no_backup_files_dir
            .join(ANDROID_APP_DIR_NAME)
            .join("save-backups");
        let settings = state_dir.join(SETTINGS_FILE_NAME);
        let session_state = state_dir.join(SESSION_STATE_FILE_NAME);
        let lock = state_dir.join(SAVE_LOCK_FILE_NAME);
        let shader_cache = cache_dir
            .join(ANDROID_APP_DIR_NAME)
            .join("vulkan-shader-cache");

        if paths_overlap(&saves, &backups)
            || paths_overlap(&saves, &shader_cache)
            || paths_overlap(&backups, &shader_cache)
            || saves == state_dir
            || backups == state_dir
            || shader_cache == state_dir
        {
            return Err(AndroidSessionLayoutError::OverlappingRoots);
        }

        for dir in [&state_dir, &saves, &backups, &shader_cache] {
            check_existing_dir_chain_no_symlink(dir)?;
        }
        for file in [&settings, &session_state, &lock] {
            check_existing_file_no_symlink(file)?;
        }

        Ok(Self {
            state_dir,
            saves,
            backups,
            settings,
            session_state,
            lock,
            shader_cache,
        })
    }

    /// Resolves the Android session layout from `OOT_ANDROID_FILES_DIR`, optional
    /// `OOT_ANDROID_NO_BACKUP_FILES_DIR` (defaults to `files_dir`), and optional
    /// `OOT_ANDROID_CACHE_DIR` (defaults to `<files_dir>/cache`).
    pub fn resolve_from_env() -> Result<Self, AndroidSessionLayoutError> {
        let files_dir = std::env::var_os(ENV_ANDROID_FILES_DIR)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .ok_or(AndroidSessionLayoutError::MissingFilesDir)?;
        let no_backup_dir = std::env::var_os(ENV_ANDROID_NO_BACKUP_FILES_DIR)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| files_dir.clone());
        let cache_dir = std::env::var_os(ENV_ANDROID_CACHE_DIR)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| files_dir.join("cache"));
        Self::resolve_from_context_dirs(&files_dir, &no_backup_dir, &cache_dir)
    }

    /// Constructs an [`AndroidSessionLayout`] from explicit `saves`, `backups`, `state_dir`,
    /// and `shader_cache` roots.
    ///
    /// `saves`, `backups`, and `shader_cache` may reside inside `state_dir`, provided none of
    /// them overlap each other and none equals `state_dir`.
    pub fn from_roots(
        saves: PathBuf,
        backups: PathBuf,
        state_dir: PathBuf,
        shader_cache: PathBuf,
    ) -> Result<Self, AndroidSessionLayoutError> {
        validate_layout_root(&saves)?;
        validate_layout_root(&backups)?;
        validate_layout_root(&state_dir)?;
        validate_layout_root(&shader_cache)?;
        if paths_overlap(&saves, &backups)
            || paths_overlap(&saves, &shader_cache)
            || paths_overlap(&backups, &shader_cache)
            || saves == state_dir
            || backups == state_dir
            || shader_cache == state_dir
        {
            return Err(AndroidSessionLayoutError::OverlappingRoots);
        }
        let settings = state_dir.join(SETTINGS_FILE_NAME);
        let session_state = state_dir.join(SESSION_STATE_FILE_NAME);
        let lock = state_dir.join(SAVE_LOCK_FILE_NAME);
        Ok(Self {
            state_dir,
            saves,
            backups,
            settings,
            session_state,
            lock,
            shader_cache,
        })
    }

    /// Creates `state_dir`, `saves`, `backups`, and `shader_cache` (and any missing parents)
    /// with mode `0o700` while rejecting symlinks along those paths or on existing `settings`,
    /// `session_state`, or `lock` files.
    pub fn ensure_layout(&self) -> Result<(), AndroidSessionLayoutError> {
        validate_layout_root(&self.state_dir)?;
        validate_layout_root(&self.saves)?;
        validate_layout_root(&self.backups)?;
        validate_layout_root(&self.shader_cache)?;
        if paths_overlap(&self.saves, &self.backups)
            || paths_overlap(&self.saves, &self.shader_cache)
            || paths_overlap(&self.backups, &self.shader_cache)
            || self.saves == self.state_dir
            || self.backups == self.state_dir
            || self.shader_cache == self.state_dir
        {
            return Err(AndroidSessionLayoutError::OverlappingRoots);
        }
        if self.session_state != self.state_dir.join(SESSION_STATE_FILE_NAME)
            || self.lock != self.state_dir.join(SAVE_LOCK_FILE_NAME)
        {
            return Err(AndroidSessionLayoutError::InvalidStateFiles);
        }

        for dir in [
            &self.state_dir,
            &self.saves,
            &self.backups,
            &self.shader_cache,
        ] {
            ensure_dir_no_symlink(dir)?;
        }

        for file in [&self.settings, &self.session_state, &self.lock] {
            check_existing_file_no_symlink(file)?;
        }
        Ok(())
    }
}

/// Classification of how an Android runtime process exited.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AndroidRuntimeExit {
    /// Exit status `0`, the sole clean exit.
    Clean,
    /// Non-zero exit code.
    Code(i32),
    /// Terminated by a Unix signal (crash, abort, or kill).
    Signal(i32),
    /// Waiting on the child process failed, leaving exit status unknown.
    Unknown,
}

impl AndroidRuntimeExit {
    /// Returns `true` only when the runtime exited cleanly with status `0`.
    pub const fn is_clean(self) -> bool {
        matches!(self, Self::Clean)
    }
}

/// Classifies an [`ExitStatus`] into an [`AndroidRuntimeExit`] (`0` is clean; everything else is a crash).
pub fn classify_android_exit(status: ExitStatus) -> AndroidRuntimeExit {
    if status.success() {
        AndroidRuntimeExit::Clean
    } else if let Some(signal) = status.signal() {
        AndroidRuntimeExit::Signal(signal)
    } else {
        AndroidRuntimeExit::Code(status.code().unwrap_or(-1))
    }
}

/// Reason an Android Continue session stopped early or recorded an error.
#[derive(Debug)]
pub enum AndroidRunError {
    /// `ContinueSession` was not idle or rejected an event transition.
    Flow(FlowError),
    /// The invocation's `--user` argument did not match `layout.saves`.
    SaveFolderMismatch,
    /// The Android session layout failed validation or directory creation.
    Layout(AndroidSessionLayoutError),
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
    /// The Vulkan shader cache directory was invalid or contained a symlink.
    InvalidShaderCacheDir(&'static str),
    /// Writing `relink_options.ini` or `relink_env.txt` failed.
    Config(io::Error),
    /// Spawning the runtime process failed.
    Spawn(io::Error),
    /// Waiting on the spawned runtime child failed; treated as a crash.
    Wait(io::Error),
}

impl fmt::Display for AndroidRunError {
    /// Formats a path-redacted plain-language summary of the failed Android session step (`M10`).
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
            Self::InvalidShaderCacheDir(reason) => {
                write!(f, "invalid Vulkan shader cache directory: {reason}")
            }
            Self::Config(error) => write!(f, "could not write runtime settings ({})", error.kind()),
            Self::Spawn(error) => write!(f, "could not start runtime process ({})", error.kind()),
            Self::Wait(error) => write!(f, "could not wait for the runtime ({})", error.kind()),
        }
    }
}

impl std::error::Error for AndroidRunError {}

impl<E: fmt::Debug> From<PersistedSessionError<E>> for AndroidRunError {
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

impl AndroidRunError {
    /// Maps this error to the [`SaveSyncStatus`] surfaced on the Continue and Saves views.
    fn sync_status(&self) -> SaveSyncStatus {
        match self {
            Self::Lock(LockError::Busy) => SaveSyncStatus::HeldElsewhere,
            Self::Relay(_) => SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable),
            _ => SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
        }
    }
}

/// Inputs for a single Android Continue session execution.
pub struct AndroidContinueConfig<'a> {
    /// Resolved Android app-private save, backup, state, and shader cache layout.
    pub layout: &'a AndroidSessionLayout,
    /// Prepared runtime invocation built with `layout.saves` as its `--user` folder.
    pub invocation: &'a RuntimeInvocation,
    /// Bounding limits for save backup snapshots and receipts.
    pub limits: BackupLimits,
    /// Optional Vulkan shader cache directory override; defaults to `layout.shader_cache` when `None`.
    pub shader_cache_dir: Option<&'a Path>,
    /// Cancellation flag checked before writing runtime files or spawning the process.
    pub cancel: &'a AtomicBool,
}

/// Step-by-step outcome of running one Android Continue session.
#[derive(Debug)]
pub struct AndroidContinueOutcome {
    /// Outcome of retrying any pending push before `pre_launch`.
    pub retry: Option<RetryOutcome>,
    /// Outcome of the pre-launch sync and crash-recovery step.
    pub pre_launch: Option<PreLaunchOutcome>,
    /// Exit classification of the spawned runtime child, if launched.
    pub exit: Option<AndroidRuntimeExit>,
    /// Outcome of the post-exit save sync or crash-preservation step.
    pub post_exit: Option<PostExitOutcome>,
    /// Resulting [`SaveSyncStatus`] for the Continue and Saves views.
    pub sync_status: SaveSyncStatus,
    /// Ordered [`Event`] sequence applied to [`ContinueSession`].
    pub events: Vec<Event>,
    /// First error encountered during the session, if any.
    pub error: Option<AndroidRunError>,
}

/// Internal accumulator pairing the caller's [`ContinueSession`] with its [`AndroidContinueOutcome`].
struct AndroidRun<'a> {
    flow: &'a mut ContinueSession,
    outcome: AndroidContinueOutcome,
}

impl AndroidRun<'_> {
    /// Appends `event` to the outcome trace and advances `flow`, recording any state-machine error.
    fn apply(&mut self, event: Event) -> Option<Effect> {
        self.outcome.events.push(event);
        match self.flow.apply(event) {
            Ok(effect) => effect,
            Err(error) => {
                self.fail(AndroidRunError::Flow(error));
                None
            }
        }
    }

    /// Records the first [`AndroidRunError`] and updates `sync_status` accordingly.
    fn fail(&mut self, error: AndroidRunError) {
        if self.outcome.error.is_none() {
            self.outcome.sync_status = error.sync_status();
            self.outcome.error = Some(error);
        }
    }

    /// Records `error` and emits [`Event::PullFailed`] for `operation`.
    fn pull_failed(&mut self, operation: OperationId, error: AndroidRunError) {
        self.fail(error);
        self.apply(Event::PullFailed { operation });
    }
}

/// Runs one Android Continue session using the current process's UTF-8 environment pairs.
pub fn run_android_continue<B: RelayBackend>(
    config: &AndroidContinueConfig<'_>,
    backend: &mut B,
    flow: &mut ContinueSession,
) -> AndroidContinueOutcome {
    let inherited_env = collect_current_env();
    run_android_continue_with_env(config, &inherited_env, backend, flow)
}

/// Runs one Android Continue session against an explicit inherited `(key, value)` environment slice,
/// allowing deterministic tests to verify environment scrubbing without mutating global env.
pub fn run_android_continue_with_env<B, K, V>(
    config: &AndroidContinueConfig<'_>,
    inherited_env: &[(K, V)],
    backend: &mut B,
    flow: &mut ContinueSession,
) -> AndroidContinueOutcome
where
    B: RelayBackend,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let mut run = AndroidRun {
        flow,
        outcome: AndroidContinueOutcome {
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
            run.fail(AndroidRunError::Flow(FlowError::UnexpectedCompletion));
            return run.outcome;
        }
        Err(error) => {
            run.fail(AndroidRunError::Flow(error));
            return run.outcome;
        }
    };
    android_session(config, inherited_env, backend, &mut run, pull);
    run.outcome
}

/// Collects valid UTF-8 environment pairs from the current process without panicking on non-UTF-8 entries.
fn collect_current_env() -> Vec<(String, String)> {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

/// Executes the fixed locked Android Continue session pipeline while holding [`SaveRootLock`]
/// alive across child spawn, wait, post-exit sync, and `R14` backup pruning.
fn android_session<B, K, V>(
    config: &AndroidContinueConfig<'_>,
    inherited_env: &[(K, V)],
    backend: &mut B,
    run: &mut AndroidRun<'_>,
    pull: OperationId,
) where
    B: RelayBackend,
    K: AsRef<str>,
    V: AsRef<str>,
{
    let layout = config.layout;
    // 1. Refuse to launch if `--user` does not target `layout.saves`.
    if !user_folder_is(config.invocation, layout) {
        return run.pull_failed(pull, AndroidRunError::SaveFolderMismatch);
    }
    // 2. Ensure app-private state, saves, backups, and shader cache directories exist without symlinks.
    if let Err(error) = layout.ensure_layout() {
        return run.pull_failed(pull, AndroidRunError::Layout(error));
    }
    // 3. Acquire `SaveRootLock` and keep `saves` (which owns `lock`) alive for the entire function.
    let lock = match SaveRootLock::acquire(&layout.lock, &layout.saves) {
        Ok(lock) => lock,
        Err(error) => return run.pull_failed(pull, AndroidRunError::Lock(error)),
    };
    let mut saves = match PersistedSaveRelaySession::open_locked(
        lock,
        layout.saves.clone(),
        layout.backups.clone(),
        layout.session_state.clone(),
        config.limits,
    ) {
        Ok(saves) => saves,
        Err(error) => return run.pull_failed(pull, AndroidRunError::Store(error)),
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
        return abort_before_spawn::<B>(&mut saves, run, launch, AndroidRunError::Cancelled);
    }

    // 7. Validate runtime target and Vulkan shader cache dir, then write `relink_options.ini` and `relink_env.txt`.
    let invocation = config.invocation;
    if let Err(err) = validate_runtime_target(&invocation.executable, &invocation.cwd) {
        return abort_before_spawn::<B>(&mut saves, run, launch, err);
    }
    let effective_shader_cache = config
        .shader_cache_dir
        .unwrap_or(layout.shader_cache.as_path());
    if let Err(err) = validate_shader_cache_dir(effective_shader_cache) {
        return abort_before_spawn::<B>(&mut saves, run, launch, err);
    }
    if let Err(err) = invocation.write_files() {
        return abort_before_spawn::<B>(&mut saves, run, launch, AndroidRunError::Config(err));
    }
    if config.cancel.load(Ordering::Relaxed) {
        return abort_before_spawn::<B>(&mut saves, run, launch, AndroidRunError::Cancelled);
    }

    // 8. Build scrubbed child environment (removing LD_*/DYLD_*, stale upscaling vars,
    //    OOT_METALFX_*, and invocation.env_remove; setting OOT_VULKAN_SHADER_CACHE_DIR;
    //    propagating validated Android Vulkan FSR upscaling/frame-pacing env vars (`U13`/`M13`);
    //    and enforcing RELINK_NO_UPDATE_CHECK=1 (`R11`) last).
    let child_env = build_scrubbed_child_env(inherited_env, effective_shader_cache, invocation);

    // TODO(remaining: M18 / U12 / #198): Replace direct subprocess `Command::new` on
    // `target_os = "android"` with an in-process JNI / `NativeActivity` handoff loading the
    // verified app-local `librelink_game.so` (Android W^X / SELinux blocks `execve` from
    // app-private writable dirs). Keep `saves` (and its `SaveRootLock`) held across the
    // native runtime's lifetime, map `onPause`/`onStop` crashes to `Exit::Crashed` (never
    // pushing), and preserve `M10` redaction + `R14` backup pruning in `finish_session`.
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
            return abort_before_spawn::<B>(&mut saves, run, launch, AndroidRunError::Spawn(err));
        }
    };
    run.apply(Event::LaunchCompleted { operation: launch });

    let exit = match child.wait() {
        Ok(status) => classify_android_exit(status),
        Err(error) => {
            run.fail(AndroidRunError::Wait(error));
            AndroidRuntimeExit::Unknown
        }
    };
    run.outcome.exit = Some(exit);
    let outcome = if exit.is_clean() {
        Exit::Clean
    } else {
        Exit::Crashed
    };
    if let Some(mut logger) = crate::session_diagnostics::SessionRunLogger::open_now(
        &config.layout.state_dir.join("logs"),
        "oot-session",
    ) {
        logger.log_line(&format!(
            "android session exit={exit:?} outcome={outcome:?}"
        ));
        if !exit.is_clean() {
            logger.record_crash(&format!("android session exited uncleanly: {exit:?}"));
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
    run: &mut AndroidRun<'_>,
    launch: OperationId,
    error: AndroidRunError,
) {
    run.fail(error);
    run.apply(Event::LaunchFailed { operation: launch });
    if let Err(err) = saves.abandon_launch::<B::Error>() {
        run.fail(err.into());
    }
}

/// Computes validated Android Vulkan FSR upscaling and frame-pacing `(env_set, env_remove)`
/// bindings from [`RuntimeLaunchConfig`], rejecting non-Vulkan modes such as Apple MetalFX.
pub fn android_vulkan_upscaling_env(
    config: &RuntimeLaunchConfig,
) -> Result<crate::UpscalingEnvOverlay, SettingsError> {
    if let Some(required) = config.upscaler_mode().required_capability() {
        let supported = TargetProfile::new(Architecture::Aarch64, TargetPlatform::Android)
            .is_ok_and(|target| target.supports_upscaler(required));
        if !supported {
            return Err(SettingsError::IncompatibleUpscaler {
                mode: config.upscaler_mode(),
                platform: TargetPlatform::Android,
            });
        }
    }
    Ok(config.upscaling_env_bindings())
}

/// Returns `true` for dynamic-linker / loader environment variables that must be scrubbed before launch.
fn is_scrubbed_loader_var(key: &str) -> bool {
    key.starts_with("LD_") || key.starts_with("DYLD_")
}

/// Returns `true` for Apple MetalFX environment keys that are never valid on Android Vulkan.
fn is_non_android_upscaling_var(key: &str) -> bool {
    matches!(
        key,
        ENV_OOT_METALFX_MODE | ENV_OOT_METALFX_QUALITY | ENV_OOT_METALFX_SHARPNESS
    )
}

/// Returns `true` when `(key, value)` is a validated Android Vulkan FSR upscaling or
/// frame-pacing binding (`U13` / `M13`), or when `key` is not a managed upscaling variable.
fn is_valid_android_upscaling_binding(key: &str, value: &str) -> bool {
    if is_non_android_upscaling_var(key) {
        return false;
    }
    match key {
        ENV_RX_VK_UPSCALE => value == "fsr1",
        ENV_RX_VK_FSR_QUALITY => {
            matches!(
                value,
                "ultra_quality" | "quality" | "balanced" | "performance"
            )
        }
        ENV_RX_VK_FSR_SHARPNESS => {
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

/// Builds the final scrubbed child `(key, value)` environment pairs for an Android runtime launch.
fn build_scrubbed_child_env<K, V>(
    inherited_env: &[(K, V)],
    shader_cache_dir: &Path,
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
        if key == ENV_VULKAN_SHADER_CACHE_DIR || key == ENV_RELINK_NO_UPDATE_CHECK {
            continue;
        }
        if let Some(existing) = env_pairs.iter_mut().find(|(ek, _)| ek == key) {
            *existing = (key.to_owned(), v.as_ref().to_owned());
        } else {
            env_pairs.push((key.to_owned(), v.as_ref().to_owned()));
        }
    }

    env_pairs.push((
        ENV_VULKAN_SHADER_CACHE_DIR.to_owned(),
        shader_cache_dir.to_string_lossy().into_owned(),
    ));

    for (key, value) in &invocation.env {
        if !is_valid_android_upscaling_binding(key, value) {
            continue;
        }
        if let Some(existing) = env_pairs.iter_mut().find(|(ek, _)| ek == key) {
            *existing = (key.clone(), value.clone());
        } else {
            env_pairs.push((key.clone(), value.clone()));
        }
    }

    // Always enforce R11 (`RELINK_NO_UPDATE_CHECK=1`) last so neither inherited nor invocation
    // environment entries can disable it.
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

/// Validates the Vulkan shader cache directory (absolute, no traversal/control bytes, no symlinks).
fn validate_shader_cache_dir(cache_dir: &Path) -> Result<(), AndroidRunError> {
    let raw = cache_dir.as_os_str();
    if raw.is_empty() || !cache_dir.is_absolute() {
        return Err(AndroidRunError::InvalidShaderCacheDir(
            "Vulkan shader cache directory must be an absolute path",
        ));
    }
    if raw
        .as_encoded_bytes()
        .iter()
        .any(|b| matches!(b, 0 | b'\r' | b'\n'))
    {
        return Err(AndroidRunError::InvalidShaderCacheDir(
            "Vulkan shader cache directory contains control or NUL bytes",
        ));
    }
    if cache_dir.components().any(|c| {
        matches!(c, Component::ParentDir)
            || matches!(c, Component::Normal(s) if s == ".." || s == ".")
    }) {
        return Err(AndroidRunError::InvalidShaderCacheDir(
            "Vulkan shader cache directory must not contain `.` or `..` traversal",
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
                return Err(AndroidRunError::InvalidShaderCacheDir(
                    "Vulkan shader cache directory has unsupported path components",
                ));
            }
            Component::Normal(seg) => cursor.push(seg),
        }
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(AndroidRunError::InvalidShaderCacheDir(
                        "Vulkan shader cache directory must not contain symlinks",
                    ));
                }
                if !meta.is_dir() {
                    return Err(AndroidRunError::InvalidShaderCacheDir(
                        "Vulkan shader cache directory component is not a directory",
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(_) => {
                return Err(AndroidRunError::InvalidShaderCacheDir(
                    "Vulkan shader cache directory could not be inspected",
                ));
            }
        }
    }
    Ok(())
}

/// Validates that `executable` is an existing regular non-symlink file and `cwd` is an existing real non-symlink directory.
fn validate_runtime_target(executable: &Path, cwd: &Path) -> Result<(), AndroidRunError> {
    if cwd.as_os_str().is_empty() || !cwd.is_absolute() {
        return Err(AndroidRunError::InvalidRuntime(
            "working directory must be an absolute path",
        ));
    }
    if executable.as_os_str().is_empty() || !executable.is_absolute() {
        return Err(AndroidRunError::InvalidRuntime(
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
        AndroidRunError::InvalidRuntime("runtime executable does not exist or cannot be inspected")
    })?;
    if exec_meta.file_type().is_symlink() {
        return Err(AndroidRunError::InvalidRuntime(
            "runtime executable must not be a symlink",
        ));
    }
    if !exec_meta.is_file() {
        return Err(AndroidRunError::InvalidRuntime(
            "runtime executable must be a regular file",
        ));
    }
    Ok(())
}

/// Walks every normal directory component of `dir` and verifies each is a real non-symlink directory.
fn verify_existing_dir_chain(dir: &Path) -> Result<(), AndroidRunError> {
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
                return Err(AndroidRunError::InvalidRuntime(
                    "path must not contain `..` traversal",
                ));
            }
            Component::Normal(seg) => {
                if seg == ".." || seg == "." {
                    return Err(AndroidRunError::InvalidRuntime(
                        "path must not contain `.` or `..` traversal",
                    ));
                }
                cursor.push(seg);
            }
        }
        let meta = std::fs::symlink_metadata(&cursor).map_err(|_| {
            AndroidRunError::InvalidRuntime(
                "working directory does not exist or cannot be inspected",
            )
        })?;
        if meta.file_type().is_symlink() {
            return Err(AndroidRunError::InvalidRuntime(
                "working directory path contains a symlink",
            ));
        }
        if !meta.is_dir() {
            return Err(AndroidRunError::InvalidRuntime(
                "working directory path is not a directory",
            ));
        }
    }
    let final_meta = std::fs::symlink_metadata(dir).map_err(|_| {
        AndroidRunError::InvalidRuntime("working directory does not exist or cannot be inspected")
    })?;
    if final_meta.file_type().is_symlink() || !final_meta.is_dir() {
        return Err(AndroidRunError::InvalidRuntime(
            "working directory must be a real non-symlink directory",
        ));
    }
    Ok(())
}

/// Returns `true` when `invocation` passes `--user` equal to `layout.saves`.
fn user_folder_is(invocation: &RuntimeInvocation, layout: &AndroidSessionLayout) -> bool {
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

/// Validates a layout root path (`files_dir`, `no_backup_files_dir`, `cache_dir`, `state_dir`, `saves`, `backups`, or `shader_cache`) without mutating disk.
fn validate_layout_root(path: &Path) -> Result<(), AndroidSessionLayoutError> {
    let raw = path.as_os_str();
    if raw.is_empty() {
        return Err(AndroidSessionLayoutError::EmptyPath);
    }
    if raw
        .as_encoded_bytes()
        .iter()
        .any(|b| matches!(b, 0 | b'\r' | b'\n'))
    {
        return Err(AndroidSessionLayoutError::ControlByte);
    }
    if path.components().any(|c| {
        matches!(c, Component::ParentDir)
            || matches!(c, Component::Normal(s) if s == ".." || s == ".")
    }) {
        return Err(AndroidSessionLayoutError::Traversal);
    }
    if !path.is_absolute() {
        return Err(AndroidSessionLayoutError::RelativePath);
    }
    if path.file_name().is_none()
        || path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .is_none()
    {
        return Err(AndroidSessionLayoutError::FilesystemRoot);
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
fn check_existing_dir_chain_no_symlink(dir: &Path) -> Result<(), AndroidSessionLayoutError> {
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
            Component::ParentDir => return Err(AndroidSessionLayoutError::Traversal),
            Component::Normal(seg) => {
                if seg == ".." || seg == "." {
                    return Err(AndroidSessionLayoutError::Traversal);
                }
                cursor.push(seg);
            }
        }
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(AndroidSessionLayoutError::Symlink(cursor));
                }
                if !meta.is_dir() {
                    return Err(AndroidSessionLayoutError::NotDirectory(cursor));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => {
                return Err(AndroidSessionLayoutError::Io {
                    path: cursor,
                    kind: err.kind(),
                });
            }
        }
    }
    Ok(())
}

/// Verifies that `file`, if it exists, is a regular non-symlink file.
fn check_existing_file_no_symlink(file: &Path) -> Result<(), AndroidSessionLayoutError> {
    match std::fs::symlink_metadata(file) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(AndroidSessionLayoutError::Symlink(file.to_path_buf()));
            }
            if !meta.is_file() {
                return Err(AndroidSessionLayoutError::NotRegularFile(
                    file.to_path_buf(),
                ));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(AndroidSessionLayoutError::Io {
            path: file.to_path_buf(),
            kind: err.kind(),
        }),
    }
}

/// Walks `target` component-by-component, creating missing directories with mode `0o700`
/// while rejecting any symlink or non-directory component along the chain.
fn ensure_dir_no_symlink(target: &Path) -> Result<(), AndroidSessionLayoutError> {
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
            Component::ParentDir => return Err(AndroidSessionLayoutError::Traversal),
            Component::Normal(seg) => {
                if seg == ".." || seg == "." {
                    return Err(AndroidSessionLayoutError::Traversal);
                }
                cursor.push(seg);
            }
        }
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(AndroidSessionLayoutError::Symlink(cursor));
                }
                if !meta.is_dir() {
                    return Err(AndroidSessionLayoutError::NotDirectory(cursor));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut builder = DirBuilder::new();
                builder.recursive(false).mode(0o700);
                match builder.create(&cursor) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(e) => {
                        return Err(AndroidSessionLayoutError::Io {
                            path: cursor,
                            kind: e.kind(),
                        });
                    }
                }
                let created_meta = std::fs::symlink_metadata(&cursor).map_err(|e| {
                    AndroidSessionLayoutError::Io {
                        path: cursor.clone(),
                        kind: e.kind(),
                    }
                })?;
                if created_meta.file_type().is_symlink() {
                    return Err(AndroidSessionLayoutError::Symlink(cursor));
                }
                if !created_meta.is_dir() {
                    return Err(AndroidSessionLayoutError::NotDirectory(cursor));
                }
            }
            Err(err) => {
                return Err(AndroidSessionLayoutError::Io {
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
    fn fsr_vulkan_and_frame_pacing_propagate_while_r11_stays_forced_last() {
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
            android_vulkan_upscaling_env(&launch_cfg).expect("Android supports FSR-Vulkan");
        assert!(set.contains(&(ENV_RX_VK_UPSCALE, "fsr1".to_owned())));
        assert!(set.contains(&(ENV_RX_VK_FSR_QUALITY, "balanced".to_owned())));
        assert!(set.contains(&(ENV_RX_VK_FSR_SHARPNESS, "75".to_owned())));
        assert!(set.contains(&(ENV_RX_VK_FRAME_PACING, "low_latency".to_owned())));
        assert!(remove.contains(&ENV_OOT_METALFX_MODE));

        let mut invocation = RuntimeInvocation::new(
            &launch_cfg,
            Path::new("/data/local/oot/relink"),
            Path::new("/data/local/oot/saves"),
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
            ("LD_PRELOAD", "/tmp/evil.so"),
            ("OOT_METALFX_MODE", "temporal"),
            ("RX_VK_FSR_SHARPNESS", "99"),
            ("RELINK_NO_UPDATE_CHECK", "0"),
            ("KEEP_ME", "yes"),
        ];
        let cache_dir = Path::new("/data/local/oot/cache/vulkan");
        let child_env = build_scrubbed_child_env(&inherited, cache_dir, &invocation);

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
        assert_eq!(
            env_lookup(&child_env, ENV_RELINK_NO_UPDATE_CHECK),
            Some("1")
        );
        assert_eq!(
            env_lookup(&child_env, ENV_VULKAN_SHADER_CACHE_DIR),
            Some("/data/local/oot/cache/vulkan")
        );
        assert_eq!(env_lookup(&child_env, "KEEP_ME"), Some("yes"));
        assert_eq!(env_lookup(&child_env, "LD_PRELOAD"), None);
        assert_eq!(env_lookup(&child_env, ENV_OOT_METALFX_MODE), None);
    }

    #[test]
    fn upscaler_off_scrubs_stale_inherited_upscaling_and_frame_pacing_env() {
        let launch_cfg = RuntimeLaunchConfig::from_settings(&Settings::default()).expect("config");
        let invocation = RuntimeInvocation::new(
            &launch_cfg,
            Path::new("/data/local/oot/relink"),
            Path::new("/data/local/oot/saves"),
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
            ("RELINK_NO_UPDATE_CHECK", "0"),
        ];
        let child_env = build_scrubbed_child_env(
            &inherited,
            Path::new("/data/local/oot/cache/vulkan"),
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
    fn non_android_metalfx_and_invalid_fsr_values_are_rejected_or_scrubbed() {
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
        assert_eq!(
            android_vulkan_upscaling_env(&metalfx_cfg),
            Err(SettingsError::IncompatibleUpscaler {
                mode: UpscalerMode::MetalFxTemporal,
                platform: TargetPlatform::Android,
            })
        );

        let mut invocation = RuntimeInvocation::new(
            &metalfx_cfg,
            Path::new("/data/local/oot/relink"),
            Path::new("/data/local/oot/saves"),
        )
        .expect("invocation");
        // Inject malformed Vulkan FSR values directly to verify defensive scrubbing.
        invocation
            .env
            .push((ENV_RX_VK_UPSCALE.to_owned(), "dlss".to_owned()));
        invocation
            .env
            .push((ENV_RX_VK_FSR_QUALITY.to_owned(), "bogus".to_owned()));
        invocation
            .env
            .push((ENV_RX_VK_FSR_SHARPNESS.to_owned(), "150".to_owned()));

        let child_env = build_scrubbed_child_env(
            &[("KEEP", "1")],
            Path::new("/data/local/oot/cache/vulkan"),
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
    }

    #[test]
    fn android_save_relay_native_lib_resolution_and_lifecycle_hooks() {
        struct TempDir(PathBuf);
        impl TempDir {
            fn new(prefix: &str) -> Self {
                let path = std::env::temp_dir().join(format!(
                    "oot-{prefix}-{}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                ));
                std::fs::create_dir_all(&path).unwrap();
                Self(path)
            }
        }
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = TempDir::new("relay-native-lib");
        let native_dir = dir.0.join("lib").join("arm64-v8a");
        std::fs::create_dir_all(&native_dir).unwrap();
        let expected_lib = native_dir.join(ANDROID_SAVE_RELAY_LIB_NAME);

        // Missing file still resolves canonical path (readiness checked separately at load time).
        assert_eq!(
            AndroidSessionLayout::resolve_save_relay_native_lib(&native_dir).unwrap(),
            expected_lib
        );

        // Symlink at libsave_relay.so is rejected.
        let other = dir.0.join("other.so");
        std::fs::write(&other, b"so").unwrap();
        std::os::unix::fs::symlink(&other, &expected_lib).unwrap();
        let sym_err = AndroidSessionLayout::resolve_save_relay_native_lib(&native_dir).unwrap_err();
        assert!(matches!(sym_err, AndroidSessionLayoutError::Symlink(_)));
        assert!(!sym_err.to_string().contains(dir.0.to_str().unwrap()));

        // Regular file passes.
        std::fs::remove_file(&expected_lib).unwrap();
        std::fs::write(&expected_lib, b"so").unwrap();
        assert_eq!(
            AndroidSessionLayout::resolve_save_relay_native_lib(&native_dir).unwrap(),
            expected_lib
        );

        // Deterministic lifecycle hooks matching save-relay/docs/android.md:
        // onPause -> checkpoint (keep open-elsewhere mark)
        // onResume -> remark only when mark_waiting is set
        // onDestroy -> bounded final push (3000 ms) with offline fallback
        let mut state = AndroidRelayLifecycleState::new(true);
        assert_eq!(
            state.on_event(AndroidRelayLifecycleEvent::OnResume),
            AndroidRelayHookAction::None
        );
        assert_eq!(
            state.on_event(AndroidRelayLifecycleEvent::OnPause),
            AndroidRelayHookAction::CheckpointLocalAndKeepMark
        );
        state.record_checkpoint_failure("network down at /data/user/0/app/relay-data");
        assert!(state.mark_waiting);
        assert!(state.offline_fallback);
        assert!(!state
            .last_error_redacted
            .as_deref()
            .unwrap()
            .contains("/data/user/0"));
        assert_eq!(
            state.on_event(AndroidRelayLifecycleEvent::OnResume),
            AndroidRelayHookAction::RetryMarkIfWaiting
        );
        state.record_remark_cleared();
        assert!(!state.mark_waiting);
        assert!(!state.offline_fallback);

        assert_eq!(
            state.on_event(AndroidRelayLifecycleEvent::OnDestroy),
            AndroidRelayHookAction::BoundedFinalPush {
                timeout_ms: ANDROID_FINAL_PUSH_TIMEOUT_MS
            }
        );
        assert!(state.push_waiting);
        state.record_final_push_late_or_offline("offline: /data/user/0/app/saves");
        assert!(state.push_waiting);
        assert!(state.offline_fallback);
        assert!(!state
            .last_error_redacted
            .as_deref()
            .unwrap()
            .contains("/data/user/0"));
        state.record_final_push_done();
        assert!(!state.push_waiting);
        assert!(!state.offline_fallback);
        assert!(state.last_error_redacted.is_none());

        // Disabled sync emits no relay actions.
        let mut disabled = AndroidRelayLifecycleState::new(false);
        assert_eq!(
            disabled.on_event(AndroidRelayLifecycleEvent::OnPause),
            AndroidRelayHookAction::None
        );
        assert_eq!(
            disabled.on_event(AndroidRelayLifecycleEvent::OnDestroy),
            AndroidRelayHookAction::None
        );
    }
}

/// Bundled native shared-library filename for `save-relay` on Android (`arm64-v8a`).
pub const ANDROID_SAVE_RELAY_LIB_NAME: &str = "libsave_relay.so";

/// Default bounded final-push wait on Android `onDestroy` (`save-relay/docs/android.md`).
pub const ANDROID_FINAL_PUSH_TIMEOUT_MS: u64 = 3000;

impl AndroidSessionLayout {
    /// Resolves `<native_lib_dir>/libsave_relay.so`, validating that `native_lib_dir` is an
    /// absolute traversal-free path and refusing any symlink or non-regular entry if present.
    pub fn resolve_save_relay_native_lib(
        native_lib_dir: &Path,
    ) -> Result<PathBuf, AndroidSessionLayoutError> {
        validate_layout_root(native_lib_dir)?;
        let candidate = native_lib_dir.join(ANDROID_SAVE_RELAY_LIB_NAME);
        check_existing_file_no_symlink(&candidate)?;
        Ok(candidate)
    }
}

/// Android Activity lifecycle events that drive `save-relay` hooks (`save-relay/docs/android.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidRelayLifecycleEvent {
    /// App moved to the background (`onPause` / `APP_CMD_PAUSE`).
    OnPause,
    /// App returned to the foreground (`onResume`).
    OnResume,
    /// Game exited or Activity is being destroyed (`onDestroy`).
    OnDestroy,
}

/// Action requested from the Android `save-relay` bridge for a lifecycle transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidRelayHookAction {
    /// Run `checkpoint` off the main thread, uploading local saves while keeping `playing.json`.
    CheckpointLocalAndKeepMark,
    /// Run `remark` off the main thread to retry writing `playing.json` after a failed checkpoint.
    RetryMarkIfWaiting,
    /// Run `pushBounded` with the given timeout so shutdown never hangs indefinitely.
    BoundedFinalPush {
        /// Maximum milliseconds to wait for the final push worker before continuing offline.
        timeout_ms: u64,
    },
    /// No relay network operation is required for this event.
    None,
}

/// Deterministic state tracker for Android `save-relay` lifecycle hooks and offline fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidRelayLifecycleState {
    /// Whether save sync is enabled for this session.
    pub sync_enabled: bool,
    /// True when a prior checkpoint could not restore this device's open-elsewhere mark.
    pub mark_waiting: bool,
    /// True when a final push has started or finished late/offline and awaits retry on next start.
    pub push_waiting: bool,
    /// True when the most recent relay operation fell back to local-only persistence.
    pub offline_fallback: bool,
    /// Most recent `M10`-redacted error summary, if any.
    pub last_error_redacted: Option<String>,
}

impl AndroidRelayLifecycleState {
    /// Creates a new lifecycle hook tracker with sync enabled or disabled.
    pub const fn new(sync_enabled: bool) -> Self {
        Self {
            sync_enabled,
            mark_waiting: false,
            push_waiting: false,
            offline_fallback: false,
            last_error_redacted: None,
        }
    }

    /// Maps an [`AndroidRelayLifecycleEvent`] to the corresponding [`AndroidRelayHookAction`].
    pub fn on_event(&mut self, event: AndroidRelayLifecycleEvent) -> AndroidRelayHookAction {
        if !self.sync_enabled {
            return AndroidRelayHookAction::None;
        }
        match event {
            AndroidRelayLifecycleEvent::OnPause => {
                AndroidRelayHookAction::CheckpointLocalAndKeepMark
            }
            AndroidRelayLifecycleEvent::OnResume => {
                if self.mark_waiting {
                    AndroidRelayHookAction::RetryMarkIfWaiting
                } else {
                    AndroidRelayHookAction::None
                }
            }
            AndroidRelayLifecycleEvent::OnDestroy => {
                self.push_waiting = true;
                AndroidRelayHookAction::BoundedFinalPush {
                    timeout_ms: ANDROID_FINAL_PUSH_TIMEOUT_MS,
                }
            }
        }
    }

    /// Records a failed background checkpoint, setting `mark_waiting` and offline fallback (`M10`).
    pub fn record_checkpoint_failure(&mut self, raw_error: &str) {
        self.mark_waiting = true;
        self.offline_fallback = true;
        self.last_error_redacted = Some(redact_host_paths(raw_error));
    }

    /// Clears `mark_waiting` after `remark` succeeds on resume.
    pub fn record_remark_cleared(&mut self) {
        self.mark_waiting = false;
        self.offline_fallback = false;
        self.last_error_redacted = None;
    }

    /// Records a `late` or offline final push so `push_waiting` stays durable without blocking exit.
    pub fn record_final_push_late_or_offline(&mut self, raw_error: &str) {
        self.push_waiting = true;
        self.offline_fallback = true;
        self.last_error_redacted = Some(redact_host_paths(raw_error));
    }

    /// Clears pending flags after a clean final push completes within its timeout.
    pub fn record_final_push_done(&mut self) {
        self.push_waiting = false;
        self.mark_waiting = false;
        self.offline_fallback = false;
        self.last_error_redacted = None;
    }
}
