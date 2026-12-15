//! Production Linux setup service (E6, Issue #288).
//!
//! Orchestrates the full Linux setup pipeline behind [`SetupService`]:
//! 1. Copy verification & toolchain consent gate: [`accept_nup_stable_with_options`]
//!    (read-only) and [`probe_toolchain`] preflight; when provisioning is needed,
//!    fails closed with [`SetupServiceError::ToolchainConsentRequired`] before any
//!    extraction or `StageCompleted(CopyVerification)` event.
//! 2. Copy extraction: [`extract_nup`] (bridging [`CopyRefusalReason`] onto
//!    [`SetupFailure::CopyRejected`]).
//! 3. Consent-gated provisioning (when unsatisfied): [`plan_provisioning`] +
//!    [`run_provisioning`] and re-probe.
//! 4. Pinned source staging, production cache key, game build, shader warmup,
//!    and retention: [`stage_relink_source`] -> [`compute_production_cache_key`]
//!    -> [`build_relink_game`] (forwarding C2 `relink_progress` updates live) ->
//!    [`ShaderPrepHook`] -> [`prune_relink_game_generations`].

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use oot_build_probe::prepare_cpm::CpmProvisionSpec;
use oot_build_probe::provision::{
    plan_provisioning, run_provisioning, ProvisionConsent, ProvisionError, ProvisionObserver,
    ProvisionReport, ProvisionSpec, ProvisionStepKind,
};
use oot_build_probe::relink_progress::{parse_progress_line, ProgressEvent, RelinkStage};
use oot_build_probe::relink_source::{
    stage_relink_source, FileHash, PatchManifest, SourceProvenance,
};
use oot_build_probe::toolchain::{
    probe_toolchain, ToolchainFailure, ToolchainReport, ToolchainSpec,
};
use oot_build_probe::{
    build_relink_game, compute_production_cache_key, evict_relink_game_generation,
    prune_relink_game_generations, verify_keyed_relink_game_generation, BuildError, CpuBaseline,
    GameBuildSpec, GameRetentionPolicy, GameRetentionReport, GameRetentionRequest, GameSandbox,
    ProductionCacheKey, ProductionCacheKeyInputs, DEFAULT_CPU_BASELINE, RELINK_VERSION,
};
use oot_contracts::relink_invocation::RuntimeInvocation;
use oot_contracts::setup_progress::{
    AttemptId, CopyRefusalReason, ProductionSetupEvent, ProductionSetupFailure,
    ProductionSetupProgress, ProductionSetupStage, SetupEvent, SetupFailure, SetupStage,
};
use oot_contracts::{copy_refusal_message, ToolchainConsent};
use oot_copy::extract::{extract_nup, ExtractError};
use oot_copy::nup::{
    accept_nup_stable_with_options, AcceptedCopy, FileSource, NupMetadataError, RomFsByteBudget,
};

use super::setup::{
    NoopShaderPrepHook, SetupOutcome, SetupRequest, SetupService, SetupServiceError, SetupUpdate,
    ShaderPrepContext, ShaderPrepError, ShaderPrepHook, ShaderPrepReport,
};

static NEXT_STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

const DEFAULT_SHADER_PREP_TIMEOUT: Duration = Duration::from_secs(300);
const SHADER_PREP_POLL_INTERVAL: Duration = Duration::from_millis(10);
const MAX_SHADER_PREP_LINE_BYTES: usize = 8192;
const MAX_SHADER_PREP_LINES_PER_STREAM: usize = 4096;

/// Linux [`ShaderPrepHook`] that warms the shader cache by running the
/// verified `relink` binary with `--prepare-shaders`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuntimeShaderPrepHook {
    user_dir: Option<PathBuf>,
    timeout: Duration,
}

impl RuntimeShaderPrepHook {
    /// Creates a hook with the default 300-second timeout and `<generation>/cache` user dir.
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

impl Default for RuntimeShaderPrepHook {
    /// Returns a [`RuntimeShaderPrepHook`] with default timeout and `<generation>/cache` user dir.
    fn default() -> Self {
        Self::new()
    }
}

impl ShaderPrepHook for RuntimeShaderPrepHook {
    /// Warms the shader cache by running the verified `relink` binary with `--prepare-shaders`.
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
        .map_err(|e| ShaderPrepError::Failed(sanitize_status_message(&e.to_string())))?;

        let relink_exe = context.generation_dir.join("relink");
        validate_executable_file(&relink_exe).map_err(ShaderPrepError::Failed)?;

        let effective_user_dir = match &self.user_dir {
            Some(dir) => dir.clone(),
            None => context.generation_dir.join("cache"),
        };
        validate_non_symlink_dir(
            &effective_user_dir,
            false,
            "shader prep user_dir must be an absolute non-symlink directory",
        )
        .map_err(|e| ShaderPrepError::Failed(sanitize_status_message(&e.to_string())))?;
        ensure_real_dir_tree(&effective_user_dir).map_err(|_| {
            ShaderPrepError::Failed("failed to prepare shader cache directory".to_owned())
        })?;

        let invocation = RuntimeInvocation::prepare_shaders(&relink_exe, &effective_user_dir)
            .map_err(|e| ShaderPrepError::Failed(sanitize_status_message(&e.to_string())))?;

        run_shader_prep_process(&invocation, self.timeout, on_progress, cancelled)
    }
}

/// Verifies that `path` exists as a regular, non-symlink file with at least one execute bit set.
fn validate_executable_file(path: &Path) -> Result<(), String> {
    let meta = fs::symlink_metadata(path)
        .map_err(|_| "verified relink executable not found".to_owned())?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err("verified relink executable must be a regular non-symlink file".to_owned());
    }
    if meta.permissions().mode() & 0o111 == 0 {
        return Err("verified relink executable is not executable".to_owned());
    }
    Ok(())
}

const LINUX_P_PID: i32 = 1;
const LINUX_WNOHANG: i32 = 1;
const LINUX_WEXITED: i32 = 4;
const LINUX_WNOWAIT: i32 = 0x0100_0000;

/// 128-byte aligned buffer matching Linux `siginfo_t` (`__SI_MAX_SIZE = 128`).
#[repr(C, align(8))]
struct LinuxSigInfo {
    si_signo: i32,
    si_errno: i32,
    si_code: i32,
    _pad: [u8; 116],
}

struct ShaderProcessGuard {
    child: Option<Child>,
    pgid: i32,
}

impl ShaderProcessGuard {
    /// Sends `SIGKILL` to the negative process group ID when `pgid > 0`.
    fn kill_group(&self) {
        if self.pgid > 0 {
            unsafe {
                kill_pid(-self.pgid, 9);
            }
        }
    }

    /// Terminates the entire isolated process group while the leader PID is still unreaped,
    /// drains surviving group descendants via `/proc`, then reaps the leader and disarms `pgid`.
    fn terminate_and_wait(&mut self) {
        let group = self.pgid;
        if let Some(mut child) = self.child.take() {
            // Signal the entire process group BEFORE reaping `child` so `pgid` remains
            // pinned in the kernel PID table and no forked descendant survives or holds pipes open.
            self.kill_group();
            self.pgid = 0;
            let _ = child.kill();
            let _ = child.wait();
            if group > 0 {
                drain_shader_group_best_effort(group);
            }
        } else if group > 0 {
            self.kill_group();
            self.pgid = 0;
            drain_shader_group_best_effort(group);
        }
    }
}

impl Drop for ShaderProcessGuard {
    /// Ensures the child process group is killed and reaped when the guard drops.
    fn drop(&mut self) {
        self.terminate_and_wait();
    }
}

extern "C" {
    /// POSIX `kill(2)` used to signal the isolated shader preparation process group.
    #[link_name = "kill"]
    fn kill_pid(pid: i32, sig: i32) -> i32;

    /// POSIX `waitid(2)` used with `WEXITED | WNOHANG | WNOWAIT` to detect leader exit before reaping.
    fn waitid(idtype: i32, id: u32, infop: *mut LinuxSigInfo, options: i32) -> i32;
}

