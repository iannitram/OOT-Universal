//! Linux game build orchestration, verification, keyed publication, and
//! bounded generation retention (`oot-build.relink-game-linux.v1`).
//!
//! - **C9 (`build_relink_game`)**: runs pinned `nx2/make_game.py` through the
//!   contained worker runner with a cleared environment (`RELINK_NGX_SDK` stays
//!   unset) and optional Flatpak sandbox (`--unshare=network`), forwarding C2
//!   [`crate::relink_progress::ProgressEvent`] lines to the caller observer.
//! - **C10**: re-verifies the extracted ExeFS/RomFS tree against the
//!   [`AcceptedCopy`] digest before every build and binds `accepted_digest` +
//!   [`ProductionCacheKey`] in `artifact.key` alongside `artifact.manifest`.
//! - **C11**: prunes and evicts published generations while keeping the active
//!   generation, any in-use/locked generation, and up to `N` last-good rollback
//!   generations within a bounded disk budget without traversing symlinks.
//!
//! ## Remaining / Implementation Guide (`U13`, `M13`, `O6`)
//! - **Implemented today:** Linux x86-64 game build orchestration (`relink`, `relink_vk.so`,
//!   `image.bin`), C10 keyed receipts, and C11 advisory-locked retention tested with fake
//!   workers.
//! - **Missing:**
//!   1. **Upscaling hook integration (`U13`, `M13`):** Record the active FSR-Vulkan upscaler
//!      feature/version token in `GameBuildSpec::build_options` and pass the corresponding
//!      build flags to `nx2/make_game.py` once `U13` lands, so C10 cache keys invalidate
//!      cleanly when upscaling code changes (while keeping `RELINK_NGX_SDK` unset).
//!   2. **Owner-device compile verification (`O6`):** Real on-device `build_relink_game` run
//!      against the owner's accepted copy on each Linux/SteamOS handheld.
//! - **Invariants to preserve:** `R28`/`M10` (no game files or host paths in keys/logs),
//!   C10 (`verify_extracted_copy_cancellable` before every build), and C11 symlink-safe
//!   retention.

use super::relink_progress::{parse_progress_line, ProgressEvent};
use super::relink_renderer::{
    base_sandbox_env, build_sandbox_launch, invalid, normalize_plain_absolute, plain_text,
    prepare_output_root, require_dir, require_regular_script, validate_host_sandbox_paths, Launch,
    RendererSandbox, DEFAULT_SDK_PATH,
};
use super::worker::{run_worker, LineObserver, WorkerSpec, WorkerStream};
use super::{
    check_cancelled, create_staging_dir, decode_hex_32, encode_hex, hash_limited,
    is_active_staging, open_regular_file, valid_hex, validate_linux_elf, BuildError, CacheKeyError,
    CacheLookupError, CompilerIdentity, CpuBaseline, ElfRole, ProductionCacheKey,
    ProductionCacheKeyInputs, TargetTriple, VerifyError, KEY_RECEIPT_NAME, MANIFEST_NAME,
    MAX_CACHE_LOOKUP_CANDIDATES, MAX_CACHE_LOOKUP_ENTRIES, PROJECT_RELINK_PIN_SHA,
};
use oot_copy::extract::{verify_extracted_copy_cancellable, ExtractError};
use oot_copy::nup::AcceptedCopy;
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::{Duration, UNIX_EPOCH};

/// Artifact id carried by the manifest of a Linux game install generation.
pub const RELINK_GAME_ARTIFACT_ID: &str = "oot-build.relink-game-linux.v1";

/// Default CPU baseline token recorded in the production cache key.
pub const DEFAULT_CPU_BASELINE: &str = "x86-64-v3";

/// Default number of last-good rollback generations kept alongside the active generation.
pub const DEFAULT_KEEP_ROLLBACKS: usize = 2;

/// Default maximum total disk bytes retained under the game generation root (64 GiB).
pub const DEFAULT_MAX_GAME_ROOT_BYTES: u64 = 64 * 1024 * 1024 * 1024;

/// Sandbox configuration for running `nx2/make_game.py` on Linux.
pub type GameSandbox = RendererSandbox;

const RELINK_NAME: &str = "relink";
const RELINK_VK_NAME: &str = "relink_vk.so";
const IMAGE_NAME: &str = "image.bin";
/// Optional allowlisted sidecar files emitted alongside `relink`, `relink_vk.so`, and `image.bin`.
pub const LINUX_OPTIONAL_SIDECAR_FILES: [&str; 6] = [
    "relink_shaders.bin",
    "relink_programs.idx",
    "relink_pipelines_warm.txt",
    "relink_hot_chunks.txt",
    "relink_symbol_order.txt",
    "relink_pgo_seeds.txt",
];

/// Post-launch runtime-only mutable files tolerated during generation verification.
pub const LINUX_RUNTIME_ONLY_FILES: [&str; 5] = [
    "relink_options.ini",
    "relink_env.txt",
    "relink_env.txt.txt",
    "relink_pipelines_warm.txt.stuck",
    "relink_exefs_mods_told.txt",
];

const TOLERATED_DIRS: [&str; 8] = [
    "romfs",
    "cache",
    ".relink_exefs",
    "mods",
    "wheel",
    "prompts",
    "teleport_pictures",
    "save_thumbnails",
];

const SCRATCH_NAME: &str = "scratch";
const LOG_NAME: &str = "worker.log";
const MAX_JOBS: u32 = 64;
const MAX_LOG_BYTES: u64 = 64 * 1024;

/// Leaves room for manifest fields without inviting abuse.
const MAX_GAME_MANIFEST_BYTES: usize = 8192;
const MAX_GAME_KEY_RECEIPT_BYTES: usize = 512;
const MAX_RELINK_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_RELINK_VK_BYTES: u64 = 512 * 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Maximum size of any single optional sidecar emitted by `nx2/make_game.py` (2 GiB).
pub const MAX_SIDECAR_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Bounds the lstat-only walk of tolerated directories and retention measurements.
const MAX_TOLERATED_ENTRIES: usize = 500_000;
const MAX_TOLERATED_DEPTH: usize = 64;
const MAX_RETENTION_SCAN_ENTRIES: usize = 1024;

/// Returns `true` when `name` is an allowlisted post-launch Linux runtime file or a `.tmp`
/// sibling of an allowlisted runtime or mutable sidecar file.
pub fn is_tolerated_linux_runtime_file(name: &str) -> bool {
    if LINUX_RUNTIME_ONLY_FILES.contains(&name) {
        return true;
    }
    if let Some(stem) = name.strip_suffix(".tmp") {
        return LINUX_RUNTIME_ONLY_FILES.contains(&stem)
            || LINUX_OPTIONAL_SIDECAR_FILES.contains(&stem);
    }
    false
}

/// Size and digest of one pinned file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameFileRecord {
    pub size: u64,
    pub sha256: String,
}

/// Verified record of a Linux game install generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameArtifactRecord {
    pub format_version: u32,
    pub artifact_id: String,
    pub relink: GameFileRecord,
    pub relink_vk: GameFileRecord,
    pub image: GameFileRecord,
}

/// Verified C10 receipt binding a published generation to its `AcceptedCopy` digest,
/// `ProductionCacheKey`, and `artifact.manifest` digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameKeyReceipt {
    pub format_version: u32,
    pub artifact_id: String,
    pub cache_key: ProductionCacheKey,
    pub accepted_digest: [u8; 32],
    pub manifest_sha256: [u8; 32],
}

/// Combined verified game artifact record and key receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameKeyedRecord {
    pub artifact: GameArtifactRecord,
    pub receipt: GameKeyReceipt,
}

/// Inputs for building a Linux game install generation via pinned `nx2/make_game.py`.
#[derive(Debug, Clone)]
pub struct GameBuildSpec {
    /// Staged, patched ProjectReLink source tree (absolute). Mounted writable inside Flatpak
    /// game builds so `nx2/zbic.py` and `third_party/a64-kit/lift/build_emit.py` can compile
    /// helper shared libraries (`zbic.so`, `liba64emit.so`) into the private staged tree.
    pub source: PathBuf,
    /// Verified extracted copy directory holding `extract.manifest`, `exefs/`, and `romfs/` (absolute).
    pub extracted: PathBuf,
    /// Prepared `RX_CPM` directory (absolute).
    pub cpm: PathBuf,
    /// Absolute path of the Python 3 program as seen inside the sandbox.
    pub python: PathBuf,
    /// Further read-only directories the sandbox needs (for example the Python venv).
    pub read_only_dirs: Vec<PathBuf>,
    /// `PATH` entries as seen inside the sandbox.
    pub tool_path: Vec<PathBuf>,
    /// `PKG_CONFIG_PATH` and `PKG_CONFIG_LIBDIR` entries as seen inside the sandbox.
    pub pkg_config_path: Vec<PathBuf>,
    /// Parallel compile jobs, 1 to 64.
    pub jobs: u32,
    pub sandbox: GameSandbox,
    /// Longest the build may run.
    pub deadline: Duration,
    /// Pinned ProjectReLink commit SHA-1 (40 lowercase hex).
    pub relink_pin: String,
    /// Canonical patch-series SHA-256 (64 lowercase hex).
    pub patch_series_digest: String,
    /// Validated compiler identity line from toolchain preflight.
    pub compiler: CompilerIdentity,
    /// Validated target triple from toolchain preflight.
    pub target: TargetTriple,
    /// Validated CPU baseline token.
    pub cpu_baseline: CpuBaseline,
    /// Build option tokens recorded in `ProductionCacheKey`.
    pub build_options: Vec<String>,
    /// Optional U13 upscaler build hook (`Some(UpscalerCapability::FsrVulkan)` on Linux).
    pub upscaling: Option<oot_contracts::UpscalerCapability>,
}

