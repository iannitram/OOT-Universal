//! Production Windows `x86_64` setup service (`U04`, Issue `#341`).
//!
//! Orchestrates the full Windows `x86_64` setup pipeline behind [`SetupService`]:
//! 1. Copy verification & toolchain consent gate: [`accept_nup_stable_with_options`]
//!    (read-only) and [`probe_windows_toolchain`] preflight; when consent-gated
//!    `RX_CPM` provisioning is required, fails closed with
//!    [`SetupServiceError::ToolchainConsentRequired`] before any extraction or
//!    `StageCompleted(CopyVerification)` event.
//! 2. Copy extraction: [`extract_nup`] (bridging [`CopyRefusalReason`] onto
//!    [`SetupFailure::CopyRejected`]).
//! 3. Consent-gated `RX_CPM` header provisioning (when missing):
//!    [`prepare_cpm_headers_with_options`] and re-probe.
//! 4. Pinned source staging, production cache key, Windows game build, PE32+ &
//!    keyed receipt verification, shader warmup, and generation retention:
//!    [`stage_relink_source`] -> [`WindowsGameBuildSpec::cache_key`] ->
//!    [`build_windows_relink_game_with_progress`] (forwarding redacted C2
//!    `relink_progress` updates live) -> [`ShaderPrepHook`] (evicting the newly
//!    built generation on failure or cancellation) ->
//!    [`prune_windows_relink_game_generations`].

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use oot_build_probe::prepare_cpm::{
    prepare_cpm_headers_with_options, CpmPackagePin, CpmProvisionOptions, CpmProvisionReport,
    CpmProvisionSpec, DEFAULT_CPM_PINS,
};
use oot_build_probe::relink_progress::{parse_progress_line, ProgressEvent, RelinkStage};
use oot_build_probe::relink_source::{
    stage_relink_source, FileHash, PatchManifest, SourceProvenance,
};
use oot_build_probe::windows_relink_game::{
    build_windows_relink_game_with_progress, default_windows_compile_jobs,
    evict_windows_relink_game_generation, prune_windows_relink_game_generations,
    validate_windows_pe, verify_keyed_windows_relink_game_generation, WindowsGameBuildSpec,
    WindowsGameRetentionPolicy, WindowsGameRetentionReport, WindowsGameRetentionRequest,
    WindowsPeRole, WINDOWS_DEFAULT_CPU_BASELINE, WINDOWS_RELINK_VERSION,
};
use oot_build_probe::windows_toolchain::{
    probe_windows_toolchain, WindowsToolchainFailure, WindowsToolchainReport, WindowsToolchainSpec,
};
use oot_build_probe::{BuildError, CpuBaseline, ProductionCacheKey};
use oot_contracts::relink_invocation::RuntimeInvocation;
use oot_contracts::setup_progress::{
    AttemptId, CopyRefusalReason, ProductionSetupEvent, ProductionSetupFailure,
    ProductionSetupProgress, ProductionSetupStage, SetupEvent, SetupFailure, SetupStage,
};
use oot_contracts::{copy_refusal_message, ToolchainConsent};
use oot_copy::extract::{extract_nup, verify_extracted_copy_cancellable, ExtractError};
use oot_copy::nup::{
    accept_nup_stable_with_options, AcceptedCopy, FileSource, NupMetadataError, RomFsByteBudget,
};

use super::setup::{
    NoopShaderPrepHook, SetupOutcome, SetupRequest, SetupService, SetupServiceError, SetupUpdate,
    ShaderPrepContext, ShaderPrepError, ShaderPrepHook, ShaderPrepReport,
};

static NEXT_WINDOWS_STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

const DEFAULT_SHADER_PREP_TIMEOUT: Duration = Duration::from_secs(1800);
const SHADER_PREP_POLL_INTERVAL: Duration = Duration::from_millis(10);
const MAX_SHADER_PREP_LINE_BYTES: usize = 8192;
const MAX_SHADER_PREP_LINES_PER_STREAM: usize = 4096;

/// Windows [`ShaderPrepHook`] that warms the shader cache by resolving the
/// verified Windows game executable (`relink-game.exe` -> `bin/relink-game.exe` -> `relink.exe`),
/// verifying its `PE32+` `x86_64` executable header, and running it with `--prepare-shaders`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WindowsRuntimeShaderPrepHook {
    user_dir: Option<PathBuf>,
    timeout: Duration,
}

impl WindowsRuntimeShaderPrepHook {
    /// Creates a hook with the default 1800-second timeout and `<generation>/cache` user dir.
    pub const fn new() -> Self {
        Self {
            user_dir: None,
            timeout: DEFAULT_SHADER_PREP_TIMEOUT,
        }
    }

    /// Overrides the maximum duration allowed for `--prepare-shaders`.
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Overrides the `--user` directory passed to `--prepare-shaders`.
    pub fn with_user_dir(mut self, user_dir: PathBuf) -> Self {
        self.user_dir = Some(user_dir);
        self
    }
}

impl Default for WindowsRuntimeShaderPrepHook {
    /// Returns a [`WindowsRuntimeShaderPrepHook`] with default timeout and `<generation>/cache` user dir.
    fn default() -> Self {
        Self::new()
    }
}

impl ShaderPrepHook for WindowsRuntimeShaderPrepHook {
    /// Warms the shader cache by validating and executing the Windows game executable with `--prepare-shaders`.
    fn prepare_shaders(
        &mut self,
        context: &ShaderPrepContext,
        on_progress: &mut dyn FnMut(u16, &str),
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<ShaderPrepReport, ShaderPrepError> {
        if cancelled() {
            return Err(ShaderPrepError::Cancelled);
        }
        if self.timeout.is_zero() {
            return Err(ShaderPrepError::Failed(
                "shader preparation timeout must be positive".to_owned(),
            ));
        }

        validate_non_symlink_dir(
            &context.generation_dir,
            true,
            "generation_dir must be an existing non-symlink directory",
        )
        .map_err(|e| ShaderPrepError::Failed(sanitize_status_message(&e)))?;

        let relink_exe = crate::headless::resolve_windows_game_executable(&context.generation_dir)
            .map_err(|_| {
                ShaderPrepError::Failed(
                    "verified Windows game executable could not be resolved".to_owned(),
                )
            })?;
        validate_windows_pe(&relink_exe, WindowsPeRole::Executable).map_err(|_| {
            ShaderPrepError::Failed(
                "verified Windows game executable failed PE32+ x86_64 check".to_owned(),
            )
        })?;

        let effective_user_dir = match &self.user_dir {
            Some(dir) => dir.clone(),
            None => context.generation_dir.join("cache"),
        };
        validate_non_symlink_dir(
            &effective_user_dir,
            false,
            "shader prep user_dir must be an absolute non-symlink directory",
        )
        .map_err(|e| ShaderPrepError::Failed(sanitize_status_message(&e)))?;
        ensure_real_dir_tree(&effective_user_dir).map_err(|_| {
            ShaderPrepError::Failed("failed to prepare shader cache directory".to_owned())
        })?;

        let invocation = RuntimeInvocation::prepare_shaders(&relink_exe, &effective_user_dir)
            .map_err(|e| ShaderPrepError::Failed(sanitize_status_message(&e.to_string())))?;

        run_windows_shader_prep_process(&invocation, self.timeout, on_progress, cancelled)
    }
}

struct ChildKillGuard {
    child: Option<Child>,
}

impl ChildKillGuard {
    /// Terminates and reaps the child process when still held.
    fn terminate_and_wait(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildKillGuard {
    /// Ensures the shader warmup process is killed and reaped on scope exit.
    fn drop(&mut self) {
        self.terminate_and_wait();
    }
}

fn spawn_line_reader<R: Read + Send + 'static>(
    reader: R,
    tx: mpsc::Sender<String>,
) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let mut buf_reader = BufReader::new(reader);
        let mut line = Vec::new();
        for _ in 0..MAX_SHADER_PREP_LINES_PER_STREAM {
            line.clear();
            let mut limited = (&mut buf_reader).take((MAX_SHADER_PREP_LINE_BYTES + 1) as u64);
            match limited.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => return,
                Ok(_) => {
                    while line.last().is_some_and(|b| matches!(b, b'\n' | b'\r')) {
                        line.pop();
                    }
                    line.truncate(MAX_SHADER_PREP_LINE_BYTES);
                    let text = String::from_utf8_lossy(&line).into_owned();
                    if tx.send(text).is_err() {
                        break;
                    }
                }
            }
        }
        drop(tx);
        let _ = io::copy(&mut buf_reader, &mut io::sink());
    })
}

fn parse_shader_prep_line(raw: &str, current_pm: u16) -> Option<(u16, String, usize)> {
    match parse_progress_line(raw) {
        ProgressEvent::Step { fraction, text } => {
            let pm = ((fraction.clamp(0.0, 1.0) * 1000.0).round() as u16).max(current_pm);
            let msg = sanitize_status_message(&text);
            let msg = if msg.is_empty() {
                "Preparing shader cache...".to_owned()
            } else {
                msg
            };
            Some((pm.min(999), msg, 1))
        }
        ProgressEvent::Progress { fraction } => {
            let pm = ((fraction.clamp(0.0, 1.0) * 1000.0).round() as u16).max(current_pm);
            Some((pm.min(999), "Preparing shader cache...".to_owned(), 0))
        }
        ProgressEvent::Stage { text, .. } => {
            let msg = sanitize_status_message(&text);
            let msg = if msg.is_empty() {
                "Preparing shader cache...".to_owned()
            } else {
                msg
            };
            Some((current_pm, msg, 0))
        }
        ProgressEvent::Done => Some((999, "Shader preparation finishing...".to_owned(), 0)),
        ProgressEvent::Error { text } => {
            let msg = sanitize_status_message(&text);
            let msg = if msg.is_empty() {
                "Shader preparation error reported.".to_owned()
            } else {
                msg
            };
            Some((current_pm, msg, 0))
        }
        ProgressEvent::Log { text } => {
            let msg = sanitize_status_message(&text);
            if msg.is_empty() {
                None
            } else {
                Some((current_pm, msg, 0))
            }
        }
        ProgressEvent::Times { .. } => None,
    }
}

