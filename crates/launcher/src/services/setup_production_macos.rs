#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Production macOS Apple Silicon (`arm64`) setup service (`U04`, `U07`, `M16`, Issue `#358`).
//!
//! Orchestrates the macOS `arm64` setup pipeline behind [`SetupService`]:
//! 1. Copy verification & toolchain consent gate: [`accept_nup_stable_with_options`]
//!    (read-only) and [`probe_macos_toolchain`] preflight; when consent-gated
//!    `RX_CPM` provisioning is required, fails closed with
//!    [`SetupServiceError::ToolchainConsentRequired`] before any extraction or
//!    `StageCompleted(CopyVerification)` event.
//! 2. Copy extraction: [`extract_nup`] (bridging [`CopyRefusalReason`] onto
//!    [`SetupFailure::CopyRejected`]).
//! 3. Consent-gated `RX_CPM` header provisioning (when missing):
//!    [`prepare_cpm_headers_with_options`] and re-probe.
//! 4. Pinned source staging, production cache key, macOS game build, Mach-O `arm64`
//!    & keyed receipt verification, Metal shader warmup, and generation retention:
//!    [`stage_relink_source`] -> [`MacosGameBuildSpec::cache_key`] ->
//!    [`build_macos_relink_game_with_progress`] (forwarding redacted C2
//!    `relink_progress` updates live) -> [`ShaderPrepHook`] (evicting the newly
//!    built generation on failure or cancellation) ->
//!    [`prune_macos_relink_game_generations`].
//!
//! Note: Cross-platform tests exercise this service with authored NUP/Mach-O
//! fixtures and fake toolchains; physical Apple Silicon hardware acceptance
//! remains gated on `M16`.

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

use oot_build_probe::macos_relink_game::{
    build_macos_relink_game_with_progress, evict_macos_relink_game_generation,
    prune_macos_relink_game_generations, validate_macos_macho_arm64,
    verify_keyed_macos_relink_game_generation, MacosGameBuildSpec, MacosGameRetentionPolicy,
    MacosGameRetentionReport, MacosGameRetentionRequest, MacosMachoRole,
    MACOS_DEFAULT_CPU_BASELINE, MACOS_GAME_EXECUTABLE_NAME, MACOS_RELINK_VERSION,
};
use oot_build_probe::macos_toolchain::{
    probe_macos_toolchain, MacosToolchainError, MacosToolchainProbe, MacosToolchainProblem,
    MacosToolchainSpec,
};
use oot_build_probe::prepare_cpm::{
    prepare_cpm_headers_with_options, CpmPackagePin, CpmProvisionOptions, CpmProvisionReport,
    CpmProvisionSpec, DEFAULT_CPM_PINS,
};
use oot_build_probe::relink_progress::{parse_progress_line, ProgressEvent};
use oot_build_probe::relink_source::{stage_relink_source, PatchManifest, SourceProvenance};
use oot_build_probe::{BuildError, CpuBaseline, ProductionCacheKey};
use oot_contracts::relink_invocation::{MetalInvocationConfig, RuntimeInvocation};
use oot_contracts::setup_progress::{
    AttemptId, CopyRefusalReason, ProductionSetupEvent, ProductionSetupFailure,
    ProductionSetupProgress, ProductionSetupStage, SetupEvent, SetupFailure, SetupStage,
};
use oot_contracts::{copy_refusal_message, ToolchainConsent, UpscalerCapability};
use oot_copy::extract::{extract_nup, ExtractError};
use oot_copy::nup::{
    accept_nup_stable_with_options, AcceptedCopy, FileSource, NupMetadataError, RomFsByteBudget,
};
use oot_platform_support::apple_metal::{
    build_metal_runtime_env, AppleGpuFamily, AppleMetalTarget, MetalRuntimeConfig,
    DEFAULT_METAL_BACKEND_NAME, ENV_METAL_CACHE_DIR, ENV_MTL_HUD_ENABLED,
};

use super::setup::{
    NoopShaderPrepHook, SetupOutcome, SetupRequest, SetupService, SetupServiceError, SetupUpdate,
    ShaderPrepContext, ShaderPrepError, ShaderPrepHook, ShaderPrepReport,
};