/// Checks via `waitid(..., WEXITED | WNOHANG | WNOWAIT)` whether child `pid` has exited without reaping it yet,
/// retrying on transient `EINTR` (`errno == 4`).
fn peek_leader_exited(pid: u32) -> io::Result<bool> {
    loop {
        let mut info = LinuxSigInfo {
            si_signo: 0,
            si_errno: 0,
            si_code: 0,
            _pad: [0; 116],
        };
        let rc = unsafe {
            waitid(
                LINUX_P_PID,
                pid,
                &mut info,
                LINUX_WEXITED | LINUX_WNOHANG | LINUX_WNOWAIT,
            )
        };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(4) {
                continue;
            }
            return Err(err);
        }
        return Ok(info.si_signo != 0);
    }
}

/// Polls `/proc/<pid>/stat` briefly until no non-zombie member of `pgid` remains, ignoring `ESRCH` (`errno == 3`).
fn drain_shader_group_best_effort(pgid: i32) {
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        let Ok(entries) = fs::read_dir("/proc") else {
            return;
        };
        let mut live = false;
        for entry in entries.take(131_072).flatten() {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|s| s.parse::<u32>().ok())
            else {
                continue;
            };
            let stat = match fs::read_to_string(format!("/proc/{pid}/stat")) {
                Ok(s) => s,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied
                    ) || e.raw_os_error() == Some(3) =>
                {
                    continue;
                }
                Err(_) => continue,
            };
            let Some((_, rest)) = stat.rsplit_once(')') else {
                continue;
            };
            let mut fields = rest.split_whitespace();
            let state = fields.next().unwrap_or_default();
            let _ppid = fields.next();
            let grp = fields.next().and_then(|v| v.parse::<i32>().ok());
            if grp == Some(pgid) && state != "Z" && state != "X" {
                live = true;
                break;
            }
        }
        if !live {
            return;
        }
        thread::sleep(Duration::from_millis(2));
    }
}

/// Spawns `cmd`, retrying up to 20 times with a 5 ms sleep on Linux `ETXTBSY` (`errno == 26`).
fn spawn_shader_command_retrying_etxtbsy(cmd: &mut Command) -> io::Result<Child> {
    let mut tries = 0usize;
    loop {
        match cmd.spawn() {
            Err(err) if err.raw_os_error() == Some(26) && tries < 20 => {
                tries += 1;
                thread::sleep(Duration::from_millis(5));
            }
            other => return other,
        }
    }
}

/// Spawns a bounded line reader forwarding up to [`MAX_SHADER_PREP_LINES_PER_STREAM`] lines
/// to `tx` and then draining remaining bytes to `io::sink()` until EOF so chatty children never hit `EPIPE`.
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
                Ok(0) => return,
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
                Err(_) => return,
            }
        }
        drop(tx);
        let _ = io::copy(&mut buf_reader, &mut io::sink());
    })
}

/// Parses one raw output line from `--prepare-shaders` into `(per_mille, sanitized_status, step_increment)`.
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

/// Spawns `invocation` in its own process group, streams sanitized progress, and enforces `timeout` and `cancelled`.
fn run_shader_prep_process(
    invocation: &RuntimeInvocation,
    timeout: Duration,
    on_progress: &mut dyn FnMut(u16, &str),
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<ShaderPrepReport, ShaderPrepError> {
    let mut cmd = Command::new(&invocation.executable);
    cmd.args(&invocation.args)
        .current_dir(&invocation.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    for key in &invocation.env_remove {
        cmd.env_remove(key);
    }
    for (key, value) in &invocation.env {
        cmd.env(key, value);
    }

    let mut child = spawn_shader_command_retrying_etxtbsy(&mut cmd)
        .map_err(|_| ShaderPrepError::Failed("failed to launch shader preparation".to_owned()))?;
    let pgid = child.id() as i32;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let mut guard = ShaderProcessGuard {
        child: Some(child),
        pgid,
    };

    let (tx, rx) = mpsc::channel::<String>();
    let out_handle = stdout.map(|s| spawn_line_reader(s, tx.clone()));
    let err_handle = stderr.map(|s| spawn_line_reader(s, tx.clone()));
    drop(tx);

    let start = Instant::now();
    let mut last_pm = 0u16;
    let mut warmed_pipelines = 0usize;

    let mut handle_line = |line: &str| {
        if let Some((pm, msg, count_inc)) = parse_shader_prep_line(line, last_pm) {
            last_pm = last_pm.max(pm);
            warmed_pipelines = warmed_pipelines.saturating_add(count_inc);
            on_progress(last_pm, &msg);
        }
    };

    let mut handles = [out_handle, err_handle];
    let join_readers = |handles: &mut [Option<thread::JoinHandle<()>>; 2]| {
        for slot in handles.iter_mut() {
            if let Some(h) = slot.take() {
                let _ = h.join();
            }
        }
    };

    let exit_status = loop {
        while let Ok(line) = rx.try_recv() {
            handle_line(&line);
        }
        if cancelled() {
            guard.terminate_and_wait();
            join_readers(&mut handles);
            return Err(ShaderPrepError::Cancelled);
        }
        if start.elapsed() >= timeout {
            guard.terminate_and_wait();
            join_readers(&mut handles);
            return Err(ShaderPrepError::Failed(
                "shader preparation timed out".to_owned(),
            ));
        }

        let child_id = guard
            .child
            .as_ref()
            .expect("child present while polling")
            .id();
        match peek_leader_exited(child_id) {
            Ok(true) => {
                // Kill any surviving forked group members while the zombie leader still pins `pgid`
                // so no descendant leaks or holds stdout/stderr open during `join_readers`.
                let group = guard.pgid;
                guard.kill_group();
                guard.pgid = 0;
                let mut child = guard.child.take().expect("child present when reaping");
                match child.wait() {
                    Ok(status) => {
                        if group > 0 {
                            drain_shader_group_best_effort(group);
                        }
                        break status;
                    }
                    Err(_) => {
                        join_readers(&mut handles);
                        return Err(ShaderPrepError::Failed(
                            "failed waiting for shader preparation process".to_owned(),
                        ));
                    }
                }
            }
            Ok(false) => {
                if let Ok(line) = rx.recv_timeout(SHADER_PREP_POLL_INTERVAL) {
                    handle_line(&line);
                }
            }
            Err(_) => {
                guard.terminate_and_wait();
                join_readers(&mut handles);
                return Err(ShaderPrepError::Failed(
                    "failed waiting for shader preparation process".to_owned(),
                ));
            }
        }
    };

    join_readers(&mut handles);
    while let Ok(line) = rx.try_recv() {
        handle_line(&line);
    }

    if !exit_status.success() {
        let detail = match exit_status.code() {
            Some(code) => format!("shader preparation exited with code {code}"),
            None => "shader preparation terminated by signal".to_owned(),
        };
        return Err(ShaderPrepError::Failed(detail));
    }

    on_progress(1000, "Shader preparation complete.");
    Ok(ShaderPrepReport {
        warmed_pipelines,
        summary: format!("Shader preparation complete ({warmed_pipelines} step updates)."),
    })
}

/// Explicit configuration for [`ProductionSetupService`].
#[derive(Clone, Debug)]
pub struct ProductionSetupConfig {
    /// Default NUP package path (overridden when [`SetupRequest::nup_path`] is `Some`).
    pub nup_path: Option<PathBuf>,
    /// Required RomFS asset paths verified against `RESTBL` during NUP acceptance.
    pub required_assets: Vec<String>,
    /// RomFS byte budget enforced during NUP acceptance.
    pub romfs_budget: RomFsByteBudget,
    /// Destination directory holding `exefs/`, `romfs/`, and `extract.manifest`.
    pub extracted_dir: PathBuf,
    /// Toolchain preflight specification (`probe_toolchain`).
    pub toolchain: ToolchainSpec,
    /// Optional provisioning specification (`plan_provisioning` + `run_provisioning`).
    pub provision: Option<ProvisionSpec>,
    /// Local git object directory (`.git` or bare repository) holding the pinned commit.
    pub git_dir: PathBuf,
    /// Pinned commit and ordered hash-verified patch series manifest.
    pub patch_manifest: PatchManifest,
    /// Directory containing patch files declared in `patch_manifest`.
    pub patch_dir: PathBuf,
    /// Parent directory under which temporary per-attempt source trees are staged.
    pub source_staging_root: PathBuf,
    /// Output root holding immutable `generation-*` game directories.
    pub output_root: PathBuf,
    /// Optional explicit Python 3 executable path for `build_relink_game`.
    /// When `None`, resolves `python3` from the probed/provisioned toolchain `search_dirs`
    /// (or uses the Flatpak SDK `python3` path under `GameSandbox::Flatpak`).
    pub game_python: Option<PathBuf>,
    /// Additional read-only directories exposed to the game build sandbox.
    pub read_only_dirs: Vec<PathBuf>,
    /// Sandbox mode for `build_relink_game`.
    pub sandbox: GameSandbox,
    /// Parallel compile jobs (`1..=64`) for `build_relink_game`.
    pub jobs: u32,
    /// Maximum runtime for `build_relink_game`.
    pub build_deadline: Duration,
    /// CPU baseline token included in `ProductionCacheKey`.
    pub cpu_baseline: CpuBaseline,
    /// Build option tokens included in `ProductionCacheKey`.
    pub build_options: Vec<String>,
    /// Retention policy enforced by `prune_relink_game_generations`.
    pub retention_policy: GameRetentionPolicy,
    /// Prior last-good rollback generations (newest first) prioritized during retention.
    pub rollback_generations: Vec<PathBuf>,
    /// Additional generations currently in use (never deleted during retention).
    pub in_use_generations: Vec<PathBuf>,
}

impl ProductionSetupConfig {
    /// Creates a configuration with safe defaults (`Direct` sandbox, 2 jobs,
    /// `DEFAULT_CPU_BASELINE`, release options, and default retention policy).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        extracted_dir: PathBuf,
        toolchain: ToolchainSpec,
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
            provision: None,
            git_dir,
            patch_manifest,
            patch_dir,
            source_staging_root,
            output_root,
            game_python: None,
            read_only_dirs: Vec::new(),
            sandbox: GameSandbox::Direct,
            jobs: 2,
            build_deadline: Duration::from_secs(3600),
            cpu_baseline: CpuBaseline::new(DEFAULT_CPU_BASELINE)
                .expect("DEFAULT_CPU_BASELINE must be valid"),
            build_options: vec![
                "RX_RELEASE=1".to_owned(),
                format!("RELINK_VERSION={RELINK_VERSION}"),
            ],
            retention_policy: GameRetentionPolicy::default(),
            rollback_generations: Vec::new(),
            in_use_generations: Vec::new(),
        }
    }
}