fn run_windows_shader_prep_process(
    invocation: &RuntimeInvocation,
    timeout: Duration,
    on_progress: &mut dyn FnMut(u16, &str),
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<ShaderPrepReport, ShaderPrepError> {
    on_progress(0, "Starting Windows shader cache preparation...");

    let mut cmd = Command::new(&invocation.executable);
    cmd.args(&invocation.args)
        .current_dir(&invocation.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(any(target_os = "linux", windows))]
    {
        use oot_platform_support::windows_fossilize::{
            sanitize_windows_launch_env, FossilizeCallerPolicy, NvidiaCacheObservation,
        };
        let ambient: Vec<(String, String)> = std::env::vars().collect();
        let sanitized = sanitize_windows_launch_env(
            &ambient,
            FossilizeCallerPolicy::SuppressUnderSteam,
            NvidiaCacheObservation::UnknownOrInaccessible,
        );
        cmd.env_clear();
        for (k, v) in sanitized {
            cmd.env(k, v);
        }
    }
    for key in &invocation.env_remove {
        cmd.env_remove(key);
    }
    for (k, v) in &invocation.env {
        cmd.env(k, v);
    }

    let mut child = cmd.spawn().map_err(|_| {
        ShaderPrepError::Failed("failed to spawn Windows shader preparation process".to_owned())
    })?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut guard = ChildKillGuard { child: Some(child) };

    let (tx, rx) = mpsc::channel::<String>();
    let out_handle = stdout.map(|s| spawn_line_reader(s, tx.clone()));
    let err_handle = stderr.map(|s| spawn_line_reader(s, tx));

    let started = Instant::now();
    let mut last_pm = 0u16;
    let mut warmed_pipelines = 0usize;

    let status = loop {
        while let Ok(line) = rx.try_recv() {
            if let Some((pm, msg, count_inc)) = parse_shader_prep_line(&line, last_pm) {
                last_pm = last_pm.max(pm);
                warmed_pipelines = warmed_pipelines.saturating_add(count_inc);
                on_progress(last_pm, &msg);
            }
        }

        if cancelled() {
            guard.terminate_and_wait();
            if let Some(h) = out_handle {
                let _ = h.join();
            }
            if let Some(h) = err_handle {
                let _ = h.join();
            }
            return Err(ShaderPrepError::Cancelled);
        }

        if started.elapsed() >= timeout {
            guard.terminate_and_wait();
            if let Some(h) = out_handle {
                let _ = h.join();
            }
            if let Some(h) = err_handle {
                let _ = h.join();
            }
            return Err(ShaderPrepError::Failed(
                "Windows shader preparation timed out".to_owned(),
            ));
        }

        let Some(child_ref) = guard.child.as_mut() else {
            break Err(ShaderPrepError::Failed(
                "Windows shader preparation child missing".to_owned(),
            ));
        };
        match child_ref.try_wait() {
            Ok(Some(status)) => {
                guard.child = None;
                break Ok(status);
            }
            Ok(None) => thread::sleep(SHADER_PREP_POLL_INTERVAL),
            Err(_) => {
                guard.terminate_and_wait();
                break Err(ShaderPrepError::Failed(
                    "failed waiting on Windows shader preparation process".to_owned(),
                ));
            }
        }
    };

    if let Some(h) = out_handle {
        let _ = h.join();
    }
    if let Some(h) = err_handle {
        let _ = h.join();
    }
    while let Ok(line) = rx.try_recv() {
        if let Some((pm, msg, count_inc)) = parse_shader_prep_line(&line, last_pm) {
            last_pm = last_pm.max(pm);
            warmed_pipelines = warmed_pipelines.saturating_add(count_inc);
            on_progress(last_pm, &msg);
        }
    }

    let exit_status = status?;
    if !exit_status.success() {
        return Err(ShaderPrepError::Failed(
            "Windows shader preparation exited with non-zero status".to_owned(),
        ));
    }

    on_progress(1000, "Windows shader cache preparation complete.");
    Ok(ShaderPrepReport {
        warmed_pipelines,
        summary: format!("Prepared Windows shader cache ({warmed_pipelines} steps)."),
    })
}

/// Consent-gated `RX_CPM` git-SHA header provisioning settings for [`WindowsProductionSetupConfig`].
#[derive(Clone, Debug)]
pub struct WindowsCpmProvisionConfig {
    /// Destination `RX_CPM` directory and base Git host URL (`https://github.com` or `file:///...`).
    pub cpm: CpmProvisionSpec,
    /// Pinned 40-hex commit packages provisioned into `RX_CPM` (defaults to [`DEFAULT_CPM_PINS`]).
    pub pins: Vec<CpmPackagePin>,
    /// Execution controls (`tool_path`, optional `git_program`, deadline, log cap, and optional log path).
    pub options: CpmProvisionOptions,
}

impl WindowsCpmProvisionConfig {
    /// Creates an `RX_CPM` header provisioning configuration using `rx_cpm_dir`, [`DEFAULT_CPM_PINS`], and `tool_path`.
    pub fn new(rx_cpm_dir: PathBuf, tool_path: Vec<PathBuf>) -> Self {
        let options = CpmProvisionOptions {
            tool_path,
            ..CpmProvisionOptions::default()
        };
        Self {
            cpm: CpmProvisionSpec::new(rx_cpm_dir),
            pins: DEFAULT_CPM_PINS.to_vec(),
            options,
        }
    }

    /// Overrides the Git base URL (for example, `file:///...` in offline tests).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.cpm = self.cpm.with_base_url(base_url);
        self
    }

    /// Overrides the pinned `RX_CPM` packages (used for deterministic local bare-git fixture tests).
    pub fn with_pins(mut self, pins: Vec<CpmPackagePin>) -> Self {
        self.pins = pins;
        self
    }

    /// Sets an optional diagnostic log path (such as `<work_dir>/05-prepare-cpm-headers.log`).
    pub fn with_log_path(mut self, log_path: PathBuf) -> Self {
        self.options.log_path = Some(log_path);
        self
    }
}

/// Explicit configuration for [`WindowsProductionSetupService`].
#[derive(Clone, Debug)]
pub struct WindowsProductionSetupConfig {
    /// Default NUP package path (overridden when [`SetupRequest::nup_path`] is `Some`).
    pub nup_path: Option<PathBuf>,
    /// Required RomFS asset paths verified against `RESTBL` during NUP acceptance.
    pub required_assets: Vec<String>,
    /// RomFS byte budget enforced during NUP acceptance.
    pub romfs_budget: RomFsByteBudget,
    /// Destination directory holding `exefs/`, `romfs/`, and `extract.manifest`.
    pub extracted_dir: PathBuf,
    /// Windows `x86_64` toolchain preflight specification (`probe_windows_toolchain`).
    pub toolchain: WindowsToolchainSpec,
    /// Optional consent-gated `RX_CPM` header provisioning configuration.
    pub cpm_provision: Option<WindowsCpmProvisionConfig>,
    /// Local git object directory (`.git` or bare repository) holding the pinned commit.
    pub git_dir: PathBuf,
    /// Pinned commit and ordered hash-verified patch series manifest.
    pub patch_manifest: PatchManifest,
    /// Directory containing patch files declared in `patch_manifest`.
    pub patch_dir: PathBuf,
    /// Parent directory under which temporary per-attempt source trees are staged.
    pub source_staging_root: PathBuf,
    /// Output root holding immutable `generation-*` Windows game directories.
    pub output_root: PathBuf,
    /// Optional explicit `llvm-mingw` root directory forwarded as `RELINK_MINGW`.
    pub mingw_root: Option<PathBuf>,
    /// Optional explicit `third_party` runtime assets overlay staged into `<source>/third_party/`.
    /// When `None`, auto-detects `<rx_cpm.parent()>/third_party` if it exists as a real directory.
    pub third_party_overlay: Option<PathBuf>,
    /// Optional explicit PGO `work` profile overlay staged into `<source>/work/` and `--work`.
    /// When `None`, auto-detects `<rx_cpm.parent()>/work_profile` if it exists as a real directory.
    pub work_profile_overlay: Option<PathBuf>,
    /// Optional explicit Python 3 executable path for `build_windows_relink_game_with_progress`.
    /// When `None`, resolves `python.exe` / `python3.exe` / `python3` / `python` from `toolchain.search_dirs`.
    pub game_python: Option<PathBuf>,
    /// Parallel compile jobs (`1..=64`) for `build_windows_relink_game_with_progress`.
    pub jobs: u32,
    /// Maximum runtime for `build_windows_relink_game_with_progress`.
    pub build_deadline: Duration,
    /// CPU baseline token included in `ProductionCacheKey`.
    pub cpu_baseline: CpuBaseline,
    /// Build option tokens included in `ProductionCacheKey`.
    pub build_options: Vec<String>,
    /// Retention policy enforced by `prune_windows_relink_game_generations`.
    pub retention_policy: WindowsGameRetentionPolicy,
    /// Prior last-good rollback generations (newest first) prioritized during retention.
    pub rollback_generations: Vec<PathBuf>,
    /// Additional generations currently in use (never deleted during retention).
    pub in_use_generations: Vec<PathBuf>,
}