impl GameBuildSpec {
    /// Construct a spec with defaults: 2 jobs, 1 hour deadline, SDK `PATH`,
    /// `PROJECT_RELINK_PIN_SHA`, `x86-64-v3` CPU baseline, and release build options.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        source: PathBuf,
        extracted: PathBuf,
        cpm: PathBuf,
        python: PathBuf,
        sandbox: GameSandbox,
        patch_series_digest: String,
        compiler: CompilerIdentity,
        target: TargetTriple,
    ) -> Self {
        Self {
            source,
            extracted,
            cpm,
            python,
            read_only_dirs: Vec::new(),
            tool_path: DEFAULT_SDK_PATH.iter().map(PathBuf::from).collect(),
            pkg_config_path: Vec::new(),
            jobs: 2,
            sandbox,
            deadline: Duration::from_secs(3600),
            relink_pin: PROJECT_RELINK_PIN_SHA.to_owned(),
            patch_series_digest,
            compiler,
            target,
            cpu_baseline: CpuBaseline::new(DEFAULT_CPU_BASELINE)
                .expect("DEFAULT_CPU_BASELINE must be valid"),
            build_options: vec![
                "RX_RELEASE=1".to_owned(),
                format!("RELINK_VERSION={}", super::RELINK_VERSION),
            ],
            upscaling: None,
        }
    }

    /// Enables or disables an optional U13 upscaler build hook on this game spec.
    pub fn with_upscaling(mut self, upscaling: Option<oot_contracts::UpscalerCapability>) -> Self {
        self.upscaling = upscaling;
        self
    }

    /// Compute the deterministic C10 [`ProductionCacheKey`] for this spec and `accepted`.
    pub fn cache_key(&self, accepted: &AcceptedCopy) -> Result<ProductionCacheKey, CacheKeyError> {
        let options: Vec<&str> = self.build_options.iter().map(String::as_str).collect();
        ProductionCacheKey::compute_with_upscaling(
            &ProductionCacheKeyInputs {
                accepted_copy_digest: accepted.accepted_digest(),
                relink_pin: &self.relink_pin,
                patch_series_digest: &self.patch_series_digest,
                compiler: &self.compiler,
                target: &self.target,
                cpu_baseline: &self.cpu_baseline,
                build_options: &options,
            },
            self.upscaling,
        )
    }
}

// Construct the scrubbed sandbox environment for `nx2/make_game.py` (`RELINK_NGX_SDK` unset).
fn game_env(spec: &GameBuildSpec, scratch: &Path) -> Result<Vec<(String, String)>, BuildError> {
    let mut env = base_sandbox_env(&spec.tool_path, &spec.pkg_config_path, &spec.cpm, scratch)?;
    match spec.upscaling {
        None => {}
        Some(oot_contracts::UpscalerCapability::FsrVulkan) => {
            env.push(("RX_VK_FSR_ENABLE".to_owned(), "1".to_owned()));
        }
        Some(
            oot_contracts::UpscalerCapability::MetalFxSpatial
            | oot_contracts::UpscalerCapability::MetalFxTemporal,
        ) => {
            return Err(invalid(
                "Linux Vulkan game build does not support MetalFX upscaling",
            ));
        }
    }
    debug_assert!(!env.iter().any(|(k, _)| k == "RELINK_NGX_SDK"));
    Ok(env)
}

// Construct the fixed `python -I -u nx2/make_game.py` invocation arguments.
fn game_args(
    spec: &GameBuildSpec,
    extracted: &Path,
    scratch: &Path,
) -> Result<Vec<OsString>, BuildError> {
    let exefs = extracted.join("exefs");
    let romfs = extracted.join("romfs");
    let out = scratch.join("out");
    let work = scratch.join("work");
    Ok(vec![
        "-I".into(),
        "-u".into(),
        "nx2/make_game.py".into(),
        "--exefs".into(),
        plain_text(&exefs)?.into(),
        "--romfs".into(),
        plain_text(&romfs)?.into(),
        "--out".into(),
        plain_text(&out)?.into(),
        "--work".into(),
        plain_text(&work)?.into(),
        "--jobs".into(),
        spec.jobs.to_string().into(),
        "--progress-lines".into(),
    ])
}

/// Lay out the `make_game.py` worker start. Crate-visible for tests verifying the
/// Flatpak `--unshare=network` / `--nofilesystem=host` / `--nofilesystem=home` contract.
pub(crate) fn launch_game(spec: &GameBuildSpec, scratch: &Path) -> Result<Launch, BuildError> {
    let extracted = normalize_plain_absolute(
        &spec.extracted,
        "extracted must be an absolute path without '..'",
    )?;
    let env = game_env(spec, scratch)?;
    let args = game_args(spec, &extracted, scratch)?;
    build_sandbox_launch(
        &spec.sandbox,
        &spec.python,
        &spec.source,
        true,
        &spec.cpm,
        scratch,
        std::slice::from_ref(&extracted),
        &spec.read_only_dirs,
        env,
        args,
    )
}

