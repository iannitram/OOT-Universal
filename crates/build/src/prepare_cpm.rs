// SPDX-License-Identifier: GPL-3.0-only
//! SHA-pinned `RX_CPM` C/C++ header provisioning (`Vulkan-Headers`, `SPIRV-Headers`,
//! and `VulkanMemoryAllocator`) for on-device Linux and Windows builds.
//!
//! Mirrors the pinned layout and commit verification of `tools/probes/steamos/prepare_cpm.sh`
//! while supporting incremental per-package marker skipping, strict symlink and Win32
//! reparse-point rejection, isolated environment execution, cancellation, step deadlines,
//! bounded logging, and atomic sibling `.partial-*` staging without leaving `.git` metadata behind.

use std::borrow::Cow;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// Default Git host base URL used when fetching pinned `RX_CPM` repositories.
pub const DEFAULT_CPM_BASE_URL: &str = "https://github.com";

/// Canonical log filename written under `ProvisionSpec::log_dir` for `PrepareCpmHeaders`.
pub const PREPARE_CPM_HEADERS_LOG_NAME: &str = "05-prepare-cpm-headers.log";

/// Maximum total extracted bytes permitted per `RX_CPM` header archive (256 MiB).
pub const MAX_CPM_ARCHIVE_BYTES: u64 = 256 * 1024 * 1024;

/// Maximum tar entries permitted per `RX_CPM` header archive.
pub const MAX_CPM_ARCHIVE_ENTRIES: usize = 16_384;

/// Monotonic counter used to disambiguate concurrent `.partial-*` staging directories.
static NEXT_PARTIAL_SEQ: AtomicU64 = AtomicU64::new(0);

/// Pinned `RX_CPM` header package descriptor matching `tools/probes/steamos/prepare_cpm.sh`
/// and toolchain preflight markers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpmPackagePin {
    /// Relative destination subdirectory under `RX_CPM` (for example, `"vulkanheaders/v1.4.345"`).
    pub subdir: Cow<'static, str>,
    /// Upstream `<owner>/<repo>` slug appended to `CpmProvisionSpec::base_url`.
    pub repo: Cow<'static, str>,
    /// Exact 40-character lowercase hex Git commit SHA-1 pin.
    pub sha: Cow<'static, str>,
    /// Relative marker header path inside `subdir` verified by toolchain preflight.
    pub marker: Cow<'static, str>,
}

impl CpmPackagePin {
    /// Constructs a static `CpmPackagePin` from compile-time string literals.
    pub const fn new_static(
        subdir: &'static str,
        repo: &'static str,
        sha: &'static str,
        marker: &'static str,
    ) -> Self {
        Self {
            subdir: Cow::Borrowed(subdir),
            repo: Cow::Borrowed(repo),
            sha: Cow::Borrowed(sha),
            marker: Cow::Borrowed(marker),
        }
    }

    /// Returns a copy of this pin overriding `sha` (used by offline bare-git fixture tests).
    pub fn with_sha(&self, sha: impl Into<String>) -> Self {
        Self {
            subdir: self.subdir.clone(),
            repo: self.repo.clone(),
            sha: Cow::Owned(sha.into()),
            marker: self.marker.clone(),
        }
    }
}

/// Pinned `KhronosGroup/Vulkan-Headers` (`v1.4.345`) package definition.
pub const VULKAN_HEADERS_PIN: CpmPackagePin = CpmPackagePin::new_static(
    "vulkanheaders/v1.4.345",
    "KhronosGroup/Vulkan-Headers",
    "74d8a6cb930c68ef617b202c3ff3c59d919e086b",
    "include/vulkan/vulkan.h",
);

/// Pinned `KhronosGroup/SPIRV-Headers` (`vulkan-sdk-1.4.341.0`) package definition.
pub const SPIRV_HEADERS_PIN: CpmPackagePin = CpmPackagePin::new_static(
    "spirv-headers/vulkan-sdk-1.4.341.0",
    "KhronosGroup/SPIRV-Headers",
    "04f10f650d514df88b76d25e83db360142c7b174",
    "include/spirv/unified1/spirv.h",
);

/// Pinned `GPUOpen-LibrariesAndSDKs/VulkanMemoryAllocator` (`v3.3.0`) package definition.
pub const VULKAN_MEMORY_ALLOCATOR_PIN: CpmPackagePin = CpmPackagePin::new_static(
    "vulkanmemoryallocator/v3.3.0",
    "GPUOpen-LibrariesAndSDKs/VulkanMemoryAllocator",
    "1d8f600fd424278486eade7ed3e877c99f0846b1",
    "include/vk_mem_alloc.h",
);

/// Default table of all three SHA-pinned `RX_CPM` header packages required by ProjectReLink.
pub const DEFAULT_CPM_PINS: [CpmPackagePin; 3] = [
    VULKAN_HEADERS_PIN,
    SPIRV_HEADERS_PIN,
    VULKAN_MEMORY_ALLOCATOR_PIN,
];

/// Configuration for SHA-pinned `RX_CPM` header directory provisioning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpmProvisionSpec {
    /// Absolute destination directory for `RX_CPM` header trees.
    pub rx_cpm_dir: PathBuf,
    /// Git base URL (`"https://github.com"` by default, or `"file:///..."` in offline tests).
    pub base_url: String,
}

impl CpmProvisionSpec {
    /// Creates a `CpmProvisionSpec` targeting `rx_cpm_dir` with [`DEFAULT_CPM_BASE_URL`].
    pub fn new(rx_cpm_dir: PathBuf) -> Self {
        Self {
            rx_cpm_dir,
            base_url: DEFAULT_CPM_BASE_URL.to_owned(),
        }
    }

    /// Overrides `base_url` (for example, with a local `file:///...` bare Git fixture root).
    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }
}

/// Execution controls for [`prepare_cpm_headers_with_options`].
#[derive(Debug, Clone)]
pub struct CpmProvisionOptions {
    /// Optional explicit `git` executable path; when `None`, resolved from `tool_path`.
    pub git_program: Option<PathBuf>,
    /// Search directories placed on `PATH` inside the isolated `git` environment.
    pub tool_path: Vec<PathBuf>,
    /// Optional explicit `HOME` directory passed to `git` when `clear_env` is enabled.
    pub home: Option<PathBuf>,
    /// Whether to scrub the parent process environment before spawning `git`.
    pub clear_env: bool,
    /// Maximum wall-clock time permitted across the `PrepareCpmHeaders` step.
    pub step_deadline: Duration,
    /// Maximum diagnostic log bytes retained in memory and written to `log_path`.
    pub max_log_bytes: u64,
    /// Optional log file path (such as `<log_dir>/05-prepare-cpm-headers.log`).
    pub log_path: Option<PathBuf>,
}

impl Default for CpmProvisionOptions {
    /// Returns conservative defaults (`clear_env: true`, 30-minute deadline, 64 KiB log cap).
    fn default() -> Self {
        #[cfg(unix)]
        let tool_path = vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")];
        #[cfg(windows)]
        let tool_path = default_windows_git_tool_path();
        Self {
            git_program: None,
            tool_path,
            home: None,
            clear_env: true,
            step_deadline: Duration::from_secs(1800),
            max_log_bytes: 64 * 1024,
            log_path: None,
        }
    }
}

#[cfg(windows)]
fn default_windows_git_tool_path() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for key in ["ProgramFiles", "ProgramW6432"] {
        if let Some(root) = std::env::var_os(key) {
            let cmd = PathBuf::from(&root).join("Git").join("cmd");
            if validate_plain_abs_path(&cmd, "invalid ProgramFiles git path").is_ok()
                && !dirs.contains(&cmd)
            {
                dirs.push(cmd);
            }
        }
    }
    if let Some(sysroot) = std::env::var_os("SystemRoot").or_else(|| std::env::var_os("SYSTEMROOT"))
    {
        let sys32 = PathBuf::from(sysroot).join("System32");
        if validate_plain_abs_path(&sys32, "invalid System32 path").is_ok()
            && !dirs.contains(&sys32)
        {
            dirs.push(sys32);
        }
    }
    if dirs.is_empty() {
        dirs.push(PathBuf::from(r"C:\Program Files\Git\cmd"));
    }
    dirs
}

/// Summary report returned after `RX_CPM` header provisioning completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpmProvisionReport {
    /// Package `subdir` names newly fetched, verified, and atomically published.
    pub staged_packages: Vec<String>,
    /// Package `subdir` names skipped because their regular non-symlink marker already existed.
    pub skipped_packages: Vec<String>,
    /// Bounded diagnostic log text captured during provisioning.
    pub diagnostics: String,
}