impl WindowsProductionSetupConfig {
    /// Creates a Windows production setup configuration with safe defaults (`default_windows_compile_jobs()`,
    /// 2-hour build deadline, `WINDOWS_DEFAULT_CPU_BASELINE`, `R28` release options, and default retention policy).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        extracted_dir: PathBuf,
        toolchain: WindowsToolchainSpec,
        git_dir: PathBuf,
        patch_manifest: PatchManifest,
        patch_dir: PathBuf,
        source_staging_root: PathBuf,
        output_root: PathBuf,
    ) -> Self {
        Self {
            nup_path: None,
            required_assets: Vec::new(),
            romfs_budget: RomFsByteBudget::default(),
            extracted_dir,
            toolchain,
            cpm_provision: None,
            git_dir,
            patch_manifest,
            patch_dir,
            source_staging_root,
            output_root,
            mingw_root: None,
            third_party_overlay: None,
            work_profile_overlay: None,
            game_python: None,
            jobs: default_windows_compile_jobs(),
            build_deadline: Duration::from_secs(7200),
            cpu_baseline: CpuBaseline::new(WINDOWS_DEFAULT_CPU_BASELINE)
                .expect("WINDOWS_DEFAULT_CPU_BASELINE must be valid"),
            build_options: vec![
                "RX_TARGET=windows".to_owned(),
                "RX_RELEASE=1".to_owned(),
                "RELINK_VK_PREBUILT_OFF=1".to_owned(),
                format!("RELINK_VERSION={WINDOWS_RELINK_VERSION}"),
            ],
            retention_policy: WindowsGameRetentionPolicy::default(),
            rollback_generations: Vec::new(),
            in_use_generations: Vec::new(),
        }
    }

    /// Sets an optional `third_party` runtime assets overlay directory.
    pub fn with_third_party_overlay(mut self, dir: PathBuf) -> Self {
        self.third_party_overlay = Some(dir);
        self
    }

    /// Sets an optional PGO `work` profile overlay directory.
    pub fn with_work_profile_overlay(mut self, dir: PathBuf) -> Self {
        self.work_profile_overlay = Some(dir);
        self
    }
}

/// Detailed report produced by one [`WindowsProductionSetupService`] attempt.
///
/// All diagnostic strings are redacted of host filesystem paths (`M10`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowsProductionSetupReport {
    /// Launcher-level [`SetupOutcome`] containing emitted [`SetupEvent`] items.
    pub outcome: SetupOutcome,
    /// Canonical SHA-256 digest of the accepted NUP copy, when copy verification succeeded.
    pub accepted_digest: Option<[u8; 32]>,
    /// Validated Windows `x86_64` toolchain report, when toolchain preflight succeeded.
    pub toolchain: Option<WindowsToolchainReport>,
    /// `RX_CPM` header provisioning report, when provisioning ran during this attempt.
    pub cpm_provision: Option<CpmProvisionReport>,
    /// Staged pinned source and patch series provenance, when source staging succeeded.
    pub provenance: Option<SourceProvenance>,
    /// Deterministic `ProductionCacheKey` computed for the Windows game build.
    pub cache_key: Option<ProductionCacheKey>,
    /// Published and verified Windows game generation directory (`generation-*`).
    pub generation: Option<PathBuf>,
    /// Generation retention pruning summary, when retention completed.
    pub retention: Option<WindowsGameRetentionReport>,
    /// Post-build shader warmup report, when `ShaderPrepHook` succeeded.
    pub shader_prep: Option<ShaderPrepReport>,
    /// Fine-grained [`ProductionSetupEvent`] sequence recorded across all 8 production stages.
    pub production_events: Vec<ProductionSetupEvent>,
    /// Path-redacted terminal error summary, when the attempt failed.
    pub error_summary: Option<String>,
}

impl WindowsProductionSetupReport {
    fn empty(attempt: AttemptId) -> Self {
        Self {
            outcome: SetupOutcome {
                attempt,
                generation_verified: false,
                events: Vec::new(),
            },
            accepted_digest: None,
            toolchain: None,
            cpm_provision: None,
            provenance: None,
            cache_key: None,
            generation: None,
            retention: None,
            shader_prep: None,
            production_events: Vec::new(),
            error_summary: None,
        }
    }
}

/// Windows `x86_64` production [`SetupService`] orchestrating NUP verification/extraction,
/// Windows toolchain preflight + consent-gated `RX_CPM` provisioning, pinned source staging,
/// keyed `PE32+` `relink-game.exe`/`relink_vk.dll` build, post-build shader preparation,
/// and C11 generation retention pruning.
#[derive(Debug)]
pub struct WindowsProductionSetupService {
    config: WindowsProductionSetupConfig,
    shader_hook: Box<dyn ShaderPrepHook>,
    cancel_flag: Arc<AtomicBool>,
    last_report: Option<WindowsProductionSetupReport>,
}

impl WindowsProductionSetupService {
    /// Creates a [`WindowsProductionSetupService`] with the default [`NoopShaderPrepHook`].
    pub fn new(config: WindowsProductionSetupConfig) -> Self {
        Self::with_shader_prep_hook(config, Box::new(NoopShaderPrepHook))
    }

    /// Creates a [`WindowsProductionSetupService`] with a custom [`ShaderPrepHook`].
    pub fn with_shader_prep_hook(
        config: WindowsProductionSetupConfig,
        shader_hook: Box<dyn ShaderPrepHook>,
    ) -> Self {
        Self {
            config,
            shader_hook,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            last_report: None,
        }
    }

    /// Replaces the post-build [`ShaderPrepHook`].
    pub fn set_shader_prep_hook(&mut self, shader_hook: Box<dyn ShaderPrepHook>) {
        self.shader_hook = shader_hook;
    }