/// Build, verify, and atomically publish a keyed Linux game generation under `output_root`.
///
/// Before running `nx2/make_game.py`, re-verifies the extracted `exefs/` + `romfs/` +
/// `extract.manifest` tree against `accepted` (refusing tampering, symlinks, or drift).
/// Forwards parsed C2 [`ProgressEvent`] lines from stdout to `progress`, supports
/// cancellation and deadline, verifies `relink` (PIE), `relink_vk.so` (`ET_DYN`), and
/// `image.bin`, and records `accepted_digest` + `ProductionCacheKey` in `artifact.key`.
pub fn build_relink_game<F, O>(
    spec: &GameBuildSpec,
    accepted: &AcceptedCopy,
    output_root: &Path,
    mut progress: O,
    mut cancelled: F,
) -> Result<PathBuf, BuildError>
where
    F: FnMut() -> bool,
    O: FnMut(ProgressEvent),
{
    // 1. Validate directories, scripts, sandbox paths, and production cache key inputs.
    check_cancelled(&mut cancelled)?;
    if spec.jobs == 0 || spec.jobs > MAX_JOBS {
        return Err(invalid("jobs must be 1 to 64"));
    }
    let source = require_dir(&spec.source, "source must be an absolute directory")?;
    let cpm = require_dir(&spec.cpm, "RX_CPM must be an absolute directory")?;
    let extracted = require_dir(
        &spec.extracted,
        "extracted must be an absolute non-symlink directory",
    )?;
    require_regular_script(
        &source,
        "nx2",
        "make_game.py",
        "source has no regular nx2/make_game.py",
    )?;
    validate_host_sandbox_paths(
        &spec.python,
        &spec.tool_path,
        &spec.pkg_config_path,
        &spec.read_only_dirs,
        &spec.sandbox,
    )?;

    let cache_key = spec.cache_key(accepted).map_err(BuildError::CacheKey)?;

    let mut validated = spec.clone();
    validated.source = source.clone();
    validated.cpm = cpm;
    validated.extracted = extracted.clone();
    // Validate sandbox and path invariants before touching output_root or staging.
    launch_game(&validated, Path::new("/scratch"))?;

    // 2. Re-verify extracted copy integrity and prepare private staging/scratch dirs.
    // C10: re-verify the extracted ExeFS/RomFS tree against `accepted` before every build,
    // propagating caller cancellation throughout the verification walk and hashing.
    verify_extracted_copy_cancellable(&extracted, accepted, &mut cancelled).map_err(|error| {
        match error {
            ExtractError::Cancelled => BuildError::Cancelled,
            other => BuildError::ExtractedCopyVerification(other),
        }
    })?;
    check_cancelled(&mut cancelled)?;

    let root = prepare_output_root(output_root)?;
    let (staging, _) = create_staging_dir(&root)?;
    let scratch = staging.path().join(SCRATCH_NAME);
    let mut worker_drained = true;

    // 3. Run `nx2/make_game.py` in the contained worker while streaming stdout progress events.
    let outcome = (|| {
        for dir in ["home", "tmp", "work", "out"] {
            fs::create_dir_all(scratch.join(dir))?;
        }
        let start = launch_game(&validated, &scratch)?;
        let (tx, rx) = mpsc::channel::<ProgressEvent>();
        let observer: LineObserver = Arc::new(move |stream, line| {
            if stream == WorkerStream::Stdout {
                let _ = tx.send(parse_progress_line(line));
            }
        });
        let worker = WorkerSpec {
            program: start.program,
            args: start.args,
            current_dir: source.clone(),
            clear_env: true,
            env: start.env,
            deadline: validated.deadline,
            log_path: staging.path().join(LOG_NAME),
            max_log_bytes: MAX_LOG_BYTES,
            observer: Some(observer),
        };
        let mut drain_and_check = || {
            while let Ok(event) = rx.try_recv() {
                progress(event);
            }
            cancelled()
        };
        let worker_result = run_worker(&worker, &mut drain_and_check);
        while let Ok(event) = rx.try_recv() {
            progress(event);
        }
        let report = match worker_result {
            Ok(report) => report,
            Err(error) => {
                worker_drained = !matches!(error, BuildError::SharedLibraryWorkerDrain(_));
                return Err(error);
            }
        };
        if !report.status.success() {
            return Err(BuildError::GameWorkerFailed {
                status: report.status.code(),
                stderr: report.diagnostics,
            });
        }

        // 4. Move built `relink`, `relink_vk.so`, `image.bin`, and tolerated `romfs/`/`cache/`
        // into staging, clean scratch/log, verify ELF/hashes, and publish keyed generation.
        let scratch_out = scratch.join("out");
        let out_meta = fs::symlink_metadata(&scratch_out).map_err(|_| {
            BuildError::UnexpectedOutput("the build output directory is missing".into())
        })?;
        if !out_meta.file_type().is_dir() {
            return Err(BuildError::UnexpectedOutput(
                "the build output directory is not a real directory".into(),
            ));
        }

        for name in [RELINK_NAME, RELINK_VK_NAME, IMAGE_NAME] {
            let built = scratch_out.join(name);
            open_regular_file(&built).map_err(|_| {
                BuildError::UnexpectedOutput(format!("the build did not produce {name}"))
            })?;
            fs::rename(&built, staging.path().join(name))?;
        }
        for name in LINUX_OPTIONAL_SIDECAR_FILES {
            let built = scratch_out.join(name);
            match fs::symlink_metadata(&built) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                        return Err(BuildError::UnexpectedOutput(format!(
                            "the build output {name} is not a regular file"
                        )));
                    }
                    if meta.len() > MAX_SIDECAR_BYTES {
                        return Err(BuildError::UnexpectedOutput(format!(
                            "the build output {name} exceeds MAX_SIDECAR_BYTES"
                        )));
                    }
                    fs::rename(&built, staging.path().join(name))?;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        for dir in TOLERATED_DIRS {
            let src = scratch_out.join(dir);
            match fs::symlink_metadata(&src) {
                Ok(meta) => {
                    if !meta.file_type().is_dir() {
                        return Err(BuildError::UnexpectedOutput(format!(
                            "the build output {dir} is not a real directory"
                        )));
                    }
                    fs::rename(&src, staging.path().join(dir))?;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }

        fs::remove_dir_all(&scratch)?;
        fs::remove_file(staging.path().join(LOG_NAME))?;
        check_cancelled(&mut cancelled)?;

        let generation = publish_keyed_relink_game_generation(
            &root,
            staging.path(),
            accepted.accepted_digest(),
            cache_key,
        )
        .map_err(BuildError::GameVerification)?;
        // If an identical keyed generation already existed and was reused, remove our unused stage.
        if staging.path().exists() {
            let _ = fs::remove_dir_all(staging.path());
        }
        Ok(generation)
    })();

    if outcome.is_err() && worker_drained {
        let _ = fs::remove_dir_all(staging.path());
    }
    outcome
}

// Construct an `InvalidGameManifest` verification error.
fn bad_manifest(reason: &'static str) -> VerifyError {
    VerifyError::InvalidGameManifest(reason)
}

// Validate `path` has no NUL or `..` and that every existing component (including the leaf) exists and is not a symlink.
fn normalize_verify_path(path: &Path) -> Result<PathBuf, VerifyError> {
    if path.as_os_str().is_empty() || path.to_str().is_some_and(|s| s.contains('\0')) {
        return Err(VerifyError::UnexpectedGameEntries);
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => return Err(VerifyError::UnexpectedGameEntries),
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(VerifyError::UnexpectedGameEntries);
    }
    let mut cursor = PathBuf::new();
    for component in normalized.components() {
        cursor.push(component.as_os_str());
        let meta = fs::symlink_metadata(&cursor)?;
        if meta.file_type().is_symlink() {
            return Err(VerifyError::UnexpectedGameEntries);
        }
        if cursor != normalized && !meta.file_type().is_dir() {
            return Err(VerifyError::UnexpectedGameEntries);
        }
    }
    Ok(normalized)
}

/// Check one directory entry set against the allowlist, lstat only.
fn check_layout(dir: &Path, allow_manifest: bool) -> Result<PathBuf, VerifyError> {
    let dir = normalize_verify_path(dir)?;
    let meta = fs::symlink_metadata(&dir)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(VerifyError::UnexpectedGameEntries);
    }
    let max_entries = 5
        + TOLERATED_DIRS.len()
        + LINUX_OPTIONAL_SIDECAR_FILES.len()
        + (LINUX_RUNTIME_ONLY_FILES.len() * 2)
        + LINUX_OPTIONAL_SIDECAR_FILES.len();
    let mut seen = 0_usize;
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        seen += 1;
        if seen > max_entries {
            return Err(VerifyError::UnexpectedGameEntries);
        }
        let name = entry.file_name();
        let name = name.to_str().ok_or(VerifyError::UnexpectedGameEntries)?;
        let entry_meta = fs::symlink_metadata(entry.path())?;
        let file_type = entry_meta.file_type();
        let ok = match name {
            RELINK_NAME | RELINK_VK_NAME | IMAGE_NAME => file_type.is_file(),
            MANIFEST_NAME | KEY_RECEIPT_NAME => allow_manifest && file_type.is_file(),
            other if LINUX_OPTIONAL_SIDECAR_FILES.contains(&other) => {
                file_type.is_file() && entry_meta.len() <= MAX_SIDECAR_BYTES
            }
            other if is_tolerated_linux_runtime_file(other) => file_type.is_file(),
            other if TOLERATED_DIRS.contains(&other) => file_type.is_dir(),
            _ => false,
        };
        if !ok {
            return Err(VerifyError::UnexpectedGameEntries);
        }
        if file_type.is_dir() {
            check_tolerated_tree(&entry.path())?;
        }
    }
    Ok(dir)
}

/// Walk a tolerated tree without opening files: regular files and directories
/// only, bounded in count and depth.
fn check_tolerated_tree(root: &Path) -> Result<(), VerifyError> {
    let mut stack = vec![(root.to_path_buf(), 0_usize)];
    let mut entries = 0_usize;
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_TOLERATED_DEPTH {
            return Err(VerifyError::UnexpectedGameEntries);
        }
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            entries += 1;
            if entries > MAX_TOLERATED_ENTRIES {
                return Err(VerifyError::UnexpectedGameEntries);
            }
            let file_type = fs::symlink_metadata(entry.path())?.file_type();
            if file_type.is_dir() {
                stack.push((entry.path(), depth + 1));
            } else if !file_type.is_file() {
                return Err(VerifyError::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "symlink or special file inside a tolerated directory",
                )));
            }
        }
    }
    Ok(())
}

/// Validate one pinned file by role and hash it.
fn measure(dir: &Path, name: &str) -> Result<GameFileRecord, VerifyError> {
    let path = dir.join(name);
    let limit = match name {
        RELINK_NAME => {
            validate_linux_elf(&path, ElfRole::PieExecutable)?;
            let mode = fs::metadata(&path)?.permissions().mode();
            if mode & 0o100 == 0 {
                return Err(VerifyError::InvalidGameExecutable("file is not executable"));
            }
            MAX_RELINK_BYTES
        }
        RELINK_VK_NAME => {
            validate_linux_elf(&path, ElfRole::SharedObject)?;
            MAX_RELINK_VK_BYTES
        }
        _ => MAX_IMAGE_BYTES,
    };
    let (size, sha256) = hash_limited(open_regular_file(&path)?, limit)?;
    if name == IMAGE_NAME && size == 0 {
        return Err(bad_manifest("image is empty"));
    }
    Ok(GameFileRecord { size, sha256 })
}