/// Typed failure produced while validating or provisioning `RX_CPM` header trees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CpmProvisionError {
    /// Input specification, base URL, or pin metadata failed validation.
    InvalidSpec(&'static str),
    /// A target, ancestor, child, or archive entry was a symlink, reparse point, or unexpected file type.
    UnsafePath(&'static str),
    /// Provisioning was cancelled via the caller's cancellation predicate.
    Cancelled,
    /// A `git` subprocess or overall provisioning step exceeded `step_deadline`.
    Timeout,
    /// `git` could not be found or spawned.
    Launch(String),
    /// Failed to terminate or drain the `git` worker process container.
    Drain(String),
    /// A `git` command exited non-zero, fetched a mismatched commit SHA, or produced an invalid archive.
    StepFailed {
        /// Exit code when failure came from a subprocess exit status.
        status: Option<i32>,
        /// Bounded diagnostic details without private host paths.
        diagnostics: String,
    },
    /// Filesystem I/O failure with path-free context.
    Io(String),
}

impl fmt::Display for CpmProvisionError {
    /// Formats a path-safe description of the `RX_CPM` provisioning error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSpec(msg) => write!(f, "invalid RX_CPM provisioning spec: {msg}"),
            Self::UnsafePath(msg) => write!(f, "unsafe RX_CPM path rejected: {msg}"),
            Self::Cancelled => f.write_str("RX_CPM header provisioning cancelled"),
            Self::Timeout => f.write_str("RX_CPM header provisioning timed out"),
            Self::Launch(msg) => write!(f, "failed to launch git for RX_CPM: {msg}"),
            Self::Drain(msg) => write!(f, "failed to drain git process group: {msg}"),
            Self::StepFailed {
                status,
                diagnostics,
            } => write!(
                f,
                "RX_CPM header provisioning failed ({status:?}): {diagnostics}"
            ),
            Self::Io(msg) => write!(f, "RX_CPM provisioning I/O error: {msg}"),
        }
    }
}

impl std::error::Error for CpmProvisionError {}

/// Validates `spec` (destination path and base URL) before planning or running provisioning.
pub fn validate_cpm_spec(spec: &CpmProvisionSpec) -> Result<(), CpmProvisionError> {
    validate_plain_abs_path(
        &spec.rx_cpm_dir,
        "rx_cpm_dir must be a non-root absolute path without '..'",
    )?;
    validate_base_url(&spec.base_url)?;
    Ok(())
}

/// Validates a table of [`CpmPackagePin`] definitions against traversal, flag injection, and bad SHAs.
pub fn validate_cpm_pins(pins: &[CpmPackagePin]) -> Result<(), CpmProvisionError> {
    if pins.is_empty() {
        return Err(CpmProvisionError::InvalidSpec(
            "CPM pin table must not be empty",
        ));
    }
    for pin in pins {
        if !is_safe_rel_path(&pin.subdir) {
            return Err(CpmProvisionError::InvalidSpec(
                "CPM pin subdir must be a safe relative path",
            ));
        }
        if !is_safe_repo_slug(&pin.repo) {
            return Err(CpmProvisionError::InvalidSpec(
                "CPM pin repo must be a valid <owner>/<repo> slug",
            ));
        }
        if !is_lower_hex_40(&pin.sha) {
            return Err(CpmProvisionError::InvalidSpec(
                "CPM pin sha must be 40 lowercase hex digits",
            ));
        }
        if !is_safe_rel_path(&pin.marker) {
            return Err(CpmProvisionError::InvalidSpec(
                "CPM pin marker must be a safe relative path",
            ));
        }
    }
    Ok(())
}

/// Resolves an executable `git` or `git.exe` binary across `tool_path`, rejecting symlinked
/// or reparse-point search directories and binaries.
pub fn resolve_git_in_tool_path(tool_path: &[PathBuf]) -> Option<PathBuf> {
    #[cfg(windows)]
    const CANDIDATES: [&str; 2] = ["git.exe", "git"];
    #[cfg(not(windows))]
    const CANDIDATES: [&str; 2] = ["git", "git.exe"];

    for dir in tool_path {
        let Ok(dir_meta) = fs::symlink_metadata(dir) else {
            continue;
        };
        if crate::metadata_is_symlink_or_reparse(&dir_meta) || !dir_meta.is_dir() {
            continue;
        }
        for name in CANDIDATES {
            let candidate = dir.join(name);
            let Ok(sym_meta) = fs::symlink_metadata(&candidate) else {
                continue;
            };
            if crate::metadata_is_symlink_or_reparse(&sym_meta) || !sym_meta.is_file() {
                continue;
            }
            #[cfg(unix)]
            if sym_meta.permissions().mode() & 0o111 == 0 {
                continue;
            }
            return Some(candidate);
        }
    }
    None
}

/// Provisions missing [`DEFAULT_CPM_PINS`] packages into `spec.rx_cpm_dir` with default options.
pub fn prepare_cpm_headers(
    spec: &CpmProvisionSpec,
) -> Result<CpmProvisionReport, CpmProvisionError> {
    let options = CpmProvisionOptions::default();
    let mut never_cancel = || false;
    let default_pins = DEFAULT_CPM_PINS;
    prepare_cpm_headers_with_options(spec, &default_pins, &options, None, &mut never_cancel)
}