    /// Returns a shared cancellation handle that aborts an in-flight setup run.
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel_flag)
    }

    /// Signals cancellation for the active setup run.
    pub fn cancel(&self) {
        self.cancel_flag.store(true, Ordering::SeqCst);
    }

    /// Returns the detailed report from the most recent setup attempt.
    pub fn last_report(&self) -> Option<&WindowsProductionSetupReport> {
        self.last_report.as_ref()
    }

    /// Returns the verified Windows game generation directory published by the most recent completed run.
    pub fn last_generation(&self) -> Option<PathBuf> {
        self.last_report
            .as_ref()
            .filter(|r| r.outcome.generation_verified)
            .and_then(|r| r.generation.clone())
    }

    /// Runs the full Windows production setup pipeline and returns the detailed report.
    pub fn run_production_setup(
        &mut self,
        request: &SetupRequest,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<WindowsProductionSetupReport, SetupServiceError> {
        let mut never = || false;
        self.run_production_setup_with_cancel(request, &mut never, on_update)
    }

    /// Runs the full Windows production setup pipeline with an explicit cancellation callback.
    pub fn run_production_setup_with_cancel(
        &mut self,
        request: &SetupRequest,
        cancelled: &mut dyn FnMut() -> bool,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<WindowsProductionSetupReport, SetupServiceError> {
        self.cancel_flag.store(false, Ordering::SeqCst);
        let nup_path = self.validate_config(request)?;

        // Fail closed before any disk mutation when consent is not granted and consent-gated
        // RX_CPM provisioning is needed (or when consent does not allow builds).
        if !request.toolchain_consent.allows_build() {
            return Err(SetupServiceError::ToolchainConsentRequired);
        }
        if self.config.cpm_provision.is_some()
            && request.toolchain_consent != ToolchainConsent::Granted
            && self.preflight_requires_cpm_provision()
        {
            return Err(SetupServiceError::ToolchainConsentRequired);
        }

        let report = self.execute_pipeline(request, &nup_path, cancelled, on_update)?;
        self.cancel_flag.store(false, Ordering::SeqCst);
        self.last_report = Some(report.clone());
        Ok(report)
    }

    fn preflight_requires_cpm_provision(&self) -> bool {
        if self.config.cpm_provision.is_none() {
            return false;
        }
        match probe_windows_toolchain(&self.config.toolchain) {
            Ok(_) => false,
            Err(failure) => can_remediate_with_cpm(&failure),
        }
    }

    fn validate_config(&self, request: &SetupRequest) -> Result<PathBuf, SetupServiceError> {
        let nup_path = request
            .nup_path
            .as_deref()
            .or(self.config.nup_path.as_deref())
            .ok_or(SetupServiceError::InvalidConfig(
                "NUP package path is required",
            ))?;
        validate_plain_absolute(nup_path, "nup_path must be an absolute path without '..'")?;
        if let Some(parent) = nup_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            validate_no_symlink_ancestors(
                parent,
                "nup_path parent directories must not be symlinks",
            )?;
        }

        for (dir, msg) in [
            (
                &self.config.extracted_dir,
                "extracted_dir must be an absolute non-symlink path without '..'",
            ),
            (
                &self.config.git_dir,
                "git_dir must be an absolute non-symlink path without '..'",
            ),
            (
                &self.config.patch_dir,
                "patch_dir must be an absolute non-symlink path without '..'",
            ),
            (
                &self.config.source_staging_root,
                "source_staging_root must be an absolute non-symlink path without '..'",
            ),
            (
                &self.config.output_root,
                "output_root must be an absolute non-symlink path without '..'",
            ),
            (
                &self.config.toolchain.rx_cpm,
                "toolchain.rx_cpm must be an absolute non-symlink path without '..'",
            ),
            (
                &self.config.toolchain.ffmpeg_prefix,
                "toolchain.ffmpeg_prefix must be an absolute non-symlink path without '..'",
            ),
            (
                &self.config.toolchain.work_dir,
                "toolchain.work_dir must be an absolute non-symlink path without '..'",
            ),
        ] {
            validate_plain_absolute(dir, msg)?;
            validate_no_symlink_ancestors(dir, msg)?;
        }

        if self.config.toolchain.search_dirs.is_empty() {
            return Err(SetupServiceError::InvalidConfig(
                "toolchain.search_dirs must not be empty",
            ));
        }
        for dir in &self.config.toolchain.search_dirs {
            validate_plain_absolute(
                dir,
                "toolchain.search_dirs entries must be absolute paths without '..'",
            )?;
            validate_no_symlink_ancestors(
                dir,
                "toolchain.search_dirs entries must not traverse symlinks",
            )?;
        }

        if let Some(cpuinfo) = &self.config.toolchain.cpuinfo_path {
            validate_plain_absolute(
                cpuinfo,
                "toolchain.cpuinfo_path must be an absolute path without '..'",
            )?;
            validate_no_symlink_ancestors(
                cpuinfo,
                "toolchain.cpuinfo_path must not traverse symlinks",
            )?;
        }

        if let Some(mingw) = &self.config.mingw_root {
            validate_plain_absolute(mingw, "mingw_root must be an absolute path without '..'")?;
            validate_no_symlink_ancestors(mingw, "mingw_root must not traverse symlinks")?;
        }

        if let Some(tp) = &self.config.third_party_overlay {
            validate_plain_absolute(
                tp,
                "third_party_overlay must be an absolute path without '..'",
            )?;
            validate_no_symlink_ancestors(tp, "third_party_overlay must not traverse symlinks")?;
        }

        if let Some(wp) = &self.config.work_profile_overlay {
            validate_plain_absolute(
                wp,
                "work_profile_overlay must be an absolute path without '..'",
            )?;
            validate_no_symlink_ancestors(wp, "work_profile_overlay must not traverse symlinks")?;
        }

        if let Some(py) = &self.config.game_python {
            validate_plain_absolute(py, "game_python must be an absolute path without '..'")?;
            validate_no_symlink_ancestors(py, "game_python must not traverse symlinks")?;
        }

        if let Some(cpm_cfg) = &self.config.cpm_provision {
            validate_plain_absolute(
                &cpm_cfg.cpm.rx_cpm_dir,
                "cpm_provision.rx_cpm_dir must be an absolute path without '..'",
            )?;
            validate_no_symlink_ancestors(
                &cpm_cfg.cpm.rx_cpm_dir,
                "cpm_provision.rx_cpm_dir must not traverse symlinks",
            )?;
            for dir in &cpm_cfg.options.tool_path {
                validate_plain_absolute(
                    dir,
                    "cpm_provision.tool_path entries must be absolute paths without '..'",
                )?;
                validate_no_symlink_ancestors(
                    dir,
                    "cpm_provision.tool_path entries must not traverse symlinks",
                )?;
            }
            if let Some(log_path) = &cpm_cfg.options.log_path {
                validate_plain_absolute(
                    log_path,
                    "cpm_provision.log_path must be an absolute path without '..'",
                )?;
                validate_no_symlink_ancestors(
                    log_path,
                    "cpm_provision.log_path must not traverse symlinks",
                )?;
            }
        }

        if self.config.jobs == 0 || self.config.jobs > 64 {
            return Err(SetupServiceError::InvalidConfig(
                "jobs must be between 1 and 64",
            ));
        }

        validate_patch_manifest(&self.config.patch_manifest)?;
        Ok(nup_path.to_path_buf())
    }

    fn execute_pipeline(
        &mut self,
        request: &SetupRequest,
        nup_path: &Path,
        cancelled: &mut dyn FnMut() -> bool,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<WindowsProductionSetupReport, SetupServiceError> {
        let mut ctx = PipelineCtx::new(
            request.attempt,
            request.cancelled,
            Arc::clone(&self.cancel_flag),
            cancelled,
            on_update,
        );

        let Some(accepted) = self.run_copy_verify_and_extract(nup_path, &mut ctx) else {
            return Ok(ctx.report);
        };

        let Some(toolchain_report) =
            self.run_toolchain_check_and_provision(request.toolchain_consent, &mut ctx)?
        else {
            return Ok(ctx.report);
        };

        let Some((provenance, staged_dir_guard)) = self.run_source_stage(&mut ctx) else {
            return Ok(ctx.report);
        };

        let Some((generation, prior_generations)) = self.run_windows_game_build(
            &accepted,
            &toolchain_report,
            &provenance,
            &staged_dir_guard.0,
            &mut ctx,
        ) else {
            return Ok(ctx.report);
        };

        drop(staged_dir_guard);

        if !self.run_shader_prep_stage(&generation, &prior_generations, &mut ctx) {
            return Ok(ctx.report);
        }

        self.run_retention_and_complete(&generation, &prior_generations, &mut ctx);
        Ok(ctx.report)
    }

    fn run_copy_verify_and_extract(
        &self,
        nup_path: &Path,
        ctx: &mut PipelineCtx<'_>,
    ) -> Option<AcceptedCopy> {
        let attempt = ctx.attempt;
        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::CopyVerify,
                SetupStage::CopyVerification,
                0,
                "Setup cancelled before copy verification.",
            );
            return None;
        }

        ctx.emit_progress(10, "Copy verification", "Verifying game copy...");

        let sym_meta = match fs::symlink_metadata(nup_path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                ctx.record_copy_rejected(
                    ProductionSetupFailure::CopyRejected {
                        reason: CopyRefusalReason::Incomplete,
                    },
                    CopyRefusalReason::Incomplete,
                    20,
                );
                return None;
            }
            Err(_) => {
                ctx.record_copy_rejected(
                    ProductionSetupFailure::CopyRejected {
                        reason: CopyRefusalReason::FileChanged,
                    },
                    CopyRefusalReason::FileChanged,
                    20,
                );
                return None;
            }
        };
        if is_symlink_or_reparse(&sym_meta) || !sym_meta.file_type().is_file() {
            ctx.record_copy_rejected(
                ProductionSetupFailure::CopyRejected {
                    reason: CopyRefusalReason::FileChanged,
                },
                CopyRefusalReason::FileChanged,
                20,
            );
            return None;
        }

        let mut source = match FileSource::open(nup_path) {
            Ok(src) => src,
            Err(err) => {
                if matches!(err, NupMetadataError::Cancelled) || ctx.is_cancelled() {
                    ctx.record_cancelled(
                        ProductionSetupStage::CopyVerify,
                        SetupStage::CopyVerification,
                        0,
                        "Setup cancelled during copy verification.",
                    );
                } else {
                    let reason = err.refusal_reason();
                    ctx.record_copy_rejected(
                        ProductionSetupFailure::CopyRejected { reason },
                        reason,
                        0,
                    );
                }
                return None;
            }
        };

        let required_refs: Vec<&str> = self
            .config
            .required_assets
            .iter()
            .map(String::as_str)
            .collect();
        let mut last_verify_pm = 10u16;
        let accepted = {
            let on_update = &mut *ctx.on_update;
            let cancelled_cb = &mut *ctx.cancelled_cb;
            let request_cancelled = ctx.request_cancelled;
            let cancel_flag = Arc::clone(&ctx.cancel_flag);
            let mut on_romfs = |prog: oot_copy::nup::RomFsVerifyProgress| {
                if request_cancelled || cancel_flag.load(Ordering::Relaxed) || cancelled_cb() {
                    cancel_flag.store(true, Ordering::SeqCst);
                    return;
                }
                let total = prog.total_files.max(1);
                let pm = 10 + ((prog.files_verified.min(total) * 105) / total) as u16;
                if pm > last_verify_pm {
                    last_verify_pm = pm;
                    on_update(SetupUpdate {
                        event: None,
                        progress_per_mille: pm,
                        stage_label: "Copy verification",
                        status_message: "Verifying game copy contents...".to_owned(),
                    });
                }
            };
            accept_nup_stable_with_options(
                &mut source,
                &required_refs,
                self.config.romfs_budget,
                &mut on_romfs,
                &ctx.cancel_flag,
            )
        };
        let accepted = match accepted {
            Ok(acc) => acc,
            Err(err) => {
                if matches!(err, NupMetadataError::Cancelled) || ctx.is_cancelled() {
                    ctx.record_cancelled(
                        ProductionSetupStage::CopyVerify,
                        SetupStage::CopyVerification,
                        last_verify_pm,
                        "Setup cancelled during copy verification.",
                    );
                } else {
                    let reason = err.refusal_reason();
                    ctx.record_copy_rejected(
                        ProductionSetupFailure::CopyRejected { reason },
                        reason,
                        last_verify_pm,
                    );
                }
                return None;
            }
        };

        ctx.report.accepted_digest = Some(accepted.accepted_digest());
        ctx.record_prod(ProductionSetupEvent::StageCompleted {
            attempt,
            stage: ProductionSetupStage::CopyVerify,
        });

        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::CopyExtract,
                SetupStage::CopyVerification,
                125,
                "Setup cancelled before copy extraction.",
            );
            return None;
        }

        if let Some(parent) = self
            .config
            .extracted_dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
        {
            if let Err(err) = ensure_real_dir_tree(parent) {
                let reason = map_io_refusal(&err);
                ctx.record_copy_rejected(ProductionSetupFailure::CopyExtractionFailed, reason, 125);
                return None;
            }
        }

        ctx.emit_progress(125, "Copy extraction", "Extracting verified game copy...");
        let already_verified = self.config.extracted_dir.join("extract.manifest").is_file()
            && verify_extracted_copy_cancellable(
                &self.config.extracted_dir,
                &accepted,
                &mut || ctx.is_cancelled(),
            )
            .is_ok();
        let mut last_extract_pm = 125u16;
        let extract_res = if already_verified {
            ctx.emit_progress(
                220,
                "Copy extraction",
                "Verified extracted game copy already present; reusing.",
            );
            Ok(())
        } else {
            let on_update = &mut *ctx.on_update;
            let cancelled_cb = &mut *ctx.cancelled_cb;
            let request_cancelled = ctx.request_cancelled;
            let cancel_flag = Arc::clone(&ctx.cancel_flag);
            let mut on_extract = |prog: oot_copy::extract::ExtractProgress| {
                if request_cancelled || cancel_flag.load(Ordering::Relaxed) || cancelled_cb() {
                    cancel_flag.store(true, Ordering::SeqCst);
                    return;
                }
                let total = prog.total_files.max(1);
                let pm = 125 + ((prog.files_completed.min(total) * 100) / total) as u16;
                if pm > last_extract_pm {
                    last_extract_pm = pm;
                    on_update(SetupUpdate {
                        event: None,
                        progress_per_mille: pm,
                        stage_label: "Copy extraction",
                        status_message: "Extracting verified game files...".to_owned(),
                    });
                }
            };
            extract_nup(
                &accepted,
                &mut source,
                &self.config.extracted_dir,
                &mut on_extract,
                &ctx.cancel_flag,
            )
            .map(|_| ())
        };
        if let Err(err) = extract_res {
            if matches!(err, ExtractError::Cancelled) || ctx.is_cancelled() {
                ctx.record_cancelled(
                    ProductionSetupStage::CopyExtract,
                    SetupStage::CopyVerification,
                    last_extract_pm,
                    "Setup cancelled during copy extraction.",
                );
            } else {
                let reason = map_extract_error_reason(&err);
                ctx.record_copy_rejected(
                    ProductionSetupFailure::CopyExtractionFailed,
                    reason,
                    last_extract_pm,
                );
            }
            return None;
        }

        ctx.record_prod(ProductionSetupEvent::StageCompleted {
            attempt,
            stage: ProductionSetupStage::CopyExtract,
        });
        ctx.emit_setup_event(
            SetupEvent::StageCompleted {
                attempt,
                stage: SetupStage::CopyVerification,
            },
            225,
            "Toolchain",
            "Verified copy accepted and extracted.",
        );
        Some(accepted)
    }

    fn run_toolchain_check_and_provision(
        &self,
        consent: ToolchainConsent,
        ctx: &mut PipelineCtx<'_>,
    ) -> Result<Option<WindowsToolchainReport>, SetupServiceError> {
        let attempt = ctx.attempt;
        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::ToolchainCheck,
                SetupStage::SyntheticBuild,
                230,
                "Setup cancelled before Windows toolchain check.",
            );
            return Ok(None);
        }

        let _ = ensure_real_dir_tree(&self.config.toolchain.work_dir);
        ctx.emit_progress(235, "Toolchain", "Checking Windows x86_64 toolchain...");

        match probe_windows_toolchain(&self.config.toolchain) {
            Ok(report) => {
                ctx.report.toolchain = Some(report.clone());
                ctx.record_prod(ProductionSetupEvent::StageCompleted {
                    attempt,
                    stage: ProductionSetupStage::ToolchainCheck,
                });
                ctx.record_prod(ProductionSetupEvent::StageSkipped {
                    attempt,
                    stage: ProductionSetupStage::ToolchainProvision,
                });
                Ok(Some(report))
            }
            Err(failure) => {
                let Some(cpm_cfg) = &self.config.cpm_provision else {
                    let msg = format!("Windows toolchain check failed: {failure}");
                    ctx.record_build_failed(
                        ProductionSetupFailure::ToolchainCheckFailed,
                        250,
                        &msg,
                    );
                    return Ok(None);
                };

                if !can_remediate_with_cpm(&failure) {
                    let msg = format!("Windows toolchain check failed: {failure}");
                    ctx.record_build_failed(
                        ProductionSetupFailure::ToolchainCheckFailed,
                        250,
                        &msg,
                    );
                    return Ok(None);
                }

                if consent != ToolchainConsent::Granted {
                    return Err(SetupServiceError::ToolchainConsentRequired);
                }

                ctx.record_prod(ProductionSetupEvent::StageCompleted {
                    attempt,
                    stage: ProductionSetupStage::ToolchainCheck,
                });

                if ctx.is_cancelled() {
                    ctx.record_cancelled(
                        ProductionSetupStage::ToolchainProvision,
                        SetupStage::SyntheticBuild,
                        265,
                        "Setup cancelled before RX_CPM header provisioning.",
                    );
                    return Ok(None);
                }

                if let Some(parent) = cpm_cfg
                    .cpm
                    .rx_cpm_dir
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                {
                    let _ = ensure_real_dir_tree(parent);
                }
                if let Some(log_parent) = cpm_cfg
                    .options
                    .log_path
                    .as_deref()
                    .and_then(Path::parent)
                    .filter(|p| !p.as_os_str().is_empty())
                {
                    let _ = ensure_real_dir_tree(log_parent);
                }

                ctx.emit_progress(
                    275,
                    "Provision",
                    "Provisioning SHA-pinned RX_CPM headers...",
                );
                let cpm_res = {
                    let cancelled_cb = &mut *ctx.cancelled_cb;
                    let request_cancelled = ctx.request_cancelled;
                    let cancel_flag = &ctx.cancel_flag;
                    let mut check_cancel = || {
                        request_cancelled || cancel_flag.load(Ordering::Relaxed) || cancelled_cb()
                    };
                    prepare_cpm_headers_with_options(
                        &cpm_cfg.cpm,
                        &cpm_cfg.pins,
                        &cpm_cfg.options,
                        None,
                        &mut check_cancel,
                    )
                };
                let cpm_report = match cpm_res {
                    Ok(rep) => rep,
                    Err(err) => {
                        if ctx.is_cancelled() {
                            ctx.record_cancelled(
                                ProductionSetupStage::ToolchainProvision,
                                SetupStage::SyntheticBuild,
                                295,
                                "Setup cancelled during RX_CPM header provisioning.",
                            );
                        } else {
                            let msg = format!("RX_CPM header provisioning failed: {err}");
                            ctx.record_build_failed(
                                ProductionSetupFailure::ToolchainProvisionFailed,
                                295,
                                &msg,
                            );
                        }
                        return Ok(None);
                    }
                };
                ctx.report.cpm_provision = Some(cpm_report);

                match probe_windows_toolchain(&self.config.toolchain) {
                    Ok(report) => {
                        ctx.report.toolchain = Some(report.clone());
                        ctx.record_prod(ProductionSetupEvent::StageCompleted {
                            attempt,
                            stage: ProductionSetupStage::ToolchainProvision,
                        });
                        Ok(Some(report))
                    }
                    Err(reprobe_err) => {
                        let msg = format!(
                            "Windows toolchain remained incomplete after RX_CPM provisioning: {reprobe_err}"
                        );
                        ctx.record_build_failed(
                            ProductionSetupFailure::ToolchainProvisionFailed,
                            310,
                            &msg,
                        );
                        Ok(None)
                    }
                }
            }
        }
    }

    fn run_source_stage(
        &self,
        ctx: &mut PipelineCtx<'_>,
    ) -> Option<(SourceProvenance, StagingDirGuard)> {
        let attempt = ctx.attempt;
        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::SourceStage,
                SetupStage::SyntheticBuild,
                325,
                "Setup cancelled before pinned source staging.",
            );
            return None;
        }

        if ensure_real_dir_tree(&self.config.source_staging_root).is_err() {
            ctx.record_build_failed(
                ProductionSetupFailure::SourceStageFailed,
                330,
                "Failed to prepare source staging root.",
            );
            return None;
        }

        ctx.emit_progress(
            340,
            "Source stage",
            "Staging pinned ProjectReLink source and patches...",
        );
        let seq = NEXT_WINDOWS_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let stage_dir = self.config.source_staging_root.join(format!(
            "windows-relink-src-attempt-{}-{}-{seq}",
            attempt.get(),
            std::process::id()
        ));
        let guard = StagingDirGuard(stage_dir.clone());

        let provenance = match stage_relink_source(
            &self.config.git_dir,
            &self.config.patch_manifest,
            &self.config.patch_dir,
            &stage_dir,
        ) {
            Ok(prov) => prov,
            Err(_) => {
                ctx.record_build_failed(
                    ProductionSetupFailure::SourceStageFailed,
                    365,
                    "Pinned ProjectReLink source staging or patch verification failed.",
                );
                return None;
            }
        };

        if let Some(tp) = self.resolved_third_party_overlay() {
            if copy_overlay_tree(&tp, &stage_dir.join("third_party")).is_err() {
                ctx.record_build_failed(
                    ProductionSetupFailure::SourceStageFailed,
                    375,
                    "Failed to stage Windows third_party runtime assets overlay.",
                );
                return None;
            }
        }
        if let Some(wp) = self.resolved_work_profile_overlay() {
            if copy_overlay_tree(&wp, &stage_dir.join("work")).is_err() {
                ctx.record_build_failed(
                    ProductionSetupFailure::SourceStageFailed,
                    380,
                    "Failed to stage Windows PGO work profile overlay.",
                );
                return None;
            }
        }

        ctx.report.provenance = Some(provenance.clone());
        ctx.record_prod(ProductionSetupEvent::StageCompleted {
            attempt,
            stage: ProductionSetupStage::SourceStage,
        });
        ctx.record_prod(ProductionSetupEvent::StageSkipped {
            attempt,
            stage: ProductionSetupStage::RendererBuild,
        });
        Some((provenance, guard))
    }

    fn run_windows_game_build(
        &self,
        accepted: &AcceptedCopy,
        toolchain_report: &WindowsToolchainReport,
        provenance: &SourceProvenance,
        staged_source: &Path,
        ctx: &mut PipelineCtx<'_>,
    ) -> Option<(PathBuf, BTreeSet<String>)> {
        let attempt = ctx.attempt;
        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::GameBuild,
                SetupStage::SyntheticBuild,
                400,
                "Setup cancelled before Windows game build.",
            );
            return None;
        }

        if ensure_real_dir_tree(&self.config.output_root).is_err() {
            ctx.record_build_failed(
                ProductionSetupFailure::GameBuildFailed,
                400,
                "Failed to prepare Windows build output root.",
            );
            return None;
        }

        let Some(python_exe) = self.resolve_python_executable() else {
            ctx.record_build_failed(
                ProductionSetupFailure::GameBuildFailed,
                400,
                "Python 3 executable was not found in configured search directories.",
            );
            return None;
        };

        let mut game_spec = WindowsGameBuildSpec::new(
            staged_source.to_path_buf(),
            self.config.extracted_dir.clone(),
            self.config.toolchain.rx_cpm.clone(),
            python_exe,
            self.config.toolchain.search_dirs.clone(),
            provenance.series_digest.clone(),
            toolchain_report.compiler.clone(),
            toolchain_report.target.clone(),
        );
        game_spec.relink_pin = provenance.pin.clone();
        game_spec.jobs = self.config.jobs;
        game_spec.deadline = self.config.build_deadline;
        game_spec.cpu_baseline = self.config.cpu_baseline.clone();
        game_spec.build_options = self.config.build_options.clone();
        game_spec.ffmpeg_prefix = Some(toolchain_report.ffmpeg_prefix.clone());
        if let Some(mingw) = &self.config.mingw_root {
            game_spec = game_spec.with_mingw_root(mingw.clone());
        }
        if let Some(tp) = self.resolved_third_party_overlay() {
            game_spec = game_spec.with_third_party_overlay(tp);
        }
        if let Some(wp) = self.resolved_work_profile_overlay() {
            game_spec = game_spec.with_work_profile_overlay(wp);
        }
        game_spec =
            game_spec.with_work_cache_dir(self.config.toolchain.work_dir.join("relink_work"));

        let cache_key = match game_spec.cache_key(accepted) {
            Ok(key) => key,
            Err(_) => {
                ctx.record_build_failed(
                    ProductionSetupFailure::GameBuildFailed,
                    400,
                    "Failed to compute production build cache key.",
                );
                return None;
            }
        };
        ctx.report.cache_key = Some(cache_key);

        let prior_generations = snapshot_existing_generations(&self.config.output_root);
        ctx.emit_progress(400, "Build", "Building Windows native game and renderer...");

        let mut progress_tracker = BuildProgressTracker::new();
        let build_result = {
            let on_update = &mut *ctx.on_update;
            let cancelled_cb = &mut *ctx.cancelled_cb;
            let request_cancelled = ctx.request_cancelled;
            let cancel_flag = &ctx.cancel_flag;
            let mut on_line = |line: &str| {
                let parsed_line = line
                    .strip_prefix("[RELINK_PROGRESS]")
                    .map(str::trim_start)
                    .unwrap_or(line);
                let ev = parse_progress_line(parsed_line);
                if let Some((pm, stage_label, msg)) = progress_tracker.map(&ev) {
                    on_update(SetupUpdate {
                        event: None,
                        progress_per_mille: pm,
                        stage_label,
                        status_message: msg,
                    });
                }
            };
            build_windows_relink_game_with_progress(
                &game_spec,
                accepted,
                &self.config.output_root,
                &mut on_line,
                || request_cancelled || cancel_flag.load(Ordering::Relaxed) || cancelled_cb(),
            )
        };

        let generation = match build_result {
            Ok(gen_dir) => gen_dir,
            Err(BuildError::Cancelled) => {
                ctx.record_cancelled(
                    ProductionSetupStage::GameBuild,
                    SetupStage::SyntheticBuild,
                    progress_tracker.last_pm,
                    "Setup cancelled during Windows game build.",
                );
                return None;
            }
            Err(err) => {
                let redacted = oot_platform_support::redact_host_paths(&err.to_string());
                let msg = format!(
                    "Windows game build failed ({redacted}); any prior verified generation was preserved."
                );
                ctx.record_build_failed(
                    ProductionSetupFailure::GameBuildFailed,
                    progress_tracker.last_pm,
                    &msg,
                );
                return None;
            }
        };

        ctx.record_prod(ProductionSetupEvent::StageCompleted {
            attempt,
            stage: ProductionSetupStage::GameBuild,
        });

        if ctx.is_cancelled() {
            cleanup_new_windows_generation(
                &self.config.output_root,
                &generation,
                &prior_generations,
            );
            ctx.record_cancelled(
                ProductionSetupStage::VerifyPublish,
                SetupStage::SyntheticBuild,
                900,
                "Setup cancelled before Windows generation verification.",
            );
            return None;
        }

        let verify_err = verify_keyed_windows_relink_game_generation(
            &generation,
            cache_key,
            accepted.accepted_digest(),
        )
        .err()
        .map(|e| oot_platform_support::redact_host_paths(&e.to_string()))
        .or_else(|| {
            crate::headless::resolve_windows_game_executable(&generation)
                .err()
                .map(|e| oot_platform_support::redact_host_paths(&e.to_string()))
        });
        if let Some(reason) = verify_err {
            cleanup_new_windows_generation(
                &self.config.output_root,
                &generation,
                &prior_generations,
            );
            let msg = format!(
                "Published Windows generation failed PE32+ or keyed receipt verification ({reason})."
            );
            ctx.record_build_failed(ProductionSetupFailure::VerificationFailed, 905, &msg);
            return None;
        }

        Some((generation, prior_generations))
    }

    fn resolved_third_party_overlay(&self) -> Option<PathBuf> {
        resolve_overlay_dir(
            self.config.third_party_overlay.as_deref(),
            &self.config.toolchain.rx_cpm,
            "third_party",
        )
    }

    fn resolved_work_profile_overlay(&self) -> Option<PathBuf> {
        resolve_overlay_dir(
            self.config.work_profile_overlay.as_deref(),
            &self.config.toolchain.rx_cpm,
            "work_profile",
        )
    }

    fn resolve_python_executable(&self) -> Option<PathBuf> {
        if let Some(explicit) = &self.config.game_python {
            if is_regular_non_symlink_file(explicit) {
                return Some(explicit.clone());
            }
            return None;
        }
        #[cfg(windows)]
        let candidates = [
            "python.exe",
            "python3.exe",
            "python.cmd",
            "python3.cmd",
            "python.bat",
            "python3.bat",
            "python3",
            "python",
        ];
        #[cfg(not(windows))]
        let candidates = ["python.exe", "python3.exe", "python3", "python"];

        for dir in &self.config.toolchain.search_dirs {
            for name in candidates {
                let cand = dir.join(name);
                if is_regular_non_symlink_file(&cand) {
                    return Some(cand);
                }
            }
        }
        None
    }

    fn run_shader_prep_stage(
        &mut self,
        generation: &Path,
        prior_generations: &BTreeSet<String>,
        ctx: &mut PipelineCtx<'_>,
    ) -> bool {
        if ctx.is_cancelled() {
            cleanup_new_windows_generation(&self.config.output_root, generation, prior_generations);
            ctx.record_cancelled(
                ProductionSetupStage::VerifyPublish,
                SetupStage::SyntheticBuild,
                905,
                "Setup cancelled before shader preparation.",
            );
            return false;
        }

        ctx.emit_progress(905, "Shader prep", "Preparing Windows shader cache...");
        let shader_ctx = ShaderPrepContext {
            attempt: ctx.attempt,
            generation_dir: generation.to_path_buf(),
        };
        let hook_res = {
            let on_update = &mut *ctx.on_update;
            let cancelled_cb = &mut *ctx.cancelled_cb;
            let request_cancelled = ctx.request_cancelled;
            let cancel_flag = &ctx.cancel_flag;
            let mut on_hook_progress = |hook_pm: u16, msg: &str| {
                let scaled = 905 + ((hook_pm.min(1000) as u32 * 55) / 1000) as u16;
                on_update(SetupUpdate {
                    event: None,
                    progress_per_mille: scaled.min(960),
                    stage_label: "Shader prep",
                    status_message: sanitize_status_message(msg),
                });
            };
            let mut check_cancel =
                || request_cancelled || cancel_flag.load(Ordering::Relaxed) || cancelled_cb();
            self.shader_hook
                .prepare_shaders(&shader_ctx, &mut on_hook_progress, &mut check_cancel)
        };

        match hook_res {
            Ok(rep) => {
                ctx.report.shader_prep = Some(rep);
                true
            }
            Err(ShaderPrepError::Cancelled) => {
                cleanup_new_windows_generation(
                    &self.config.output_root,
                    generation,
                    prior_generations,
                );
                ctx.record_cancelled(
                    ProductionSetupStage::VerifyPublish,
                    SetupStage::SyntheticBuild,
                    905,
                    "Setup cancelled during shader preparation.",
                );
                false
            }
            Err(ShaderPrepError::Failed(reason)) => {
                cleanup_new_windows_generation(
                    &self.config.output_root,
                    generation,
                    prior_generations,
                );
                let redacted = oot_platform_support::redact_host_paths(&reason);
                let msg = format!("Post-build Windows shader preparation failed ({redacted}).");
                ctx.record_build_failed(ProductionSetupFailure::VerificationFailed, 905, &msg);
                false
            }
        }
    }

    fn run_retention_and_complete(
        &self,
        generation: &Path,
        prior_generations: &BTreeSet<String>,
        ctx: &mut PipelineCtx<'_>,
    ) {
        let attempt = ctx.attempt;
        if ctx.is_cancelled() {
            cleanup_new_windows_generation(&self.config.output_root, generation, prior_generations);
            ctx.record_cancelled(
                ProductionSetupStage::VerifyPublish,
                SetupStage::SyntheticBuild,
                965,
                "Setup cancelled before Windows generation retention.",
            );
            return;
        }

        ctx.emit_progress(
            965,
            "Retention",
            "Pruning older Windows build generations...",
        );
        let retention_report =
            match prune_windows_relink_game_generations(&WindowsGameRetentionRequest {
                output_root: &self.config.output_root,
                active: Some(generation),
                rollback_order: &self.config.rollback_generations,
                in_use: &self.config.in_use_generations,
                policy: &self.config.retention_policy,
            }) {
                Ok(ret) => ret,
                Err(err) => {
                    cleanup_new_windows_generation(
                        &self.config.output_root,
                        generation,
                        prior_generations,
                    );
                    let redacted = oot_platform_support::redact_host_paths(&err.to_string());
                    let msg = format!("Windows generation retention pruning failed ({redacted}).");
                    ctx.record_build_failed(ProductionSetupFailure::VerificationFailed, 965, &msg);
                    return;
                }
            };

        ctx.report.retention = Some(retention_report);
        ctx.report.generation = Some(generation.to_path_buf());
        ctx.record_prod(ProductionSetupEvent::StageCompleted {
            attempt,
            stage: ProductionSetupStage::VerifyPublish,
        });
        ctx.report.outcome.generation_verified = true;
        ctx.emit_setup_event(
            SetupEvent::StageCompleted {
                attempt,
                stage: SetupStage::SyntheticBuild,
            },
            1000,
            "Ready",
            "Setup complete.",
        );
    }
}