// Format the 8-line `artifact.manifest` body for a Linux game generation.
fn render_manifest(record: &GameArtifactRecord) -> String {
    format!(
        "format_version={}\nartifact_id={}\nrelink_size={}\nrelink_sha256={}\nrelink_vk_size={}\nrelink_vk_sha256={}\nimage_size={}\nimage_sha256={}\n",
        record.format_version,
        record.artifact_id,
        record.relink.size,
        record.relink.sha256,
        record.relink_vk.size,
        record.relink_vk.sha256,
        record.image.size,
        record.image.sha256,
    )
}

// Format the 5-line `artifact.key` receipt binding cache key, accepted copy, and manifest.
fn render_key_receipt(receipt: &GameKeyReceipt) -> String {
    format!(
        "format_version={}\nartifact_id={}\ncache_key={}\naccepted_digest={}\nmanifest_sha256={}\n",
        receipt.format_version,
        receipt.artifact_id,
        receipt.cache_key,
        encode_hex(&receipt.accepted_digest),
        encode_hex(&receipt.manifest_sha256),
    )
}

// Safely open a non-symlink regular text file and read up to `max_bytes`.
fn read_bounded_text(path: &Path, max_bytes: usize) -> Result<Vec<u8>, VerifyError> {
    let file = open_regular_file(path)?;
    if file.metadata()?.len() > max_bytes as u64 {
        return Err(VerifyError::MetadataTooLarge);
    }
    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max_bytes {
        return Err(VerifyError::MetadataTooLarge);
    }
    Ok(bytes)
}

// Read and strictly parse `<dir>/artifact.manifest`, also returning its SHA-256 digest.
fn parse_manifest(dir: &Path) -> Result<(GameArtifactRecord, [u8; 32]), VerifyError> {
    let bytes = read_bounded_text(&dir.join(MANIFEST_NAME), MAX_GAME_MANIFEST_BYTES)?;
    let text = std::str::from_utf8(&bytes).map_err(|_| bad_manifest("manifest is not UTF-8"))?;
    if !text.ends_with('\n') {
        return Err(bad_manifest("missing final newline"));
    }
    let lines: Vec<&str> = text.split_terminator('\n').collect();
    if lines.len() != 8
        || lines[0] != "format_version=1"
        || lines[1] != format!("artifact_id={RELINK_GAME_ARTIFACT_ID}")
    {
        return Err(bad_manifest("manifest fields are invalid"));
    }
    let size = |line: &str, key: &str| -> Result<u64, VerifyError> {
        let text = line
            .strip_prefix(key)
            .ok_or(bad_manifest("manifest fields are invalid"))?;
        let value: u64 = text.parse().map_err(|_| bad_manifest("size is invalid"))?;
        if value.to_string() != text {
            return Err(bad_manifest("size is not canonical"));
        }
        Ok(value)
    };
    let digest = |line: &str, key: &str| -> Result<String, VerifyError> {
        let text = line
            .strip_prefix(key)
            .ok_or(bad_manifest("manifest fields are invalid"))?;
        if !valid_hex(text, 64) {
            return Err(bad_manifest("digest is invalid"));
        }
        Ok(text.to_owned())
    };
    let record = GameArtifactRecord {
        format_version: 1,
        artifact_id: RELINK_GAME_ARTIFACT_ID.to_owned(),
        relink: GameFileRecord {
            size: size(lines[2], "relink_size=")?,
            sha256: digest(lines[3], "relink_sha256=")?,
        },
        relink_vk: GameFileRecord {
            size: size(lines[4], "relink_vk_size=")?,
            sha256: digest(lines[5], "relink_vk_sha256=")?,
        },
        image: GameFileRecord {
            size: size(lines[6], "image_size=")?,
            sha256: digest(lines[7], "image_sha256=")?,
        },
    };
    let manifest_sha256: [u8; 32] = Sha256::digest(&bytes).into();
    Ok((record, manifest_sha256))
}

/// Read and strictly parse `<generation>/artifact.key` without following symlinks.
pub fn read_relink_game_key_receipt(generation: &Path) -> Result<GameKeyReceipt, VerifyError> {
    let generation = normalize_verify_path(generation)?;
    let path = generation.join(KEY_RECEIPT_NAME);
    let bytes = match read_bounded_text(&path, MAX_GAME_KEY_RECEIPT_BYTES) {
        Ok(bytes) => bytes,
        Err(VerifyError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            return Err(VerifyError::KeyReceiptMissing);
        }
        Err(VerifyError::MetadataTooLarge) => {
            return Err(VerifyError::MalformedKeyReceipt(
                "receipt exceeds the size limit",
            ));
        }
        Err(error) => return Err(error),
    };
    if !bytes.ends_with(b"\n") {
        return Err(VerifyError::MalformedKeyReceipt("missing final newline"));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| VerifyError::MalformedKeyReceipt("receipt is not UTF-8"))?;
    let lines: Vec<&str> = text.split_terminator('\n').collect();
    if lines.len() != 5
        || lines[0] != "format_version=1"
        || lines[1] != format!("artifact_id={RELINK_GAME_ARTIFACT_ID}")
    {
        return Err(VerifyError::MalformedKeyReceipt("invalid receipt header"));
    }
    let key_hex = lines[2]
        .strip_prefix("cache_key=")
        .ok_or(VerifyError::MalformedKeyReceipt("missing cache_key"))?;
    let cache_key = ProductionCacheKey::from_hex(key_hex)
        .map_err(|_| VerifyError::MalformedKeyReceipt("invalid cache_key"))?;
    let accepted_hex = lines[3]
        .strip_prefix("accepted_digest=")
        .ok_or(VerifyError::MalformedKeyReceipt("missing accepted_digest"))?;
    let accepted_digest = decode_hex_32(accepted_hex)
        .ok_or(VerifyError::MalformedKeyReceipt("invalid accepted_digest"))?;
    let manifest_hex = lines[4]
        .strip_prefix("manifest_sha256=")
        .ok_or(VerifyError::MalformedKeyReceipt("missing manifest_sha256"))?;
    let manifest_sha256 = decode_hex_32(manifest_hex)
        .ok_or(VerifyError::MalformedKeyReceipt("invalid manifest_sha256"))?;
    Ok(GameKeyReceipt {
        format_version: 1,
        artifact_id: RELINK_GAME_ARTIFACT_ID.to_owned(),
        cache_key,
        accepted_digest,
        manifest_sha256,
    })
}

// Verify generation directory layout, parse `artifact.manifest`, and verify ELF roles,
// sizes, and SHA-256 digests of `relink`, `relink_vk.so`, and `image.bin`.
fn verify_game_generation_inner(
    generation: &Path,
) -> Result<(PathBuf, GameArtifactRecord, [u8; 32]), VerifyError> {
    let generation = check_layout(generation, true)?;
    let (expected, manifest_sha256) = parse_manifest(&generation)?;
    for (name, want) in [
        (RELINK_NAME, &expected.relink),
        (RELINK_VK_NAME, &expected.relink_vk),
        (IMAGE_NAME, &expected.image),
    ] {
        let actual = measure(&generation, name)?;
        if actual.size != want.size {
            return Err(VerifyError::SizeMismatch {
                expected: want.size,
                actual: actual.size,
            });
        }
        if actual.sha256 != want.sha256 {
            return Err(VerifyError::DigestMismatch);
        }
    }
    Ok((generation, expected, manifest_sha256))
}

