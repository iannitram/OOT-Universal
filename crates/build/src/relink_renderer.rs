//! Game-free build of the pinned ProjectReLink `relink_vk.so` renderer (Linux).
//!
//! Runs `python -I -u nx2/build.py --standalone --jobs N` with `RX_VK_ONLY=1 RX_RELEASE=1`
//! against a staged, patched source tree (see [`crate::relink_source`]). At the pinned
//! commit that mode needs no game input: it compiles the Vulkan back end alone. The worker
//! runs through the contained runner with a cleared environment and, in the Flatpak mode,
//! with the network unshared and no host or home access beyond the named directories.
//!
//! The result must be an ELF64 x86-64 `ET_DYN` shared object whose `DT_NEEDED` closure stays
//! inside an allowlist. It is published as an immutable generation holding only
//! `relink_vk.so` and `artifact.manifest`. Nothing here reads game data.
//!
//! Provisional: the real compile is an ignored, compiler-gated test, and the Flatpak argument
//! list follows the earlier hand run but has not been run from this code on a device.
//!
//! ## Remaining / Implementation Guide (`U07`, `U13`, `M12`, `M13`)
//! - **Implemented today:** Linux standalone Vulkan renderer build (`relink_vk.so`) via
//!   `RX_VK_ONLY=1 RX_RELEASE=1`, ELF64 x86-64 `ET_DYN` + `DT_NEEDED` allowlist verification,
//!   and Flatpak/direct worker containment.
//! - **Missing:**
//!   1. **Metal backend build flags (`U07`, `M12`):** Add a macOS Apple Metal renderer build
//!      path (`aarch64-apple-darwin`) that invokes `metal -c` /
//!      `metallib` using `oot_platform_support::apple_metal::AppleMetalTarget::compile_flags`,
//!      validates scratch volume capacity via `assess_scratch_volume` (2 GiB floor, APFS
//!      redirect), and keys shader libraries with `canonicalize_metal_cache_key`.
//!   2. **Upscaling build hooks (`U13`, `M13`):** Wire native FSR-Vulkan build flags/shaders
//!      on Vulkan targets and MetalFX linkage/flags on Apple targets while keeping
//!      `RELINK_NGX_SDK` unset and folding the upscaler backend/version token into cache keys.
//! - **Invariants to preserve:** `R28` (renderer builds stay 100% game-free and never ship
//!   prebuilt in releases), `M10` (scrub `InstalledDir:`/`Target:` and host paths from cache
//!   keys and logs), and bounded worker timeouts/output capture.

use super::worker::{run_worker, WorkerSpec};
use super::{
    check_cancelled, create_staging_dir, encode_hex, fs, io, open_regular_file, validate_linux_elf,
    BuildError, ElfRole, VerifyError, MANIFEST_NAME,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Artifact id carried by the manifest of a renderer generation.
pub const RELINK_RENDERER_ARTIFACT_ID: &str = "oot-build.relink-renderer-linux.v1";
/// The ReLink version string the build stamps; the pin is v0.7.9.2.
pub const RELINK_VERSION: &str = "v0.7.9.2";
/// Libraries the renderer may list as `DT_NEEDED`: the glibc set. The link uses
/// `-static-libstdc++ -static-libgcc -ldl -lpthread -lm`; Vulkan is loaded at run time.
pub const DEFAULT_ALLOWED_NEEDED: [&str; 6] = [
    "libc.so.6",
    "libm.so.6",
    "libdl.so.2",
    "libpthread.so.0",
    "librt.so.1",
    "ld-linux-x86-64.so.2",
];
/// The user Flatpak SDK the owner ruled.
pub const DEFAULT_SDK_REF: &str = "org.freedesktop.Sdk//26.08";
/// `PATH` inside the SDK sandbox: the llvm22 extension first.
pub const DEFAULT_SDK_PATH: [&str; 2] = ["/usr/lib/sdk/llvm22/bin", "/usr/bin"];

const RENDERER_NAME: &str = "relink_vk.so";
const SCRATCH_NAME: &str = "scratch";
const LOG_NAME: &str = "worker.log";
const MAX_RENDERER_BYTES: u64 = 128 * 1024 * 1024;
const MAX_MANIFEST_BYTES: usize = 4096;
const MAX_JOBS: u32 = 64;
const MAX_LOG_BYTES: u64 = 64 * 1024;
const MAX_DYNAMIC_BYTES: u64 = 64 * 1024;
const MAX_STRTAB_BYTES: u64 = 1024 * 1024;
const MAX_PHNUM: u64 = 256;
const PHDR_SIZE: u64 = 56;

/// How the worker is started.
#[derive(Debug, Clone)]
pub enum RendererSandbox {
    /// Start `python` directly with a cleared environment. For fake-worker tests, or when the
    /// caller is already inside the SDK and has unshared the network itself.
    Direct,
    /// `flatpak run --devel` of the user SDK, with the network unshared, no host or home
    /// filesystem and only the directories the build needs.
    Flatpak {
        /// Absolute path of the `flatpak` program.
        flatpak: PathBuf,
        /// `HOME` and `XDG_DATA_HOME` of the host process, so Flatpak finds the user install.
        home: PathBuf,
        data_home: PathBuf,
        /// `XDG_RUNTIME_DIR` of the host process.
        runtime_dir: PathBuf,
        /// Normally [`DEFAULT_SDK_REF`].
        sdk_ref: String,
    },
}

/// What to build and how.
#[derive(Debug, Clone)]
pub struct RendererBuildSpec {
    /// Staged, patched source tree (absolute). It is only read.
    pub source: PathBuf,
    /// The `RX_CPM` directory, laid out by `tools/probes/steamos/prepare_cpm.sh` (absolute).
    pub cpm: PathBuf,
    /// Absolute path of the Python 3 program, as seen inside the sandbox.
    pub python: PathBuf,
    /// Further read-only directories the sandbox needs (for example the Python venv).
    pub read_only_dirs: Vec<PathBuf>,
    /// `PATH` entries as seen inside the sandbox; must hold clang, clang++, lld and `nm`.
    pub tool_path: Vec<PathBuf>,
    /// `PKG_CONFIG_PATH` and `PKG_CONFIG_LIBDIR` entries as seen inside the sandbox.
    pub pkg_config_path: Vec<PathBuf>,
    /// Parallel compile jobs, 1 to 64.
    pub jobs: u32,
    pub sandbox: RendererSandbox,
    /// Longest the build may run.
    pub deadline: Duration,
    /// Sonames the finished library may need; see [`DEFAULT_ALLOWED_NEEDED`].
    pub allowed_needed: Vec<String>,
    /// Optional U13 upscaler build hook (`Some(UpscalerCapability::FsrVulkan)` on Linux).
    pub upscaling: Option<oot_contracts::UpscalerCapability>,
}

impl RendererBuildSpec {
    /// A spec with the defaults: two jobs, one hour, the glibc allowlist, the SDK `PATH`.
    pub fn new(source: PathBuf, cpm: PathBuf, python: PathBuf, sandbox: RendererSandbox) -> Self {
        Self {
            source,
            cpm,
            python,
            read_only_dirs: Vec::new(),
            tool_path: DEFAULT_SDK_PATH.iter().map(PathBuf::from).collect(),
            pkg_config_path: Vec::new(),
            jobs: 2,
            sandbox,
            deadline: Duration::from_secs(3600),
            allowed_needed: DEFAULT_ALLOWED_NEEDED
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
            upscaling: None,
        }
    }

    /// Enables or disables an optional U13 upscaler build hook on this renderer spec.
    pub fn with_upscaling(mut self, upscaling: Option<oot_contracts::UpscalerCapability>) -> Self {
        self.upscaling = upscaling;
        self
    }
}

/// Verified record of a renderer generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RendererRecord {
    pub format_version: u32,
    pub artifact_id: String,
    pub size: u64,
    pub sha256: String,
    /// The `DT_NEEDED` sonames, sorted and unique.
    pub needed: Vec<String>,
}