static NEXT_MACOS_STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

const DEFAULT_SHADER_PREP_TIMEOUT: Duration = Duration::from_secs(300);
const SHADER_PREP_POLL_INTERVAL: Duration = Duration::from_millis(10);
const MAX_SHADER_PREP_LINE_BYTES: usize = 8192;
const MAX_SHADER_PREP_LINES_PER_STREAM: usize = 4096;

/// Default Apple Metal target for Apple Silicon M1+ macOS hosts.
fn default_macos_metal_target() -> AppleMetalTarget {
    AppleMetalTarget::MacOs {
        min_version: "14.0".to_owned(),
        gpu_family: AppleGpuFamily::Apple7,
    }
}

/// macOS Apple Silicon (`arm64`) [`ShaderPrepHook`] that warms the Metal shader cache by
/// resolving `<generation>/relink-game`, verifying its 64-bit `arm64` `MH_EXECUTE` Mach-O
/// header, and running it with `--prepare-shaders` under `RELINK_NO_UPDATE_CHECK=1` (`R11`),
/// scrubbed `DYLD_*`, and deterministic `OOT_METAL_*` env (`U07`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MacosRuntimeShaderPrepHook {
    user_dir: Option<PathBuf>,
    metal_cache_key: Option<String>,
    metal_target: AppleMetalTarget,
    timeout: Duration,
}

impl MacosRuntimeShaderPrepHook {
    /// Creates a hook with the default 300-second timeout and `<generation>/cache` user dir.
    pub fn new() -> Self {
        Self {
            user_dir: None,
            metal_cache_key: None,
            metal_target: default_macos_metal_target(),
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

    /// Binds a 64-hex Metal shader cache key (`U07`) into the warmup environment.
    pub fn with_metal_cache_key(mut self, key_hex: impl Into<String>) -> Self {
        self.metal_cache_key = Some(key_hex.into());
        self
    }

    /// Selects the Apple Metal compilation target for `OOT_METAL_COMPILE_FLAGS`.
    pub fn with_metal_target(mut self, target: AppleMetalTarget) -> Self {
        self.metal_target = target;
        self
    }
}

impl Default for MacosRuntimeShaderPrepHook {
    fn default() -> Self {
        Self::new()
    }
}

impl ShaderPrepHook for MacosRuntimeShaderPrepHook {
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

        let relink_exe = resolve_macos_game_executable(&context.generation_dir).map_err(|_| {
            ShaderPrepError::Failed(
                "verified macOS game executable could not be resolved".to_owned(),
            )
        })?;
        validate_macos_macho_arm64(&relink_exe, MacosMachoRole::Executable).map_err(|_| {
            ShaderPrepError::Failed(
                "verified macOS game executable failed Mach-O arm64 check".to_owned(),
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

        let mut invocation =
            RuntimeInvocation::prepare_shaders(&relink_exe, &effective_user_dir)
                .map_err(|e| ShaderPrepError::Failed(sanitize_status_message(&e.to_string())))?;

        let mut extra_metal_env: Vec<(String, String)> = Vec::new();
        if let Some(ref key_hex) = self.metal_cache_key {
            let metal_cfg = MetalRuntimeConfig::new(
                DEFAULT_METAL_BACKEND_NAME,
                effective_user_dir.clone(),
                key_hex.clone(),
                self.metal_target.clone(),
            );
            let env_pairs = build_metal_runtime_env(&metal_cfg).map_err(|_| {
                ShaderPrepError::Failed(
                    "invalid Metal shader cache runtime configuration".to_owned(),
                )
            })?;
            let compile_flags = self.metal_target.compile_flags().join(" ");
            invocation = invocation
                .with_metal_env(&MetalInvocationConfig {
                    metal_backend: Some(metal_cfg.backend_name.clone()),
                    metal_cache_key: Some(key_hex.clone()),
                    metal_compile_flags: Some(compile_flags),
                })
                .map_err(|e| ShaderPrepError::Failed(sanitize_status_message(&e.to_string())))?;
            for (k, v) in env_pairs {
                if k == ENV_METAL_CACHE_DIR || k == ENV_MTL_HUD_ENABLED {
                    extra_metal_env.push((k, v));
                }
            }
        }

        run_macos_shader_prep_process(
            &invocation,
            &extra_metal_env,
            self.timeout,
            on_progress,
            cancelled,
        )
    }
}

fn resolve_macos_game_executable(generation_dir: &Path) -> Result<PathBuf, &'static str> {
    let candidates = [
        generation_dir.join(MACOS_GAME_EXECUTABLE_NAME),
        generation_dir.join("bin").join(MACOS_GAME_EXECUTABLE_NAME),
        generation_dir.join("relink"),
    ];
    for candidate in candidates {
        if is_regular_non_symlink_file(&candidate) {
            return Ok(candidate);
        }
    }
    Err("macOS game executable not found")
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
                "Preparing Metal shader cache...".to_owned()
            } else {
                msg
            };
            Some((pm.min(999), msg, 1))
        }
        ProgressEvent::Progress { fraction } => {
            let pm = ((fraction.clamp(0.0, 1.0) * 1000.0).round() as u16).max(current_pm);
            Some((pm.min(999), "Preparing Metal shader cache...".to_owned(), 0))
        }
        ProgressEvent::Stage { text, .. } => {
            let msg = sanitize_status_message(&text);
            let msg = if msg.is_empty() {
                "Preparing Metal shader cache...".to_owned()
            } else {
                msg
            };
            Some((current_pm, msg, 0))
        }
        ProgressEvent::Done => Some((999, "Metal shader preparation finishing...".to_owned(), 0)),
        ProgressEvent::Error { text } => {
            let msg = sanitize_status_message(&text);
            let msg = if msg.is_empty() {
                "Metal shader preparation error reported.".to_owned()
            } else {
                msg
            };
            Some((current_pm, msg, 0))
        }
        _ => None,
    }
}