/// Verify an immutable published (or staged) game install generation: strict
/// allowlisted layout, no symlinks, ELF roles, then size and digest of the
/// three pinned files against the manifest. If `artifact.key` is present, its
/// format and `manifest_sha256` binding are also verified. `romfs/` and
/// `cache/` are checked for shape only and never hashed.
pub fn verify_relink_game_generation(generation: &Path) -> Result<GameArtifactRecord, VerifyError> {
    let (generation, record, manifest_sha256) = verify_game_generation_inner(generation)?;
    match fs::symlink_metadata(generation.join(KEY_RECEIPT_NAME)) {
        Ok(_) => {
            let receipt = read_relink_game_key_receipt(&generation)?;
            if receipt.manifest_sha256 != manifest_sha256 {
                return Err(VerifyError::KeyManifestMismatch);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(record)
}

/// Verify a published keyed game install generation against `expected_key` and
/// `expected_accepted_digest`, requiring `artifact.key` and exact manifest binding.
pub fn verify_keyed_relink_game_generation(
    generation: &Path,
    expected_key: ProductionCacheKey,
    expected_accepted_digest: [u8; 32],
) -> Result<GameKeyedRecord, VerifyError> {
    let (generation, artifact, manifest_sha256) = verify_game_generation_inner(generation)?;
    let receipt = read_relink_game_key_receipt(&generation)?;
    if receipt.cache_key != expected_key || receipt.accepted_digest != expected_accepted_digest {
        return Err(VerifyError::KeyMismatch);
    }
    if receipt.manifest_sha256 != manifest_sha256 {
        return Err(VerifyError::KeyManifestMismatch);
    }
    Ok(GameKeyedRecord { artifact, receipt })
}

/// Find the first verified keyed game generation matching `expected_key` and
/// `expected_accepted_digest` under a trusted `output_root`.
pub fn lookup_verified_relink_game_generation(
    output_root: &Path,
    expected_key: ProductionCacheKey,
    expected_accepted_digest: [u8; 32],
) -> Result<Option<PathBuf>, CacheLookupError> {
    let normalized = match normalize_verify_path(output_root) {
        Ok(path) => path,
        Err(VerifyError::Io(error)) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(VerifyError::Io(error)) => return Err(error.into()),
        Err(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid output_root for cache lookup",
            )
            .into());
        }
    };
    let root = match normalized.canonicalize() {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut candidates = Vec::new();
    for (index, entry) in fs::read_dir(root)?.enumerate() {
        if index == MAX_CACHE_LOOKUP_ENTRIES {
            return Err(CacheLookupError::EntryLimitExceeded);
        }
        let entry = entry?;
        let name = entry.file_name();
        if !name.as_encoded_bytes().starts_with(b"generation-") || !entry.file_type()?.is_dir() {
            continue;
        }
        if candidates.len() == MAX_CACHE_LOOKUP_CANDIDATES {
            return Err(CacheLookupError::CandidateLimitExceeded);
        }
        candidates.push((name, entry.path()));
    }
    candidates.sort_by(|left, right| left.0.cmp(&right.0));
    for (_, candidate) in candidates {
        if verify_keyed_relink_game_generation(&candidate, expected_key, expected_accepted_digest)
            .is_ok()
        {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

/// Seal a staged install into an immutable generation under `output_root`.
///
/// `staged` must hold exactly `relink`, `relink_vk.so`, `image.bin` and
/// optionally `romfs/` and `cache/`, and no manifest. The manifest is written,
/// the result verified, and the stage renamed to a content-addressed
/// `generation-*` directory. If that generation already exists and verifies it
/// holds exactly the measured record it is reused and the stage is left
/// untouched; one that verifies but holds a different record is refused. A failure leaves the stage as it
/// was given.
pub fn publish_relink_game_generation(
    output_root: &Path,
    staged: &Path,
) -> Result<PathBuf, VerifyError> {
    publish_game_generation_inner(output_root, staged, None)
}

/// Seal a staged install into an immutable keyed generation under `output_root`,
/// recording `accepted_digest` and `cache_key` in `artifact.key`.
pub fn publish_keyed_relink_game_generation(
    output_root: &Path,
    staged: &Path,
    accepted_digest: [u8; 32],
    cache_key: ProductionCacheKey,
) -> Result<PathBuf, VerifyError> {
    publish_game_generation_inner(output_root, staged, Some((cache_key, accepted_digest)))
}

// Exclusively create `path`, write `contents`, and `fsync` to disk.
fn write_new_synced(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

// Measure staged game artifacts, derive content-addressed `generation-<16hex>`,
// reuse an identically verified existing generation if present, or write/verify/rename.
fn publish_game_generation_inner(
    output_root: &Path,
    staged: &Path,
    key_binding: Option<(ProductionCacheKey, [u8; 32])>,
) -> Result<PathBuf, VerifyError> {
    let output_root = normalize_verify_path(output_root)?;
    let staged = check_layout(staged, false)?;
    let record = GameArtifactRecord {
        format_version: 1,
        artifact_id: RELINK_GAME_ARTIFACT_ID.to_owned(),
        relink: measure(&staged, RELINK_NAME)?,
        relink_vk: measure(&staged, RELINK_VK_NAME)?,
        image: measure(&staged, IMAGE_NAME)?,
    };
    let manifest = render_manifest(&record);
    let manifest_sha256: [u8; 32] = Sha256::digest(manifest.as_bytes()).into();
    let receipt = key_binding.map(|(cache_key, accepted_digest)| GameKeyReceipt {
        format_version: 1,
        artifact_id: RELINK_GAME_ARTIFACT_ID.to_owned(),
        cache_key,
        accepted_digest,
        manifest_sha256,
    });
    let receipt_text = receipt.as_ref().map(render_key_receipt);

    let mut id_hasher = Sha256::new();
    id_hasher.update(manifest.as_bytes());
    if let Some(ref text) = receipt_text {
        id_hasher.update(text.as_bytes());
    }
    let digest = encode_hex(&id_hasher.finalize());
    let generation = output_root.join(format!("generation-{}", &digest[..16]));

    match fs::symlink_metadata(&generation) {
        Ok(_) => {
            if let Some(ref expected) = receipt {
                let verified = verify_keyed_relink_game_generation(
                    &generation,
                    expected.cache_key,
                    expected.accepted_digest,
                )?;
                if verified.artifact != record || verified.receipt != *expected {
                    return Err(VerifyError::DigestMismatch);
                }
            } else if verify_relink_game_generation(&generation)? != record {
                return Err(VerifyError::DigestMismatch);
            }
            return Ok(generation);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }

    let manifest_path = staged.join(MANIFEST_NAME);
    let receipt_path = staged.join(KEY_RECEIPT_NAME);
    let outcome = (|| {
        write_new_synced(&manifest_path, manifest.as_bytes())?;
        if let Some(ref text) = receipt_text {
            write_new_synced(&receipt_path, text.as_bytes())?;
        }
        if let Some(ref expected) = receipt {
            let verified = verify_keyed_relink_game_generation(
                &staged,
                expected.cache_key,
                expected.accepted_digest,
            )?;
            if verified.artifact != record || verified.receipt != *expected {
                return Err(VerifyError::DigestMismatch);
            }
        } else if verify_relink_game_generation(&staged)? != record {
            return Err(VerifyError::DigestMismatch);
        }
        fs::rename(&staged, &generation)?;
        Ok(())
    })();
    if outcome.is_err() {
        let _ = fs::remove_file(&manifest_path);
        if receipt_text.is_some() {
            let _ = fs::remove_file(&receipt_path);
        }
    }
    outcome.map(|()| generation)
}

// ---------------------------------------------------------------------------
// C11: Retention, in-use locking, and bounded disk eviction
// ---------------------------------------------------------------------------

/// Policy governing retention and eviction of published game generations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameRetentionPolicy {
    /// Maximum number of verified last-good rollback generations kept besides `active`.
    pub keep_rollbacks: usize,
    /// Maximum total bytes kept across retained generations under `output_root`.
    /// `active` and in-use generations are never deleted even if they alone exceed `max_bytes`.
    pub max_bytes: u64,
}

impl Default for GameRetentionPolicy {
    // Default to keeping 2 rollbacks within a 64 GiB generation-root disk budget.
    fn default() -> Self {
        Self {
            keep_rollbacks: DEFAULT_KEEP_ROLLBACKS,
            max_bytes: DEFAULT_MAX_GAME_ROOT_BYTES,
        }
    }
}

/// Inputs to [`prune_relink_game_generations`].
#[derive(Debug, Clone)]
pub struct GameRetentionRequest<'a> {
    /// Trusted output root holding `generation-*` directories.
    pub output_root: &'a Path,
    /// Currently active generation, if any. Never deleted.
    pub active: Option<&'a Path>,
    /// Optional ordered list of last-good rollback generations (newest first).
    /// Direct children listed here rank in this exact order ahead of other verified
    /// generations (which rank by `artifact.manifest` mtime newest-first, then name).
    pub rollback_order: &'a [PathBuf],
    /// Additional generations currently in use (never deleted).
    pub in_use: &'a [PathBuf],
    pub policy: &'a GameRetentionPolicy,
}

/// Summary of one retention and eviction pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameRetentionReport {
    /// Generations kept in `output_root` (active/in-use first, then kept rollbacks).
    pub kept: Vec<PathBuf>,
    /// Non-active, non-in-use generations deleted.
    pub removed: Vec<PathBuf>,
    /// Stale non-active `staging-*` directories deleted.
    pub removed_staging: Vec<PathBuf>,
    /// Total bytes across all kept generations.
    pub retained_bytes: u64,
    /// Total bytes reclaimed across removed generations and stale staging dirs.
    pub freed_bytes: u64,
    /// True when `active`/in-use generations alone exceed `policy.max_bytes`.
    pub over_budget: bool,
    /// True when `output_root` had more than `MAX_RETENTION_SCAN_ENTRIES` entries.
    pub truncated: bool,
}

/// Failure during game generation retention, locking, or eviction.
#[derive(Debug)]
pub enum GameRetentionError {
    InvalidPolicy(&'static str),
    NotAChild(PathBuf),
    ActiveGenerationProtected(PathBuf),
    GenerationInUse(PathBuf),
    SymlinkRefused(PathBuf),
    UnsafeEntry(PathBuf),
    InvalidActiveGeneration(VerifyError),
    Io(io::Error),
}

impl fmt::Display for GameRetentionError {
    // Format a diagnostic for retention policy, symlink refusal, lock, or eviction failures.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPolicy(reason) => write!(f, "invalid game retention policy: {reason}"),
            Self::NotAChild(path) => write!(
                f,
                "generation path is not a direct generation child of output root: {}",
                path.display()
            ),
            Self::ActiveGenerationProtected(path) => {
                write!(f, "refused deleting active generation: {}", path.display())
            }
            Self::GenerationInUse(path) => {
                write!(f, "generation is currently in use: {}", path.display())
            }
            Self::SymlinkRefused(path) => {
                write!(f, "refused symlink during retention: {}", path.display())
            }
            Self::UnsafeEntry(path) => {
                write!(f, "unsafe non-regular entry: {}", path.display())
            }
            Self::InvalidActiveGeneration(error) => {
                write!(f, "active generation failed verification: {error}")
            }
            Self::Io(error) => write!(f, "game retention I/O error: {error}"),
        }
    }
}

impl std::error::Error for GameRetentionError {
    // Expose underlying verification or I/O errors.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidActiveGeneration(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for GameRetentionError {
    // Wrap standard I/O errors in `GameRetentionError::Io`.
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Advisory OS lock marking a published game generation as currently in use.
///
/// Uses a sibling lock file `<output_root>/.<generation_name>.lock` outside the
/// immutable generation directory so `verify_relink_game_generation` layout stays untouched.
#[derive(Debug)]
pub struct GameGenerationLock {
    _file: File,
    generation: PathBuf,
    lock_path: PathBuf,
}

impl GameGenerationLock {
    /// Take a shared advisory lock on `generation` without blocking.
    ///
    /// Refuses symlinks, non-generation directories, or generations currently locked
    /// exclusively for eviction. Re-verifies the directory after acquiring the lock
    /// so a concurrent eviction cannot leave a lock on a deleted generation.
    pub fn acquire(generation: &Path) -> Result<Self, GameRetentionError> {
        let generation = normalize_retention_path(generation)?;
        check_retention_ancestors_not_symlink(&generation)?;
        let Some(parent) = generation.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return Err(GameRetentionError::NotAChild(generation));
        };
        let Some(name) = generation
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned)
        else {
            return Err(GameRetentionError::NotAChild(generation));
        };
        if !name.starts_with("generation-") {
            return Err(GameRetentionError::NotAChild(generation));
        }
        check_real_dir_no_symlink(parent)?;
        check_real_dir_no_symlink(&generation)?;
        let canon_parent = parent.canonicalize()?;
        check_real_dir_no_symlink(&canon_parent)?;
        let canon_gen = canon_parent.join(&name);
        check_real_dir_no_symlink(&canon_gen)?;
        let lock_path = sibling_lock_path(&canon_parent, &name);
        let file = open_lock_file(&lock_path, true)?;
        match file.try_lock_shared() {
            Ok(()) => {
                // Re-verify after acquiring the shared lock so we never hold a lock on
                // a generation that was concurrently evicted or unlinked.
                if let Err(error) = check_real_dir_no_symlink(&canon_gen) {
                    let _ = file.unlock();
                    return Err(error);
                }
                let lock_meta = match fs::symlink_metadata(&lock_path) {
                    Ok(meta) => meta,
                    Err(error) => {
                        let _ = file.unlock();
                        return Err(error.into());
                    }
                };
                let opened_meta = match file.metadata() {
                    Ok(meta) => meta,
                    Err(error) => {
                        let _ = file.unlock();
                        return Err(error.into());
                    }
                };
                if lock_meta.file_type().is_symlink()
                    || (opened_meta.dev(), opened_meta.ino()) != (lock_meta.dev(), lock_meta.ino())
                {
                    let _ = file.unlock();
                    return Err(GameRetentionError::GenerationInUse(canon_gen));
                }
                Ok(Self {
                    _file: file,
                    generation: canon_gen,
                    lock_path,
                })
            }
            Err(TryLockError::WouldBlock) => Err(GameRetentionError::GenerationInUse(canon_gen)),
            Err(TryLockError::Error(error)) => Err(GameRetentionError::Io(error)),
        }
    }

    /// Return the canonical path of the locked `generation-*` directory.
    pub fn generation(&self) -> &Path {
        &self.generation
    }

    /// Return the path of the sibling advisory `.lock` file.
    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }
}

impl Drop for GameGenerationLock {
    fn drop(&mut self) {
        // Explicitly release the advisory `flock` before closing the FD so a concurrent
        // sibling test thread in the `fork()..execve()` window cannot keep `LOCK_SH`
        // alive via an inherited duplicate file descriptor.
        let _ = self._file.unlock();
    }
}

// Validate `path` is non-empty, absolute, and free of NUL and `..` components.
fn normalize_retention_path(path: &Path) -> Result<PathBuf, GameRetentionError> {
    if path.as_os_str().is_empty()
        || !path.is_absolute()
        || path.to_str().is_some_and(|s| s.contains('\0'))
    {
        return Err(GameRetentionError::NotAChild(path.to_path_buf()));
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => return Err(GameRetentionError::NotAChild(path.to_path_buf())),
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(GameRetentionError::NotAChild(path.to_path_buf()));
    }
    Ok(normalized)
}

// Walk `normalized` via `lstat` to refuse symlinks and non-directory parent entries.
fn check_retention_ancestors_not_symlink(normalized: &Path) -> Result<(), GameRetentionError> {
    let mut cursor = PathBuf::new();
    for component in normalized.components() {
        cursor.push(component.as_os_str());
        let meta = fs::symlink_metadata(&cursor)?;
        if meta.file_type().is_symlink() {
            return Err(GameRetentionError::SymlinkRefused(cursor));
        }
        if cursor != normalized && !meta.file_type().is_dir() {
            return Err(GameRetentionError::UnsafeEntry(cursor));
        }
    }
    Ok(())
}

// Compute the sibling advisory lock file path `<root>/.<gen_name>.lock`.
fn sibling_lock_path(root: &Path, gen_name: &str) -> PathBuf {
    root.join(format!(".{gen_name}.lock"))
}

// Open `path` with `O_NOFOLLOW`, rejecting symlinks, non-regular files, and `(dev, ino)` swaps.
fn open_lock_file(path: &Path, create: bool) -> Result<File, GameRetentionError> {
    if !create {
        match fs::symlink_metadata(path) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(GameRetentionError::SymlinkRefused(path.to_path_buf()));
                }
                if !meta.file_type().is_file() {
                    return Err(GameRetentionError::UnsafeEntry(path.to_path_buf()));
                }
            }
            Err(error) => return Err(GameRetentionError::Io(error)),
        }
    } else if let Ok(meta) = fs::symlink_metadata(path) {
        if meta.file_type().is_symlink() {
            return Err(GameRetentionError::SymlinkRefused(path.to_path_buf()));
        }
        if !meta.file_type().is_file() {
            return Err(GameRetentionError::UnsafeEntry(path.to_path_buf()));
        }
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true).custom_flags(libc_o_nofollow());
    if create {
        opts.create(true);
    }
    let file = opts.open(path).map_err(|error| {
        if error.raw_os_error() == Some(40) {
            // ELOOP from O_NOFOLLOW
            GameRetentionError::SymlinkRefused(path.to_path_buf())
        } else {
            GameRetentionError::Io(error)
        }
    })?;
    let meta = file.metadata()?;
    if !meta.is_file() {
        return Err(GameRetentionError::UnsafeEntry(path.to_path_buf()));
    }
    if let Ok(link_meta) = fs::symlink_metadata(path) {
        if (meta.dev(), meta.ino()) != (link_meta.dev(), link_meta.ino()) {
            return Err(GameRetentionError::SymlinkRefused(path.to_path_buf()));
        }
    }
    Ok(file)
}