/// Detailed report produced by one [`ProductionSetupService`] attempt.
///
/// All diagnostic strings are redacted of host paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProductionSetupReport {
    pub outcome: SetupOutcome,
    pub accepted_digest: Option<[u8; 32]>,
    pub toolchain: Option<ToolchainReport>,
    pub provision: Option<ProvisionReport>,
    pub provenance: Option<SourceProvenance>,
    pub cache_key: Option<ProductionCacheKey>,
    pub generation: Option<PathBuf>,
    pub retention: Option<GameRetentionReport>,
    pub shader_prep: Option<ShaderPrepReport>,
    pub production_events: Vec<ProductionSetupEvent>,
    pub error_summary: Option<String>,
}

impl ProductionSetupReport {
    /// Initializes an empty, unverified report for `attempt`.
    fn empty(attempt: AttemptId) -> Self {
        Self {
            outcome: SetupOutcome {
                attempt,
                generation_verified: false,
                events: Vec::new(),
            },
            accepted_digest: None,
            toolchain: None,
            provision: None,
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

/// Linux production [`SetupService`] orchestrating NUP verification/extraction,
/// consent-gated toolchain provisioning, pinned source staging, keyed game
/// build, post-build shader preparation, and generation retention pruning.
#[derive(Debug)]
pub struct ProductionSetupService {
    config: ProductionSetupConfig,
    shader_hook: Box<dyn ShaderPrepHook>,
    cancel_flag: Arc<AtomicBool>,
    last_report: Option<ProductionSetupReport>,
}

impl ProductionSetupService {
    /// Creates a [`ProductionSetupService`] with the default [`NoopShaderPrepHook`].
    pub fn new(config: ProductionSetupConfig) -> Self {
        Self::with_shader_prep_hook(config, Box::new(NoopShaderPrepHook))
    }

    /// Creates a [`ProductionSetupService`] with a custom [`ShaderPrepHook`].
    pub fn with_shader_prep_hook(
        config: ProductionSetupConfig,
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
    pub fn last_report(&self) -> Option<&ProductionSetupReport> {
        self.last_report.as_ref()
    }

    /// Returns the verified game generation directory published by the most recent completed setup run.
    pub fn last_generation(&self) -> Option<PathBuf> {
        self.last_report
            .as_ref()
            .filter(|r| r.outcome.generation_verified)
            .and_then(|r| r.generation.clone())
    }

    /// Runs the full production setup pipeline and returns the detailed report.
    pub fn run_production_setup(
        &mut self,
        request: &SetupRequest,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<ProductionSetupReport, SetupServiceError> {
        let mut never = || false;
        self.run_production_setup_with_cancel(request, &mut never, on_update)
    }

    /// Runs the full production setup pipeline with an additional cancellation
    /// callback polled throughout copy verification, extraction, provisioning,
    /// build, and shader preparation.
    pub fn run_production_setup_with_cancel(
        &mut self,
        request: &SetupRequest,
        cancelled: &mut dyn FnMut() -> bool,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<ProductionSetupReport, SetupServiceError> {
        // Reset any stale cancellation from a prior attempt before starting.
        self.cancel_flag.store(false, Ordering::SeqCst);
        let nup_path = self.validate_config(request)?;
        let report = self.execute_pipeline(request, &nup_path, cancelled, on_update)?;
        self.cancel_flag.store(false, Ordering::SeqCst);
        self.last_report = Some(report.clone());
        Ok(report)
    }

    /// Validates all configured paths, search dirs, sandbox paths, and the patch manifest before any disk writes.
    ///
    /// Returns the resolved NUP path from `request.nup_path` or `self.config.nup_path`, or
    /// `SetupServiceError::InvalidConfig` if any path is relative, contains `..`, or traverses a symlink.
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

        validate_non_symlink_dir(
            &self.config.extracted_dir,
            false,
            "extracted_dir must be an absolute non-symlink directory without '..'",
        )?;
        validate_non_symlink_dir(
            &self.config.git_dir,
            true,
            "git_dir must be an existing absolute non-symlink directory without '..'",
        )?;
        validate_non_symlink_dir(
            &self.config.patch_dir,
            true,
            "patch_dir must be an existing absolute non-symlink directory without '..'",
        )?;
        validate_patch_manifest(&self.config.patch_manifest, &self.config.patch_dir)?;
        validate_non_symlink_dir(
            &self.config.source_staging_root,
            false,
            "source_staging_root must be an absolute non-symlink directory without '..'",
        )?;
        validate_non_symlink_dir(
            &self.config.output_root,
            false,
            "output_root must be an absolute non-symlink directory without '..'",
        )?;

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
        }
        for dir in &self.config.toolchain.pkg_config_path {
            validate_plain_absolute(
                dir,
                "toolchain.pkg_config_path entries must be absolute paths without '..'",
            )?;
        }
        if let Some(prefix) = &self.config.toolchain.ffmpeg_prefix {
            validate_plain_absolute(
                prefix,
                "toolchain.ffmpeg_prefix must be an absolute path without '..'",
            )?;
        }
        validate_non_symlink_dir(
            &self.config.toolchain.rx_cpm,
            false,
            "toolchain.rx_cpm must be an absolute non-symlink directory without '..'",
        )?;
        validate_non_symlink_dir(
            &self.config.toolchain.work_dir,
            false,
            "toolchain.work_dir must be an absolute non-symlink directory without '..'",
        )?;
        validate_no_symlink_file(
            &self.config.toolchain.cpuinfo_path,
            "toolchain.cpuinfo_path must be an absolute non-symlink path without '..'",
        )?;

        if let Some(provision) = &self.config.provision {
            validate_plain_absolute(
                &provision.flatpak,
                "provision.flatpak must be an absolute path without '..'",
            )?;
            validate_non_symlink_dir(
                &provision.home,
                false,
                "provision.home must be an absolute non-symlink directory without '..'",
            )?;
            validate_non_symlink_dir(
                &provision.data_home,
                false,
                "provision.data_home must be an absolute non-symlink directory without '..'",
            )?;
            validate_non_symlink_dir(
                &provision.venv_dir,
                false,
                "provision.venv_dir must be an absolute non-symlink directory without '..'",
            )?;
            validate_non_symlink_dir(
                &provision.log_dir,
                false,
                "provision.log_dir must be an absolute non-symlink directory without '..'",
            )?;
            if let Some(runtime_dir) = &provision.runtime_dir {
                validate_plain_absolute(
                    runtime_dir,
                    "provision.runtime_dir must be an absolute path without '..'",
                )?;
            }
            if let Some(python) = &provision.python {
                validate_plain_absolute(
                    python,
                    "provision.python must be an absolute path without '..'",
                )?;
            }
            if let Some(wheel_dir) = &provision.wheel_dir {
                validate_non_symlink_dir(
                    wheel_dir,
                    false,
                    "provision.wheel_dir must be an absolute non-symlink directory without '..'",
                )?;
            }
            for dir in &provision.tool_path {
                validate_plain_absolute(
                    dir,
                    "provision.tool_path entries must be absolute paths without '..'",
                )?;
            }
        }

        if let Some(python) = &self.config.game_python {
            validate_plain_absolute(python, "game_python must be an absolute path without '..'")?;
        }
        for dir in &self.config.read_only_dirs {
            validate_plain_absolute(
                dir,
                "read_only_dirs entries must be absolute paths without '..'",
            )?;
        }
        for path in &self.config.rollback_generations {
            validate_non_symlink_dir(
                path,
                false,
                "rollback_generations entries must be absolute non-symlink paths without '..'",
            )?;
        }
        for path in &self.config.in_use_generations {
            validate_non_symlink_dir(
                path,
                false,
                "in_use_generations entries must be absolute non-symlink paths without '..'",
            )?;
        }
        if let GameSandbox::Flatpak {
            flatpak,
            home,
            data_home,
            runtime_dir,
            ..
        } = &self.config.sandbox
        {
            validate_plain_absolute(
                flatpak,
                "sandbox.flatpak must be an absolute path without '..'",
            )?;
            validate_non_symlink_dir(
                home,
                false,
                "sandbox.home must be an absolute non-symlink directory without '..'",
            )?;
            validate_non_symlink_dir(
                data_home,
                false,
                "sandbox.data_home must be an absolute non-symlink directory without '..'",
            )?;
            validate_plain_absolute(
                runtime_dir,
                "sandbox.runtime_dir must be an absolute path without '..'",
            )?;
        }

        Ok(nup_path.to_path_buf())
    }

    /// Executes the 7-stage production setup pipeline sequentially, aborting cleanly on cancellation or failure.
    fn execute_pipeline(
        &mut self,
        request: &SetupRequest,
        nup_path: &Path,
        cancelled: &mut dyn FnMut() -> bool,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<ProductionSetupReport, SetupServiceError> {
        let attempt = request.attempt;
        let mut ctx = PipelineCtx::new(
            attempt,
            request.cancelled,
            Arc::clone(&self.cancel_flag),
            cancelled,
            on_update,
        );

        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::CopyVerify,
                SetupStage::CopyVerification,
                0,
                "Setup cancelled during copy verification.",
            );
            return Ok(ctx.report);
        }

        // 1. Read-only NUP acceptance (zero disk mutation).
        let Some((mut source, accepted)) = self.run_copy_verify(nup_path, &mut ctx) else {
            return Ok(ctx.report);
        };

        // 2. Toolchain preflight & consent gate BEFORE extracting to disk or
        // emitting SetupEvent::StageCompleted(CopyVerification).
        let Some(pre_probe) = self.preflight_toolchain_before_extract(
            request.toolchain_consent,
            &accepted,
            &mut ctx,
        )?
        else {
            return Ok(ctx.report);
        };

        // 3. Extract verified copy and emit CopyVerification completion.
        if !self.run_copy_extract(&accepted, &mut source, &mut ctx) {
            return Ok(ctx.report);
        }

        // 4. Provision toolchain if preflight failed (with Granted consent) and re-probe.
        let Some((effective_toolchain, toolchain_report, extra_ro_dirs)) =
            self.finish_toolchain_stage(pre_probe, &mut ctx)
        else {
            return Ok(ctx.report);
        };

        // 5. Stage source -> compute cache key -> build_relink_game -> verify.
        let Some((generation, prior_generations)) = self.run_source_and_build_stage(
            &accepted,
            &effective_toolchain,
            &toolchain_report,
            extra_ro_dirs,
            &mut ctx,
        ) else {
            return Ok(ctx.report);
        };

        // 6. Post-build ShaderPrepHook BEFORE pruning prior rollback generations.
        if !self.run_shader_prep_stage(&generation, &prior_generations, &mut ctx) {
            return Ok(ctx.report);
        }

        // 7. Prune older generations and publish final verified Ready state.
        self.run_retention_and_complete(&generation, &prior_generations, &mut ctx);
        Ok(ctx.report)
    }

    /// Opens and verifies the NUP package read-only without mutating disk, mapping errors to copy refusals or cancellation.
    fn run_copy_verify(
        &self,
        nup_path: &Path,
        ctx: &mut PipelineCtx<'_>,
    ) -> Option<(FileSource, AcceptedCopy)> {
        let attempt = ctx.attempt;
        ctx.emit_progress(10, "Copy verification", "Verifying game copy...");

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

        let req_assets: Vec<&str> = self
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
                let pm = 10 + ((prog.files_verified.min(total) * 115) / total) as u16;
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
            // Enforce asset presence and RomFS byte budget while streaming progress/cancellation callbacks.
            accept_nup_stable_with_options(
                &mut source,
                &req_assets,
                self.config.romfs_budget,
                &mut on_romfs,
                &ctx.cancel_flag,
            )
        };
        let accepted = match accepted {
            Ok(accepted) => accepted,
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
        Some((source, accepted))
    }

    /// Runs read-only toolchain preflight before extraction so missing consent fails closed with zero disk writes.
    fn preflight_toolchain_before_extract(
        &self,
        consent: ToolchainConsent,
        _accepted: &AcceptedCopy,
        ctx: &mut PipelineCtx<'_>,
    ) -> Result<Option<Result<ToolchainReport, ToolchainFailure>>, SetupServiceError> {
        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::CopyExtract,
                SetupStage::CopyVerification,
                125,
                "Setup cancelled before toolchain preflight.",
            );
            return Ok(None);
        }

        let probe_res = probe_toolchain(&self.config.toolchain);
        if probe_res.is_err()
            && self.config.provision.is_some()
            && consent != ToolchainConsent::Granted
        {
            // Fail closed BEFORE extracting files or emitting StageCompleted(CopyVerification).
            return Err(SetupServiceError::ToolchainConsentRequired);
        }
        Ok(Some(probe_res))
    }

    /// Extracts the verified NUP into `extracted_dir` and emits `SetupStage::CopyVerification` completion.
    fn run_copy_extract(
        &self,
        accepted: &AcceptedCopy,
        source: &mut FileSource,
        ctx: &mut PipelineCtx<'_>,
    ) -> bool {
        let attempt = ctx.attempt;
        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::CopyExtract,
                SetupStage::CopyVerification,
                125,
                "Setup cancelled before copy extraction.",
            );
            return false;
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
                return false;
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
                let pm = 125 + ((prog.files_completed.min(total) * 125) / total) as u16;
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
            // Extract into a symlink-free directory tree while forwarding per-file progress and cancellation.
            extract_nup(
                accepted,
                source,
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
            return false;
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
            250,
            "Toolchain",
            "Copy verified and extracted; checking build toolchain...",
        );
        true
    }