fn run_macos_shader_prep_process(
    invocation: &RuntimeInvocation,
    extra_metal_env: &[(String, String)],
    timeout: Duration,
    on_progress: &mut dyn FnMut(u16, &str),
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<ShaderPrepReport, ShaderPrepError> {
    let mut cmd = Command::new(&invocation.executable);
    cmd.args(&invocation.args)
        .current_dir(&invocation.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    // Scrub DYLD_* and RELINK_NGX_SDK before applying invocation env (R11/R28).
    for (k, _) in std::env::vars_os() {
        if let Some(key) = k.to_str() {
            if key.starts_with("DYLD_") || key == "RELINK_NGX_SDK" {
                cmd.env_remove(key);
            }
        }
    }
    for key in &invocation.env_remove {
        cmd.env_remove(key);
    }
    for (key, value) in &invocation.env {
        cmd.env(key, value);
    }
    for (key, value) in extra_metal_env {
        cmd.env(key, value);
    }

    let mut child = cmd.spawn().map_err(|_| {
        ShaderPrepError::Failed("failed to launch macOS shader preparation worker".to_owned())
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
                "macOS shader preparation timed out".to_owned(),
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
                    "failed while waiting for macOS shader preparation worker".to_owned(),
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
            Some(code) => format!("macOS shader preparation exited with status {code}"),
            None => "macOS shader preparation terminated by signal".to_owned(),
        });
        return Err(ShaderPrepError::Failed(sanitize_status_message(&reason)));
    }

    on_progress(1000, "Metal shader cache prepared.");
    Ok(ShaderPrepReport {
        warmed_pipelines,
        summary: "Metal shader cache prepared.".to_owned(),
    })
}

/// Consent-gated `RX_CPM` git-SHA header provisioning settings for [`MacosProductionSetupConfig`].
#[derive(Clone, Debug)]
pub struct MacosCpmProvisionConfig {
    /// Destination `RX_CPM` directory and base Git host URL (`https://github.com` or `file:///...`).
    pub cpm: CpmProvisionSpec,
    /// Pinned 40-hex commit packages provisioned into `RX_CPM` (defaults to [`DEFAULT_CPM_PINS`]).
    pub pins: Vec<CpmPackagePin>,
    /// Execution controls (`tool_path`, optional `git_program`, deadline, log cap, and optional log path).
    pub options: CpmProvisionOptions,
}

impl MacosCpmProvisionConfig {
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

/// Explicit configuration for [`MacosProductionSetupService`].
#[derive(Clone, Debug)]
pub struct MacosProductionSetupConfig {
    /// Default NUP package path (overridden when [`SetupRequest::nup_path`] is `Some`).
    pub nup_path: Option<PathBuf>,
    /// Required RomFS asset paths verified against `RESTBL` during NUP acceptance.
    pub required_assets: Vec<String>,
    /// RomFS byte budget enforced during NUP acceptance.
    pub romfs_budget: RomFsByteBudget,
    /// Destination directory holding `exefs/`, `romfs/`, and `extract.manifest`.
    pub extracted_dir: PathBuf,
    /// macOS Apple Silicon (`arm64`) toolchain preflight specification (`probe_macos_toolchain`).
    pub toolchain: MacosToolchainSpec,
    /// Optional consent-gated `RX_CPM` header provisioning configuration.
    pub cpm_provision: Option<MacosCpmProvisionConfig>,
    /// Local git object directory (`.git` or bare repository) holding the pinned commit.
    pub git_dir: PathBuf,
    /// Pinned commit and ordered hash-verified patch series manifest.
    pub patch_manifest: PatchManifest,
    /// Directory containing patch files declared in `patch_manifest`.
    pub patch_dir: PathBuf,
    /// Parent directory under which temporary per-attempt source trees are staged.
    pub source_staging_root: PathBuf,
    /// Output root holding immutable `generation-*` macOS game directories.
    pub output_root: PathBuf,
    /// Optional explicit Python 3 executable path for `build_macos_relink_game_with_progress`.
    pub game_python: Option<PathBuf>,
    /// Parallel compile jobs (`1..=64`) for `build_macos_relink_game_with_progress`.
    pub jobs: u32,
    /// Maximum runtime for `build_macos_relink_game_with_progress`.
    pub build_deadline: Duration,
    /// CPU baseline token included in `ProductionCacheKey` (defaults to `apple-m1`).
    pub cpu_baseline: CpuBaseline,
    /// Build option tokens included in `ProductionCacheKey`.
    pub build_options: Vec<String>,
    /// Optional U13 MetalFX upscaler build hook.
    pub upscaling: Option<UpscalerCapability>,
    /// Optional 64-hex Metal shader cache key (`U07`).
    pub metal_cache_key: Option<String>,
    /// Optional deterministic `metal -c` compile flags (`U07`).
    pub metal_compile_flags: Vec<String>,
    /// Retention policy enforced by `prune_macos_relink_game_generations`.
    pub retention_policy: MacosGameRetentionPolicy,
    /// Prior last-good rollback generations (newest first) prioritized during retention.
    pub rollback_generations: Vec<PathBuf>,
    /// Additional generations currently in use (never deleted during retention).
    pub in_use_generations: Vec<PathBuf>,
}

impl MacosProductionSetupConfig {
    /// Creates a macOS production setup configuration with safe defaults (2 jobs, 1-hour build
    /// deadline, `MACOS_DEFAULT_CPU_BASELINE` (`apple-m1`), `R28` release options, and default retention policy).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        extracted_dir: PathBuf,
        toolchain: MacosToolchainSpec,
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
            game_python: None,
            jobs: 2,
            build_deadline: Duration::from_secs(3600),
            cpu_baseline: CpuBaseline::new(MACOS_DEFAULT_CPU_BASELINE)
                .expect("MACOS_DEFAULT_CPU_BASELINE must be valid"),
            build_options: vec![
                "RX_TARGET=macos".to_owned(),
                "RX_RELEASE=1".to_owned(),
                "RELINK_VK_PREBUILT_OFF=1".to_owned(),
                format!("RELINK_VERSION={MACOS_RELINK_VERSION}"),
            ],
            upscaling: None,
            metal_cache_key: None,
            metal_compile_flags: Vec::new(),
            retention_policy: MacosGameRetentionPolicy::default(),
            rollback_generations: Vec::new(),
            in_use_generations: Vec::new(),
        }
    }
}

