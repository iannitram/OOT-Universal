#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Production Android ARM64 (`aarch64-linux-android24+`) setup service (`U04`, `U12`, `M15`, `M18`, `#198`, Issue `#362`).
//!
//! Orchestrates the Android ARM64 setup pipeline behind [`SetupService`]:
//! 1. Copy verification & toolchain consent gate: [`accept_nup_stable_with_options`]
//!    (read-only) and [`probe_android_toolchain`] preflight inside the isolated app-local
//!    `:compiler` sandbox root (`#198`); when consent-gated `RX_CPM` provisioning is
//!    required, fails closed with [`SetupServiceError::ToolchainConsentRequired`] before
//!    any extraction or `StageCompleted(CopyVerification)` event.
//! 2. Copy extraction: [`extract_nup`] (bridging [`CopyRefusalReason`] onto
//!    [`SetupFailure::CopyRejected`]).
//! 3. Consent-gated `RX_CPM` header provisioning (when missing):
//!    [`prepare_cpm_headers_with_options`] and re-probe.
//! 4. Pinned source staging, production cache key, Android game build, ELF64 `EM_AARCH64`
//!    `ET_DYN` & keyed receipt verification, Vulkan/Adreno shader warmup, and generation
//!    retention: [`stage_relink_source`] -> [`AndroidGameBuildSpec::cache_key`] ->
//!    [`build_android_relink_game_with_progress`] (forwarding redacted C2
//!    `relink_progress` updates live) -> [`ShaderPrepHook`] (evicting the newly
//!    built generation on failure or cancellation) ->
//!    [`prune_android_relink_game_generations`].
//!
//! Note: Cross-platform tests exercise this service with authored NUP/ELF64 fixtures
//! and fake toolchains; physical Android SM-X840 `:compiler` APK proof and on-device
//! Vulkan/Adreno hardware acceptance remain gated on `M15`, `M18`, and `#198`.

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

use oot_build_probe::android_relink_game::{
    build_android_relink_game_with_progress, evict_android_relink_game_generation,
    prune_android_relink_game_generations, validate_android_elf_aarch64_so,
    verify_keyed_android_relink_game_generation, AndroidGameBuildSpec, AndroidGameRetentionPolicy,
    AndroidGameRetentionReport, AndroidGameRetentionRequest, ANDROID_DEFAULT_CPU_BASELINE,
    ANDROID_GAME_SO_NAME, ANDROID_RELINK_VERSION,
};
use oot_build_probe::android_toolchain::{
    probe_android_toolchain, AndroidToolchainError, AndroidToolchainProblem,
    AndroidToolchainReport, AndroidToolchainSpec,
};
use oot_build_probe::prepare_cpm::{
    prepare_cpm_headers_with_options, CpmPackagePin, CpmProvisionOptions, CpmProvisionReport,
    CpmProvisionSpec, DEFAULT_CPM_PINS,
};
use oot_build_probe::relink_progress::{parse_progress_line, ProgressEvent};
use oot_build_probe::relink_source::{stage_relink_source, PatchManifest, SourceProvenance};
use oot_build_probe::{BuildError, CpuBaseline, ProductionCacheKey};
use oot_contracts::setup_progress::{
    AttemptId, CopyRefusalReason, ProductionSetupEvent, ProductionSetupFailure,
    ProductionSetupProgress, ProductionSetupStage, SetupEvent, SetupFailure, SetupStage,
};
use oot_contracts::{copy_refusal_message, ToolchainConsent, UpscalerCapability};
use oot_copy::extract::{extract_nup, ExtractError};
use oot_copy::nup::{
    accept_nup_stable_with_options, AcceptedCopy, FileSource, NupMetadataError, RomFsByteBudget,
};
use oot_platform_support::android_runtime::{
    prepare_android_native_library_handoff, AndroidProcessRole, ANDROID_SCRUBBED_ENV_KEYS,
    DEFAULT_ANDROID_GAME_ENTRYPOINT,
};

use super::setup::{
    NoopShaderPrepHook, SetupOutcome, SetupRequest, SetupService, SetupServiceError, SetupUpdate,
    ShaderPrepContext, ShaderPrepError, ShaderPrepHook, ShaderPrepReport,
};

static NEXT_ANDROID_STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

const DEFAULT_SHADER_PREP_TIMEOUT: Duration = Duration::from_secs(300);
const SHADER_PREP_POLL_INTERVAL: Duration = Duration::from_millis(10);
const MAX_SHADER_PREP_LINE_BYTES: usize = 8192;
const MAX_SHADER_PREP_LINES_PER_STREAM: usize = 4096;

/// Android ARM64 (`aarch64-linux-android24+`) [`ShaderPrepHook`] for Vulkan/Adreno shader
/// cache preparation (`U12`, `M15`, `M18`, `#198`).
///
/// Always validates `<generation>/librelink_game.so` as a real non-symlink 64-bit
/// `EM_AARCH64` `ET_DYN` ELF, prepares the shader cache directory, and verifies the
/// `MainApp` `dlopen` handoff plan under `RELINK_NO_UPDATE_CHECK=1` (`R11`),
/// `RELINK_VK_PREBUILT_OFF=1`, and scrubbed `LD_PRELOAD`/`RELINK_NGX_SDK`.
///
/// When an optional `warmup_runner` executable is configured (for host-side harness tests
/// or an Android native warmup helper), it executes that helper with `--prepare-shaders`
/// and streams bounded C2 progress lines.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AndroidRuntimeShaderPrepHook {
    user_dir: Option<PathBuf>,
    saves_dir: Option<PathBuf>,
    warmup_runner: Option<PathBuf>,
    timeout: Duration,
}