/// Construct an `InvalidInput` [`BuildError`] with a static diagnostic message.
pub(crate) fn invalid(message: &'static str) -> BuildError {
    io::Error::new(io::ErrorKind::InvalidInput, message).into()
}

// Construct an `InvalidSharedLibraryManifest` verification error.
fn bad_manifest(reason: &'static str) -> VerifyError {
    VerifyError::InvalidSharedLibraryManifest(reason)
}

/// Validate that `path` is non-empty UTF-8 free of `:`, `=`, `,`, and control
/// characters so it can safely appear inside `--filesystem=`, `--env=`, or `PATH`.
pub(crate) fn plain_text(path: &Path) -> Result<&str, BuildError> {
    path.to_str()
        .filter(|text| {
            !text.is_empty()
                && !text.contains([':', '=', ','])
                && !text.chars().any(char::is_control)
        })
        .ok_or_else(|| invalid("paths must be plain UTF-8 without ':', '=', ',' or control chars"))
}

/// Normalize an absolute path by stripping trailing `/` and `.` components while
/// rejecting empty, relative, NUL-containing, or `..` (`ParentDir`) paths.
pub(crate) fn normalize_absolute_no_parent(
    path: &Path,
    what: &'static str,
) -> Result<PathBuf, BuildError> {
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return Err(invalid(what));
    }
    if path.to_str().is_some_and(|s| s.contains('\0')) {
        return Err(invalid(what));
    }
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => return Err(invalid(what)),
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(invalid(what));
    }
    Ok(normalized)
}

/// Normalize an absolute path without `..` and enforce [`plain_text`] safety.
pub(crate) fn normalize_plain_absolute(
    path: &Path,
    what: &'static str,
) -> Result<PathBuf, BuildError> {
    let normalized = normalize_absolute_no_parent(path, what)?;
    plain_text(&normalized)?;
    Ok(normalized)
}