impl SetupService for WindowsProductionSetupService {
    /// Adapts [`WindowsProductionSetupService::run_production_setup`] to [`SetupService`].
    fn run_setup(
        &mut self,
        request: &SetupRequest,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<SetupOutcome, SetupServiceError> {
        let report = self.run_production_setup(request, on_update)?;
        Ok(report.outcome)
    }
}

fn can_remediate_with_cpm(failure: &WindowsToolchainFailure) -> bool {
    failure.needs_cpm_headers()
        && !failure.needs_llvm_mingw()
        && !failure.needs_python_packages()
        && !failure.needs_ffmpeg()
}

fn map_extract_error_reason(err: &ExtractError) -> CopyRefusalReason {
    match err {
        ExtractError::Nup(nup_err) => nup_err.refusal_reason(),
        ExtractError::SourceMismatch
        | ExtractError::UnsafePath(_)
        | ExtractError::SymlinkRefused(_) => CopyRefusalReason::FileChanged,
        ExtractError::Cancelled => CopyRefusalReason::Incomplete,
        ExtractError::SizeMismatch { .. }
        | ExtractError::DigestMismatch { .. }
        | ExtractError::InvalidManifest(_)
        | ExtractError::Io(_) => CopyRefusalReason::Damaged,
    }
}

fn map_io_refusal(err: &io::Error) -> CopyRefusalReason {
    match err.kind() {
        io::ErrorKind::NotFound => CopyRefusalReason::Incomplete,
        _ => CopyRefusalReason::FileChanged,
    }
}

struct PipelineCtx<'a> {
    attempt: AttemptId,
    request_cancelled: bool,
    cancel_flag: Arc<AtomicBool>,
    cancelled_cb: &'a mut dyn FnMut() -> bool,
    on_update: &'a mut dyn FnMut(SetupUpdate),
    prod_progress: ProductionSetupProgress,
    report: WindowsProductionSetupReport,
}