    /// Completes toolchain verification or runs consent-gated provisioning and re-probes the effective toolchain.
    fn finish_toolchain_stage(
        &self,
        pre_probe: Result<ToolchainReport, ToolchainFailure>,
        ctx: &mut PipelineCtx<'_>,
    ) -> Option<(ToolchainSpec, ToolchainReport, Vec<PathBuf>)> {
        let attempt = ctx.attempt;
        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::ToolchainCheck,
                SetupStage::SyntheticBuild,
                250,
                "Setup cancelled before toolchain provisioning.",
            );
            return None;
        }

        let mut effective_toolchain = self.config.toolchain.clone();
        let mut extra_ro_dirs = self.config.read_only_dirs.clone();

        let toolchain_report = match pre_probe {
            Ok(tc_report) => {
                ctx.record_prod(ProductionSetupEvent::StageCompleted {
                    attempt,
                    stage: ProductionSetupStage::ToolchainCheck,
                });
                ctx.record_prod(ProductionSetupEvent::StageSkipped {
                    attempt,
                    stage: ProductionSetupStage::ToolchainProvision,
                });
                ctx.emit_progress(350, "Toolchain", "Build toolchain verified.");
                tc_report
            }
            Err(failure) => {
                let Some(raw_provision_spec) = &self.config.provision else {
                    ctx.record_build_failed(
                        ProductionSetupFailure::ToolchainCheckFailed,
                        260,
                        &redacted_toolchain_failure(&failure),
                    );
                    return None;
                };
                let mut effective_provision = raw_provision_spec.clone();
                if effective_provision.cpm.is_none() {
                    effective_provision.cpm =
                        Some(CpmProvisionSpec::new(self.config.toolchain.rx_cpm.clone()));
                }
                let provision_spec = &effective_provision;

                ctx.record_prod(ProductionSetupEvent::StageCompleted {
                    attempt,
                    stage: ProductionSetupStage::ToolchainCheck,
                });

                ctx.emit_progress(270, "Provisioning", "Planning toolchain provisioning...");

                let probe_err: Result<ToolchainReport, ToolchainFailure> = Err(failure);
                let plan = match plan_provisioning(provision_spec, Some(&probe_err)) {
                    Ok(plan) => plan,
                    Err(err) => {
                        ctx.record_build_failed(
                            ProductionSetupFailure::ToolchainProvisionFailed,
                            270,
                            &redacted_provision_error(&err),
                        );
                        return None;
                    }
                };

                let (tx, rx) = mpsc::channel::<ProvisionStepKind>();
                let observer: ProvisionObserver = Arc::new(move |step, _line| {
                    let _ = tx.send(step);
                });
                let mut seen_steps = BTreeSet::new();
                let prov_res = {
                    let on_update = &mut *ctx.on_update;
                    let cancelled_cb = &mut *ctx.cancelled_cb;
                    let request_cancelled = ctx.request_cancelled;
                    let cancel_flag = &ctx.cancel_flag;
                    let mut drain_provision = || {
                        while let Ok(step) = rx.try_recv() {
                            if seen_steps.insert(step) {
                                let (pm, msg) = provision_step_progress(step);
                                on_update(SetupUpdate {
                                    event: None,
                                    progress_per_mille: pm,
                                    stage_label: "Provisioning",
                                    status_message: msg.to_owned(),
                                });
                            }
                        }
                        request_cancelled || cancel_flag.load(Ordering::Relaxed) || cancelled_cb()
                    };
                    // Run Flatpak/venv provisioning with explicit consent while draining step updates into `on_update`.
                    run_provisioning(
                        provision_spec,
                        &plan,
                        ProvisionConsent::Granted,
                        Some(observer),
                        &mut drain_provision,
                    )
                };

                let prov_report = match prov_res {
                    Ok(rep) => rep,
                    Err(ProvisionError::Cancelled { .. }) => {
                        ctx.record_cancelled(
                            ProductionSetupStage::ToolchainProvision,
                            SetupStage::SyntheticBuild,
                            290,
                            "Setup cancelled during toolchain provisioning.",
                        );
                        return None;
                    }
                    Err(err) => {
                        ctx.record_build_failed(
                            ProductionSetupFailure::ToolchainProvisionFailed,
                            290,
                            &redacted_provision_error(&err),
                        );
                        return None;
                    }
                };

                if is_real_dir(&prov_report.venv_bin)
                    && !effective_toolchain
                        .search_dirs
                        .contains(&prov_report.venv_bin)
                {
                    effective_toolchain.prepend_search_dir(prov_report.venv_bin.clone());
                }
                if is_real_dir(&prov_report.venv_dir)
                    && !extra_ro_dirs.contains(&prov_report.venv_dir)
                {
                    extra_ro_dirs.push(prov_report.venv_dir.clone());
                }
                if let Some(fp_dirs) = ToolchainSpec::try_flatpak_user_dirs(
                    &provision_spec.data_home,
                    &provision_spec.arch,
                    &provision_spec.branch,
                ) {
                    for dir in fp_dirs {
                        if is_real_dir(&dir) && !effective_toolchain.search_dirs.contains(&dir) {
                            effective_toolchain.search_dirs.push(dir);
                        }
                    }
                }
                ctx.report.provision = Some(prov_report);

                ctx.emit_progress(340, "Toolchain", "Re-verifying provisioned toolchain...");

                match probe_toolchain(&effective_toolchain) {
                    Ok(tc_report) => {
                        ctx.record_prod(ProductionSetupEvent::StageCompleted {
                            attempt,
                            stage: ProductionSetupStage::ToolchainProvision,
                        });
                        ctx.emit_progress(350, "Toolchain", "Toolchain provisioned and verified.");
                        tc_report
                    }
                    Err(reprobe_err) => {
                        ctx.record_build_failed(
                            ProductionSetupFailure::ToolchainProvisionFailed,
                            340,
                            &redacted_toolchain_failure(&reprobe_err),
                        );
                        return None;
                    }
                }
            }
        };

        ctx.report.toolchain = Some(toolchain_report.clone());
        Some((effective_toolchain, toolchain_report, extra_ro_dirs))
    }

    /// Constructs the `GameBuildSpec` for `build_relink_game`, preserving in-sandbox paths under Flatpak.
    fn build_game_spec(
        &self,
        staged_source_dir: PathBuf,
        effective_toolchain: &ToolchainSpec,
        toolchain_report: &ToolchainReport,
        provenance: &SourceProvenance,
        extra_ro_dirs: Vec<PathBuf>,
        python: PathBuf,
    ) -> GameBuildSpec {
        let mut game_spec = GameBuildSpec::new(
            staged_source_dir,
            self.config.extracted_dir.clone(),
            effective_toolchain.rx_cpm.clone(),
            python,
            self.config.sandbox.clone(),
            provenance.series_digest.clone(),
            toolchain_report.compiler.clone(),
            toolchain_report.target.clone(),
        );
        // Only apply host toolchain paths for Direct sandboxes. Under
        // GameSandbox::Flatpak, preserve GameBuildSpec::new's in-sandbox
        // DEFAULT_SDK_PATH and empty pkg_config_path.
        if matches!(self.config.sandbox, GameSandbox::Direct) {
            game_spec.tool_path = effective_toolchain.search_dirs.clone();
            game_spec.pkg_config_path = effective_toolchain.pkg_config_path.clone();
        }
        game_spec.read_only_dirs = extra_ro_dirs;
        game_spec.jobs = self.config.jobs;
        game_spec.deadline = self.config.build_deadline;
        game_spec.relink_pin = provenance.pin.clone();
        game_spec.cpu_baseline = self.config.cpu_baseline.clone();
        game_spec.build_options = self.config.build_options.clone();
        game_spec
    }

    /// Stages pinned source, computes the production cache key, builds and key-verifies the game generation.
    ///
    /// Returns `(generation_dir, prior_generations)` on success, cleaning up any newly created directory on failure.
    fn run_source_and_build_stage(
        &self,
        accepted: &AcceptedCopy,
        effective_toolchain: &ToolchainSpec,
        toolchain_report: &ToolchainReport,
        extra_ro_dirs: Vec<PathBuf>,
        ctx: &mut PipelineCtx<'_>,
    ) -> Option<(PathBuf, BTreeSet<String>)> {
        let attempt = ctx.attempt;
        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::SourceStage,
                SetupStage::SyntheticBuild,
                350,
                "Setup cancelled before source staging.",
            );
            return None;
        }

        if ensure_real_dir_tree(&self.config.source_staging_root).is_err() {
            ctx.record_build_failed(
                ProductionSetupFailure::SourceStageFailed,
                355,
                "Failed to prepare source staging directory.",
            );
            return None;
        }

        ctx.emit_progress(360, "Source staging", "Staging pinned recompiler source...");

        let seq = NEXT_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let staged_source_dir = self.config.source_staging_root.join(format!(
            "source-attempt-{}-{}-{seq}",
            attempt.get(),
            std::process::id()
        ));
        // Guard ensures the per-attempt staging tree is removed when leaving this scope.
        let _source_guard = StagingDirGuard(staged_source_dir.clone());

        // Materialize the pinned commit + verified patch series into an isolated staging directory.
        let provenance = match stage_relink_source(
            &self.config.git_dir,
            &self.config.patch_manifest,
            &self.config.patch_dir,
            &staged_source_dir,
        ) {
            Ok(prov) => prov,
            Err(_) => {
                ctx.record_build_failed(
                    ProductionSetupFailure::SourceStageFailed,
                    360,
                    "Failed to stage and verify recompiler source.",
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

        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::GameBuild,
                SetupStage::SyntheticBuild,
                400,
                "Setup cancelled before game build.",
            );
            return None;
        }

        let option_refs: Vec<&str> = self
            .config
            .build_options
            .iter()
            .map(String::as_str)
            .collect();
        let cache_key = match compute_production_cache_key(&ProductionCacheKeyInputs {
            accepted_copy_digest: accepted.accepted_digest(),
            relink_pin: &provenance.pin,
            patch_series_digest: &provenance.series_digest,
            compiler: &toolchain_report.compiler,
            target: &toolchain_report.target,
            cpu_baseline: &self.config.cpu_baseline,
            build_options: &option_refs,
        }) {
            Ok(key) => key,
            Err(_) => {
                ctx.record_build_failed(
                    ProductionSetupFailure::GameBuildFailed,
                    400,
                    "Invalid build cache key inputs.",
                );
                return None;
            }
        };
        ctx.report.cache_key = Some(cache_key);

        let python = match self.config.game_python.clone() {
            Some(path) => path,
            None => match resolve_python_in_search_dirs(&effective_toolchain.search_dirs) {
                Some(path) => path,
                None if matches!(self.config.sandbox, GameSandbox::Flatpak { .. }) => {
                    PathBuf::from("/usr/bin/python3")
                }
                None => {
                    ctx.record_build_failed(
                        ProductionSetupFailure::GameBuildFailed,
                        400,
                        "Python executable not found in verified toolchain.",
                    );
                    return None;
                }
            },
        };

        let game_spec = self.build_game_spec(
            staged_source_dir,
            effective_toolchain,
            toolchain_report,
            &provenance,
            extra_ro_dirs,
            python,
        );

        let prior_generations = snapshot_generation_names(&self.config.output_root);

        ctx.emit_progress(400, "Build", "Building verified game runtime...");

        let mut progress_tracker = BuildProgressTracker::new();
        let build_result = {
            let on_update = &mut *ctx.on_update;
            let cancelled_cb = &mut *ctx.cancelled_cb;
            let request_cancelled = ctx.request_cancelled;
            let cancel_flag = &ctx.cancel_flag;
            // Build into a fresh generation directory under `output_root`, mapping live relink progress.
            build_relink_game(
                &game_spec,
                accepted,
                &self.config.output_root,
                |progress_event| {
                    if let Some((pm, stage_label, msg)) = progress_tracker.map(&progress_event) {
                        on_update(SetupUpdate {
                            event: None,
                            progress_per_mille: pm,
                            stage_label,
                            status_message: msg,
                        });
                    }
                },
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
                    "Setup cancelled during game build.",
                );
                return None;
            }
            Err(_) => {
                ctx.record_build_failed(
                    ProductionSetupFailure::GameBuildFailed,
                    progress_tracker.last_pm,
                    "Game build failed; any prior verified generation was preserved.",
                );
                return None;
            }
        };
        ctx.record_prod(ProductionSetupEvent::StageCompleted {
            attempt,
            stage: ProductionSetupStage::GameBuild,
        });

        if ctx.is_cancelled() {
            cleanup_new_generation(&self.config.output_root, &generation, &prior_generations);
            ctx.record_cancelled(
                ProductionSetupStage::VerifyPublish,
                SetupStage::SyntheticBuild,
                900,
                "Setup cancelled before generation verification.",
            );
            return None;
        }

        if verify_keyed_relink_game_generation(&generation, cache_key, accepted.accepted_digest())
            .is_err()
        {
            cleanup_new_generation(&self.config.output_root, &generation, &prior_generations);
            ctx.record_build_failed(
                ProductionSetupFailure::VerificationFailed,
                905,
                "Published generation failed key verification.",
            );
            return None;
        }

        Some((generation, prior_generations))
    }

    /// Runs the pluggable `ShaderPrepHook` on the verified generation before older generations are pruned.
    fn run_shader_prep_stage(
        &mut self,
        generation: &Path,
        prior_generations: &BTreeSet<String>,
        ctx: &mut PipelineCtx<'_>,
    ) -> bool {
        if ctx.is_cancelled() {
            cleanup_new_generation(&self.config.output_root, generation, prior_generations);
            ctx.record_cancelled(
                ProductionSetupStage::VerifyPublish,
                SetupStage::SyntheticBuild,
                905,
                "Setup cancelled before shader preparation.",
            );
            return false;
        }

        ctx.emit_progress(905, "Shader prep", "Preparing shader cache...");

        let attempt = ctx.attempt;
        let shader_ctx = ShaderPrepContext {
            attempt,
            generation_dir: generation.to_path_buf(),
        };
        let hook_res = {
            let on_update = &mut *ctx.on_update;
            let cancelled_cb = &mut *ctx.cancelled_cb;
            let request_cancelled = ctx.request_cancelled;
            let cancel_flag = &ctx.cancel_flag;
            // Scale hook progress [0..1000] into the [905..960] overall pipeline window.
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

        let shader_report = match hook_res {
            Ok(rep) => rep,
            Err(ShaderPrepError::Cancelled) => {
                cleanup_new_generation(&self.config.output_root, generation, prior_generations);
                ctx.record_cancelled(
                    ProductionSetupStage::VerifyPublish,
                    SetupStage::SyntheticBuild,
                    905,
                    "Setup cancelled during shader preparation.",
                );
                return false;
            }
            Err(ShaderPrepError::Failed(_)) => {
                cleanup_new_generation(&self.config.output_root, generation, prior_generations);
                ctx.record_build_failed(
                    ProductionSetupFailure::VerificationFailed,
                    905,
                    "Post-build shader preparation failed.",
                );
                return false;
            }
        };

        ctx.report.shader_prep = Some(shader_report);
        true
    }

    /// Prunes older build generations according to the retention policy and marks the attempt `Ready`.
    fn run_retention_and_complete(
        &self,
        generation: &Path,
        prior_generations: &BTreeSet<String>,
        ctx: &mut PipelineCtx<'_>,
    ) {
        let attempt = ctx.attempt;
        if ctx.is_cancelled() {
            cleanup_new_generation(&self.config.output_root, generation, prior_generations);
            ctx.record_cancelled(
                ProductionSetupStage::VerifyPublish,
                SetupStage::SyntheticBuild,
                965,
                "Setup cancelled before generation retention.",
            );
            return;
        }

        ctx.emit_progress(965, "Retention", "Pruning older build generations...");

        // Prune excess generations while keeping active, in-use, and newest rollback generations intact.
        let retention_report = match prune_relink_game_generations(&GameRetentionRequest {
            output_root: &self.config.output_root,
            active: Some(generation),
            rollback_order: &self.config.rollback_generations,
            in_use: &self.config.in_use_generations,
            policy: &self.config.retention_policy,
        }) {
            Ok(ret) => ret,
            Err(_) => {
                cleanup_new_generation(&self.config.output_root, generation, prior_generations);
                ctx.record_build_failed(
                    ProductionSetupFailure::VerificationFailed,
                    965,
                    "Generation retention pruning failed.",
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
            "Setup complete.",
        );
    }
}

struct PipelineCtx<'a> {
    attempt: AttemptId,
    request_cancelled: bool,
    cancel_flag: Arc<AtomicBool>,
    cancelled_cb: &'a mut dyn FnMut() -> bool,
    on_update: &'a mut dyn FnMut(SetupUpdate),
    prod_progress: ProductionSetupProgress,
    report: ProductionSetupReport,
}

impl<'a> PipelineCtx<'a> {
    /// Initializes pipeline tracking state, advancing `ProductionSetupProgress` to match `attempt`.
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
            report: ProductionSetupReport::empty(attempt),
        }
    }

    /// Returns `true` if cancellation was requested via the request, atomic flag, or callback.
    fn is_cancelled(&mut self) -> bool {
        self.request_cancelled || self.cancel_flag.load(Ordering::Relaxed) || (self.cancelled_cb)()
    }

    /// Applies and records an internal `ProductionSetupEvent` in the detailed report.
    fn record_prod(&mut self, ev: ProductionSetupEvent) {
        self.prod_progress.apply(ev);
        self.report.production_events.push(ev);
    }

    /// Emits a sanitized non-terminal progress update to the caller's `on_update` callback.
    fn emit_progress(&mut self, progress_per_mille: u16, stage_label: &'static str, msg: &str) {
        (self.on_update)(SetupUpdate {
            event: None,
            progress_per_mille,
            stage_label,
            status_message: sanitize_status_message(msg),
        });
    }

    /// Appends a `SetupEvent` to the outcome and emits a sanitized `SetupUpdate` to `on_update`.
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

    /// Records a cancellation event in both production and launcher setup progress streams.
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

    /// Records a copy-rejection or extraction failure mapped onto `CopyRefusalReason`.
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

    /// Records a sanitized build/toolchain failure and emits `SetupFailure::BuildFailed`.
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