/// Walk `normalized` component by component via `lstat`, rejecting any existing
/// symlink or non-directory ancestor before creation or sandbox mounting.
pub(crate) fn check_existing_ancestors_not_symlink(
    normalized: &Path,
    what: &'static str,
) -> Result<(), BuildError> {
    let mut cursor = PathBuf::new();
    for component in normalized.components() {
        cursor.push(component.as_os_str());
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(invalid(what));
                }
                if cursor != normalized && !meta.file_type().is_dir() {
                    return Err(invalid(what));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Verify `<source>/<dir>/<file>` exists as a non-symlink directory and regular file.
pub(crate) fn require_regular_script(
    source: &Path,
    dir: &str,
    file: &str,
    what: &'static str,
) -> Result<(), BuildError> {
    let sub = source.join(dir);
    let sub_meta = fs::symlink_metadata(&sub).map_err(|_| invalid(what))?;
    if sub_meta.file_type().is_symlink() || !sub_meta.file_type().is_dir() {
        return Err(invalid(what));
    }
    let script = sub.join(file);
    let script_meta = fs::symlink_metadata(&script).map_err(|_| invalid(what))?;
    if script_meta.file_type().is_symlink() || !script_meta.file_type().is_file() {
        return Err(invalid(what));
    }
    Ok(())
}

/// Validate `output_root` has no symlink ancestors, create it if missing, and
/// return its canonical real directory path.
pub(crate) fn prepare_output_root(output_root: &Path) -> Result<PathBuf, BuildError> {
    let normalized = normalize_absolute_no_parent(
        output_root,
        "output root must be an absolute path without '..'",
    )?;
    check_existing_ancestors_not_symlink(
        &normalized,
        "output root and its ancestors must not be symlinks",
    )?;
    fs::create_dir_all(&normalized)?;
    let meta = fs::symlink_metadata(&normalized)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(invalid("output root must be a real directory"));
    }
    Ok(normalized.canonicalize()?)
}

// Validate and join absolute colon-free path entries into a `:`-separated list.
fn join_paths(paths: &[PathBuf]) -> Result<String, BuildError> {
    let mut parts = Vec::with_capacity(paths.len());
    for path in paths {
        let normalized = normalize_plain_absolute(
            path,
            "PATH and PKG_CONFIG_PATH entries must be absolute paths without '..'",
        )?;
        parts.push(normalized.to_string_lossy().into_owned());
    }
    Ok(parts.join(":"))
}

/// Shared scrubbed environment fields for ReLink Python workers. Nothing is inherited.
pub(crate) fn base_sandbox_env(
    tool_path: &[PathBuf],
    pkg_config_path: &[PathBuf],
    cpm: &Path,
    scratch: &Path,
) -> Result<Vec<(String, String)>, BuildError> {
    let mut env = vec![
        ("PATH".to_owned(), join_paths(tool_path)?),
        (
            "HOME".to_owned(),
            plain_text(&scratch.join("home"))?.to_owned(),
        ),
        (
            "TMPDIR".to_owned(),
            plain_text(&scratch.join("tmp"))?.to_owned(),
        ),
        ("LANG".to_owned(), "C.UTF-8".to_owned()),
        ("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned()),
        ("RX_RELEASE".to_owned(), "1".to_owned()),
        ("RX_CPM".to_owned(), plain_text(cpm)?.to_owned()),
        ("RELINK_VERSION".to_owned(), RELINK_VERSION.to_owned()),
    ];
    if !pkg_config_path.is_empty() {
        let list = join_paths(pkg_config_path)?;
        env.push(("PKG_CONFIG_PATH".to_owned(), list.clone()));
        env.push(("PKG_CONFIG_LIBDIR".to_owned(), list));
    }
    Ok(env)
}

/// The scrubbed build environment, seen inside the sandbox. Nothing is inherited.
// Extend the scrubbed sandbox environment with standalone renderer flags (`RX_VK_ONLY=1`).
fn build_env(
    spec: &RendererBuildSpec,
    scratch: &Path,
) -> Result<Vec<(String, String)>, BuildError> {
    let mut env = base_sandbox_env(&spec.tool_path, &spec.pkg_config_path, &spec.cpm, scratch)?;
    env.push(("RX_VK_ONLY".to_owned(), "1".to_owned()));
    env.push((
        "OOT_WORK".to_owned(),
        plain_text(&scratch.join("work"))?.to_owned(),
    ));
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
                "Linux Vulkan renderer build does not support MetalFX upscaling",
            ));
        }
    }
    debug_assert!(!env.iter().any(|(k, _)| k == "RELINK_NGX_SDK"));
    Ok(env)
}

// Build the fixed `python -I -u nx2/build.py --standalone --jobs N` argument list.
fn build_args(spec: &RendererBuildSpec) -> Vec<OsString> {
    vec![
        "-I".into(),
        "-u".into(),
        "nx2/build.py".into(),
        "--standalone".into(),
        "--jobs".into(),
        spec.jobs.to_string().into(),
    ]
}

/// The program, its arguments and the environment of the process that is started. The
/// environment is always applied to a cleared one.
pub(crate) struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(OsString, OsString)>,
}

// Format a Flatpak `--filesystem=<path><suffix>` bind-mount flag after plain-text validation.
fn flatpak_dir(path: &Path, suffix: &str) -> Result<OsString, BuildError> {
    Ok(format!("--filesystem={}{suffix}", plain_text(path)?).into())
}