impl AndroidRuntimeShaderPrepHook {
    /// Creates a hook with the default 300-second timeout and `<generation>/cache` shader cache dir.
    pub fn new() -> Self {
        Self {
            user_dir: None,
            saves_dir: None,
            warmup_runner: None,
            timeout: DEFAULT_SHADER_PREP_TIMEOUT,
        }
    }

    /// Overrides the maximum duration allowed for `--prepare-shaders`.
    pub const fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Overrides the shader cache directory passed to the Vulkan/Adreno runtime plan.
    pub fn with_user_dir(mut self, user_dir: PathBuf) -> Self {
        self.user_dir = Some(user_dir);
        self
    }

    /// Overrides the saves directory validated in the Android `dlopen` handoff plan.
    pub fn with_saves_dir(mut self, saves_dir: PathBuf) -> Self {
        self.saves_dir = Some(saves_dir);
        self
    }

    /// Configures an optional native helper executable to invoke with `--prepare-shaders`.
    pub fn with_warmup_runner(mut self, runner: PathBuf) -> Self {
        self.warmup_runner = Some(runner);
        self
    }
}

impl Default for AndroidRuntimeShaderPrepHook {
    fn default() -> Self {
        Self::new()
    }
}

impl ShaderPrepHook for AndroidRuntimeShaderPrepHook {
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

        let game_so = resolve_android_game_so(&context.generation_dir).map_err(|_| {
            ShaderPrepError::Failed(
                "verified Android game library could not be resolved".to_owned(),
            )
        })?;
        validate_android_elf_aarch64_so(&game_so).map_err(|_| {
            ShaderPrepError::Failed(
                "verified Android game library failed ELF64 aarch64 check".to_owned(),
            )
        })?;

        let builds_root = context
            .generation_dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .ok_or_else(|| {
                ShaderPrepError::Failed("generation_dir has no parent builds root".to_owned())
            })?;

        // Keep published `generation-*` directories immutable (0555) by placing default
        // shader cache and saves directories alongside the generation under `builds_root`.
        let effective_cache_dir = match &self.user_dir {
            Some(dir) => dir.clone(),
            None => builds_root.join("android-shader-cache"),
        };
        validate_non_symlink_dir(
            &effective_cache_dir,
            false,
            "shader prep cache directory must be an absolute non-symlink directory",
        )
        .map_err(|e| ShaderPrepError::Failed(sanitize_status_message(&e)))?;
        ensure_real_dir_tree(&effective_cache_dir).map_err(|_| {
            ShaderPrepError::Failed(
                "failed to prepare Vulkan/Adreno shader cache directory".to_owned(),
            )
        })?;

        let effective_saves_dir = match &self.saves_dir {
            Some(dir) => dir.clone(),
            None => builds_root.join("android-saves"),
        };
        validate_non_symlink_dir(
            &effective_saves_dir,
            false,
            "shader prep saves directory must be an absolute non-symlink directory",
        )
        .map_err(|e| ShaderPrepError::Failed(sanitize_status_message(&e)))?;
        ensure_real_dir_tree(&effective_saves_dir).map_err(|_| {
            ShaderPrepError::Failed("failed to prepare Android saves directory".to_owned())
        })?;

        // Enforce #198 MainApp boundary, R11 RELINK_NO_UPDATE_CHECK=1, and ELF64 aarch64 handoff.
        let dlopen_plan = prepare_android_native_library_handoff(
            AndroidProcessRole::MainApp,
            builds_root,
            &context.generation_dir,
            &effective_saves_dir,
            &effective_cache_dir,
            DEFAULT_ANDROID_GAME_ENTRYPOINT,
            None,
        )
        .map_err(|e| ShaderPrepError::Failed(sanitize_status_message(&e.to_string())))?;

        if let Some(ref runner) = self.warmup_runner {
            if !is_regular_non_symlink_file(runner) {
                return Err(ShaderPrepError::Failed(
                    "Android shader warmup runner must be an existing non-symlink file".to_owned(),
                ));
            }
            return run_android_shader_prep_process(
                runner,
                &context.generation_dir,
                &dlopen_plan.library_path,
                &dlopen_plan.shader_cache_dir,
                &dlopen_plan.env,
                self.timeout,
                on_progress,
                cancelled,
            );
        }

        if cancelled() {
            return Err(ShaderPrepError::Cancelled);
        }

        on_progress(1000, "Vulkan/Adreno shader cache environment verified.");
        Ok(ShaderPrepReport {
            warmed_pipelines: 0,
            summary: "Vulkan/Adreno shader cache environment verified.".to_owned(),
        })
    }
}

fn resolve_android_game_so(generation_dir: &Path) -> Result<PathBuf, &'static str> {
    let candidates = [
        generation_dir.join(ANDROID_GAME_SO_NAME),
        generation_dir.join("lib").join(ANDROID_GAME_SO_NAME),
    ];
    for candidate in candidates {
        if is_regular_non_symlink_file(&candidate) {
            return Ok(candidate);
        }
    }
    Err("Android game shared library not found")
}