impl<'a> PipelineCtx<'a> {
    fn new(
        attempt: AttemptId,
        request_cancelled: bool,
        cancel_flag: Arc<AtomicBool>,
        cancelled_cb: &'a mut dyn FnMut() -> bool,
        on_update: &'a mut dyn FnMut(SetupUpdate),
    ) -> Self {
        let mut prod_progress = ProductionSetupProgress::new();
        while prod_progress.attempt() != attempt {
            let cur = prod_progress.attempt();
            if cur.get() > attempt.get() {
                break;
            }
            prod_progress.apply(ProductionSetupEvent::Cancelled {
                attempt: cur,
                stage: ProductionSetupStage::CopyVerify,
            });
            if prod_progress.retry().is_err() {
                break;
            }
        }
        Self {
            attempt,
            request_cancelled,
            cancel_flag,
            cancelled_cb,
            on_update,
            prod_progress,
            report: WindowsProductionSetupReport::empty(attempt),
        }
    }

    fn is_cancelled(&mut self) -> bool {
        self.request_cancelled || self.cancel_flag.load(Ordering::Relaxed) || (self.cancelled_cb)()
    }

    fn record_prod(&mut self, ev: ProductionSetupEvent) {
        self.prod_progress.apply(ev);
        self.report.production_events.push(ev);
    }