impl SetupService for ProductionSetupService {
    /// Adapts `run_production_setup` to the trait's `SetupOutcome` return type.
    fn run_setup(
        &mut self,
        request: &SetupRequest,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<SetupOutcome, SetupServiceError> {
        let report = self.run_production_setup(request, on_update)?;
        Ok(report.outcome)
    }
}

struct StagingDirGuard(PathBuf);

impl Drop for StagingDirGuard {
    /// Best-effort removes the per-attempt staged source directory on scope exit.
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
    /// Starts tracking build progress at the base `400` per-mille mark of `RelinkStage::Read`.
    fn new() -> Self {
        Self {
            last_pm: 400,
            substage: RelinkStage::Read,
            saw_step: false,
        }
    }

    /// Returns the `[start, end, label]` per-mille window reserved for `stage`.
    fn substage_range(stage: RelinkStage) -> (u16, u16, &'static str) {
        match stage {
            RelinkStage::Read => (400, 500, "Build (read)"),
            RelinkStage::Lift => (500, 650, "Build (lift)"),
            RelinkStage::Compile => (650, 850, "Build (compile)"),
            RelinkStage::Finish => (850, 900, "Build (finish)"),
        }
    }

    /// Maps a `ProgressEvent` into a monotonic `(per_mille, stage_label, sanitized_message)` update.
    fn map(&mut self, event: &ProgressEvent) -> Option<(u16, &'static str, String)> {
        match event {
            ProgressEvent::Stage { stage, text } => {
                self.substage = *stage;
                let (base, _, label) = Self::substage_range(*stage);
                self.last_pm = self.last_pm.max(base);
                let msg = sanitize_status_message(text);
                let msg = if msg.is_empty() {
                    "Building game runtime...".to_owned()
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
                Some((self.last_pm, label, "Building game runtime...".to_owned()))
            }
            ProgressEvent::Step { fraction, text } => {
                self.saw_step = true;
                let candidate = 400 + (fraction.clamp(0.0, 1.0) * 500.0).round() as u16;
                self.last_pm = self.last_pm.max(candidate).min(900);
                let msg = sanitize_status_message(text);
                let msg = if msg.is_empty() {
                    "Building game runtime...".to_owned()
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
                Some((900, "Build", "Game build artifacts produced.".to_owned()))
            }
            ProgressEvent::Times { .. } | ProgressEvent::Log { .. } => None,
        }
    }
}

/// Captures existing `generation-*` directory names in `output_root` prior to building.
fn snapshot_generation_names(output_root: &Path) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let Ok(entries) = fs::read_dir(output_root) else {
        return names;
    };
    for entry in entries.flatten() {
        if let Some(name) = entry.file_name().to_str() {
            if name.starts_with("generation-") {
                names.insert(name.to_owned());
            }
        }
    }
    names
}

/// Evicts `generation` if it was newly created during this attempt rather than present in `prior_generations`.
fn cleanup_new_generation(
    output_root: &Path,
    generation: &Path,
    prior_generations: &BTreeSet<String>,
) {
    let Some(name) = generation.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    if !prior_generations.contains(name) {
        let _ = evict_relink_game_generation(output_root, generation, None);
    }
}

/// Redacts any status string containing path separators, `~`, NUL/CR/LF bytes, or drive prefixes.
fn sanitize_status_message(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let has_forbidden = trimmed
        .chars()
        .any(|c| matches!(c, '/' | '\\' | '~' | '\0' | '\r' | '\n'));
    if has_forbidden {
        return "<redacted>".to_owned();
    }
    let has_drive = trimmed.split_whitespace().any(|word| {
        let b = word.as_bytes();
        b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
    });
    if has_drive {
        return "<redacted>".to_owned();
    }
    trimmed.to_owned()
}

/// Maps a `ProvisionStepKind` to its pipeline per-mille progress and status label.
fn provision_step_progress(step: ProvisionStepKind) -> (u16, &'static str) {
    match step {
        ProvisionStepKind::InstallFlatpakSdk => (280, "Installing Flatpak SDK runtime..."),
        ProvisionStepKind::InstallFlatpakLlvmExtension => {
            (300, "Installing Flatpak LLVM toolchain extension...")
        }
        ProvisionStepKind::CreatePythonVenv => (320, "Creating isolated Python environment..."),
        ProvisionStepKind::InstallPythonPackages => {
            (335, "Installing required Python build modules...")
        }
        ProvisionStepKind::PrepareCpmHeaders => {
            (338, "Preparing pinned Vulkan and SPIR-V headers...")
        }
    }
}

/// Formats a `ToolchainFailure` with path-bearing details redacted.
fn redacted_toolchain_failure(failure: &ToolchainFailure) -> String {
    sanitize_status_message(&failure.to_string())
}

/// Formats a `ProvisionError` as a generic, path-free diagnostic message.
fn redacted_provision_error(err: &ProvisionError) -> String {
    match err {
        ProvisionError::ConsentRequired => {
            "Explicit toolchain consent is required before provisioning.".to_owned()
        }
        ProvisionError::InvalidSpec(_) => {
            "Invalid toolchain provisioning configuration.".to_owned()
        }
        ProvisionError::UnsafePath(_) => "Unsafe toolchain provisioning path rejected.".to_owned(),
        ProvisionError::Cancelled { .. } => "Toolchain provisioning cancelled.".to_owned(),
        ProvisionError::Timeout { step } => format!("Provisioning step {step:?} timed out."),
        ProvisionError::StepFailed { step, status, .. } => {
            format!("Provisioning step {step:?} failed ({status:?}).")
        }
        ProvisionError::Launch { step, .. } => {
            format!("Failed to launch provisioning step {step:?}.")
        }
        ProvisionError::Drain { step, .. } => {
            format!("Failed to drain provisioning step {step:?}.")
        }
        ProvisionError::Diagnostics { step, .. } => {
            format!("Failed to read diagnostics for provisioning step {step:?}.")
        }
        ProvisionError::Io(_) => "Toolchain provisioning I/O error.".to_owned(),
    }
}

/// Maps an `ExtractError` from NUP extraction to the launcher's `CopyRefusalReason`.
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

/// Maps a filesystem `io::Error` encountered during extraction setup to a `CopyRefusalReason`.
fn map_io_refusal(err: &io::Error) -> CopyRefusalReason {
    match err.kind() {
        io::ErrorKind::NotFound => CopyRefusalReason::Incomplete,
        _ => CopyRefusalReason::FileChanged,
    }
}

/// Returns `true` when `path` exists as a real non-symlink directory.
fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_dir())
}