/// Provisions missing `pins` into `spec.rx_cpm_dir` with bounded logging, deadline, observer, and cancellation.
pub fn prepare_cpm_headers_with_options(
    spec: &CpmProvisionSpec,
    pins: &[CpmPackagePin],
    options: &CpmProvisionOptions,
    observer: Option<&dyn Fn(&str)>,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<CpmProvisionReport, CpmProvisionError> {
    validate_cpm_spec(spec)?;
    validate_cpm_pins(pins)?;
    if options.step_deadline.is_zero() {
        return Err(CpmProvisionError::InvalidSpec(
            "step_deadline must be positive",
        ));
    }
    if options.max_log_bytes == 0 {
        return Err(CpmProvisionError::InvalidSpec(
            "max_log_bytes must be positive",
        ));
    }
    if cancelled() {
        return Err(CpmProvisionError::Cancelled);
    }

    let mut logger = BoundedLogBuffer::new(options.max_log_bytes, options.log_path.as_deref())?;
    let overall_deadline = Instant::now() + options.step_deadline;

    // Validate all ancestors of `rx_cpm_dir` via `symlink_metadata` and create `rx_cpm_dir` safely.
    ensure_real_dir_hierarchy(&spec.rx_cpm_dir)?;

    let mut staged_packages = Vec::new();
    let mut skipped_packages = Vec::new();
    let mut git_exe: Option<PathBuf> = None;
    let base_trimmed = spec.base_url.trim_end_matches('/');

    for pin in pins {
        if cancelled() {
            return Err(CpmProvisionError::Cancelled);
        }
        if Instant::now() >= overall_deadline {
            return Err(CpmProvisionError::Timeout);
        }

        if package_marker_present(&spec.rx_cpm_dir, &pin.subdir, &pin.marker)? {
            let line = format!("skipped {} (marker present)", pin.subdir);
            logger.record_line(&line, observer)?;
            skipped_packages.push(pin.subdir.to_string());
            continue;
        }

        // Resolve `git` lazily so an already-populated `rx_cpm_dir` requires zero subprocesses.
        let git = match &git_exe {
            Some(path) => path.clone(),
            None => {
                let resolved = match &options.git_program {
                    Some(explicit) => {
                        validate_plain_abs_path(
                            explicit,
                            "git_program must be an absolute path without '..'",
                        )?;
                        explicit.clone()
                    }
                    None => resolve_git_in_tool_path(&options.tool_path).ok_or_else(|| {
                        CpmProvisionError::Launch("git was not found in tool_path".to_owned())
                    })?,
                };
                git_exe = Some(resolved.clone());
                resolved
            }
        };

        stage_single_package(
            &git,
            &spec.rx_cpm_dir,
            base_trimmed,
            pin,
            options,
            overall_deadline,
            &mut logger,
            observer,
            cancelled,
        )?;
        let line = format!("prepared {} at {}", pin.subdir, pin.sha);
        logger.record_line(&line, observer)?;
        staged_packages.push(pin.subdir.to_string());
    }

    logger.record_line("RX_CPM ready", observer)?;
    Ok(CpmProvisionReport {
        staged_packages,
        skipped_packages,
        diagnostics: logger.finish(),
    })
}

/// Guard that removes a temporary `.partial-*` directory on scope exit unless disarmed after rename.
struct PartialDirGuard {
    /// Absolute path to the temporary staging directory.
    path: PathBuf,
    /// Set to `false` once the staged package has been atomically renamed into place.
    armed: bool,
}

impl PartialDirGuard {
    /// Creates an armed cleanup guard for `path`.
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    /// Disarms cleanup after atomic publication succeeds.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for PartialDirGuard {
    /// Best-effort removes the unreferenced `.partial-*` staging tree on failure or cancellation.
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// Fetches, SHA-verifies, tar-extracts (rejecting symlinks/reparse points), and atomically renames one pinned package.
#[allow(clippy::too_many_arguments)]
fn stage_single_package(
    git: &Path,
    rx_cpm_dir: &Path,
    base_url: &str,
    pin: &CpmPackagePin,
    options: &CpmProvisionOptions,
    overall_deadline: Instant,
    logger: &mut BoundedLogBuffer,
    observer: Option<&dyn Fn(&str)>,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<(), CpmProvisionError> {
    let target_dir = rx_cpm_dir.join(pin.subdir.as_ref());
    let target_parent = target_dir.parent().ok_or(CpmProvisionError::InvalidSpec(
        "package target directory has no parent",
    ))?;
    ensure_real_child_dirs(rx_cpm_dir, target_parent)?;

    // Inspect any pre-existing incomplete directory at `target_dir` (marker was absent).
    if let Ok(meta) = fs::symlink_metadata(&target_dir) {
        if crate::metadata_is_symlink_or_reparse(&meta) {
            return Err(CpmProvisionError::UnsafePath(
                "existing CPM package path must not be a symlink",
            ));
        }
        if !meta.file_type().is_dir() {
            return Err(CpmProvisionError::UnsafePath(
                "existing CPM package path is not a directory",
            ));
        }
        remove_real_dir_tree(&target_dir)?;
    }

    let seq = NEXT_PARTIAL_SEQ.fetch_add(1, Ordering::Relaxed);
    let leaf_name = target_dir
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("pkg");
    let partial_root =
        target_parent.join(format!(".partial-{leaf_name}-{}-{seq}", std::process::id()));
    create_private_dir_new(&partial_root)?;
    let mut partial_guard = PartialDirGuard::new(partial_root.clone());

    let work_git_dir = partial_root.join(".fetch");
    let extract_dir = partial_root.join("tree");
    create_private_dir_new(&work_git_dir)?;
    create_private_dir_new(&extract_dir)?;

    let env = build_git_env(options)?;
    let repo_url = format!("{base_url}/{}", pin.repo);

    // 1. `git init --quiet -- <work_git_dir>`
    run_git_text_command(
        git,
        &[
            OsString::from("init"),
            OsString::from("--quiet"),
            OsString::from("--"),
            work_git_dir.clone().into_os_string(),
        ],
        &partial_root,
        options.clear_env,
        &env,
        overall_deadline,
        logger,
        observer,
        cancelled,
    )?;

    // 2. `git -C <work_git_dir> fetch --quiet --depth 1 -- <repo_url> <sha>`
    run_git_text_command(
        git,
        &[
            OsString::from("-C"),
            work_git_dir.clone().into_os_string(),
            OsString::from("fetch"),
            OsString::from("--quiet"),
            OsString::from("--depth"),
            OsString::from("1"),
            OsString::from("--"),
            OsString::from(&repo_url),
            OsString::from(pin.sha.as_ref()),
        ],
        &partial_root,
        options.clear_env,
        &env,
        overall_deadline,
        logger,
        observer,
        cancelled,
    )?;

    // 3. Verify `git -C <work_git_dir> rev-parse FETCH_HEAD` equals `pin.sha`.
    let fetched_sha = run_git_text_command(
        git,
        &[
            OsString::from("-C"),
            work_git_dir.clone().into_os_string(),
            OsString::from("rev-parse"),
            OsString::from("FETCH_HEAD"),
        ],
        &partial_root,
        options.clear_env,
        &env,
        overall_deadline,
        logger,
        observer,
        cancelled,
    )?;
    if fetched_sha.trim() != pin.sha.as_ref() {
        return Err(CpmProvisionError::StepFailed {
            status: None,
            diagnostics: format!(
                "fetched commit does not match pinned SHA for {}",
                pin.subdir
            ),
        });
    }

    // 4. Stream `git -C <work_git_dir> archive --format=tar <sha>` and extract regular files only.
    extract_git_archive_no_symlinks(
        git,
        &work_git_dir,
        pin.sha.as_ref(),
        &extract_dir,
        &partial_root,
        options.clear_env,
        &env,
        overall_deadline,
        logger,
        observer,
        cancelled,
    )?;

    // Ensure no `.git` metadata exists inside `extract_dir` and marker is a regular non-symlink file.
    if fs::symlink_metadata(extract_dir.join(".git")).is_ok() {
        return Err(CpmProvisionError::UnsafePath(
            "extracted CPM archive unexpectedly contained .git",
        ));
    }
    if !relative_regular_file_no_symlinks(&extract_dir, &pin.marker)? {
        return Err(CpmProvisionError::StepFailed {
            status: None,
            diagnostics: format!(
                "extracted archive for {} did not produce expected marker header",
                pin.subdir
            ),
        });
    }

    if cancelled() {
        return Err(CpmProvisionError::Cancelled);
    }

    // Re-check `target_dir` is still absent and `target_parent` is not a symlink right before rename.
    let parent_meta = fs::symlink_metadata(target_parent)
        .map_err(|_| CpmProvisionError::Io("inspecting CPM target parent failed".to_owned()))?;
    if crate::metadata_is_symlink_or_reparse(&parent_meta) || !parent_meta.is_dir() {
        return Err(CpmProvisionError::UnsafePath(
            "CPM target parent must be a real non-symlink directory",
        ));
    }
    if fs::symlink_metadata(&target_dir).is_ok() {
        return Err(CpmProvisionError::UnsafePath(
            "CPM target directory appeared concurrently during staging",
        ));
    }

    fs::rename(&extract_dir, &target_dir)
        .map_err(|_| CpmProvisionError::Io("publishing staged CPM directory failed".to_owned()))?;
    let _ = fs::remove_dir_all(&partial_root);
    partial_guard.disarm();
    Ok(())
}

/// Builds the isolated environment passed to `git` commands.
fn build_git_env(
    options: &CpmProvisionOptions,
) -> Result<Vec<(OsString, OsString)>, CpmProvisionError> {
    if options.tool_path.is_empty() {
        return Err(CpmProvisionError::InvalidSpec(
            "tool_path must not be empty",
        ));
    }
    for dir in &options.tool_path {
        validate_plain_abs_path(dir, "tool_path entries must be absolute paths without '..'")?;
    }
    let path_list = std::env::join_paths(&options.tool_path).map_err(|_| {
        CpmProvisionError::InvalidSpec("tool_path contains an unjoinable PATH entry")
    })?;
    #[cfg(windows)]
    let null_device = "NUL";
    #[cfg(not(windows))]
    let null_device = "/dev/null";
    let mut env = vec![
        (OsString::from("PATH"), path_list),
        (OsString::from("LC_ALL"), OsString::from("C")),
        (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
        (
            OsString::from("GIT_CONFIG_GLOBAL"),
            OsString::from(null_device),
        ),
        (OsString::from("GIT_TERMINAL_PROMPT"), OsString::from("0")),
    ];
    if let Some(home) = &options.home {
        validate_plain_abs_path(home, "home must be an absolute path without '..'")?;
        env.push((OsString::from("HOME"), home.clone().into_os_string()));
    }
    #[cfg(windows)]
    if options.clear_env {
        if let Some(sysroot) =
            std::env::var_os("SystemRoot").or_else(|| std::env::var_os("SYSTEMROOT"))
        {
            if !sysroot
                .as_encoded_bytes()
                .iter()
                .any(|b| matches!(b, 0 | b'\r' | b'\n'))
            {
                env.push((OsString::from("SystemRoot"), sysroot.clone()));
                env.push((OsString::from("SYSTEMROOT"), sysroot));
            }
        }
        if let Some(comspec) = std::env::var_os("COMSPEC").or_else(|| std::env::var_os("ComSpec")) {
            if !comspec
                .as_encoded_bytes()
                .iter()
                .any(|b| matches!(b, 0 | b'\r' | b'\n'))
            {
                env.push((OsString::from("COMSPEC"), comspec));
            }
        }
    }
    Ok(env)
}

/// Runs a short-output `git` command in a contained worker, enforcing `deadline` and `cancelled`.
#[allow(clippy::too_many_arguments)]
fn run_git_text_command(
    git: &Path,
    args: &[OsString],
    cwd: &Path,
    clear_env: bool,
    env: &[(OsString, OsString)],
    deadline: Instant,
    logger: &mut BoundedLogBuffer,
    observer: Option<&dyn Fn(&str)>,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<String, CpmProvisionError> {
    let mut cmd = Command::new(git);
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if clear_env {
        cmd.env_clear();
    }
    for (k, v) in env {
        cmd.env(k, v);
    }

    let mut running = spawn_contained_git(cmd)?;
    let stdout = running.child_mut().stdout.take();
    let stderr = running.child_mut().stderr.take();

    let (tx, rx) = mpsc::channel::<(bool, String)>();
    let out_tx = tx.clone();
    let out_handle = stdout.map(|s| {
        thread::spawn(move || {
            stream_lines_bounded(s, true, out_tx);
        })
    });
    let err_handle = stderr.map(|s| {
        thread::spawn(move || {
            stream_lines_bounded(s, false, tx);
        })
    });

    let mut captured_stdout = String::new();
    let status = loop {
        while let Ok((is_stdout, line)) = rx.try_recv() {
            if is_stdout && captured_stdout.len() < 8192 {
                if !captured_stdout.is_empty() {
                    captured_stdout.push('\n');
                }
                captured_stdout.push_str(&line);
            }
            logger.record_line(&line, observer)?;
        }
        if cancelled() {
            running.terminate()?;
            join_opt(out_handle);
            join_opt(err_handle);
            return Err(CpmProvisionError::Cancelled);
        }
        if Instant::now() >= deadline {
            running.terminate()?;
            join_opt(out_handle);
            join_opt(err_handle);
            return Err(CpmProvisionError::Timeout);
        }
        match running.try_wait()? {
            Some(status) => break status,
            None => thread::sleep(Duration::from_millis(5)),
        }
    };

    running.drain_after_exit()?;
    join_opt(out_handle);
    join_opt(err_handle);
    while let Ok((is_stdout, line)) = rx.try_recv() {
        if is_stdout && captured_stdout.len() < 8192 {
            if !captured_stdout.is_empty() {
                captured_stdout.push('\n');
            }
            captured_stdout.push_str(&line);
        }
        logger.record_line(&line, observer)?;
    }

    if !status.success() {
        return Err(CpmProvisionError::StepFailed {
            status: status.code(),
            diagnostics: logger.snapshot(),
        });
    }
    Ok(captured_stdout)
}

/// Runs `git archive --format=tar <sha>` and extracts regular files/directories into `extract_dir`,
/// failing closed on any symlink, hardlink, FIFO, device, PAX global/extended link, or path traversal.
#[allow(clippy::too_many_arguments)]
fn extract_git_archive_no_symlinks(
    git: &Path,
    work_git_dir: &Path,
    sha: &str,
    extract_dir: &Path,
    cwd: &Path,
    clear_env: bool,
    env: &[(OsString, OsString)],
    deadline: Instant,
    logger: &mut BoundedLogBuffer,
    observer: Option<&dyn Fn(&str)>,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<(), CpmProvisionError> {
    let mut cmd = Command::new(git);
    cmd.arg("-C")
        .arg(work_git_dir)
        .arg("archive")
        .arg("--format=tar")
        .arg(sha)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if clear_env {
        cmd.env_clear();
    }
    for (k, v) in env {
        cmd.env(k, v);
    }

    let mut running = spawn_contained_git(cmd)?;
    let mut stdout =
        running.child_mut().stdout.take().ok_or_else(|| {
            CpmProvisionError::Launch("missing git archive stdout pipe".to_owned())
        })?;
    let stderr = running.child_mut().stderr.take();

    let (err_tx, err_rx) = mpsc::channel::<(bool, String)>();
    let err_handle = stderr.map(|s| {
        thread::spawn(move || {
            stream_lines_bounded(s, false, err_tx);
        })
    });

    let extract_res =
        unpack_tar_stream_strict(&mut stdout, extract_dir, deadline, cancelled, &mut || {
            while let Ok((_, line)) = err_rx.try_recv() {
                let _ = logger.record_line(&line, observer);
            }
        });
    drop(stdout);

    if let Err(err) = extract_res {
        let _ = running.terminate();
        join_opt(err_handle);
        while let Ok((_, line)) = err_rx.try_recv() {
            let _ = logger.record_line(&line, observer);
        }
        return Err(err);
    }

    let status = loop {
        while let Ok((_, line)) = err_rx.try_recv() {
            logger.record_line(&line, observer)?;
        }
        if cancelled() {
            running.terminate()?;
            join_opt(err_handle);
            return Err(CpmProvisionError::Cancelled);
        }
        if Instant::now() >= deadline {
            running.terminate()?;
            join_opt(err_handle);
            return Err(CpmProvisionError::Timeout);
        }
        match running.try_wait()? {
            Some(status) => break status,
            None => thread::sleep(Duration::from_millis(5)),
        }
    };

    running.drain_after_exit()?;
    join_opt(err_handle);
    while let Ok((_, line)) = err_rx.try_recv() {
        logger.record_line(&line, observer)?;
    }

    if !status.success() {
        return Err(CpmProvisionError::StepFailed {
            status: status.code(),
            diagnostics: logger.snapshot(),
        });
    }
    Ok(())
}

/// Strictly unpacks a POSIX/USTAR tar stream into `dest_root`, rejecting symlinks, special files,
/// `.git` entries, path traversal, and archives exceeding [`MAX_CPM_ARCHIVE_BYTES`].
fn unpack_tar_stream_strict<R: Read>(
    reader: &mut R,
    dest_root: &Path,
    deadline: Instant,
    cancelled: &mut dyn FnMut() -> bool,
    pump_stderr: &mut dyn FnMut(),
) -> Result<(), CpmProvisionError> {
    /// USTAR/PAX header and payload block alignment size in bytes.
    const BLOCK: usize = 512;
    let mut header = [0u8; BLOCK];
    let mut total_bytes = 0u64;
    let mut entry_count = 0usize;
    let mut pending_long_path: Option<String> = None;
    let mut pending_pax_path: Option<String> = None;

    loop {
        pump_stderr();
        if cancelled() {
            return Err(CpmProvisionError::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(CpmProvisionError::Timeout);
        }

        if !read_exact_or_eof(reader, &mut header)? {
            break;
        }
        if header.iter().all(|&b| b == 0) {
            break;
        }

        let size = parse_tar_octal(&header[124..136])?;
        let typeflag = header[156];
        let mode = parse_tar_octal(&header[100..108]).unwrap_or(0o644) as u32;

        // PAX global header (`g`): `git archive` emits `pax_global_header` with commit comment; discard safely.
        if typeflag == b'g' {
            discard_tar_payload(reader, size)?;
            continue;
        }
        // PAX per-entry extended header (`x`): parse `path=` if present and reject `linkpath=`.
        if typeflag == b'x' {
            let pax_bytes = read_tar_metadata_payload(reader, size, 64 * 1024)?;
            pending_pax_path = parse_pax_extended_header(&pax_bytes)?;
            continue;
        }
        // GNU LongLink (`L`) for long relative header filenames.
        if typeflag == b'L' {
            let raw_bytes = read_tar_metadata_payload(reader, size, 16 * 1024)?;
            let end = raw_bytes
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(raw_bytes.len());
            let path_str = std::str::from_utf8(&raw_bytes[..end])
                .map_err(|_| CpmProvisionError::StepFailed {
                    status: None,
                    diagnostics: "non-UTF-8 GNU LongLink in git archive".to_owned(),
                })?
                .to_owned();
            pending_long_path = Some(path_str);
            continue;
        }

        entry_count += 1;
        if entry_count > MAX_CPM_ARCHIVE_ENTRIES {
            return Err(CpmProvisionError::StepFailed {
                status: None,
                diagnostics: "CPM archive exceeded maximum entry count".to_owned(),
            });
        }

        let entry_path = if let Some(pax_path) = pending_pax_path.take() {
            pending_long_path = None;
            pax_path
        } else if let Some(long_path) = pending_long_path.take() {
            long_path
        } else {
            parse_ustar_path(&header)?
        };

        // Reject symlinks (`'2'`), hardlinks (`'1'`), character/block devices, FIFOs, or any other non-dir/non-regular entry.
        match typeflag {
            b'2' | b'1' => {
                return Err(CpmProvisionError::UnsafePath(
                    "extracted CPM archive contains a symlink or hardlink",
                ));
            }
            b'5' => {
                let trimmed = entry_path.trim_end_matches('/');
                if !trimmed.is_empty() && trimmed != "." {
                    validate_archive_entry_rel_path(trimmed)?;
                    let dir_target = dest_root.join(trimmed);
                    ensure_real_child_dirs(dest_root, &dir_target)?;
                }
                discard_tar_payload(reader, size)?;
            }
            0 | b'0' => {
                validate_archive_entry_rel_path(&entry_path)?;
                total_bytes =
                    total_bytes
                        .checked_add(size)
                        .ok_or(CpmProvisionError::StepFailed {
                            status: None,
                            diagnostics: "CPM archive byte count overflow".to_owned(),
                        })?;
                if total_bytes > MAX_CPM_ARCHIVE_BYTES {
                    return Err(CpmProvisionError::StepFailed {
                        status: None,
                        diagnostics: "CPM archive exceeded maximum extracted byte budget"
                            .to_owned(),
                    });
                }
                let out_path = dest_root.join(&entry_path);
                if let Some(parent) = out_path.parent() {
                    ensure_real_child_dirs(dest_root, parent)?;
                }
                if fs::symlink_metadata(&out_path).is_ok() {
                    return Err(CpmProvisionError::UnsafePath(
                        "duplicate or pre-existing file in CPM archive extraction",
                    ));
                }
                let mut opts = OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    let file_mode = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
                    opts.mode(file_mode);
                }
                #[cfg(not(unix))]
                let _ = mode;
                let mut out_file = opts.open(&out_path).map_err(|_| {
                    CpmProvisionError::Io("creating extracted CPM header file failed".to_owned())
                })?;
                copy_exact_tar_payload(reader, &mut out_file, size, deadline, cancelled)?;
                let created_meta = fs::symlink_metadata(&out_path).map_err(|_| {
                    CpmProvisionError::Io("verifying extracted CPM header file failed".to_owned())
                })?;
                if crate::metadata_is_symlink_or_reparse(&created_meta)
                    || !created_meta.file_type().is_file()
                {
                    return Err(CpmProvisionError::UnsafePath(
                        "extracted CPM header file is not a regular file",
                    ));
                }
            }
            _ => {
                return Err(CpmProvisionError::UnsafePath(
                    "extracted CPM archive contains unsupported non-regular entry",
                ));
            }
        }
    }
    Ok(())
}

/// Reads an exact 512-byte tar block, returning `Ok(false)` on clean EOF at block boundary.
fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<bool, CpmProvisionError> {
    let mut offset = 0usize;
    while offset < buf.len() {
        match reader.read(&mut buf[offset..]) {
            Ok(0) if offset == 0 => return Ok(false),
            Ok(0) => {
                return Err(CpmProvisionError::StepFailed {
                    status: None,
                    diagnostics: "truncated tar stream from git archive".to_owned(),
                });
            }
            Ok(n) => offset += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                return Err(CpmProvisionError::Io(
                    "reading git archive stream failed".to_owned(),
                ));
            }
        }
    }
    Ok(true)
}

/// Parses an octal numeric field from a USTAR header.
fn parse_tar_octal(field: &[u8]) -> Result<u64, CpmProvisionError> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    let text = std::str::from_utf8(&field[..end])
        .map_err(|_| CpmProvisionError::StepFailed {
            status: None,
            diagnostics: "invalid tar header numeric field".to_owned(),
        })?
        .trim();
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8).map_err(|_| CpmProvisionError::StepFailed {
        status: None,
        diagnostics: "malformed octal number in tar header".to_owned(),
    })
}

/// Extracts `prefix` + `name` from a 512-byte USTAR header block.
fn parse_ustar_path(header: &[u8; 512]) -> Result<String, CpmProvisionError> {
    let name_raw = &header[0..100];
    let prefix_raw = &header[345..500];
    let name_end = name_raw
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(name_raw.len());
    let prefix_end = prefix_raw
        .iter()
        .position(|&b| b == 0)
        .unwrap_or(prefix_raw.len());
    let name =
        std::str::from_utf8(&name_raw[..name_end]).map_err(|_| CpmProvisionError::StepFailed {
            status: None,
            diagnostics: "non-UTF-8 entry name in tar header".to_owned(),
        })?;
    let prefix = std::str::from_utf8(&prefix_raw[..prefix_end]).map_err(|_| {
        CpmProvisionError::StepFailed {
            status: None,
            diagnostics: "non-UTF-8 entry prefix in tar header".to_owned(),
        }
    })?;
    if prefix.is_empty() {
        Ok(name.to_owned())
    } else {
        Ok(format!("{prefix}/{name}"))
    }
}

/// Parses PAX extended header records (`"<len> <key>=<value>\n"`), rejecting `linkpath=`.
fn parse_pax_extended_header(bytes: &[u8]) -> Result<Option<String>, CpmProvisionError> {
    let text = std::str::from_utf8(bytes).map_err(|_| CpmProvisionError::StepFailed {
        status: None,
        diagnostics: "non-UTF-8 PAX extended header".to_owned(),
    })?;
    let mut cursor = text;
    let mut override_path = None;
    while !cursor.is_empty() {
        let Some((len_str, rest)) = cursor.split_once(' ') else {
            return Err(CpmProvisionError::StepFailed {
                status: None,
                diagnostics: "malformed PAX extended header record".to_owned(),
            });
        };
        let rec_len: usize = len_str.parse().map_err(|_| CpmProvisionError::StepFailed {
            status: None,
            diagnostics: "invalid PAX record length".to_owned(),
        })?;
        if rec_len == 0 || rec_len > cursor.len() {
            return Err(CpmProvisionError::StepFailed {
                status: None,
                diagnostics: "out-of-bounds PAX record length".to_owned(),
            });
        }
        let record_body_len = rec_len.saturating_sub(len_str.len() + 1);
        let record = &rest[..record_body_len];
        let trimmed = record.strip_suffix('\n').unwrap_or(record);
        if trimmed.starts_with("linkpath=") {
            return Err(CpmProvisionError::UnsafePath(
                "PAX linkpath entry rejected in CPM archive",
            ));
        }
        if let Some(p) = trimmed.strip_prefix("path=") {
            override_path = Some(p.to_owned());
        }
        cursor = &cursor[rec_len..];
    }
    Ok(override_path)
}

/// Reads a bounded tar metadata payload (`x` or `L`) and consumes its 512-byte padding tail.
fn read_tar_metadata_payload<R: Read>(
    reader: &mut R,
    size: u64,
    max_bytes: usize,
) -> Result<Vec<u8>, CpmProvisionError> {
    if size > max_bytes as u64 {
        return Err(CpmProvisionError::StepFailed {
            status: None,
            diagnostics: "oversized tar metadata header in git archive".to_owned(),
        });
    }
    let mut buf = vec![0u8; size as usize];
    reader
        .read_exact(&mut buf)
        .map_err(|_| CpmProvisionError::StepFailed {
            status: None,
            diagnostics: "truncated tar metadata payload".to_owned(),
        })?;
    let rem = (size as usize) % 512;
    if rem != 0 {
        let mut pad = [0u8; 512];
        reader
            .read_exact(&mut pad[..(512 - rem)])
            .map_err(|_| CpmProvisionError::StepFailed {
                status: None,
                diagnostics: "truncated tar metadata padding".to_owned(),
            })?;
    }
    Ok(buf)
}

/// Discards `size` payload bytes plus 512-byte block padding from `reader`.
fn discard_tar_payload<R: Read>(reader: &mut R, size: u64) -> Result<(), CpmProvisionError> {
    let rem = size % 512;
    let padded = if rem == 0 {
        size
    } else {
        size.saturating_add(512 - rem)
    };
    let copied = io::copy(&mut reader.take(padded), &mut io::sink())
        .map_err(|_| CpmProvisionError::Io("draining tar payload failed".to_owned()))?;
    if copied != padded {
        return Err(CpmProvisionError::StepFailed {
            status: None,
            diagnostics: "unexpected EOF while draining tar payload".to_owned(),
        });
    }
    Ok(())
}

/// Streams `size` bytes from `reader` into `out_file`, checking `deadline` and `cancelled`, then consumes block padding.
fn copy_exact_tar_payload<R: Read>(
    reader: &mut R,
    out_file: &mut File,
    size: u64,
    deadline: Instant,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<(), CpmProvisionError> {
    let mut remaining = size;
    let mut chunk = [0u8; 16 * 1024];
    while remaining > 0 {
        if cancelled() {
            return Err(CpmProvisionError::Cancelled);
        }
        if Instant::now() >= deadline {
            return Err(CpmProvisionError::Timeout);
        }
        let to_read = (remaining as usize).min(chunk.len());
        let n = match reader.read(&mut chunk[..to_read]) {
            Ok(0) => {
                return Err(CpmProvisionError::StepFailed {
                    status: None,
                    diagnostics: "unexpected EOF in git archive file payload".to_owned(),
                });
            }
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                return Err(CpmProvisionError::Io(
                    "reading git archive payload failed".to_owned(),
                ));
            }
        };
        out_file
            .write_all(&chunk[..n])
            .map_err(|_| CpmProvisionError::Io("writing extracted CPM file failed".to_owned()))?;
        remaining -= n as u64;
    }
    let rem = (size as usize) % 512;
    if rem != 0 {
        let mut pad = [0u8; 512];
        reader
            .read_exact(&mut pad[..(512 - rem)])
            .map_err(|_| CpmProvisionError::StepFailed {
                status: None,
                diagnostics: "truncated tar block padding".to_owned(),
            })?;
    }
    Ok(())
}

/// Validates an archive member path (relative, no `.`/`..`/`/`, no `.git` segment, no control bytes).
fn validate_archive_entry_rel_path(path: &str) -> Result<(), CpmProvisionError> {
    if path.is_empty()
        || path.starts_with('/')
        || path.ends_with('/')
        || path.contains(['\\', '\0'])
    {
        return Err(CpmProvisionError::UnsafePath(
            "unsafe archive entry path in CPM tar stream",
        ));
    }
    for seg in path.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.eq_ignore_ascii_case(".git") {
            return Err(CpmProvisionError::UnsafePath(
                "forbidden path segment in CPM tar stream",
            ));
        }
    }
    Ok(())
}

/// Cross-platform contained subprocess wrapper delegating to [`crate::spawn_worker_contained`].
struct ContainedGitChild {
    inner: crate::RunningChild,
}

impl ContainedGitChild {
    /// Borrows the underlying `Child` mutably.
    fn child_mut(&mut self) -> &mut std::process::Child {
        self.inner.child_mut()
    }

    /// Polls child exit status without blocking.
    fn try_wait(&mut self) -> Result<Option<ExitStatus>, CpmProvisionError> {
        self.inner.try_wait().map_err(|err| {
            CpmProvisionError::Io(format!("polling git child failed ({})", err.kind()))
        })
    }

    /// Kills and drains the entire `git` process group or Windows Job Object.
    fn terminate(&mut self) -> Result<(), CpmProvisionError> {
        self.inner
            .terminate()
            .map_err(|e| CpmProvisionError::Drain(e.kind().to_string()))
    }

    /// Kills and drains any leftover background descendants after the leader exits.
    fn drain_after_exit(&mut self) -> Result<(), CpmProvisionError> {
        self.inner
            .drain_after_exit()
            .map_err(|e| CpmProvisionError::Drain(e.kind().to_string()))
    }
}

/// Spawns `cmd` in a contained worker (Linux process group, Windows Job Object, or Unix fallback).
fn spawn_contained_git(cmd: Command) -> Result<ContainedGitChild, CpmProvisionError> {
    let inner = crate::spawn_worker_contained(cmd)
        .map_err(|err| CpmProvisionError::Launch(err.kind().to_string()))?;
    Ok(ContainedGitChild { inner })
}

/// Reads lines up to 512 bytes each from `stream` into `tx`, then drains remaining output to `io::sink()`.
fn stream_lines_bounded<R: Read>(stream: R, is_stdout: bool, tx: mpsc::Sender<(bool, String)>) {
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::new();
    for _ in 0..4096 {
        buf.clear();
        let mut limited = (&mut reader).take(513);
        match limited.read_until(b'\n', &mut buf) {
            Ok(0) | Err(_) => return,
            Ok(_) => {
                while buf.last().is_some_and(|b| matches!(b, b'\n' | b'\r')) {
                    buf.pop();
                }
                buf.truncate(512);
                let line = String::from_utf8_lossy(&buf).into_owned();
                if tx.send((is_stdout, line)).is_err() {
                    break;
                }
            }
        }
    }
    drop(tx);
    let _ = io::copy(&mut reader, &mut io::sink());
}

/// Joins an optional helper thread handle without propagating panics.
fn join_opt(handle: Option<thread::JoinHandle<()>>) {
    if let Some(h) = handle {
        let _ = h.join();
    }
}

/// Bounded in-memory and optional on-disk diagnostic log writer enforcing `max_bytes`.
struct BoundedLogBuffer {
    /// Maximum diagnostic bytes retained across all lines.
    max_bytes: u64,
    /// Current retained byte count.
    written: u64,
    /// Whether additional output beyond `max_bytes` was truncated.
    truncated: bool,
    /// Retained UTF-8 diagnostic buffer.
    memory: Arc<Mutex<String>>,
    /// Optional regular non-symlink log file (`05-prepare-cpm-headers.log`).
    file: Option<File>,
}

impl BoundedLogBuffer {
    /// Initializes the bounded diagnostic buffer and creates/replaces `log_path` safely.
    fn new(max_bytes: u64, log_path: Option<&Path>) -> Result<Self, CpmProvisionError> {
        let file = match log_path {
            Some(path) => {
                validate_plain_abs_path(path, "log_path must be an absolute path without '..'")?;
                if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                    ensure_real_dir_hierarchy(parent)?;
                }
                if let Ok(meta) = fs::symlink_metadata(path) {
                    if crate::metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_file() {
                        return Err(CpmProvisionError::UnsafePath(
                            "log_path must not be a symlink or non-regular file",
                        ));
                    }
                    fs::remove_file(path).map_err(|_| {
                        CpmProvisionError::Io("removing previous CPM log file failed".to_owned())
                    })?;
                }
                let mut opts = OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                opts.mode(0o600);
                let f = opts.open(path).map_err(|_| {
                    CpmProvisionError::Io("creating 05-prepare-cpm-headers.log failed".to_owned())
                })?;
                Some(f)
            }
            None => None,
        };
        Ok(Self {
            max_bytes,
            written: 0,
            truncated: false,
            memory: Arc::new(Mutex::new(String::new())),
            file,
        })
    }

    /// Appends `line` to the bounded buffer/file and notifies `observer`.
    fn record_line(
        &mut self,
        line: &str,
        observer: Option<&dyn Fn(&str)>,
    ) -> Result<(), CpmProvisionError> {
        if let Some(obs) = observer {
            obs(line);
        }
        if self.written >= self.max_bytes {
            self.truncated = true;
            return Ok(());
        }
        let remaining = (self.max_bytes - self.written) as usize;
        let with_nl = format!("{line}\n");
        let slice = if with_nl.len() <= remaining {
            with_nl.as_str()
        } else {
            self.truncated = true;
            truncate_utf8(&with_nl, remaining)
        };
        self.written += slice.len() as u64;
        if let Ok(mut guard) = self.memory.lock() {
            guard.push_str(slice);
        }
        if let Some(f) = self.file.as_mut() {
            f.write_all(slice.as_bytes()).map_err(|_| {
                CpmProvisionError::Io("writing 05-prepare-cpm-headers.log failed".to_owned())
            })?;
        }
        Ok(())
    }

    /// Returns a snapshot of the bounded diagnostics captured so far.
    fn snapshot(&self) -> String {
        let mut out = self.memory.lock().map(|g| g.clone()).unwrap_or_default();
        if self.truncated {
            out.push_str("\n[truncated]");
        }
        out
    }

    /// Finalizes and returns the retained diagnostic log string.
    fn finish(mut self) -> String {
        if self.truncated {
            if let Some(f) = self.file.as_mut() {
                let _ = f.write_all(b"\n[truncated]\n");
            }
        }
        self.snapshot()
    }
}

/// Truncates `s` to at most `max_bytes` on a valid UTF-8 character boundary.
fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut idx = max_bytes;
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    &s[..idx]
}