/// Shared direct/Flatpak sandbox launch builder for ReLink Python workers.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_sandbox_launch(
    sandbox: &RendererSandbox,
    python: &Path,
    source: &Path,
    source_writable: bool,
    cpm: &Path,
    scratch: &Path,
    extra_read_only_dirs: &[PathBuf],
    read_only_dirs: &[PathBuf],
    env: Vec<(String, String)>,
    script_args: Vec<OsString>,
) -> Result<Launch, BuildError> {
    let python = normalize_plain_absolute(python, "python must be an absolute path without '..'")?;
    let source = normalize_plain_absolute(source, "source must be an absolute path without '..'")?;
    let cpm = normalize_plain_absolute(cpm, "RX_CPM must be an absolute path without '..'")?;
    let scratch =
        normalize_plain_absolute(scratch, "scratch must be an absolute path without '..'")?;
    let mut normalized_extra = Vec::with_capacity(extra_read_only_dirs.len());
    for dir in extra_read_only_dirs {
        normalized_extra.push(normalize_plain_absolute(
            dir,
            "read-only directory must be an absolute path without '..'",
        )?);
    }
    let mut normalized_ro = Vec::with_capacity(read_only_dirs.len());
    for dir in read_only_dirs {
        normalized_ro.push(normalize_plain_absolute(
            dir,
            "read_only_dirs entries must be absolute paths without '..'",
        )?);
    }
    match sandbox {
        RendererSandbox::Direct => Ok(Launch {
            program: python,
            args: script_args,
            env: env
                .into_iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
        }),
        RendererSandbox::Flatpak {
            flatpak,
            home,
            data_home,
            runtime_dir,
            sdk_ref,
        } => {
            if sdk_ref.is_empty()
                || sdk_ref.starts_with('-')
                || sdk_ref.contains(char::is_whitespace)
                || sdk_ref.chars().any(char::is_control)
            {
                return Err(invalid("invalid Flatpak SDK reference"));
            }
            let flatpak =
                normalize_plain_absolute(flatpak, "flatpak must be an absolute path without '..'")?;
            let home =
                normalize_plain_absolute(home, "home must be an absolute path without '..'")?;
            let data_home = normalize_plain_absolute(
                data_home,
                "data_home must be an absolute path without '..'",
            )?;
            let runtime_dir = normalize_plain_absolute(
                runtime_dir,
                "runtime_dir must be an absolute path without '..'",
            )?;
            let mut args: Vec<OsString> = vec![
                "run".into(),
                "--devel".into(),
                "--unshare=network".into(),
                "--nofilesystem=host".into(),
                "--nofilesystem=home".into(),
                format!("--command={}", plain_text(&python)?).into(),
                format!("--cwd={}", plain_text(&source)?).into(),
                flatpak_dir(&scratch, "")?,
                flatpak_dir(&source, if source_writable { "" } else { ":ro" })?,
                flatpak_dir(&cpm, ":ro")?,
            ];
            for dir in &normalized_extra {
                args.push(flatpak_dir(dir, ":ro")?);
            }
            for dir in &normalized_ro {
                args.push(flatpak_dir(dir, ":ro")?);
            }
            for (key, value) in env {
                args.push(format!("--env={key}={value}").into());
            }
            args.push(sdk_ref.clone().into());
            args.extend(script_args);
            Ok(Launch {
                program: flatpak,
                args,
                env: vec![
                    ("HOME".into(), home.into_os_string()),
                    ("XDG_DATA_HOME".into(), data_home.into_os_string()),
                    ("XDG_RUNTIME_DIR".into(), runtime_dir.into_os_string()),
                    ("PATH".into(), "/usr/bin:/bin".into()),
                ],
            })
        }
    }
}

/// Lay out the worker start. Crate-visible for tests: the Flatpak argument list is part of the
/// contract (no network, no host or home filesystem, only the named directories).
pub(crate) fn launch(spec: &RendererBuildSpec, scratch: &Path) -> Result<Launch, BuildError> {
    let env = build_env(spec, scratch)?;
    build_sandbox_launch(
        &spec.sandbox,
        &spec.python,
        &spec.source,
        false,
        &spec.cpm,
        scratch,
        &[],
        &spec.read_only_dirs,
        env,
        build_args(spec),
    )
}

/// Validate `path` is an absolute, non-symlink existing directory and canonicalize it.
pub(crate) fn require_dir(path: &Path, what: &'static str) -> Result<PathBuf, BuildError> {
    let normalized = normalize_absolute_no_parent(path, what)?;
    check_existing_ancestors_not_symlink(&normalized, what)?;
    let meta = fs::symlink_metadata(&normalized)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(invalid(what));
    }
    let canonical = normalized.canonicalize()?;
    if !canonical.is_dir() {
        return Err(invalid(what));
    }
    Ok(canonical)
}

/// Validate host and sandbox path lists so no entry escapes via `..`, control chars, or symlinks.
pub(crate) fn validate_host_sandbox_paths(
    python: &Path,
    tool_path: &[PathBuf],
    pkg_config_path: &[PathBuf],
    read_only_dirs: &[PathBuf],
    sandbox: &RendererSandbox,
) -> Result<(), BuildError> {
    let python = normalize_plain_absolute(python, "python must be an absolute path without '..'")?;
    let is_direct = matches!(sandbox, RendererSandbox::Direct);
    if is_direct {
        if let Some(parent) = python.parent() {
            check_existing_ancestors_not_symlink(
                parent,
                "python parent path must not traverse symlinks",
            )?;
        }
    }
    for (paths, msg, check_host) in [
        (
            tool_path,
            "tool_path entries must not traverse symlinks",
            is_direct,
        ),
        (
            pkg_config_path,
            "pkg_config_path entries must not traverse symlinks",
            is_direct,
        ),
        (
            read_only_dirs,
            "read_only_dirs entries must not traverse symlinks",
            true,
        ),
    ] {
        for dir in paths {
            let normalized = normalize_plain_absolute(dir, msg)?;
            if check_host {
                check_existing_ancestors_not_symlink(&normalized, msg)?;
            }
        }
    }
    if let RendererSandbox::Flatpak {
        flatpak,
        home,
        data_home,
        runtime_dir,
        ..
    } = sandbox
    {
        for (path, msg) in [
            (flatpak, "flatpak path must not traverse symlinks"),
            (home, "home path must not traverse symlinks"),
            (data_home, "data_home path must not traverse symlinks"),
            (runtime_dir, "runtime_dir path must not traverse symlinks"),
        ] {
            let normalized = normalize_plain_absolute(path, msg)?;
            check_existing_ancestors_not_symlink(&normalized, msg)?;
        }
    }
    Ok(())
}