/// Finds an executable `python3` binary across `search_dirs`, requiring non-symlink parent directories.
fn resolve_python_in_search_dirs(search_dirs: &[PathBuf]) -> Option<PathBuf> {
    search_dirs
        .iter()
        .map(|dir| dir.join("python3"))
        .find(|candidate| {
            // Symlinked `python3` leaves are standard for `python3 -m venv` and
            // system/Flatpak installations; follow the leaf via `metadata()` while
            // rejecting symlinked directory components on `parent()`.
            let parent_ok = candidate.parent().is_some_and(|dir| {
                fs::symlink_metadata(dir).is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
            });
            parent_ok
                && fs::metadata(candidate)
                    .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

/// Returns `true` when `value` has exact length `len` and consists solely of lowercase hex digits.
fn is_lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Returns `true` when `name` is a plain relative patch filename without separators or leading dots.
fn is_safe_patch_filename(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && !name.contains(['/', '\\', '\0', '\n', '\r'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Returns `true` when `path` is a clean relative POSIX path without `.`, `..`, drives, or NUL/CR/LF bytes.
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

/// Validates that all `FileHash` entries have safe relative paths and 64-char lowercase SHA-256 digests.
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

/// Validates the pinned commit SHA, patch filenames/digests, non-symlink patch files, and file hashes.
fn validate_patch_manifest(
    manifest: &PatchManifest,
    patch_dir: &Path,
) -> Result<(), SetupServiceError> {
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
                "patch_manifest patch hash must be 64 lowercase hex digits",
            ));
        }
        let patch_path = patch_dir.join(&patch.name);
        match fs::symlink_metadata(&patch_path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    return Err(SetupServiceError::InvalidConfig(
                        "patch file must be a regular non-symlink file",
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(_) => {
                return Err(SetupServiceError::InvalidConfig(
                    "patch file metadata check failed",
                ));
            }
        }
        validate_file_hashes(&patch.before)?;
        validate_file_hashes(&patch.after)?;
    }
    Ok(())
}

/// Ensures `path` is non-empty, absolute, free of NUL/CR/LF bytes, and free of `..` components.
fn validate_plain_absolute(path: &Path, reason: &'static str) -> Result<(), SetupServiceError> {
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return Err(SetupServiceError::InvalidConfig(reason));
    }
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.contains(&0) || bytes.contains(&b'\n') || bytes.contains(&b'\r') {
        return Err(SetupServiceError::InvalidConfig(reason));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(SetupServiceError::InvalidConfig(reason));
    }
    Ok(())
}

/// Walks every existing component of `path` and rejects symlinks or non-directory ancestors.
fn validate_no_symlink_ancestors(
    path: &Path,
    reason: &'static str,
) -> Result<(), SetupServiceError> {
    let mut cursor = PathBuf::new();
    for component in path.components() {
        cursor.push(component.as_os_str());
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(SetupServiceError::InvalidConfig(reason));
                }
                if cursor != path && !meta.file_type().is_dir() {
                    return Err(SetupServiceError::InvalidConfig(reason));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(_) => return Err(SetupServiceError::InvalidConfig(reason)),
        }
    }
    Ok(())
}

/// Validates that `path` is plain-absolute, has no symlinked ancestors, and if present is a regular non-symlink file.
fn validate_no_symlink_file(path: &Path, reason: &'static str) -> Result<(), SetupServiceError> {
    validate_plain_absolute(path, reason)?;
    validate_no_symlink_ancestors(path, reason)?;
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return Err(SetupServiceError::InvalidConfig(reason));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(SetupServiceError::InvalidConfig(reason)),
    }
}

/// Validates that `path` is plain-absolute, has no symlinked ancestors, and is a real directory (if `must_exist` or present).
fn validate_non_symlink_dir(
    path: &Path,
    must_exist: bool,
    reason: &'static str,
) -> Result<(), SetupServiceError> {
    validate_plain_absolute(path, reason)?;
    validate_no_symlink_ancestors(path, reason)?;
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(SetupServiceError::InvalidConfig(reason));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound && !must_exist => Ok(()),
        Err(_) => Err(SetupServiceError::InvalidConfig(reason)),
    }
}