    fn emit_progress(&mut self, progress_per_mille: u16, stage_label: &'static str, msg: &str) {
        (self.on_update)(SetupUpdate {
            event: None,
            progress_per_mille,
            stage_label,
            status_message: sanitize_status_message(msg),
        });
    }

    fn emit_setup_event(
        &mut self,
        event: SetupEvent,
        progress_per_mille: u16,
        stage_label: &'static str,
        msg: &str,
    ) {
        self.report.outcome.events.push(event);
        (self.on_update)(SetupUpdate {
            event: Some(event),
            progress_per_mille,
            stage_label,
            status_message: sanitize_status_message(msg),
        });
    }

    fn record_cancelled(
        &mut self,
        prod_stage: ProductionSetupStage,
        stage: SetupStage,
        progress_per_mille: u16,
        msg: &str,
    ) {
        self.record_prod(ProductionSetupEvent::Cancelled {
            attempt: self.attempt,
            stage: prod_stage,
        });
        self.emit_setup_event(
            SetupEvent::Cancelled {
                attempt: self.attempt,
                stage,
            },
            progress_per_mille,
            "Cancelled",
            msg,
        );
    }

    fn record_copy_rejected(
        &mut self,
        prod_failure: ProductionSetupFailure,
        reason: CopyRefusalReason,
        progress_per_mille: u16,
    ) {
        self.record_prod(ProductionSetupEvent::Failed {
            attempt: self.attempt,
            failure: prod_failure,
        });
        let msg = copy_refusal_message(reason);
        self.report.error_summary = Some(msg.to_owned());
        self.emit_setup_event(
            SetupEvent::Failed {
                attempt: self.attempt,
                failure: SetupFailure::CopyRejected { reason },
            },
            progress_per_mille,
            "Failed",
            msg,
        );
    }

    fn record_build_failed(
        &mut self,
        prod_failure: ProductionSetupFailure,
        progress_per_mille: u16,
        msg: &str,
    ) {
        self.record_prod(ProductionSetupEvent::Failed {
            attempt: self.attempt,
            failure: prod_failure,
        });
        let clean = sanitize_status_message(msg);
        eprintln!("oot-setup-windows [{prod_failure:?}]: {clean}");
        self.report.error_summary = Some(clean.clone());
        self.emit_setup_event(
            SetupEvent::Failed {
                attempt: self.attempt,
                failure: SetupFailure::BuildFailed,
            },
            progress_per_mille,
            "Failed",
            &clean,
        );
    }
}

struct StagingDirGuard(PathBuf);

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct BuildProgressTracker {
    last_pm: u16,
    substage: RelinkStage,
    saw_step: bool,
}

impl BuildProgressTracker {
    fn new() -> Self {
        Self {
            last_pm: 400,
            substage: RelinkStage::Read,
            saw_step: false,
        }
    }

    fn substage_range(stage: RelinkStage) -> (u16, u16, &'static str) {
        match stage {
            RelinkStage::Read => (400, 500, "Build (read)"),
            RelinkStage::Lift => (500, 650, "Build (lift)"),
            RelinkStage::Compile => (650, 850, "Build (compile)"),
            RelinkStage::Finish => (850, 900, "Build (finish)"),
        }
    }