/// Detailed report produced by one [`MacosProductionSetupService`] attempt.
///
/// All diagnostic strings are redacted of host filesystem paths (`M10`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacosProductionSetupReport {
    /// Launcher-level [`SetupOutcome`] containing emitted [`SetupEvent`] items.
    pub outcome: SetupOutcome,
    /// Canonical SHA-256 digest of the accepted NUP copy, when copy verification succeeded.
    pub accepted_digest: Option<[u8; 32]>,
    /// Validated macOS Apple Silicon (`arm64`) toolchain probe report, when preflight succeeded.
    pub toolchain: Option<MacosToolchainProbe>,
    /// `RX_CPM` header provisioning report, when provisioning ran during this attempt.
    pub cpm_provision: Option<CpmProvisionReport>,
    /// Staged pinned source and patch series provenance, when source staging succeeded.
    pub provenance: Option<SourceProvenance>,
    /// Deterministic `ProductionCacheKey` computed for the macOS game build.
    pub cache_key: Option<ProductionCacheKey>,
    /// Published and verified macOS game generation directory (`generation-*`).
    pub generation: Option<PathBuf>,
    /// Generation retention pruning summary, when retention completed.
    pub retention: Option<MacosGameRetentionReport>,
    /// Post-build Metal shader warmup report, when `ShaderPrepHook` succeeded.
    pub shader_prep: Option<ShaderPrepReport>,
    /// Fine-grained [`ProductionSetupEvent`] sequence recorded across all production stages.
    pub production_events: Vec<ProductionSetupEvent>,
    /// Path-redacted terminal error summary, when the attempt failed.
    pub error_summary: Option<String>,
}