/// Validates that `path` is a non-root absolute path without `..`, NUL, or CR/LF bytes.
fn validate_plain_abs_path(path: &Path, reason: &'static str) -> Result<(), CpmProvisionError> {
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.is_empty()
        || !path.is_absolute()
        || path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .is_none()
        || bytes.iter().any(|b| matches!(b, 0 | b'\n' | b'\r'))
        || path.components().any(|c| matches!(c, Component::ParentDir))
    {
        return Err(CpmProvisionError::InvalidSpec(reason));
    }
    Ok(())
}

/// Validates `base_url` allows only `https://`, `http://`, or `file:///` URLs without flags or control bytes.
fn validate_base_url(base_url: &str) -> Result<(), CpmProvisionError> {
    if base_url.is_empty()
        || base_url.starts_with('-')
        || base_url
            .bytes()
            .any(|b| b == 0 || b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(CpmProvisionError::InvalidSpec(
            "base_url must be a non-empty URL without whitespace or control characters",
        ));
    }
    let allowed_scheme = base_url.starts_with("https://")
        || base_url.starts_with("http://")
        || base_url.starts_with("file:///");
    if !allowed_scheme {
        return Err(CpmProvisionError::InvalidSpec(
            "base_url must use https://, http://, or file:///",
        ));
    }
    if base_url.split('/').any(|seg| seg == "..") {
        return Err(CpmProvisionError::InvalidSpec(
            "base_url must not contain '..' path segments",
        ));
    }
    Ok(())
}