// Return Linux `O_NOFOLLOW` bitmask for the current CPU architecture.
fn libc_o_nofollow() -> i32 {
    if cfg!(any(target_arch = "arm", target_arch = "aarch64")) {
        0o100_000
    } else {
        0o400_000
    }
}

// Verify `dir` exists as a real directory and not a symlink.
fn check_real_dir_no_symlink(dir: &Path) -> Result<(), GameRetentionError> {
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() {
        return Err(GameRetentionError::SymlinkRefused(dir.to_path_buf()));
    }
    if !meta.file_type().is_dir() {
        return Err(GameRetentionError::UnsafeEntry(dir.to_path_buf()));
    }
    Ok(())
}

// Verify `candidate` is a direct non-symlink `generation-*` child of `canon_root`.
fn validate_direct_generation_child(
    canon_root: &Path,
    candidate: &Path,
) -> Result<(String, PathBuf), GameRetentionError> {
    let normalized = normalize_retention_path(candidate)?;
    check_retention_ancestors_not_symlink(&normalized)?;
    let Some(parent) = normalized.parent() else {
        return Err(GameRetentionError::NotAChild(normalized));
    };
    let Some(name) = normalized
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned)
    else {
        return Err(GameRetentionError::NotAChild(normalized));
    };
    if !name.starts_with("generation-") {
        return Err(GameRetentionError::NotAChild(normalized));
    }
    check_real_dir_no_symlink(parent)?;
    if parent.canonicalize()? != canon_root {
        return Err(GameRetentionError::NotAChild(normalized));
    }
    let child_path = canon_root.join(&name);
    check_real_dir_no_symlink(&child_path)?;
    Ok((name, child_path))
}