/// Build and atomically publish a game-free `relink_vk.so` generation under `output_root`.
///
/// All inputs must be absolute trusted paths. On any failure nothing is published and an
/// earlier generation is untouched. When the process group could not be confirmed dead the
/// owned staging directory is left for safe recovery.
pub fn build_relink_renderer<F>(
    spec: &RendererBuildSpec,
    output_root: &Path,
    mut cancelled: F,
) -> Result<PathBuf, BuildError>
where
    F: FnMut() -> bool,
{
    // 1. Validate job count, source script, RX_CPM, and sandbox paths.
    check_cancelled(&mut cancelled)?;
    if spec.jobs == 0 || spec.jobs > MAX_JOBS {
        return Err(invalid("jobs must be 1 to 64"));
    }
    let source = require_dir(&spec.source, "source must be an absolute directory")?;
    let cpm = require_dir(&spec.cpm, "RX_CPM must be an absolute directory")?;
    require_regular_script(
        &source,
        "nx2",
        "build.py",
        "source has no regular nx2/build.py",
    )?;
    validate_host_sandbox_paths(
        &spec.python,
        &spec.tool_path,
        &spec.pkg_config_path,
        &spec.read_only_dirs,
        &spec.sandbox,
    )?;
    let mut spec = spec.clone();
    spec.source = source.clone();
    spec.cpm = cpm;
    // Refuse bad paths and a bad Flatpak reference before anything is created.
    launch(&spec, Path::new("/scratch"))?;
    // 2. Stage isolated scratch dirs and run `nx2/build.py --standalone` in the worker.
    let root = prepare_output_root(output_root)?;
    let (staging, generation) = create_staging_dir(&root)?;
    let scratch = staging.path().join(SCRATCH_NAME);
    let mut worker_drained = true;
    let outcome = (|| {
        for dir in ["home", "tmp", "work"] {
            fs::create_dir_all(scratch.join(dir))?;
        }
        let start = launch(&spec, &scratch)?;
        let worker = WorkerSpec {
            program: start.program,
            args: start.args,
            current_dir: source.clone(),
            clear_env: true,
            env: start.env,
            deadline: spec.deadline,
            log_path: staging.path().join(LOG_NAME),
            max_log_bytes: MAX_LOG_BYTES,
            observer: None,
        };
        let report = match run_worker(&worker, &mut cancelled) {
            Ok(report) => report,
            Err(error) => {
                // Do not remove scratch beneath a worker whose process group could not be
                // confirmed dead.
                worker_drained = !matches!(error, BuildError::SharedLibraryWorkerDrain(_));
                return Err(error);
            }
        };
        if !report.status.success() {
            return Err(BuildError::SharedLibraryWorkerFailed {
                status: report.status.code(),
                stderr: report.diagnostics,
            });
        }
        // 3. Verify the built `relink_vk.so` is a regular non-symlink file, move it into staging,
        // clean scratch, verify ELF/DT_NEEDED, write `artifact.manifest`, re-verify the stage, and atomically publish.
        let work_dir = scratch.join("work");
        let mut cursor = work_dir.clone();
        for component in ["sa", "build"] {
            cursor.push(component);
            let meta = fs::symlink_metadata(&cursor).map_err(|_| {
                BuildError::UnexpectedOutput("the build did not produce relink_vk.so".into())
            })?;
            if !meta.file_type().is_dir() {
                return Err(BuildError::UnexpectedOutput(
                    "the build output directory is not a real directory".into(),
                ));
            }
        }
        let built = cursor.join(RENDERER_NAME);
        // A symlink the worker planted must not be followed out of the stage.
        open_regular_file(&built).map_err(|_| {
            BuildError::UnexpectedOutput("the build did not produce relink_vk.so".into())
        })?;
        fs::rename(&built, staging.path().join(RENDERER_NAME))?;
        fs::remove_dir_all(&scratch)?;
        fs::remove_file(staging.path().join(LOG_NAME))?;
        let record = measure(staging.path(), &spec.allowed_needed)
            .map_err(BuildError::SharedLibraryVerification)?;
        write_manifest(staging.path(), &record)?;
        verify_relink_renderer_generation(staging.path(), &spec.allowed_needed)
            .map_err(BuildError::SharedLibraryVerification)?;
        check_cancelled(&mut cancelled)?;
        fs::rename(staging.path(), &generation).map_err(BuildError::Publication)?;
        Ok(())
    })();
    if outcome.is_err() && worker_drained {
        let _ = fs::remove_dir_all(staging.path());
    }
    outcome.map(|()| generation)
}