impl MacosProductionSetupReport {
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

/// macOS Apple Silicon (`arm64`) production [`SetupService`] orchestrating NUP verification/extraction,
/// macOS toolchain preflight + consent-gated `RX_CPM` provisioning, pinned source staging,
/// keyed Mach-O `arm64` `relink-game`/`librelink_game.dylib` build, post-build Metal shader
/// preparation, and C11 generation retention pruning.
#[derive(Debug)]
pub struct MacosProductionSetupService {
    config: MacosProductionSetupConfig,
    shader_hook: Box<dyn ShaderPrepHook>,
    cancel_flag: Arc<AtomicBool>,
    last_report: Option<MacosProductionSetupReport>,
}

impl MacosProductionSetupService {
    /// Creates a [`MacosProductionSetupService`] with the default [`NoopShaderPrepHook`].
    pub fn new(config: MacosProductionSetupConfig) -> Self {
        Self::with_shader_prep_hook(config, Box::new(NoopShaderPrepHook))
    }

    /// Creates a [`MacosProductionSetupService`] with a custom [`ShaderPrepHook`].
    pub fn with_shader_prep_hook(
        config: MacosProductionSetupConfig,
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
    pub fn last_report(&self) -> Option<&MacosProductionSetupReport> {
        self.last_report.as_ref()
    }

    /// Returns the verified macOS game generation directory published by the most recent completed run.
    pub fn last_generation(&self) -> Option<PathBuf> {
        self.last_report
            .as_ref()
            .filter(|r| r.outcome.generation_verified)
            .and_then(|r| r.generation.clone())
    }

    /// Runs the full macOS production setup pipeline and returns the detailed report.
    pub fn run_production_setup(
        &mut self,
        request: &SetupRequest,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<MacosProductionSetupReport, SetupServiceError> {
        let mut never = || false;
        self.run_production_setup_with_cancel(request, &mut never, on_update)
    }

    /// Runs the full macOS production setup pipeline with an explicit cancellation callback.
    pub fn run_production_setup_with_cancel(
        &mut self,
        request: &SetupRequest,
        cancelled: &mut dyn FnMut() -> bool,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<MacosProductionSetupReport, SetupServiceError> {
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
        match probe_macos_toolchain(&self.config.toolchain) {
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
    ) -> Result<MacosProductionSetupReport, SetupServiceError> {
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

        let Some(toolchain_probe) =
            self.run_toolchain_check_and_provision(request.toolchain_consent, &mut ctx)?
        else {
            return Ok(ctx.report);
        };

        let Some((provenance, staged_dir_guard)) = self.run_source_stage(&mut ctx) else {
            return Ok(ctx.report);
        };

        let Some((generation, prior_generations)) = self.run_macos_game_build(
            &accepted,
            &toolchain_probe,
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
    ) -> Result<Option<MacosToolchainProbe>, SetupServiceError> {
        let attempt = ctx.attempt;
        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::ToolchainCheck,
                SetupStage::SyntheticBuild,
                230,
                "Setup cancelled before macOS toolchain check.",
            );
            return Ok(None);
        }

        let _ = ensure_real_dir_tree(&self.config.toolchain.work_dir);
        ctx.emit_progress(
            235,
            "Toolchain",
            "Checking macOS Apple Silicon arm64 toolchain...",
        );

        match probe_macos_toolchain(&self.config.toolchain) {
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
                    let msg = format!("macOS toolchain check failed: {err}");
                    ctx.record_build_failed(
                        ProductionSetupFailure::ToolchainCheckFailed,
                        250,
                        &msg,
                    );
                    return Ok(None);
                };

                if !can_remediate_with_cpm(&err) {
                    let msg = format!("macOS toolchain check failed: {err}");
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

                match probe_macos_toolchain(&self.config.toolchain) {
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
                            "macOS toolchain remained incomplete after RX_CPM provisioning: {reprobe_err}"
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
        let seq = NEXT_MACOS_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let stage_dir = self.config.source_staging_root.join(format!(
            "macos-relink-src-attempt-{}-{}-{seq}",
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

    fn run_macos_game_build(
        &self,
        accepted: &AcceptedCopy,
        toolchain_probe: &MacosToolchainProbe,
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
                "Setup cancelled before macOS game build.",
            );
            return None;
        }

        if ensure_real_dir_tree(&self.config.output_root).is_err() {
            ctx.record_build_failed(
                ProductionSetupFailure::GameBuildFailed,
                400,
                "Failed to prepare macOS build output root.",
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

        let mut game_spec = MacosGameBuildSpec::new(
            staged_source.to_path_buf(),
            self.config.extracted_dir.clone(),
            self.config.toolchain.rx_cpm.clone(),
            python_exe,
            self.config.toolchain.search_dirs.clone(),
            provenance.series_digest.clone(),
            toolchain_probe.compiler.clone(),
            toolchain_probe.target.clone(),
        )
        .with_ffmpeg_prefix(toolchain_probe.ffmpeg_prefix.clone())
        .with_upscaling(self.config.upscaling);
        if let Some(ref sdk) = toolchain_probe.macos_sdk {
            game_spec = game_spec.with_macos_sdk(sdk.clone());
        }
        if let Some(ref key) = self.config.metal_cache_key {
            game_spec = game_spec.with_metal_cache_key(key.clone());
        }
        if !self.config.metal_compile_flags.is_empty() {
            game_spec = game_spec.with_metal_compile_flags(self.config.metal_compile_flags.clone());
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
                    "Failed to compute macOS production build cache key.",
                );
                return None;
            }
        };
        ctx.report.cache_key = Some(cache_key);

        let prior_generations = snapshot_existing_generations(&self.config.output_root);
        ctx.emit_progress(
            400,
            "Build",
            "Building macOS Apple Silicon native game and Metal renderer...",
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
            build_macos_relink_game_with_progress(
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
                    "Setup cancelled during macOS game build.",
                );
                return None;
            }
            Err(err) => {
                let msg = format!("macOS game build failed: {err}");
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
            cleanup_new_macos_generation(&self.config.output_root, &generation, &prior_generations);
            ctx.record_cancelled(
                ProductionSetupStage::VerifyPublish,
                SetupStage::SyntheticBuild,
                900,
                "Setup cancelled before macOS generation verification.",
            );
            return None;
        }

        if verify_keyed_macos_relink_game_generation(
            &generation,
            cache_key,
            accepted.accepted_digest(),
        )
        .is_err()
            || resolve_macos_game_executable(&generation).is_err()
        {
            cleanup_new_macos_generation(&self.config.output_root, &generation, &prior_generations);
            ctx.record_build_failed(
                ProductionSetupFailure::VerificationFailed,
                905,
                "Published macOS generation failed Mach-O arm64 or keyed receipt verification.",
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
            cleanup_new_macos_generation(&self.config.output_root, generation, prior_generations);
            ctx.record_cancelled(
                ProductionSetupStage::VerifyPublish,
                SetupStage::SyntheticBuild,
                905,
                "Setup cancelled before Metal shader preparation.",
            );
            return false;
        }

        ctx.emit_progress(905, "Shader prep", "Preparing Metal shader cache...");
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
                cleanup_new_macos_generation(
                    &self.config.output_root,
                    generation,
                    prior_generations,
                );
                ctx.record_cancelled(
                    ProductionSetupStage::VerifyPublish,
                    SetupStage::SyntheticBuild,
                    905,
                    "Setup cancelled during Metal shader preparation.",
                );
                false
            }
            Err(ShaderPrepError::Failed(reason)) => {
                cleanup_new_macos_generation(
                    &self.config.output_root,
                    generation,
                    prior_generations,
                );
                let msg = format!(
                    "Post-build macOS Metal shader preparation failed: {}",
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
            cleanup_new_macos_generation(&self.config.output_root, generation, prior_generations);
            ctx.record_cancelled(
                ProductionSetupStage::VerifyPublish,
                SetupStage::SyntheticBuild,
                965,
                "Setup cancelled before macOS generation retention.",
            );
            return;
        }

        ctx.emit_progress(965, "Retention", "Pruning older macOS build generations...");
        let retention_report =
            match prune_macos_relink_game_generations(&MacosGameRetentionRequest {
                output_root: &self.config.output_root,
                active: Some(generation),
                rollback_order: &self.config.rollback_generations,
                in_use: &self.config.in_use_generations,
                policy: &self.config.retention_policy,
            }) {
                Ok(ret) => ret,
                Err(_) => {
                    cleanup_new_macos_generation(
                        &self.config.output_root,
                        generation,
                        prior_generations,
                    );
                    ctx.record_build_failed(
                        ProductionSetupFailure::VerificationFailed,
                        965,
                        "macOS generation retention pruning failed.",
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
            "macOS Apple Silicon setup complete.",
        );
    }
}

impl SetupService for MacosProductionSetupService {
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
    report: MacosProductionSetupReport,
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
            report: MacosProductionSetupReport::empty(attempt),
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

fn can_remediate_with_cpm(err: &MacosToolchainError) -> bool {
    let mut saw_cpm_missing = false;
    for problem in err.problems() {
        match problem {
            MacosToolchainProblem::CppDependencyMissing(_) => saw_cpm_missing = true,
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

fn cleanup_new_macos_generation(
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
    let _ = evict_macos_relink_game_generation(output_root, generation, None);
}

fn map_build_progress_line(line: &str, current_pm: u16) -> Option<(u16, String)> {
    match parse_progress_line(line) {
        ProgressEvent::Stage { text, .. } => {
            let clean = sanitize_status_message(&text);
            let msg = if clean.is_empty() {
                "Building macOS arm64 game binary...".to_owned()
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
                "Building macOS arm64 game binary...".to_owned()
            } else {
                clean
            };
            Some((pm, msg))
        }
        ProgressEvent::Progress { fraction } => {
            let scaled = 400 + ((fraction.clamp(0.0, 1.0) * 495.0).round() as u16);
            let pm = scaled.max(current_pm).min(895);
            Some((pm, "Building macOS arm64 game binary...".to_owned()))
        }
        ProgressEvent::Done => Some((895, "Verifying macOS arm64 game output...".to_owned())),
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