// Probe non-blocking exclusive lock on a generation's sibling lock file to see
// whether another process currently holds a shared [`GameGenerationLock`].
fn is_lock_held(
    canon_root: &Path,
    gen_name: &str,
    gen_path: &Path,
) -> Result<bool, GameRetentionError> {
    let lock_path = sibling_lock_path(canon_root, gen_name);
    match open_lock_file(&lock_path, false) {
        Ok(file) => match file.try_lock() {
            Ok(()) => {
                let _ = file.unlock();
                Ok(false)
            }
            Err(TryLockError::WouldBlock) => Ok(true),
            Err(TryLockError::Error(error)) => Err(GameRetentionError::Io(error)),
        },
        Err(GameRetentionError::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(GameRetentionError::SymlinkRefused(_)) => {
            Err(GameRetentionError::SymlinkRefused(lock_path))
        }
        Err(GameRetentionError::UnsafeEntry(_)) => {
            Err(GameRetentionError::UnsafeEntry(gen_path.to_path_buf()))
        }
        Err(error) => Err(error),
    }
}

// Acquire an exclusive advisory lock on `gen_name`'s sibling lock file prior to eviction.
fn acquire_exclusive_lock_for_evict(
    canon_root: &Path,
    gen_name: &str,
    gen_path: &Path,
) -> Result<(File, PathBuf), GameRetentionError> {
    let lock_path = sibling_lock_path(canon_root, gen_name);
    let file = open_lock_file(&lock_path, true)?;
    match file.try_lock() {
        Ok(()) => Ok((file, lock_path)),
        Err(TryLockError::WouldBlock) => {
            Err(GameRetentionError::GenerationInUse(gen_path.to_path_buf()))
        }
        Err(TryLockError::Error(error)) => Err(GameRetentionError::Io(error)),
    }
}

/// Walk a real directory tree without following symlinks, returning total regular-file bytes
/// and an ordered list of files and directories for safe bottom-up removal.
fn inspect_real_dir_tree(
    root: &Path,
) -> Result<(u64, Vec<PathBuf>, Vec<PathBuf>), GameRetentionError> {
    check_real_dir_no_symlink(root)?;
    let mut total_bytes = 0u64;
    let mut files = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut entries_seen = 0usize;

    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_TOLERATED_DEPTH {
            return Err(GameRetentionError::UnsafeEntry(dir));
        }
        for entry in fs::read_dir(&dir)? {
            entries_seen += 1;
            if entries_seen > MAX_TOLERATED_ENTRIES {
                return Err(GameRetentionError::UnsafeEntry(dir));
            }
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                return Err(GameRetentionError::SymlinkRefused(path));
            }
            if meta.file_type().is_dir() {
                dirs.push(path.clone());
                stack.push((path, depth + 1));
            } else if meta.file_type().is_file() {
                total_bytes = total_bytes.saturating_add(meta.len());
                files.push(path);
            } else {
                return Err(GameRetentionError::UnsafeEntry(path));
            }
        }
    }
    Ok((total_bytes, files, dirs))
}

/// Remove a directory tree strictly verified to contain no symlinks.
fn remove_verified_real_tree(root: &Path) -> Result<u64, GameRetentionError> {
    let (bytes, files, dirs) = inspect_real_dir_tree(root)?;
    for file in files {
        fs::remove_file(file)?;
    }
    for dir in dirs.into_iter().rev() {
        fs::remove_dir(dir)?;
    }
    Ok(bytes)
}

/// Explicitly evict one published game generation under `output_root`, returning freed bytes.
///
/// Refuses deleting `active`, any generation held by [`GameGenerationLock`], any path outside
/// `output_root`, or any tree containing symlinks. Holds the exclusive advisory lock across
/// verification and directory removal to prevent concurrent [`GameGenerationLock::acquire`] races.
pub fn evict_relink_game_generation(
    output_root: &Path,
    generation: &Path,
    active: Option<&Path>,
) -> Result<u64, GameRetentionError> {
    let normalized_root = normalize_retention_path(output_root)?;
    check_retention_ancestors_not_symlink(&normalized_root)?;
    check_real_dir_no_symlink(&normalized_root)?;
    let canon_root = normalized_root.canonicalize()?;
    let (target_name, target_path) = validate_direct_generation_child(&canon_root, generation)?;

    if let Some(active_path) = active {
        let (active_name, _) = validate_direct_generation_child(&canon_root, active_path)?;
        if active_name == target_name {
            return Err(GameRetentionError::ActiveGenerationProtected(target_path));
        }
    }

    let (held_lock, lock_path) =
        acquire_exclusive_lock_for_evict(&canon_root, &target_name, &target_path)?;
    let result = (|| -> Result<u64, GameRetentionError> {
        check_real_dir_no_symlink(&target_path)?;
        let freed = remove_verified_real_tree(&target_path)?;
        let _ = fs::remove_file(lock_path);
        Ok(freed)
    })();
    let _ = held_lock.unlock();
    drop(held_lock);
    let freed = result?;
    Ok(freed)
}

// Read `artifact.manifest` (or directory fallback) mtime in nanoseconds for rollback ordering.
fn manifest_mtime_nanos(generation: &Path) -> u128 {
    let target = generation.join(MANIFEST_NAME);
    fs::symlink_metadata(&target)
        .or_else(|_| fs::symlink_metadata(generation))
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos())
}