/// Creates `dir` component-by-component if missing, refusing any symlink or non-directory component.
fn ensure_real_dir_tree(dir: &Path) -> io::Result<()> {
    let mut cursor = PathBuf::new();
    for component in dir.components() {
        cursor.push(component.as_os_str());
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "directory component is not a real directory",
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&cursor)?;
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use oot_build_probe::{CompilerIdentity, TargetTriple, DEFAULT_SDK_PATH};

    #[test]
    fn flatpak_sandbox_preserves_in_sandbox_sdk_paths() {
        let root = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir())
            .join("oot-flatpak-spec-unit");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();

        let host_bin = root.join("host-bin");
        let host_pkg = root.join("host-pkg");
        let cpm = root.join("cpm");
        let git_dir = root.join("git");
        let patch_dir = root.join("patches");
        fs::create_dir_all(&host_bin).unwrap();
        fs::create_dir_all(&host_pkg).unwrap();
        fs::create_dir_all(&cpm).unwrap();
        fs::create_dir_all(&git_dir).unwrap();
        fs::create_dir_all(&patch_dir).unwrap();

        let mut tc = ToolchainSpec::new(vec![host_bin], cpm, root.join("work"));
        tc.pkg_config_path = vec![host_pkg];

        let mut cfg = ProductionSetupConfig::new(
            root.join("extracted"),
            tc.clone(),
            git_dir,
            PatchManifest {
                pin: "a".repeat(40),
                patches: Vec::new(),
            },
            patch_dir,
            root.join("staging"),
            root.join("out"),
        );
        cfg.sandbox = GameSandbox::Flatpak {
            flatpak: PathBuf::from("/usr/bin/flatpak"),
            home: root.join("home"),
            data_home: root.join("data"),
            runtime_dir: root.join("runtime"),
            sdk_ref: oot_build_probe::DEFAULT_SDK_REF.to_owned(),
        };

        let svc = ProductionSetupService::new(cfg);
        let tc_report = ToolchainReport {
            compiler: CompilerIdentity::new("clang version 22.1.8").unwrap(),
            target: TargetTriple::new("x86_64-unknown-linux-gnu").unwrap(),
            llvm_major: 22,
            python_version: (3, 14),
            unicorn_present: false,
            sdl2_version: "2.32.74".to_owned(),
            ffmpeg: oot_build_probe::toolchain::FfmpegSource::PkgConfig,
            free_bytes: 80 * 1024 * 1024 * 1024,
        };
        let prov = SourceProvenance {
            pin: "a".repeat(40),
            series_digest: "b".repeat(64),
            file_count: 1,
            patch_count: 0,
            patched_files: Vec::new(),
        };
        let venv_dir = root.join("venv/env");
        let spec = svc.build_game_spec(
            root.join("staged"),
            &tc,
            &tc_report,
            &prov,
            vec![venv_dir.clone()],
            venv_dir.join("bin/python3"),
        );

        let expected_sdk: Vec<PathBuf> = DEFAULT_SDK_PATH.iter().map(PathBuf::from).collect();
        assert_eq!(spec.tool_path, expected_sdk);
        assert!(spec.pkg_config_path.is_empty());
        assert_eq!(spec.read_only_dirs, vec![venv_dir]);

        let _ = fs::remove_dir_all(&root);
    }
}