/// Returns `true` when `rel` is a safe relative path (`[A-Za-z0-9._/-]`, no `.`/`..` or leading/trailing `/`).
fn is_safe_rel_path(rel: &str) -> bool {
    !rel.is_empty()
        && !rel.starts_with('/')
        && !rel.ends_with('/')
        && !rel.starts_with('-')
        && rel
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
        && rel
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != ".." && !seg.starts_with('-'))
}

/// Returns `true` when `repo` is a strict `<owner>/<name>` slug without traversal or leading `-`.
fn is_safe_repo_slug(repo: &str) -> bool {
    let mut parts = repo.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    for part in [owner, name] {
        if part.is_empty()
            || part == "."
            || part == ".."
            || part.starts_with('-')
            || part.contains("..")
            || !part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return false;
        }
    }
    true
}

/// Returns `true` when `sha` is exactly 40 lowercase ASCII hex characters.
fn is_lower_hex_40(sha: &str) -> bool {
    sha.len() == 40
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Walks every component of `dir` via `symlink_metadata`, rejecting symlinks/reparse points and creating missing dirs.
fn ensure_real_dir_hierarchy(dir: &Path) -> Result<(), CpmProvisionError> {
    let mut cursor = PathBuf::new();
    for component in dir.components() {
        cursor.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if crate::metadata_is_symlink_or_reparse(&meta) {
                    return Err(CpmProvisionError::UnsafePath(
                        "rx_cpm_dir or ancestor must not be a symlink",
                    ));
                }
                if !meta.file_type().is_dir() {
                    return Err(CpmProvisionError::UnsafePath(
                        "rx_cpm_dir or ancestor exists as a non-directory",
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut builder = DirBuilder::new();
                builder.recursive(false);
                #[cfg(unix)]
                builder.mode(0o700);
                match builder.create(&cursor) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(_) => {
                        return Err(CpmProvisionError::Io(
                            "creating rx_cpm_dir directory hierarchy failed".to_owned(),
                        ));
                    }
                }
                let meta = fs::symlink_metadata(&cursor).map_err(|_| {
                    CpmProvisionError::Io("verifying created rx_cpm_dir failed".to_owned())
                })?;
                if crate::metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                    return Err(CpmProvisionError::UnsafePath(
                        "created rx_cpm_dir component is not a real directory",
                    ));
                }
            }
            Err(_) => {
                return Err(CpmProvisionError::Io(
                    "inspecting rx_cpm_dir hierarchy failed".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

/// Creates real child directories from verified `base` down to `target`, rejecting symlinks/reparse points at every step.
fn ensure_real_child_dirs(base: &Path, target: &Path) -> Result<(), CpmProvisionError> {
    let rel = target.strip_prefix(base).map_err(|_| {
        CpmProvisionError::InvalidSpec("child directory does not reside under base directory")
    })?;
    let mut cursor = base.to_path_buf();
    for comp in rel.components() {
        cursor.push(comp.as_os_str());
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if crate::metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                    return Err(CpmProvisionError::UnsafePath(
                        "CPM subdirectory component must be a real non-symlink directory",
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                let mut builder = DirBuilder::new();
                builder.recursive(false);
                #[cfg(unix)]
                builder.mode(0o700);
                builder.create(&cursor).map_err(|_| {
                    CpmProvisionError::Io("creating CPM child directory failed".to_owned())
                })?;
                let meta = fs::symlink_metadata(&cursor).map_err(|_| {
                    CpmProvisionError::Io("verifying CPM child directory failed".to_owned())
                })?;
                if crate::metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                    return Err(CpmProvisionError::UnsafePath(
                        "created CPM subdirectory component is not a real directory",
                    ));
                }
            }
            Err(_) => {
                return Err(CpmProvisionError::Io(
                    "inspecting CPM child directory failed".to_owned(),
                ));
            }
        }
    }
    Ok(())
}

/// Atomically creates a brand-new private directory, failing closed if any entry or symlink already exists.
fn create_private_dir_new(path: &Path) -> Result<(), CpmProvisionError> {
    let mut builder = DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    builder.mode(0o700);
    builder.create(path).map_err(|_| {
        CpmProvisionError::Io("creating private staging directory failed".to_owned())
    })?;
    let meta = fs::symlink_metadata(path).map_err(|_| {
        CpmProvisionError::Io("verifying private staging directory failed".to_owned())
    })?;
    if crate::metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
        return Err(CpmProvisionError::UnsafePath(
            "private staging directory must not be a symlink",
        ));
    }
    #[cfg(unix)]
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).map_err(|_| {
        CpmProvisionError::Io("setting 0700 on staging directory failed".to_owned())
    })?;
    Ok(())
}

/// Checks whether `<rx_cpm_dir>/<subdir>/<marker>` exists as a regular non-symlink file with zero symlink ancestors.
fn package_marker_present(
    rx_cpm_dir: &Path,
    subdir: &str,
    marker: &str,
) -> Result<bool, CpmProvisionError> {
    let combined = format!("{subdir}/{marker}");
    relative_regular_file_no_symlinks(rx_cpm_dir, &combined)
}

/// Walks `rel_file` under `root` via `symlink_metadata`, rejecting any symlink/reparse point along the path
/// and returning `Ok(true)` iff the leaf is a regular file.
fn relative_regular_file_no_symlinks(
    root: &Path,
    rel_file: &str,
) -> Result<bool, CpmProvisionError> {
    let segments: Vec<&str> = rel_file.split('/').collect();
    let mut cursor = root.to_path_buf();
    for (idx, seg) in segments.iter().enumerate() {
        cursor.push(seg);
        let is_last = idx + 1 == segments.len();
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if crate::metadata_is_symlink_or_reparse(&meta) {
                    return Err(CpmProvisionError::UnsafePath(
                        "symlink detected inside RX_CPM package tree",
                    ));
                }
                if is_last {
                    if !meta.file_type().is_file() {
                        return Err(CpmProvisionError::UnsafePath(
                            "RX_CPM marker exists as a non-regular file",
                        ));
                    }
                    return Ok(true);
                } else if !meta.file_type().is_dir() {
                    return Err(CpmProvisionError::UnsafePath(
                        "RX_CPM ancestor component exists as a non-directory",
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(_) => {
                return Err(CpmProvisionError::Io(
                    "inspecting RX_CPM marker path failed".to_owned(),
                ));
            }
        }
    }
    Ok(false)
}

/// Recursively deletes an unverified/incomplete real directory tree, refusing to traverse or unlink symlinks/reparse points.
fn remove_real_dir_tree(root: &Path) -> Result<(), CpmProvisionError> {
    let meta = fs::symlink_metadata(root).map_err(|_| {
        CpmProvisionError::Io("inspecting incomplete CPM directory failed".to_owned())
    })?;
    if crate::metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
        return Err(CpmProvisionError::UnsafePath(
            "refusing to remove symlinked or non-directory CPM tree",
        ));
    }
    let mut files = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    let mut stack = vec![root.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let entries = fs::read_dir(&cur).map_err(|_| {
            CpmProvisionError::Io("reading incomplete CPM directory failed".to_owned())
        })?;
        for entry in entries {
            let entry = entry.map_err(|_| {
                CpmProvisionError::Io("reading CPM directory entry failed".to_owned())
            })?;
            let path = entry.path();
            let emeta = fs::symlink_metadata(&path)
                .map_err(|_| CpmProvisionError::Io("inspecting CPM entry failed".to_owned()))?;
            if crate::metadata_is_symlink_or_reparse(&emeta) {
                return Err(CpmProvisionError::UnsafePath(
                    "symlink found inside incomplete CPM directory",
                ));
            }
            if emeta.file_type().is_dir() {
                dirs.push(path.clone());
                stack.push(path);
            } else {
                files.push(path);
            }
        }
    }
    for f in files {
        fs::remove_file(f)
            .map_err(|_| CpmProvisionError::Io("removing incomplete CPM file failed".to_owned()))?;
    }
    for d in dirs.into_iter().rev() {
        fs::remove_dir(d)
            .map_err(|_| CpmProvisionError::Io("removing incomplete CPM dir failed".to_owned()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "oot-cpm-unit-{label}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&path).unwrap();
            let canon = path.canonicalize().unwrap_or(path);
            Self(strip_verbatim_for_test(&canon))
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn strip_verbatim_for_test(path: &Path) -> PathBuf {
        #[cfg(windows)]
        if let Some(s) = path.to_str() {
            if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{rest}"));
            }
            if let Some(rest) = s.strip_prefix(r"\\?\") {
                return PathBuf::from(rest);
            }
        }
        path.to_path_buf()
    }

    fn file_url(path: &Path) -> String {
        #[cfg(windows)]
        {
            let normalized = path.to_string_lossy().replace('\\', "/");
            format!("file:///{}", normalized.trim_start_matches('/'))
        }
        #[cfg(not(windows))]
        {
            format!("file://{}", path.display())
        }
    }

    fn git_cmd(dir: &Path, args: &[&str]) -> String {
        #[cfg(windows)]
        let null_cfg = "NUL";
        #[cfg(not(windows))]
        let null_cfg = "/dev/null";
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@users.noreply.github.com")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@users.noreply.github.com")
            .env("GIT_CONFIG_GLOBAL", null_cfg)
            .env("GIT_CONFIG_SYSTEM", null_cfg)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn make_bare_repo(remotes: &Path, slug: &str, rel_file: &str, content: &str) -> String {
        let work = remotes.join("work").join(slug);
        fs::create_dir_all(work.join(Path::new(rel_file).parent().unwrap())).unwrap();
        git_cmd(&work, &["init", "--quiet"]);
        fs::write(work.join(rel_file), content).unwrap();
        git_cmd(&work, &["add", "."]);
        git_cmd(&work, &["commit", "--quiet", "-m", "fixture"]);
        let sha = git_cmd(&work, &["rev-parse", "HEAD"]);
        let bare = remotes.join("bare").join(slug);
        fs::create_dir_all(bare.parent().unwrap()).unwrap();
        git_cmd(
            remotes,
            &[
                "clone",
                "--quiet",
                "--bare",
                work.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );
        sha
    }

    #[test]
    fn default_pins_match_prepare_cpm_sh_and_toolchain_markers() {
        let script = include_str!("../../../tools/probes/steamos/prepare_cpm.sh");
        for pin in &DEFAULT_CPM_PINS {
            let expected_line = format!("{} {} {}", pin.subdir, pin.repo, pin.sha);
            assert!(
                script.contains(&expected_line),
                "prepare_cpm.sh missing `{expected_line}`"
            );
        }
        assert_eq!(VULKAN_HEADERS_PIN.marker, "include/vulkan/vulkan.h");
        assert_eq!(SPIRV_HEADERS_PIN.marker, "include/spirv/unified1/spirv.h");
        assert_eq!(VULKAN_MEMORY_ALLOCATOR_PIN.marker, "include/vk_mem_alloc.h");
    }

    #[test]
    fn resolve_git_finds_git_exe_as_well_as_git() {
        let tmp = TempDir::new("resolve-git");
        let bin = tmp.0.join("bin");
        fs::create_dir(&bin).unwrap();
        let fake_git_exe = bin.join("git.exe");
        fs::write(&fake_git_exe, b"fake").unwrap();
        #[cfg(unix)]
        fs::set_permissions(&fake_git_exe, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            resolve_git_in_tool_path(std::slice::from_ref(&bin)),
            Some(fake_git_exe)
        );
    }

    #[test]
    fn stages_bare_git_packages_skips_present_markers_and_rejects_symlinks() {
        let tmp = TempDir::new("stage");
        let remotes = tmp.0.join("remotes");
        let vk_sha = make_bare_repo(
            &remotes,
            "KhronosGroup/Vulkan-Headers",
            "include/vulkan/vulkan.h",
            "/* vulkan */\n",
        );
        let sp_sha = make_bare_repo(
            &remotes,
            "KhronosGroup/SPIRV-Headers",
            "include/spirv/unified1/spirv.h",
            "/* spirv */\n",
        );
        let vma_sha = make_bare_repo(
            &remotes,
            "GPUOpen-LibrariesAndSDKs/VulkanMemoryAllocator",
            "include/vk_mem_alloc.h",
            "/* vma */\n",
        );

        let pins = [
            VULKAN_HEADERS_PIN.with_sha(vk_sha),
            SPIRV_HEADERS_PIN.with_sha(sp_sha),
            VULKAN_MEMORY_ALLOCATOR_PIN.with_sha(vma_sha),
        ];
        let rx_cpm = tmp.0.join("rx_cpm");
        let log_path = tmp.0.join("logs").join(PREPARE_CPM_HEADERS_LOG_NAME);
        let spec =
            CpmProvisionSpec::new(rx_cpm.clone()).with_base_url(file_url(&remotes.join("bare")));
        let opts = CpmProvisionOptions {
            log_path: Some(log_path.clone()),
            ..Default::default()
        };

        let mut never = || false;
        let first =
            prepare_cpm_headers_with_options(&spec, &pins, &opts, None, &mut never).unwrap();
        assert_eq!(first.staged_packages.len(), 3);
        assert!(first.skipped_packages.is_empty());
        assert!(log_path.is_file());

        for pin in &pins {
            let pkg_dir = rx_cpm.join(pin.subdir.as_ref());
            assert!(pkg_dir.join(pin.marker.as_ref()).is_file());
            assert!(!pkg_dir.join(".git").exists());
        }

        // Second run skips all 3 packages without invoking git fetch again.
        let second =
            prepare_cpm_headers_with_options(&spec, &pins, &opts, None, &mut never).unwrap();
        assert!(second.staged_packages.is_empty());
        assert_eq!(second.skipped_packages.len(), 3);

        // Symlinked `rx_cpm_dir` is rejected via `symlink_metadata`.
        let sym_cpm = tmp.0.join("sym_cpm");
        #[cfg(unix)]
        let linked = {
            std::os::unix::fs::symlink(&rx_cpm, &sym_cpm).unwrap();
            true
        };
        #[cfg(windows)]
        let linked = match std::os::windows::fs::symlink_dir(&rx_cpm, &sym_cpm) {
            Ok(()) => true,
            Err(err) if err.raw_os_error() == Some(1314) => false,
            Err(err) => panic!("symlink_dir failed: {err}"),
        };
        if linked {
            let sym_spec = CpmProvisionSpec::new(sym_cpm).with_base_url(spec.base_url.clone());
            let err = prepare_cpm_headers_with_options(&sym_spec, &pins, &opts, None, &mut never)
                .unwrap_err();
            assert!(matches!(err, CpmProvisionError::UnsafePath(_)));
        }
    }

    #[test]
    #[ignore = "requires live network access to github.com; run manually when verifying live pins"]
    fn live_network_prepare_cpm_headers_fetches_pinned_git_commits() {
        let tmp = TempDir::new("live-net");
        let rx_cpm = tmp.0.join("rx_cpm");
        let spec = CpmProvisionSpec::new(rx_cpm.clone());
        let report = prepare_cpm_headers(&spec).expect("live git fetch of 40-hex commit pins");
        assert_eq!(report.staged_packages.len(), 3);
        assert_eq!(report.skipped_packages.len(), 0);
        assert!(rx_cpm
            .join("vulkanheaders/v1.4.345/include/vulkan/vulkan.h")
            .is_file());
    }
}