/// Enforce retention (`active` + up to `policy.keep_rollbacks` last-good rollback
/// generations) and bounded disk usage (`policy.max_bytes`) under `output_root`.
///
/// Never deletes `active`, any path in `in_use`, or any generation locked by
/// [`GameGenerationLock`]. Never traverses symlinks (`SymlinkRefused`). Also
/// removes stale non-active `staging-*` directories.
pub fn prune_relink_game_generations(
    request: &GameRetentionRequest<'_>,
) -> Result<GameRetentionReport, GameRetentionError> {
    // 1. Validate `output_root` and resolve protected (`active` + `in_use`) and ranked rollbacks.
    let normalized_root = normalize_retention_path(request.output_root)?;
    check_retention_ancestors_not_symlink(&normalized_root)?;
    check_real_dir_no_symlink(&normalized_root)?;
    let canon_root = normalized_root.canonicalize()?;

    let active_name = if let Some(active_path) = request.active {
        let (name, path) = validate_direct_generation_child(&canon_root, active_path)?;
        verify_relink_game_generation(&path)
            .map_err(GameRetentionError::InvalidActiveGeneration)?;
        Some(name)
    } else {
        None
    };

    let mut protected_names = BTreeSet::new();
    if let Some(ref name) = active_name {
        protected_names.insert(name.clone());
    }
    for path in request.in_use {
        let (name, _) = validate_direct_generation_child(&canon_root, path)?;
        protected_names.insert(name);
    }

    let mut rollback_rank = std::collections::BTreeMap::new();
    for (idx, path) in request.rollback_order.iter().enumerate() {
        let (name, _) = validate_direct_generation_child(&canon_root, path)?;
        rollback_rank.entry(name).or_insert(idx);
    }

    // 2. Bounded scan of `output_root` into protected, rollback, and stale-staging buckets.
    let mut report = GameRetentionReport::default();
    let mut entries = fs::read_dir(&canon_root)?;
    let mut seen_entries = Vec::new();
    for entry in entries.by_ref().take(MAX_RETENTION_SCAN_ENTRIES) {
        seen_entries.push(entry?);
    }
    report.truncated = entries.next().is_some();

    struct Candidate {
        name: String,
        path: PathBuf,
        bytes: u64,
        explicit_rank: Option<usize>,
        mtime_nanos: u128,
        verified: bool,
    }

    let mut protected_entries: Vec<(String, PathBuf, u64)> = Vec::new();
    let mut rollback_candidates: Vec<Candidate> = Vec::new();
    let mut staging_candidates: Vec<PathBuf> = Vec::new();
    let mut seen_names = BTreeSet::new();

    for entry in seen_entries {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str().map(str::to_owned) else {
            continue;
        };
        let path = canon_root.join(&name);
        if name.starts_with("staging-") {
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                return Err(GameRetentionError::SymlinkRefused(path));
            }
            if meta.file_type().is_dir() && !is_active_staging(&path) {
                // Validate tree has no symlinks before scheduling removal.
                inspect_real_dir_tree(&path)?;
                staging_candidates.push(path);
            }
            continue;
        }
        if !name.starts_with("generation-") {
            continue;
        }
        seen_names.insert(name.clone());
        let (bytes, _, _) = inspect_real_dir_tree(&path)?;
        if is_lock_held(&canon_root, &name, &path)? || protected_names.contains(&name) {
            protected_entries.push((name, path, bytes));
        } else {
            let verified = verify_relink_game_generation(&path).is_ok();
            let explicit_rank = rollback_rank.get(&name).copied();
            let mtime_nanos = manifest_mtime_nanos(&path);
            rollback_candidates.push(Candidate {
                name,
                path,
                bytes,
                explicit_rank,
                mtime_nanos,
                verified,
            });
        }
    }

    // Ensure any protected entry beyond the scan limit is still accounted for in kept/retained_bytes.
    for name in &protected_names {
        if !seen_names.contains(name) {
            let path = canon_root.join(name);
            let (bytes, _, _) = inspect_real_dir_tree(&path)?;
            protected_entries.push((name.clone(), path, bytes));
        }
    }

    // Put active first (if present), then other protected/in-use entries deterministically.
    protected_entries.sort_by(|a, b| {
        let a_active = active_name.as_deref() == Some(a.0.as_str());
        let b_active = active_name.as_deref() == Some(b.0.as_str());
        b_active.cmp(&a_active).then_with(|| a.0.cmp(&b.0))
    });

    // 3. Keep `active`/in-use/locked generations, then verified rollbacks within count/disk budget.
    for (_, path, bytes) in protected_entries {
        report.retained_bytes = report.retained_bytes.saturating_add(bytes);
        report.kept.push(path);
    }

    // Separate verified rollbacks from damaged/corrupt ones.
    let (mut verified_rollbacks, corrupt_rollbacks): (Vec<_>, Vec<_>) =
        rollback_candidates.into_iter().partition(|c| c.verified);

    // Explicit caller rollback_order comes first (ascending index), then mtime newest-first,
    // then directory name ascending for determinism.
    verified_rollbacks.sort_by_key(|c| match c.explicit_rank {
        Some(idx) => (0u8, idx, Reverse(0u128), String::new()),
        None => (1u8, 0usize, Reverse(c.mtime_nanos), c.name.clone()),
    });

    let mut kept_rollbacks = 0usize;
    let mut to_evict = corrupt_rollbacks;
    for candidate in verified_rollbacks {
        let within_count = kept_rollbacks < request.policy.keep_rollbacks;
        let within_budget =
            report.retained_bytes.saturating_add(candidate.bytes) <= request.policy.max_bytes;
        if within_count && within_budget {
            kept_rollbacks += 1;
            report.retained_bytes = report.retained_bytes.saturating_add(candidate.bytes);
            report.kept.push(candidate.path);
        } else {
            to_evict.push(candidate);
        }
    }

    // 4. Evict excess/corrupt generations under exclusive lock and delete stale `staging-*` trees.
    for candidate in to_evict {
        match acquire_exclusive_lock_for_evict(&canon_root, &candidate.name, &candidate.path) {
            Ok((held_lock, lock_path)) => {
                let res = (|| -> Result<u64, GameRetentionError> {
                    check_real_dir_no_symlink(&candidate.path)?;
                    let freed = remove_verified_real_tree(&candidate.path)?;
                    let _ = fs::remove_file(lock_path);
                    Ok(freed)
                })();
                let _ = held_lock.unlock();
                drop(held_lock);
                let freed = res?;
                report.freed_bytes = report.freed_bytes.saturating_add(freed);
                report.removed.push(candidate.path);
            }
            Err(GameRetentionError::GenerationInUse(_)) => {
                // Concurrent GameGenerationLock::acquire took the shared lock; keep safely.
                report.retained_bytes = report.retained_bytes.saturating_add(candidate.bytes);
                report.kept.push(candidate.path);
            }
            Err(error) => return Err(error),
        }
    }

    for staging in staging_candidates {
        let freed = remove_verified_real_tree(&staging)?;
        report.freed_bytes = report.freed_bytes.saturating_add(freed);
        report.removed_staging.push(staging);
    }

    report.over_budget = report.retained_bytes > request.policy.max_bytes;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let base =
                fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = base.join(format!(
                "oot-relink-game-unit-{}-{}-{seq}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn flatpak_game_launch_unshares_network_and_grants_only_named_directories() {
        let compiler = CompilerIdentity::new("clang version 22.1.8").unwrap();
        let target = TargetTriple::new("x86_64-unknown-linux-gnu").unwrap();
        let mut spec = GameBuildSpec::new(
            PathBuf::from("/b/src"),
            PathBuf::from("/b/extracted"),
            PathBuf::from("/b/cpm"),
            PathBuf::from("/b/venv/bin/python"),
            GameSandbox::Flatpak {
                flatpak: PathBuf::from("/usr/bin/flatpak"),
                home: PathBuf::from("/h"),
                data_home: PathBuf::from("/h/.local/share"),
                runtime_dir: PathBuf::from("/run/user/1"),
                sdk_ref: super::super::DEFAULT_SDK_REF.to_owned(),
            },
            "a".repeat(64),
            compiler,
            target,
        );
        spec.read_only_dirs.push(PathBuf::from("/b/venv"));
        spec.jobs = 4;

        let start = launch_game(&spec, Path::new("/b/scratch")).unwrap();
        assert_eq!(start.program, Path::new("/usr/bin/flatpak"));
        let args: Vec<String> = start
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        for want in [
            "--unshare=network",
            "--nofilesystem=host",
            "--nofilesystem=home",
            "--command=/b/venv/bin/python",
            "--cwd=/b/src",
            "--filesystem=/b/scratch",
            "--filesystem=/b/src",
            "--filesystem=/b/cpm:ro",
            "--filesystem=/b/extracted:ro",
            "--filesystem=/b/venv:ro",
            "--env=RX_RELEASE=1",
            "--env=RX_CPM=/b/cpm",
        ] {
            assert!(args.iter().any(|arg| arg == want), "missing {want}");
        }
        assert!(
            !args
                .iter()
                .any(|arg| arg.contains("RELINK_NGX_SDK") || arg.contains("RX_VK_ONLY")),
            "RELINK_NGX_SDK and RX_VK_ONLY must stay unset"
        );
        let tail = &args[args.len() - 15..];
        assert_eq!(
            tail,
            [
                "org.freedesktop.Sdk//26.08",
                "-I",
                "-u",
                "nx2/make_game.py",
                "--exefs",
                "/b/extracted/exefs",
                "--romfs",
                "/b/extracted/romfs",
                "--out",
                "/b/scratch/out",
                "--work",
                "/b/scratch/work",
                "--jobs",
                "4",
                "--progress-lines",
            ]
        );
        let keys: BTreeSet<String> = start
            .env
            .iter()
            .map(|(k, _)| k.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            keys,
            ["HOME", "PATH", "XDG_DATA_HOME", "XDG_RUNTIME_DIR"]
                .map(String::from)
                .into()
        );
    }

    #[test]
    fn retention_refuses_symlinks_in_output_root_and_rejects_non_child_paths() {
        let temp = TempDir::new();
        let real = temp.0.join("real");
        fs::create_dir(&real).unwrap();
        let link = temp.0.join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let policy = GameRetentionPolicy::default();
        let err = prune_relink_game_generations(&GameRetentionRequest {
            output_root: &link,
            active: None,
            rollback_order: &[],
            in_use: &[],
            policy: &policy,
        })
        .unwrap_err();
        assert!(matches!(err, GameRetentionError::SymlinkRefused(_)));

        let outside = temp.0.join("generation-outside");
        fs::create_dir(&outside).unwrap();
        let err = evict_relink_game_generation(&real, &outside, None).unwrap_err();
        assert!(matches!(err, GameRetentionError::NotAChild(_)));
    }
}