    fn map(&mut self, event: &ProgressEvent) -> Option<(u16, &'static str, String)> {
        match event {
            ProgressEvent::Stage { stage, text } => {
                self.substage = *stage;
                let (base, _, label) = Self::substage_range(*stage);
                self.last_pm = self.last_pm.max(base);
                let msg = sanitize_status_message(text);
                let msg = if msg.is_empty() {
                    "Building Windows game runtime...".to_owned()
                } else {
                    msg
                };
                Some((self.last_pm, label, msg))
            }
            ProgressEvent::Progress { fraction } => {
                let (base, top, label) = Self::substage_range(self.substage);
                let span = (top - base) as f64;
                let candidate = base + (fraction.clamp(0.0, 1.0) * span).round() as u16;
                if !self.saw_step {
                    self.last_pm = self.last_pm.max(candidate).min(900);
                }
                Some((
                    self.last_pm,
                    label,
                    "Building Windows game runtime...".to_owned(),
                ))
            }
            ProgressEvent::Step { fraction, text } => {
                self.saw_step = true;
                let candidate = 400 + (fraction.clamp(0.0, 1.0) * 500.0).round() as u16;
                self.last_pm = self.last_pm.max(candidate).min(900);
                let msg = sanitize_status_message(text);
                let msg = if msg.is_empty() {
                    "Building Windows game runtime...".to_owned()
                } else {
                    msg
                };
                Some((self.last_pm, "Build", msg))
            }
            ProgressEvent::Error { text } => {
                let msg = sanitize_status_message(text);
                let msg = if msg.is_empty() {
                    "Build error reported.".to_owned()
                } else {
                    msg
                };
                Some((self.last_pm, "Build", msg))
            }
            ProgressEvent::Done => {
                self.last_pm = 900;
                Some((
                    900,
                    "Build",
                    "Windows game build artifacts produced.".to_owned(),
                ))
            }
            ProgressEvent::Times { .. } | ProgressEvent::Log { .. } => None,
        }
    }
}

fn snapshot_existing_generations(output_root: &Path) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    if let Ok(entries) = fs::read_dir(output_root) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                if name.starts_with("generation-") {
                    names.insert(name.to_owned());
                }
            }
        }
    }
    names
}

fn cleanup_new_windows_generation(
    output_root: &Path,
    generation: &Path,
    prior_generations: &BTreeSet<String>,
) {
    let is_new = generation
        .file_name()
        .and_then(|n| n.to_str())
        .map(|name| !prior_generations.contains(name))
        .unwrap_or(false);
    if !is_new {
        return;
    }
    if evict_windows_relink_game_generation(output_root, generation, None).is_err() {
        if let Ok(meta) = fs::symlink_metadata(generation) {
            if !is_symlink_or_reparse(&meta) && meta.is_dir() {
                let _ = fs::remove_dir_all(generation);
            }
        }
    }
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

fn is_regular_non_symlink_file(path: &Path) -> bool {
    match fs::symlink_metadata(path) {
        Ok(meta) => !is_symlink_or_reparse(&meta) && meta.file_type().is_file(),
        Err(_) => false,
    }
}

fn validate_plain_absolute(path: &Path, err_msg: &'static str) -> Result<(), SetupServiceError> {
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.is_empty() || bytes.iter().any(|b| *b == 0 || *b == b'\n' || *b == b'\r') {
        return Err(SetupServiceError::InvalidConfig(err_msg));
    }
    if bytes
        .split(|&b| b == b'/' || b == b'\\')
        .any(|seg| seg == b"..")
    {
        return Err(SetupServiceError::InvalidConfig(err_msg));
    }
    let has_root = path.is_absolute()
        || (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/'));
    if !has_root {
        return Err(SetupServiceError::InvalidConfig(err_msg));
    }
    for comp in path.components() {
        if matches!(comp, Component::ParentDir | Component::CurDir) {
            return Err(SetupServiceError::InvalidConfig(err_msg));
        }
    }
    Ok(())
}

fn validate_no_symlink_ancestors(
    path: &Path,
    err_msg: &'static str,
) -> Result<(), SetupServiceError> {
    let mut cursor = PathBuf::new();
    for comp in path.components() {
        cursor.push(comp.as_os_str());
        if matches!(comp, Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) {
                    return Err(SetupServiceError::InvalidConfig(err_msg));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(_) => return Err(SetupServiceError::InvalidConfig(err_msg)),
        }
    }
    Ok(())
}

fn validate_non_symlink_dir(
    path: &Path,
    must_exist: bool,
    err_msg: &'static str,
) -> Result<(), String> {
    validate_plain_absolute(path, err_msg).map_err(|e| e.to_string())?;
    validate_no_symlink_ancestors(path, err_msg).map_err(|e| e.to_string())?;
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                return Err(err_msg.to_owned());
            }
            Ok(())
        }
        Err(err) if !must_exist && err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(err_msg.to_owned()),
    }
}

fn resolve_overlay_dir(
    explicit: Option<&Path>,
    rx_cpm: &Path,
    sibling_name: &str,
) -> Option<PathBuf> {
    if let Some(dir) = explicit {
        return Some(dir.to_path_buf());
    }
    let candidate = rx_cpm.parent()?.join(sibling_name);
    match fs::symlink_metadata(&candidate) {
        Ok(meta) if !is_symlink_or_reparse(&meta) && meta.file_type().is_dir() => Some(candidate),
        _ => None,
    }
}

fn copy_overlay_tree(src: &Path, dst: &Path) -> io::Result<()> {
    const MAX_DEPTH: usize = 32;
    const MAX_ENTRIES: usize = 100_000;
    let src_meta = fs::symlink_metadata(src)?;
    if is_symlink_or_reparse(&src_meta) || !src_meta.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "overlay source is not a real directory",
        ));
    }
    ensure_real_dir_tree(dst)?;
    let mut stack = vec![(src.to_path_buf(), dst.to_path_buf(), 0_usize)];
    let mut entries = 0_usize;
    while let Some((cur_src, cur_dst, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "overlay directory nesting exceeds bound",
            ));
        }
        for entry in fs::read_dir(&cur_src)? {
            let entry = entry?;
            entries += 1;
            if entries > MAX_ENTRIES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "overlay entry count exceeds bound",
                ));
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if is_symlink_or_reparse(&meta) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "overlay tree contains a symlink or reparse point",
                ));
            }
            let target = cur_dst.join(entry.file_name());
            if meta.file_type().is_dir() {
                ensure_real_dir_tree(&target)?;
                stack.push((path, target, depth + 1));
            } else if meta.file_type().is_file() {
                if let Ok(existing) = fs::symlink_metadata(&target) {
                    if is_symlink_or_reparse(&existing) || !existing.file_type().is_file() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "overlay destination collides with a symlink or non-file",
                        ));
                    }
                }
                let mut reader = fs::File::open(&path)?;
                let mut writer = fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&target)?;
                io::copy(&mut reader, &mut writer)?;
            } else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "overlay tree contains a special non-regular entry",
                ));
            }
        }
    }
    Ok(())
}

fn ensure_real_dir_tree(path: &Path) -> io::Result<()> {
    let mut cursor = PathBuf::new();
    for comp in path.components() {
        cursor.push(comp.as_os_str());
        if matches!(comp, Component::Prefix(_) | Component::RootDir) {
            continue;
        }
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "directory tree component is a symlink, reparse point, or non-directory",
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&cursor)?;
                let meta = fs::symlink_metadata(&cursor)?;
                if is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "created directory resolved to a symlink or reparse point",
                    ));
                }
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

fn is_lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_safe_patch_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0', '\n', '\r'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn is_safe_manifest_rel_path(path: &str) -> bool {
    if path.is_empty()
        || path.contains(['\\', ':', '\0', '\n', '\r'])
        || Path::new(path).is_absolute()
    {
        return false;
    }
    path.split('/')
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
        && !Path::new(path)
            .components()
            .any(|c| matches!(c, Component::ParentDir))
}

fn validate_file_hashes(hashes: &[FileHash]) -> Result<(), SetupServiceError> {
    for fh in hashes {
        if !is_safe_manifest_rel_path(&fh.path) {
            return Err(SetupServiceError::InvalidConfig(
                "patch_manifest contains an unsafe relative file path",
            ));
        }
        if !is_lower_hex(&fh.sha256, 64) {
            return Err(SetupServiceError::InvalidConfig(
                "patch_manifest file hash must be 64 lowercase hex digits",
            ));
        }
    }
    Ok(())
}

fn validate_patch_manifest(manifest: &PatchManifest) -> Result<(), SetupServiceError> {
    if !is_lower_hex(&manifest.pin, 40) {
        return Err(SetupServiceError::InvalidConfig(
            "patch_manifest.pin must be 40 lowercase hex digits",
        ));
    }
    for patch in &manifest.patches {
        if !is_safe_patch_filename(&patch.name) {
            return Err(SetupServiceError::InvalidConfig(
                "patch_manifest patch name must be a plain relative filename",
            ));
        }
        if !is_lower_hex(&patch.sha256, 64) {
            return Err(SetupServiceError::InvalidConfig(
                "patch_manifest patch sha256 must be 64 lowercase hex digits",
            ));
        }
        validate_file_hashes(&patch.before)?;
        validate_file_hashes(&patch.after)?;
    }
    Ok(())
}

/// Redacts Unix (`/foo/bar`) and Windows (`C:\foo\bar`) host filesystem tokens from status strings (`M10`).
pub fn sanitize_status_message(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut out = Vec::new();
    for token in trimmed.split_whitespace() {
        let stripped = token.trim_matches(|c: char| {
            matches!(
                c,
                '\'' | '"' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';'
            )
        });
        let looks_unix_path = stripped.starts_with('/') && stripped.len() > 1;
        let bytes = stripped.as_bytes();
        let looks_win_path = (bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/'))
            || stripped.starts_with(r"\\");
        if looks_unix_path || looks_win_path {
            out.push("<path>");
        } else {
            out.push(token);
        }
    }
    out.join(" ")
}