struct ChildKillGuard {
    child: Option<Child>,
}

impl ChildKillGuard {
    fn terminate_and_wait(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for ChildKillGuard {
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
                "Preparing Vulkan/Adreno shader cache...".to_owned()
            } else {
                msg
            };
            Some((pm.min(999), msg, 1))
        }
        ProgressEvent::Progress { fraction } => {
            let pm = ((fraction.clamp(0.0, 1.0) * 1000.0).round() as u16).max(current_pm);
            Some((
                pm.min(999),
                "Preparing Vulkan/Adreno shader cache...".to_owned(),
                0,
            ))
        }
        ProgressEvent::Stage { text, .. } => {
            let msg = sanitize_status_message(&text);
            let msg = if msg.is_empty() {
                "Preparing Vulkan/Adreno shader cache...".to_owned()
            } else {
                msg
            };
            Some((current_pm, msg, 0))
        }
        ProgressEvent::Done => Some((
            999,
            "Vulkan/Adreno shader preparation finishing...".to_owned(),
            0,
        )),
        ProgressEvent::Error { text } => {
            let msg = sanitize_status_message(&text);
            let msg = if msg.is_empty() {
                "Vulkan/Adreno shader preparation error reported.".to_owned()
            } else {
                msg
            };
            Some((current_pm, msg, 0))
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_android_shader_prep_process(
    runner: &Path,
    generation_dir: &Path,
    library_path: &Path,
    shader_cache_dir: &Path,
    plan_env: &[(String, String)],
    timeout: Duration,
    on_progress: &mut dyn FnMut(u16, &str),
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<ShaderPrepReport, ShaderPrepError> {
    let mut cmd = Command::new(runner);
    cmd.arg("--prepare-shaders")
        .arg("--library")
        .arg(library_path)
        .arg("--user")
        .arg(shader_cache_dir)
        .current_dir(generation_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // Scrub LD_PRELOAD and RELINK_NGX_SDK before applying handoff plan env (R11/R28).
    for key in ANDROID_SCRUBBED_ENV_KEYS {
        cmd.env_remove(key);
    }
    for (key, value) in plan_env {
        cmd.env(key, value);
    }

    let mut child = cmd.spawn().map_err(|_| {
        ShaderPrepError::Failed("failed to launch Android shader preparation worker".to_owned())
    })?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut guard = ChildKillGuard { child: Some(child) };

    let (tx, rx) = mpsc::channel::<String>();
    let mut reader_handles = Vec::new();
    if let Some(out) = stdout {
        reader_handles.push(spawn_line_reader(out, tx.clone()));
    }
    if let Some(err) = stderr {
        reader_handles.push(spawn_line_reader(err, tx.clone()));
    }
    drop(tx);

    let deadline = Instant::now() + timeout;
    let mut current_pm: u16 = 0;
    let mut warmed_pipelines: usize = 0;
    let mut last_error_line: Option<String> = None;

    let exit_status = loop {
        while let Ok(line) = rx.try_recv() {
            if let Some((pm, msg, delta)) = parse_shader_prep_line(&line, current_pm) {
                current_pm = pm;
                warmed_pipelines = warmed_pipelines.saturating_add(delta);
                if matches!(parse_progress_line(&line), ProgressEvent::Error { .. }) {
                    last_error_line = Some(msg.clone());
                }
                on_progress(current_pm, &msg);
            }
        }
        if cancelled() {
            guard.terminate_and_wait();
            for h in reader_handles {
                let _ = h.join();
            }
            return Err(ShaderPrepError::Cancelled);
        }
        if Instant::now() >= deadline {
            guard.terminate_and_wait();
            for h in reader_handles {
                let _ = h.join();
            }
            return Err(ShaderPrepError::Failed(
                "Android shader preparation timed out".to_owned(),
            ));
        }
        match guard.child.as_mut().expect("child held").try_wait() {
            Ok(Some(status)) => {
                guard.child = None;
                break status;
            }
            Ok(None) => thread::sleep(SHADER_PREP_POLL_INTERVAL),
            Err(_) => {
                guard.terminate_and_wait();
                for h in reader_handles {
                    let _ = h.join();
                }
                return Err(ShaderPrepError::Failed(
                    "failed while waiting for Android shader preparation worker".to_owned(),
                ));
            }
        }
    };

    for h in reader_handles {
        let _ = h.join();
    }
    while let Ok(line) = rx.try_recv() {
        if let Some((pm, msg, delta)) = parse_shader_prep_line(&line, current_pm) {
            current_pm = pm;
            warmed_pipelines = warmed_pipelines.saturating_add(delta);
            if matches!(parse_progress_line(&line), ProgressEvent::Error { .. }) {
                last_error_line = Some(msg.clone());
            }
            on_progress(current_pm, &msg);
        }
    }

    if !exit_status.success() {
        let reason = last_error_line.unwrap_or_else(|| match exit_status.code() {
            Some(code) => format!("Android shader preparation exited with status {code}"),
            None => "Android shader preparation terminated by signal".to_owned(),
        });
        return Err(ShaderPrepError::Failed(sanitize_status_message(&reason)));
    }

    on_progress(1000, "Vulkan/Adreno shader cache prepared.");
    Ok(ShaderPrepReport {
        warmed_pipelines,
        summary: "Vulkan/Adreno shader cache prepared.".to_owned(),
    })
}

/// Consent-gated `RX_CPM` git-SHA header provisioning settings for [`AndroidProductionSetupConfig`].
#[derive(Clone, Debug)]
pub struct AndroidCpmProvisionConfig {
    /// Destination `RX_CPM` directory and base Git host URL (`https://github.com` or `file:///...`).
    pub cpm: CpmProvisionSpec,
    /// Pinned 40-hex commit packages provisioned into `RX_CPM` (defaults to [`DEFAULT_CPM_PINS`]).
    pub pins: Vec<CpmPackagePin>,
    /// Execution controls (`tool_path`, optional `git_program`, deadline, log cap, and optional log path).
    pub options: CpmProvisionOptions,
}

impl AndroidCpmProvisionConfig {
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

/// Explicit configuration for [`AndroidProductionSetupService`].
#[derive(Clone, Debug)]
pub struct AndroidProductionSetupConfig {
    /// Default NUP package path (overridden when [`SetupRequest::nup_path`] is `Some`).
    pub nup_path: Option<PathBuf>,
    /// Required RomFS asset paths verified against `RESTBL` during NUP acceptance.
    pub required_assets: Vec<String>,
    /// RomFS byte budget enforced during NUP acceptance.
    pub romfs_budget: RomFsByteBudget,
    /// Destination directory holding `exefs/`, `romfs/`, and `extract.manifest`.
    pub extracted_dir: PathBuf,
    /// Isolated app-local `:compiler` sandbox root (`#198` process/directory boundary).
    pub compiler_sandbox_root: PathBuf,
    /// Android ARM64 (`aarch64-linux-android24+`) toolchain preflight specification.
    pub toolchain: AndroidToolchainSpec,
    /// Optional consent-gated `RX_CPM` header provisioning configuration.
    pub cpm_provision: Option<AndroidCpmProvisionConfig>,
    /// Local git object directory (`.git` or bare repository) holding the pinned commit.
    pub git_dir: PathBuf,
    /// Pinned commit and ordered hash-verified patch series manifest.
    pub patch_manifest: PatchManifest,
    /// Directory containing patch files declared in `patch_manifest`.
    pub patch_dir: PathBuf,
    /// Parent directory under which temporary per-attempt source trees are staged.
    pub source_staging_root: PathBuf,
    /// Output root holding immutable `generation-*` Android game directories.
    pub output_root: PathBuf,
    /// Optional explicit Python 3 executable path for `build_android_relink_game_with_progress`.
    pub game_python: Option<PathBuf>,
    /// Parallel compile jobs (`1..=64`) for `build_android_relink_game_with_progress`.
    pub jobs: u32,
    /// Maximum runtime for `build_android_relink_game_with_progress`.
    pub build_deadline: Duration,
    /// CPU baseline token included in `ProductionCacheKey` (defaults to `armv8-a`).
    pub cpu_baseline: CpuBaseline,
    /// Build option tokens included in `ProductionCacheKey`.
    pub build_options: Vec<String>,
    /// Optional Vulkan FSR upscaler build hook (`UpscalerCapability::FsrVulkan`).
    pub upscaling: Option<UpscalerCapability>,
    /// Retention policy enforced by `prune_android_relink_game_generations`.
    pub retention_policy: AndroidGameRetentionPolicy,
    /// Prior last-good rollback generations (newest first) prioritized during retention.
    pub rollback_generations: Vec<PathBuf>,
    /// Additional generations currently in use (never deleted during retention).
    pub in_use_generations: Vec<PathBuf>,
}

impl AndroidProductionSetupConfig {
    /// Creates an Android production setup configuration with safe defaults (2 jobs, 1-hour
    /// build deadline, `ANDROID_DEFAULT_CPU_BASELINE` (`armv8-a`), `R28` release options,
    /// and default retention policy).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        extracted_dir: PathBuf,
        compiler_sandbox_root: PathBuf,
        toolchain: AndroidToolchainSpec,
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
            compiler_sandbox_root,
            toolchain,
            cpm_provision: None,
            git_dir,
            patch_manifest,
            patch_dir,
            source_staging_root,
            output_root,
            game_python: None,
            jobs: 2,
            build_deadline: Duration::from_secs(3600),
            cpu_baseline: CpuBaseline::new(ANDROID_DEFAULT_CPU_BASELINE)
                .expect("ANDROID_DEFAULT_CPU_BASELINE must be valid"),
            build_options: vec![
                "RX_TARGET=android".to_owned(),
                "RX_RELEASE=1".to_owned(),
                "RELINK_VK_PREBUILT_OFF=1".to_owned(),
                format!("RELINK_VERSION={ANDROID_RELINK_VERSION}"),
            ],
            upscaling: None,
            retention_policy: AndroidGameRetentionPolicy::default(),
            rollback_generations: Vec::new(),
            in_use_generations: Vec::new(),
        }
    }
}

/// Detailed report produced by one [`AndroidProductionSetupService`] attempt.
///
/// All diagnostic strings are redacted of host filesystem paths (`M10`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndroidProductionSetupReport {
    /// Launcher-level [`SetupOutcome`] containing emitted [`SetupEvent`] items.
    pub outcome: SetupOutcome,
    /// Canonical SHA-256 digest of the accepted NUP copy, when copy verification succeeded.
    pub accepted_digest: Option<[u8; 32]>,
    /// Validated Android ARM64 toolchain probe report, when preflight succeeded.
    pub toolchain: Option<AndroidToolchainReport>,
    /// `RX_CPM` header provisioning report, when provisioning ran during this attempt.
    pub cpm_provision: Option<CpmProvisionReport>,
    /// Staged pinned source and patch series provenance, when source staging succeeded.
    pub provenance: Option<SourceProvenance>,
    /// Deterministic `ProductionCacheKey` computed for the Android game build.
    pub cache_key: Option<ProductionCacheKey>,
    /// Published and verified Android game generation directory (`generation-*`).
    pub generation: Option<PathBuf>,
    /// Generation retention pruning summary, when retention completed.
    pub retention: Option<AndroidGameRetentionReport>,
    /// Post-build Vulkan/Adreno shader warmup report, when `ShaderPrepHook` succeeded.
    pub shader_prep: Option<ShaderPrepReport>,
    /// Fine-grained [`ProductionSetupEvent`] sequence recorded across all production stages.
    pub production_events: Vec<ProductionSetupEvent>,
    /// Path-redacted terminal error summary, when the attempt failed.
    pub error_summary: Option<String>,
}

impl AndroidProductionSetupReport {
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

/// Android ARM64 (`aarch64-linux-android24+`) production [`SetupService`] orchestrating
/// NUP verification/extraction, `:compiler` sandbox toolchain preflight + consent-gated
/// `RX_CPM` provisioning, pinned source staging, keyed ELF64 `aarch64` `librelink_game.so`
/// build, post-build Vulkan/Adreno shader preparation, and C11 generation retention pruning.
#[derive(Debug)]
pub struct AndroidProductionSetupService {
    config: AndroidProductionSetupConfig,
    shader_hook: Box<dyn ShaderPrepHook>,
    cancel_flag: Arc<AtomicBool>,
    last_report: Option<AndroidProductionSetupReport>,
}

impl AndroidProductionSetupService {
    /// Creates an [`AndroidProductionSetupService`] with the default [`NoopShaderPrepHook`].
    pub fn new(config: AndroidProductionSetupConfig) -> Self {
        Self::with_shader_prep_hook(config, Box::new(NoopShaderPrepHook))
    }

    /// Creates an [`AndroidProductionSetupService`] with a custom [`ShaderPrepHook`].
    pub fn with_shader_prep_hook(
        config: AndroidProductionSetupConfig,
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
    pub fn last_report(&self) -> Option<&AndroidProductionSetupReport> {
        self.last_report.as_ref()
    }

    /// Returns the verified Android game generation directory published by the most recent completed run.
    pub fn last_generation(&self) -> Option<PathBuf> {
        self.last_report
            .as_ref()
            .filter(|r| r.outcome.generation_verified)
            .and_then(|r| r.generation.clone())
    }

    /// Runs the full Android production setup pipeline and returns the detailed report.
    pub fn run_production_setup(
        &mut self,
        request: &SetupRequest,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<AndroidProductionSetupReport, SetupServiceError> {
        let mut never = || false;
        self.run_production_setup_with_cancel(request, &mut never, on_update)
    }

    /// Runs the full Android production setup pipeline with an explicit cancellation callback.
    pub fn run_production_setup_with_cancel(
        &mut self,
        request: &SetupRequest,
        cancelled: &mut dyn FnMut() -> bool,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<AndroidProductionSetupReport, SetupServiceError> {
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
        match probe_android_toolchain(&self.config.toolchain) {
            Ok(_) => false,
            Err(err) => can_remediate_with_cpm(&err),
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
        validate_plain_absolute(
            &self.config.compiler_sandbox_root,
            "compiler_sandbox_root must be an absolute path without '..'",
        )?;
        if self.config.toolchain.search_dirs.is_empty() {
            return Err(SetupServiceError::InvalidConfig(
                "toolchain.search_dirs must not be empty",
            ));
        }
        if self.config.jobs == 0 || self.config.jobs > 64 {
            return Err(SetupServiceError::InvalidConfig(
                "jobs must be between 1 and 64",
            ));
        }
        Ok(nup_path.to_path_buf())
    }

    fn execute_pipeline(
        &mut self,
        request: &SetupRequest,
        nup_path: &Path,
        cancelled: &mut dyn FnMut() -> bool,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<AndroidProductionSetupReport, SetupServiceError> {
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

        let Some((generation, prior_generations)) = self.run_android_game_build(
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
        if sym_meta.file_type().is_symlink() || !sym_meta.file_type().is_file() {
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
                let reason = err.refusal_reason();
                ctx.record_copy_rejected(
                    ProductionSetupFailure::CopyRejected { reason },
                    reason,
                    0,
                );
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
        let mut last_extract_pm = 125u16;
        let extract_res = {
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
    ) -> Result<Option<AndroidToolchainReport>, SetupServiceError> {
        let attempt = ctx.attempt;
        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::ToolchainCheck,
                SetupStage::SyntheticBuild,
                230,
                "Setup cancelled before Android toolchain check.",
            );
            return Ok(None);
        }

        let _ = ensure_real_dir_tree(&self.config.toolchain.work_dir);
        ctx.emit_progress(
            235,
            "Toolchain",
            "Checking Android ARM64 :compiler sandbox toolchain...",
        );

        match probe_android_toolchain(&self.config.toolchain) {
            Ok(probe) => {
                ctx.report.toolchain = Some(probe.clone());
                ctx.record_prod(ProductionSetupEvent::StageCompleted {
                    attempt,
                    stage: ProductionSetupStage::ToolchainCheck,
                });
                ctx.record_prod(ProductionSetupEvent::StageSkipped {
                    attempt,
                    stage: ProductionSetupStage::ToolchainProvision,
                });
                Ok(Some(probe))
            }
            Err(err) => {
                let Some(cpm_cfg) = &self.config.cpm_provision else {
                    let msg = format!("Android toolchain check failed: {err}");
                    ctx.record_build_failed(
                        ProductionSetupFailure::ToolchainCheckFailed,
                        250,
                        &msg,
                    );
                    return Ok(None);
                };

                if !can_remediate_with_cpm(&err) {
                    let msg = format!("Android toolchain check failed: {err}");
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
                    Err(e) => {
                        if ctx.is_cancelled() {
                            ctx.record_cancelled(
                                ProductionSetupStage::ToolchainProvision,
                                SetupStage::SyntheticBuild,
                                295,
                                "Setup cancelled during RX_CPM header provisioning.",
                            );
                        } else {
                            let msg = format!("RX_CPM header provisioning failed: {e}");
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

                match probe_android_toolchain(&self.config.toolchain) {
                    Ok(probe) => {
                        ctx.report.toolchain = Some(probe.clone());
                        ctx.record_prod(ProductionSetupEvent::StageCompleted {
                            attempt,
                            stage: ProductionSetupStage::ToolchainProvision,
                        });
                        Ok(Some(probe))
                    }
                    Err(reprobe_err) => {
                        let msg = format!(
                            "Android toolchain remained incomplete after RX_CPM provisioning: {reprobe_err}"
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
        let seq = NEXT_ANDROID_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let stage_dir = self.config.source_staging_root.join(format!(
            "android-relink-src-attempt-{}-{}-{seq}",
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

    fn run_android_game_build(
        &self,
        accepted: &AcceptedCopy,
        toolchain_report: &AndroidToolchainReport,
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
                "Setup cancelled before Android game build.",
            );
            return None;
        }

        if ensure_real_dir_tree(&self.config.output_root).is_err() {
            ctx.record_build_failed(
                ProductionSetupFailure::GameBuildFailed,
                400,
                "Failed to prepare Android build output root.",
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

        let mut game_spec = AndroidGameBuildSpec::new(
            self.config.compiler_sandbox_root.clone(),
            staged_source.to_path_buf(),
            self.config.extracted_dir.clone(),
            self.config.toolchain.rx_cpm.clone(),
            python_exe,
            self.config.toolchain.search_dirs.clone(),
            provenance.series_digest.clone(),
            toolchain_report.compiler.clone(),
            toolchain_report.target.clone(),
        )
        .with_upscaling(self.config.upscaling);
        if let Some(ref sysroot) = toolchain_report.android_ndk_sysroot {
            game_spec = game_spec.with_android_ndk_sysroot(sysroot.clone());
        }
        game_spec.relink_pin = provenance.pin.clone();
        game_spec.jobs = self.config.jobs;
        game_spec.deadline = self.config.build_deadline;
        game_spec.cpu_baseline = self.config.cpu_baseline.clone();
        game_spec.build_options = self.config.build_options.clone();

        let cache_key = match game_spec.cache_key(accepted) {
            Ok(key) => key,
            Err(_) => {
                ctx.record_build_failed(
                    ProductionSetupFailure::GameBuildFailed,
                    400,
                    "Failed to compute Android production build cache key.",
                );
                return None;
            }
        };
        ctx.report.cache_key = Some(cache_key);

        let prior_generations = snapshot_existing_generations(&self.config.output_root);
        ctx.emit_progress(
            400,
            "Build",
            "Building Android ARM64 native game library (librelink_game.so)...",
        );

        let mut current_pm = 400u16;
        let build_result = {
            let on_update = &mut *ctx.on_update;
            let cancelled_cb = &mut *ctx.cancelled_cb;
            let request_cancelled = ctx.request_cancelled;
            let cancel_flag = &ctx.cancel_flag;
            let mut on_line = |line: &str| {
                if let Some((pm, msg)) = map_build_progress_line(line, current_pm) {
                    current_pm = pm;
                    on_update(SetupUpdate {
                        event: None,
                        progress_per_mille: pm,
                        stage_label: "Build",
                        status_message: msg,
                    });
                }
            };
            build_android_relink_game_with_progress(
                &game_spec,
                accepted,
                &self.config.output_root,
                &mut on_line,
                || request_cancelled || cancel_flag.load(Ordering::Relaxed) || cancelled_cb(),
            )
        };

        let build_report = match build_result {
            Ok(rep) => rep,
            Err(BuildError::Cancelled) => {
                ctx.record_cancelled(
                    ProductionSetupStage::GameBuild,
                    SetupStage::SyntheticBuild,
                    current_pm,
                    "Setup cancelled during Android game build.",
                );
                return None;
            }
            Err(err) => {
                let msg = format!("Android game build failed: {err}");
                ctx.record_build_failed(ProductionSetupFailure::GameBuildFailed, current_pm, &msg);
                return None;
            }
        };

        let generation = build_report.generation;
        ctx.record_prod(ProductionSetupEvent::StageCompleted {
            attempt,
            stage: ProductionSetupStage::GameBuild,
        });

        if ctx.is_cancelled() {
            cleanup_new_android_generation(
                &self.config.output_root,
                &generation,
                &prior_generations,
            );
            ctx.record_cancelled(
                ProductionSetupStage::VerifyPublish,
                SetupStage::SyntheticBuild,
                900,
                "Setup cancelled before Android generation verification.",
            );
            return None;
        }

        if verify_keyed_android_relink_game_generation(
            &generation,
            cache_key,
            accepted.accepted_digest(),
        )
        .is_err()
            || resolve_android_game_so(&generation).is_err()
        {
            cleanup_new_android_generation(
                &self.config.output_root,
                &generation,
                &prior_generations,
            );
            ctx.record_build_failed(
                ProductionSetupFailure::VerificationFailed,
                905,
                "Published Android generation failed ELF64 aarch64 or keyed receipt verification.",
            );
            return None;
        }

        Some((generation, prior_generations))
    }

    fn resolve_python_executable(&self) -> Option<PathBuf> {
        if let Some(explicit) = &self.config.game_python {
            if is_regular_non_symlink_file(explicit) {
                return Some(explicit.clone());
            }
            return None;
        }
        #[cfg(windows)]
        let candidates = ["python3.exe", "python.exe", "python3.cmd", "python.cmd"];
        #[cfg(not(windows))]
        let candidates = ["python3", "python"];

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
            cleanup_new_android_generation(&self.config.output_root, generation, prior_generations);
            ctx.record_cancelled(
                ProductionSetupStage::VerifyPublish,
                SetupStage::SyntheticBuild,
                905,
                "Setup cancelled before Vulkan/Adreno shader preparation.",
            );
            return false;
        }

        ctx.emit_progress(
            905,
            "Shader prep",
            "Preparing Vulkan/Adreno shader cache...",
        );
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
                cleanup_new_android_generation(
                    &self.config.output_root,
                    generation,
                    prior_generations,
                );
                ctx.record_cancelled(
                    ProductionSetupStage::VerifyPublish,
                    SetupStage::SyntheticBuild,
                    905,
                    "Setup cancelled during Vulkan/Adreno shader preparation.",
                );
                false
            }
            Err(ShaderPrepError::Failed(reason)) => {
                cleanup_new_android_generation(
                    &self.config.output_root,
                    generation,
                    prior_generations,
                );
                let msg = format!(
                    "Post-build Android Vulkan/Adreno shader preparation failed: {}",
                    sanitize_status_message(&reason)
                );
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
            cleanup_new_android_generation(&self.config.output_root, generation, prior_generations);
            ctx.record_cancelled(
                ProductionSetupStage::VerifyPublish,
                SetupStage::SyntheticBuild,
                965,
                "Setup cancelled before Android generation retention.",
            );
            return;
        }

        ctx.emit_progress(
            965,
            "Retention",
            "Pruning older Android build generations...",
        );
        let retention_report =
            match prune_android_relink_game_generations(&AndroidGameRetentionRequest {
                output_root: &self.config.output_root,
                active: Some(generation),
                rollback_order: &self.config.rollback_generations,
                in_use: &self.config.in_use_generations,
                policy: &self.config.retention_policy,
            }) {
                Ok(ret) => ret,
                Err(_) => {
                    cleanup_new_android_generation(
                        &self.config.output_root,
                        generation,
                        prior_generations,
                    );
                    ctx.record_build_failed(
                        ProductionSetupFailure::VerificationFailed,
                        965,
                        "Android generation retention pruning failed.",
                    );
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
            "Android ARM64 setup complete.",
        );
    }
}

impl SetupService for AndroidProductionSetupService {
    fn run_setup(
        &mut self,
        request: &SetupRequest,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<SetupOutcome, SetupServiceError> {
        let report = self.run_production_setup(request, on_update)?;
        Ok(report.outcome)
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

struct StagingDirGuard(PathBuf);

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct PipelineCtx<'a> {
    attempt: AttemptId,
    request_cancelled: bool,
    cancel_flag: Arc<AtomicBool>,
    cancelled_cb: &'a mut dyn FnMut() -> bool,
    on_update: &'a mut dyn FnMut(SetupUpdate),
    prod_progress: ProductionSetupProgress,
    report: AndroidProductionSetupReport,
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
            report: AndroidProductionSetupReport::empty(attempt),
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

    fn record_copy_rejected(
        &mut self,
        prod_failure: ProductionSetupFailure,
        reason: CopyRefusalReason,
        pm: u16,
    ) {
        let msg = copy_refusal_message(reason);
        self.report.error_summary = Some(msg.to_owned());
        self.record_prod(ProductionSetupEvent::Failed {
            attempt: self.attempt,
            failure: prod_failure,
        });
        self.emit_setup_event(
            SetupEvent::Failed {
                attempt: self.attempt,
                failure: SetupFailure::CopyRejected { reason },
            },
            pm,
            "Copy verification",
            msg,
        );
    }

    fn record_build_failed(&mut self, prod_failure: ProductionSetupFailure, pm: u16, msg: &str) {
        let sanitized = sanitize_status_message(msg);
        self.report.error_summary = Some(sanitized.clone());
        self.record_prod(ProductionSetupEvent::Failed {
            attempt: self.attempt,
            failure: prod_failure,
        });
        self.emit_setup_event(
            SetupEvent::Failed {
                attempt: self.attempt,
                failure: SetupFailure::BuildFailed,
            },
            pm,
            "Build",
            &sanitized,
        );
    }

    fn record_cancelled(
        &mut self,
        prod_stage: ProductionSetupStage,
        setup_stage: SetupStage,
        pm: u16,
        msg: &str,
    ) {
        self.record_prod(ProductionSetupEvent::Cancelled {
            attempt: self.attempt,
            stage: prod_stage,
        });
        self.emit_setup_event(
            SetupEvent::Cancelled {
                attempt: self.attempt,
                stage: setup_stage,
            },
            pm,
            "Cancelled",
            msg,
        );
    }
}

fn can_remediate_with_cpm(err: &AndroidToolchainError) -> bool {
    let mut saw_cpm_missing = false;
    for problem in err.problems() {
        match problem {
            AndroidToolchainProblem::CppDependencyMissing(_) => saw_cpm_missing = true,
            _ => return false,
        }
    }
    saw_cpm_missing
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

fn cleanup_new_android_generation(
    output_root: &Path,
    generation: &Path,
    prior_generations: &BTreeSet<String>,
) {
    let Some(name) = generation.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    if prior_generations.contains(name) {
        return;
    }
    let _ = evict_android_relink_game_generation(output_root, generation, None);
}

fn map_build_progress_line(line: &str, current_pm: u16) -> Option<(u16, String)> {
    match parse_progress_line(line) {
        ProgressEvent::Stage { text, .. } => {
            let clean = sanitize_status_message(&text);
            let msg = if clean.is_empty() {
                "Building Android ARM64 game library...".to_owned()
            } else {
                clean
            };
            Some((current_pm.clamp(450, 895), msg))
        }
        ProgressEvent::Step { fraction, text } => {
            let scaled = 400 + ((fraction.clamp(0.0, 1.0) * 495.0).round() as u16);
            let pm = scaled.max(current_pm).min(895);
            let clean = sanitize_status_message(&text);
            let msg = if clean.is_empty() {
                "Building Android ARM64 game library...".to_owned()
            } else {
                clean
            };
            Some((pm, msg))
        }
        ProgressEvent::Progress { fraction } => {
            let scaled = 400 + ((fraction.clamp(0.0, 1.0) * 495.0).round() as u16);
            let pm = scaled.max(current_pm).min(895);
            Some((pm, "Building Android ARM64 game library...".to_owned()))
        }
        ProgressEvent::Done => Some((
            895,
            "Verifying Android ARM64 game library output...".to_owned(),
        )),
        ProgressEvent::Error { text } => {
            let clean = sanitize_status_message(&text);
            if clean.is_empty() {
                None
            } else {
                Some((current_pm, clean))
            }
        }
        _ => None,
    }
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

fn validate_plain_absolute(path: &Path, err: &'static str) -> Result<(), SetupServiceError> {
    if !path.is_absolute() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(SetupServiceError::InvalidConfig(err));
    }
    Ok(())
}

fn is_regular_non_symlink_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| !m.file_type().is_symlink() && m.file_type().is_file())
        .unwrap_or(false)
}

fn validate_non_symlink_dir(
    dir: &Path,
    must_exist: bool,
    err_msg: &'static str,
) -> Result<(), String> {
    if !dir.is_absolute() || dir.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(err_msg.to_owned());
    }
    let mut cursor = PathBuf::new();
    for component in dir.components() {
        cursor.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    return Err(err_msg.to_owned());
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if must_exist {
                    return Err(err_msg.to_owned());
                }
                break;
            }
            Err(_) => return Err(err_msg.to_owned()),
        }
    }
    Ok(())
}

fn ensure_real_dir_tree(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "target directory is a symlink",
        ));
    }
    Ok(())
}

/// Redacts host filesystem paths and control characters from diagnostic messages (`M10`).
fn sanitize_status_message(raw: &str) -> String {
    let mut out = Vec::new();
    for token in raw.split_whitespace() {
        let cleaned = token.trim_matches(|c: char| matches!(c, '"' | '\'' | '(' | ')' | '[' | ']'));
        let looks_like_unix_path =
            cleaned.starts_with('/') && cleaned.len() > 1 && cleaned[1..].contains('/');
        let looks_like_win_path = cleaned.len() >= 3
            && cleaned.as_bytes()[0].is_ascii_alphabetic()
            && cleaned.as_bytes()[1] == b':'
            && matches!(cleaned.as_bytes()[2], b'\\' | b'/');
        let looks_like_home = cleaned.starts_with("~/") || cleaned.starts_with("\\\\");
        if looks_like_unix_path || looks_like_win_path || looks_like_home {
            out.push("<path>");
        } else {
            out.push(token);
        }
    }
    let joined = out.join(" ");
    let mut filtered: String = joined
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(512)
        .collect();
    if filtered.is_empty() && !raw.trim().is_empty() {
        filtered = "setup diagnostic redacted".to_owned();
    }
    filtered
}