// Stream up to `MAX_RENDERER_BYTES` from `file` and return `(size, lowercase_sha256)`.
fn hash_limited(file: fs::File) -> io::Result<(u64, String)> {
    let mut file = file.take(MAX_RENDERER_BYTES + 1);
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > MAX_RENDERER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file exceeds the verification size limit",
            ));
        }
        hasher.update(&buffer[..read]);
    }
    Ok((size, encode_hex(&hasher.finalize())))
}

/// Check the shared object in `dir` and describe it.
fn measure(dir: &Path, allowed: &[String]) -> Result<RendererRecord, VerifyError> {
    let path = dir.join(RENDERER_NAME);
    validate_linux_elf(&path, ElfRole::SharedObject)?;
    let needed = needed_libraries(&path)?;
    // The offending soname is data from the built file and is deliberately not echoed.
    if needed.iter().any(|name| !allowed.contains(name)) {
        return Err(VerifyError::InvalidSharedLibrary(
            "a needed library is outside the allowlist",
        ));
    }
    let (size, sha256) = hash_limited(open_regular_file(&path)?)?;
    Ok(RendererRecord {
        format_version: 1,
        artifact_id: RELINK_RENDERER_ARTIFACT_ID.to_owned(),
        size,
        sha256,
        needed,
    })
}

// Format the 5-line `artifact.manifest` body for a renderer generation.
fn render_manifest(record: &RendererRecord) -> String {
    format!(
        "format_version={}\nartifact_id={}\nrelink_vk_size={}\nrelink_vk_sha256={}\nneeded={}\n",
        record.format_version,
        record.artifact_id,
        record.size,
        record.sha256,
        record.needed.join(","),
    )
}

// Exclusively write and fsync `artifact.manifest` inside the staging directory.
fn write_manifest(dir: &Path, record: &RendererRecord) -> io::Result<()> {
    use std::io::Write;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join(MANIFEST_NAME))?;
    file.write_all(render_manifest(record).as_bytes())?;
    file.sync_all()
}

// Read and strictly parse `<dir>/artifact.manifest` under the 4 KiB metadata cap.
fn parse_manifest(dir: &Path) -> Result<RendererRecord, VerifyError> {
    let file = open_regular_file(&dir.join(MANIFEST_NAME))?;
    if file.metadata()?.len() > MAX_MANIFEST_BYTES as u64 {
        return Err(VerifyError::MetadataTooLarge);
    }
    let mut bytes = Vec::new();
    file.take(MAX_MANIFEST_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_MANIFEST_BYTES {
        return Err(VerifyError::MetadataTooLarge);
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| bad_manifest("manifest is not UTF-8"))?;
    if !text.ends_with('\n') {
        return Err(bad_manifest("missing final newline"));
    }
    let lines: Vec<&str> = text.split_terminator('\n').collect();
    if lines.len() != 5
        || lines[0] != "format_version=1"
        || lines[1] != format!("artifact_id={RELINK_RENDERER_ARTIFACT_ID}")
    {
        return Err(bad_manifest("manifest fields are invalid"));
    }
    let size_text = lines[2]
        .strip_prefix("relink_vk_size=")
        .ok_or(bad_manifest("manifest fields are invalid"))?;
    let size: u64 = size_text
        .parse()
        .map_err(|_| bad_manifest("size is invalid"))?;
    if size.to_string() != size_text {
        return Err(bad_manifest("size is not canonical"));
    }
    let digest = lines[3]
        .strip_prefix("relink_vk_sha256=")
        .ok_or(bad_manifest("manifest fields are invalid"))?;
    if digest.len() != 64
        || !digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(bad_manifest("digest is invalid"));
    }
    let list = lines[4]
        .strip_prefix("needed=")
        .ok_or(bad_manifest("manifest fields are invalid"))?;
    let needed: Vec<String> = if list.is_empty() {
        Vec::new()
    } else {
        list.split(',').map(str::to_owned).collect()
    };
    if needed.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(bad_manifest("needed list is not sorted and unique"));
    }
    Ok(RendererRecord {
        format_version: 1,
        artifact_id: RELINK_RENDERER_ARTIFACT_ID.to_owned(),
        size,
        sha256: digest.to_owned(),
        needed,
    })
}

/// Verify an immutable published (or staged) renderer generation: exactly the shared object
/// and its manifest, no symlinks, the ELF role, the manifest's size, digest and `DT_NEEDED`
/// list, and every needed soname inside `allowed_needed`.
pub fn verify_relink_renderer_generation(
    generation: &Path,
    allowed_needed: &[String],
) -> Result<RendererRecord, VerifyError> {
    if !fs::symlink_metadata(generation)?.file_type().is_dir() {
        return Err(VerifyError::UnexpectedSharedLibraryEntries);
    }
    let mut seen = BTreeSet::new();
    for entry in fs::read_dir(generation)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| VerifyError::UnexpectedSharedLibraryEntries)?;
        if !fs::symlink_metadata(entry.path())?.file_type().is_file()
            || ![RENDERER_NAME, MANIFEST_NAME].contains(&name.as_str())
        {
            return Err(VerifyError::UnexpectedSharedLibraryEntries);
        }
        seen.insert(name);
    }
    if seen.len() != 2 {
        return Err(VerifyError::UnexpectedSharedLibraryEntries);
    }
    let expected = parse_manifest(generation)?;
    let actual = measure(generation, allowed_needed)?;
    if actual.size != expected.size {
        return Err(VerifyError::SizeMismatch {
            expected: expected.size,
            actual: actual.size,
        });
    }
    if actual.sha256 != expected.sha256 {
        return Err(VerifyError::DigestMismatch);
    }
    if actual.needed != expected.needed {
        return Err(bad_manifest("needed list differs from the library"));
    }
    Ok(expected)
}

// Read a little-endian `u64` at `at` from `bytes`, returning `None` if out of bounds.
fn le_u64(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

// Read a little-endian `u32` at `at` from `bytes`, returning `None` if out of bounds.
fn le_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

// Seek to `offset` and read `len` bytes under `MAX_STRTAB_BYTES`.
fn read_at(file: &mut fs::File, offset: u64, len: u64) -> io::Result<Vec<u8>> {
    if len > MAX_STRTAB_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "ELF section read exceeds limit",
        ));
    }
    let mut bytes = vec![0_u8; len as usize];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// The `DT_NEEDED` sonames of an ELF64 little-endian shared object, sorted and unique: what
/// `readelf -d` prints as `(NEEDED)`. The file must already have passed the ELF role check.
fn needed_libraries(path: &Path) -> Result<Vec<String>, VerifyError> {
    const DT_NULL: u64 = 0;
    const DT_NEEDED: u64 = 1;
    const DT_STRTAB: u64 = 5;
    const DT_STRSZ: u64 = 10;
    const PT_LOAD: u32 = 1;
    const PT_DYNAMIC: u32 = 2;
    // 1. Parse ELF64 program headers to locate `PT_LOAD` mappings and `PT_DYNAMIC`.
    let malformed = VerifyError::InvalidSharedLibrary;
    let mut file = open_regular_file(path)?;
    let file_size = file.metadata()?.len();
    let header = read_at(&mut file, 0, 64)?;
    let table_offset = le_u64(&header, 32).ok_or(malformed("ELF header is truncated"))?;
    let phentsize = u16::from_le_bytes([header[54], header[55]]);
    if u64::from(phentsize) != PHDR_SIZE {
        return Err(malformed("unexpected program header entry size"));
    }
    let count = u64::from(u16::from_le_bytes([header[56], header[57]]));
    if count > MAX_PHNUM {
        return Err(malformed("too many program headers"));
    }
    let table_bytes = count
        .checked_mul(PHDR_SIZE)
        .ok_or(malformed("program header table size overflows"))?;
    if table_offset
        .checked_add(table_bytes)
        .is_none_or(|end| end > file_size)
    {
        return Err(malformed("program header table is out of bounds"));
    }
    let table = read_at(&mut file, table_offset, table_bytes)?;
    let mut loads = Vec::new();
    let mut dynamic = None;
    for entry in table.as_chunks::<56>().0.iter() {
        let kind = le_u32(entry, 0).ok_or(malformed("program header is truncated"))?;
        let field = |at| le_u64(entry, at).ok_or(malformed("program header is truncated"));
        match kind {
            PT_LOAD => loads.push((field(8)?, field(16)?, field(32)?)),
            PT_DYNAMIC => {
                if dynamic.is_some() {
                    return Err(malformed("duplicate dynamic segment"));
                }
                dynamic = Some((field(8)?, field(32)?));
            }
            _ => {}
        }
    }
    // 2. Scan `.dynamic` entries for `DT_NEEDED` offsets, `DT_STRTAB` vaddr, and `DT_STRSZ`.
    let (dyn_offset, dyn_size) = dynamic.ok_or(malformed("dynamic segment is missing"))?;
    if dyn_size > MAX_DYNAMIC_BYTES
        || dyn_offset
            .checked_add(dyn_size)
            .is_none_or(|end| end > file_size)
    {
        return Err(malformed("dynamic segment is out of bounds"));
    }
    let dynamic_bytes = read_at(&mut file, dyn_offset, dyn_size)?;
    let (mut strtab, mut strsz) = (None, None);
    let mut needed_offsets = Vec::new();
    for entry in dynamic_bytes.as_chunks::<16>().0.iter() {
        let tag = le_u64(entry, 0).ok_or(malformed("dynamic entry is truncated"))?;
        let value = le_u64(entry, 8).ok_or(malformed("dynamic entry is truncated"))?;
        match tag {
            DT_NULL => break,
            DT_NEEDED => needed_offsets.push(value),
            DT_STRTAB => strtab = Some(value),
            DT_STRSZ => strsz = Some(value),
            _ => {}
        }
    }
    if needed_offsets.is_empty() {
        return Ok(Vec::new());
    }
    // 3. Translate `DT_STRTAB` through `PT_LOAD` and read NUL-terminated plain sonames.
    let (Some(vaddr), Some(size)) = (strtab, strsz) else {
        return Err(malformed("string table is missing"));
    };
    if size == 0 || size > MAX_STRTAB_BYTES {
        return Err(malformed("string table size is invalid"));
    }
    let file_offset = loads
        .iter()
        .find_map(|(offset, start, filesz)| {
            let delta = vaddr.checked_sub(*start)?;
            if delta.checked_add(size)? <= *filesz {
                offset.checked_add(delta)
            } else {
                None
            }
        })
        .ok_or(malformed("string table is outside the loaded segments"))?;
    if file_offset
        .checked_add(size)
        .is_none_or(|end| end > file_size)
    {
        return Err(malformed("string table is out of bounds"));
    }
    let strings = read_at(&mut file, file_offset, size)?;
    let mut names = BTreeSet::new();
    for offset in needed_offsets {
        let tail = usize::try_from(offset)
            .ok()
            .and_then(|offset| strings.get(offset..))
            .ok_or(malformed("needed name is outside the string table"))?;
        let end = tail
            .iter()
            .position(|&b| b == 0)
            .ok_or(malformed("needed name is unterminated"))?;
        let name = std::str::from_utf8(&tail[..end])
            .ok()
            .filter(|name| {
                !name.is_empty()
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
            })
            .ok_or(malformed("needed name is not a plain soname"))?;
        names.insert(name.to_owned());
    }
    Ok(names.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(sandbox: RendererSandbox) -> RendererBuildSpec {
        let mut spec = RendererBuildSpec::new(
            PathBuf::from("/b/src"),
            PathBuf::from("/b/cpm"),
            PathBuf::from("/b/venv/bin/python"),
            sandbox,
        );
        spec.read_only_dirs.push(PathBuf::from("/b/venv"));
        spec.jobs = 4;
        spec
    }

    fn flatpak(sdk_ref: &str) -> RendererSandbox {
        RendererSandbox::Flatpak {
            flatpak: PathBuf::from("/usr/bin/flatpak"),
            home: PathBuf::from("/h"),
            data_home: PathBuf::from("/h/.local/share"),
            runtime_dir: PathBuf::from("/run/user/1"),
            sdk_ref: sdk_ref.to_owned(),
        }
    }

    #[test]
    fn flatpak_launch_unshares_the_network_and_grants_only_named_directories() {
        let start = launch(&spec(flatpak(DEFAULT_SDK_REF)), Path::new("/b/scratch")).unwrap();
        assert_eq!(start.program, Path::new("/usr/bin/flatpak"));
        let args: Vec<String> = start
            .args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(&args[..2], ["run", "--devel"]);
        for want in [
            "--unshare=network",
            "--nofilesystem=host",
            "--nofilesystem=home",
            "--command=/b/venv/bin/python",
            "--cwd=/b/src",
            "--filesystem=/b/scratch",
            "--filesystem=/b/src:ro",
            "--filesystem=/b/cpm:ro",
            "--filesystem=/b/venv:ro",
            "--env=RX_VK_ONLY=1",
            "--env=RX_RELEASE=1",
            "--env=RX_CPM=/b/cpm",
            "--env=OOT_WORK=/b/scratch/work",
            "--env=PATH=/usr/lib/sdk/llvm22/bin:/usr/bin",
        ] {
            assert!(args.iter().any(|arg| arg == want), "missing {want}");
        }
        assert!(
            !args.iter().any(|arg| arg.starts_with("--share=")
                || arg == "--filesystem=host"
                || arg == "--filesystem=home"
                || arg.starts_with("--socket=")),
            "no extra grants"
        );
        let tail = &args[args.len() - 7..];
        assert_eq!(
            tail,
            [
                "org.freedesktop.Sdk//26.08",
                "-I",
                "-u",
                "nx2/build.py",
                "--standalone",
                "--jobs",
                "4"
            ]
        );
        let keys: BTreeSet<String> = start
            .env
            .iter()
            .map(|(key, _)| key.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            keys,
            ["HOME", "PATH", "XDG_DATA_HOME", "XDG_RUNTIME_DIR"]
                .map(String::from)
                .into()
        );
    }

    #[test]
    fn flatpak_launch_refuses_odd_references_and_paths() {
        for bad in ["", "--share=network", "a b"] {
            assert!(launch(&spec(flatpak(bad)), Path::new("/b/scratch")).is_err());
        }
        let mut odd = spec(flatpak(DEFAULT_SDK_REF));
        odd.cpm = PathBuf::from("/b/cp:m");
        assert!(launch(&odd, Path::new("/b/scratch")).is_err());
        let mut odd = spec(flatpak(DEFAULT_SDK_REF));
        odd.read_only_dirs.push(PathBuf::from("/b/x=y"));
        assert!(launch(&odd, Path::new("/b/scratch")).is_err());
    }

    #[test]
    fn direct_launch_runs_python_itself() {
        let start = launch(&spec(RendererSandbox::Direct), Path::new("/b/scratch")).unwrap();
        assert_eq!(start.program, Path::new("/b/venv/bin/python"));
        assert_eq!(start.args.first().unwrap(), "-I");
    }

    #[test]
    fn ngx_sdk_stays_unset_in_direct_and_flatpak_launches() {
        for sandbox in [RendererSandbox::Direct, flatpak(DEFAULT_SDK_REF)] {
            let start = launch(&spec(sandbox), Path::new("/b/scratch")).unwrap();
            assert!(
                !start
                    .env
                    .iter()
                    .any(|(key, _)| key.to_string_lossy() == "RELINK_NGX_SDK"),
                "RELINK_NGX_SDK must stay unset in process env"
            );
            assert!(
                !start
                    .args
                    .iter()
                    .any(|arg| arg.to_string_lossy().contains("RELINK_NGX_SDK")),
                "RELINK_NGX_SDK must stay unset in sandbox args"
            );
        }
    }
}
