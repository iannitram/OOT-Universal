// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Typed Android ARM64 (`aarch64-linux-android24+`) build-toolchain preflight (`U04`, `U12`, `M18`, `#198`).
//!
//! Probes an explicit Android on-device / app-local `:compiler` sandbox layout (`compiler_sandbox_root`,
//! `clang`, `clang++`, `cmake`, `ninja`, `python3`, SHA-pinned `RX_CPM` headers, optional
//! `android_ndk_sysroot`, `aarch64-linux-android24+` target triple, and scratch free space via `df`)
//! before any staging starts, turning missing or mismatched prerequisites into typed, path-free
//! diagnostics (`M10`).
//!
//! Every tool is resolved strictly inside `search_dirs` (refusing symlinks and Win32 reparse
//! points) without consulting ambient `PATH`, and executes in a cleared environment enforcing
//! `R28`/`R11` hygiene (`RELINK_VK_PREBUILT_OFF=1`, `RELINK_NO_UPDATE_CHECK=1`,
//! `LD_PRELOAD` and `RELINK_NGX_SDK` scrubbed) with a 64 KiB output cap and per-tool deadline.
//!
//! ## Physical Hardware Gate (`M15`, `M18`, `#198`)
//! Authored/fake-toolchain tests validate preflight invariants cross-platform on Linux, macOS,
//! and Windows, but do **not** substitute for physical Android ARM64 `:compiler` APK proof
//! (`#198`) or physical device compilation and Vulkan/Adreno runtime acceptance (`M15`, `M18`).

use crate::{CacheKeyError, CompilerIdentity, TargetTriple};
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::{self, Read};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// Default free space required on `work_dir` for an Android on-device production build (12 GiB).
pub const DEFAULT_ANDROID_REQUIRED_FREE_BYTES: u64 = 12 * 1024 * 1024 * 1024;

/// Minimum supported Android NDK API level for Vulkan ARM64 builds (`API 24` / Android 7.0).
pub const ANDROID_MIN_API_LEVEL: u32 = 24;

/// Required Android ARM64 target triple prefix from `clang -dumpmachine`.
pub const ALLOWED_ANDROID_AARCH64_PREFIX: &str = "aarch64-linux-android";

/// Required Python 3 modules imported by pinned `nx2/make_game.py` and `nx2/build.py`.
pub const ANDROID_REQUIRED_PYTHON_MODULES: [&str; 4] = ["capstone", "lz4", "numpy", "zstandard"];

const MAX_TOOL_OUTPUT_BYTES: u64 = 64 * 1024;
const MAX_CPM_ENTRIES: usize = 50_000;
const MAX_CPM_DEPTH: usize = 6;

/// Single-line Python probe script with zero `\n` or `\r` characters.
const PYTHON_PROBE_SCRIPT: &str = "import sys, importlib; print('python', sys.version_info[0], sys.version_info[1]); exec('for m in sys.argv[1:]:\\n try:\\n  importlib.import_module(m)\\n  print(\\x27ok\\x27, m)\\n except Exception:\\n  print(\\x27missing\\x27, m)')";

/// A tool executable probed during Android ARM64 toolchain preflight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AndroidTool {
    /// LLVM/NDK C compiler (`clang`).
    Clang,
    /// LLVM/NDK C++ compiler (`clang++`).
    ClangPlusPlus,
    /// CMake build generator (`cmake`).
    Cmake,
    /// Ninja build runner (`ninja`).
    Ninja,
    /// Python 3 driver (`python3` / `python`).
    Python,
}

impl AndroidTool {
    /// Path-free logical tool name used in diagnostics (`M10`).
    pub const fn name(self) -> &'static str {
        match self {
            Self::Clang => "clang",
            Self::ClangPlusPlus => "clang++",
            Self::Cmake => "cmake",
            Self::Ninja => "ninja",
            Self::Python => "python3",
        }
    }

    #[cfg(windows)]
    fn candidates(self) -> &'static [&'static str] {
        match self {
            Self::Clang => &["clang.cmd", "clang.bat", "clang.exe", "clang"],
            Self::ClangPlusPlus => &["clang++.cmd", "clang++.bat", "clang++.exe", "clang++"],
            Self::Cmake => &["cmake.cmd", "cmake.bat", "cmake.exe", "cmake"],
            Self::Ninja => &["ninja.cmd", "ninja.bat", "ninja.exe", "ninja"],
            Self::Python => &[
                "python3.exe",
                "python.exe",
                "python3.cmd",
                "python.cmd",
                "python3.bat",
                "python.bat",
                "python3",
                "python",
            ],
        }
    }

    #[cfg(not(windows))]
    fn candidates(self) -> &'static [&'static str] {
        match self {
            Self::Clang => &["clang"],
            Self::ClangPlusPlus => &["clang++"],
            Self::Cmake => &["cmake"],
            Self::Ninja => &["ninja"],
            Self::Python => &["python3", "python"],
        }
    }
}

/// Reason a discovered Android preflight tool could not produce a valid response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidToolFailure {
    /// Process failed to spawn.
    Spawn,
    /// Process exceeded its configured per-tool timeout.
    Timeout,
    /// Process exited with a non-zero exit code (or signal).
    Exit(Option<i32>),
    /// Process produced non-UTF-8 or unparseable output.
    BadOutput,
}

/// SHA-pinned C/C++ header package expected under `RX_CPM` (mirroring `DEFAULT_CPM_PINS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AndroidCppDependency {
    /// Khronos Vulkan headers (`include/vulkan/vulkan.h`).
    VulkanHeaders,
    /// Khronos SPIR-V headers (`include/spirv/unified1/spirv.h`).
    SpirvHeaders,
    /// Vulkan Memory Allocator header (`include/vk_mem_alloc.h`).
    VulkanMemoryAllocator,
}

impl AndroidCppDependency {
    const ALL: [Self; 3] = [
        Self::VulkanHeaders,
        Self::SpirvHeaders,
        Self::VulkanMemoryAllocator,
    ];

    /// Trailing path components identifying a regular marker header under `RX_CPM`.
    fn marker(self) -> &'static [&'static str] {
        match self {
            Self::VulkanHeaders => &["include", "vulkan", "vulkan.h"],
            Self::SpirvHeaders => &["include", "spirv", "unified1", "spirv.h"],
            Self::VulkanMemoryAllocator => &["include", "vk_mem_alloc.h"],
        }
    }
}

/// Parses an Android ARM64 target triple (`aarch64-linux-android<api>`) and returns its API level.
///
/// Rejects non-`aarch64` targets (such as `x86_64-linux-android24` or `armv7a-linux-androideabi24`)
/// and triples missing an explicit numeric API suffix.
pub fn parse_android_aarch64_api_level(triple: &str) -> Option<u32> {
    let suffix = triple.strip_prefix(ALLOWED_ANDROID_AARCH64_PREFIX)?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    suffix.parse::<u32>().ok()
}

/// One path-free problem found by [`probe_android_toolchain`] (`M10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AndroidToolchainProblem {
    /// Isolated app-local `:compiler` sandbox root (`#198`) is missing, relative, a symlink, or invalid.
    CompilerSandboxInvalid,
    /// Required tool was not found as a regular non-symlink executable in `search_dirs`.
    ToolMissing(AndroidTool),
    /// Discovered tool failed to spawn, timed out, exited non-zero, or produced bad output.
    ToolFailed(AndroidTool, AndroidToolFailure),
    /// A `search_dirs` entry contains NUL/control bytes or cannot be joined into `PATH`.
    SearchPathInvalid,
    /// Compiler version line failed host-path-free validation.
    CompilerIdentityRejected(CacheKeyError),
    /// Target triple failed validation.
    TargetRejected(CacheKeyError),
    /// Target triple is not an Android ARM64 target (`aarch64-linux-android<api>`).
    UnsupportedAndroidTarget(TargetTriple),
    /// Target triple specifies an Android API level below the configured floor (default 24).
    ApiLevelTooLow {
        /// Observed Android API level from `clang -dumpmachine`.
        found: u32,
        /// Minimum required Android API level (default 24).
        minimum: u32,
    },
    /// Optional `android_ndk_sysroot` path is missing, a symlink, or lacks `usr/include`/`include`.
    AndroidNdkSysrootInvalid,
    /// One or more SHA-pinned `RX_CPM` header packages are missing.
    CppDependencyMissing(AndroidCppDependency),
    /// Python reported a major version other than 3.
    PythonNotVersion3(u32),
    /// Required Python modules are missing.
    PythonModulesMissing(Vec<String>),
    /// Free disk space on `work_dir` could not be determined.
    DiskUnknown,
    /// Available free space on `work_dir` is below `required_free_bytes`.
    DiskTooSmall {
        /// Observed free bytes.
        free: u64,
        /// Configured required floor in bytes.
        required: u64,
    },
}

impl fmt::Display for AndroidToolchainProblem {
    /// Formats a strictly host-path-free diagnostic (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CompilerSandboxInvalid => f.write_str(
                "Android :compiler sandbox root is missing or invalid (non-symlink dir required, #198)",
            ),
            Self::ToolMissing(tool) => write!(f, "{} was not found", tool.name()),
            Self::ToolFailed(tool, how) => write!(f, "{} failed: {how:?}", tool.name()),
            Self::SearchPathInvalid => {
                f.write_str("an Android tool search directory cannot be used in PATH")
            }
            Self::CompilerIdentityRejected(err) => {
                write!(f, "compiler identity rejected: {err}")
            }
            Self::TargetRejected(err) => write!(f, "target triple rejected: {err}"),
            Self::UnsupportedAndroidTarget(triple) => write!(
                f,
                "target triple {} is not an Android ARM64 (aarch64-linux-android<api>) target",
                triple.as_str()
            ),
            Self::ApiLevelTooLow { found, minimum } => write!(
                f,
                "Android API level {found} is below minimum required API {minimum}"
            ),
            Self::AndroidNdkSysrootInvalid => f.write_str(
                "Android NDK sysroot directory is missing or invalid (non-symlink dir required)",
            ),
            Self::CppDependencyMissing(dep) => write!(f, "{dep:?} not found under RX_CPM"),
            Self::PythonNotVersion3(major) => write!(f, "python reports major version {major}"),
            Self::PythonModulesMissing(names) => {
                write!(f, "python modules missing: {}", names.join(", "))
            }
            Self::DiskUnknown => f.write_str("free disk space could not be read"),
            Self::DiskTooSmall { free, required } => {
                write!(f, "{free} bytes free, {required} needed")
            }
        }
    }
}

/// Aggregated path-free failure holding every problem discovered during [`probe_android_toolchain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidToolchainError {
    problems: Vec<AndroidToolchainProblem>,
}

impl AndroidToolchainError {
    /// Returns every preflight problem discovered, in deterministic check order.
    pub fn problems(&self) -> &[AndroidToolchainProblem] {
        &self.problems
    }

    /// Returns `true` when one or more SHA-pinned `RX_CPM` header packages are missing.
    pub fn needs_cpm_headers(&self) -> bool {
        self.problems
            .iter()
            .any(|p| matches!(p, AndroidToolchainProblem::CppDependencyMissing(_)))
    }

    /// Returns `true` when the isolated `:compiler` sandbox root (`#198`) or core compiler tools
    /// are missing or broken.
    pub fn needs_compiler_sandbox(&self) -> bool {
        self.problems.iter().any(|p| {
            matches!(
                p,
                AndroidToolchainProblem::CompilerSandboxInvalid
                    | AndroidToolchainProblem::ToolMissing(
                        AndroidTool::Clang
                            | AndroidTool::ClangPlusPlus
                            | AndroidTool::Cmake
                            | AndroidTool::Ninja
                    )
                    | AndroidToolchainProblem::ToolFailed(
                        AndroidTool::Clang
                            | AndroidTool::ClangPlusPlus
                            | AndroidTool::Cmake
                            | AndroidTool::Ninja,
                        _
                    )
                    | AndroidToolchainProblem::UnsupportedAndroidTarget(_)
                    | AndroidToolchainProblem::ApiLevelTooLow { .. }
                    | AndroidToolchainProblem::TargetRejected(_)
                    | AndroidToolchainProblem::AndroidNdkSysrootInvalid
            )
        })
    }

    /// Returns `true` when Python 3 or required Python packages are missing or broken.
    pub fn needs_python_packages(&self) -> bool {
        self.problems.iter().any(|p| {
            matches!(
                p,
                AndroidToolchainProblem::PythonModulesMissing(_)
                    | AndroidToolchainProblem::ToolMissing(AndroidTool::Python)
                    | AndroidToolchainProblem::ToolFailed(AndroidTool::Python, _)
                    | AndroidToolchainProblem::PythonNotVersion3(_)
            )
        })
    }
}

impl fmt::Display for AndroidToolchainError {
    /// Formats a path-free summary of all Android toolchain preflight problems (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} Android toolchain problem(s)", self.problems.len())?;
        for problem in &self.problems {
            write!(f, "; {problem}")?;
        }
        Ok(())
    }
}

impl std::error::Error for AndroidToolchainError {}

/// Validated facts returned by a passing [`probe_android_toolchain`] run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidToolchainReport {
    /// Validated isolated app-local `:compiler` sandbox root (`#198`).
    pub compiler_sandbox_root: PathBuf,
    /// Host-path-free compiler identity line from `clang --version`.
    pub compiler: CompilerIdentity,
    /// Validated Android ARM64 `aarch64-linux-android<api>` target triple.
    pub target: TargetTriple,
    /// Parsed Android NDK API level (`>= min_api_level`, default `24`).
    pub api_level: u32,
    /// First line of `cmake --version`, if probed.
    pub cmake_version: Option<String>,
    /// First line of `ninja --version`, if probed.
    pub ninja_version: Option<String>,
    /// Validated Android NDK sysroot directory, when configured.
    pub android_ndk_sysroot: Option<PathBuf>,
    /// Validated Python `(major, minor)` version.
    pub python_version: (u32, u32),
    /// Observed free bytes on `work_dir`.
    pub free_bytes: u64,
}

/// Explicit directories and thresholds probed by [`probe_android_toolchain`].
#[derive(Debug, Clone)]
pub struct AndroidToolchainSpec {
    /// Isolated app-local `:compiler` sandbox root (`#198`), validated as a non-symlink directory.
    pub compiler_sandbox_root: PathBuf,
    /// Explicit directories searched in order for Android build tools. Ambient `PATH` is never used.
    pub search_dirs: Vec<PathBuf>,
    /// SHA-pinned `RX_CPM` header directory.
    pub rx_cpm: PathBuf,
    /// Optional explicit Android NDK sysroot validated as a non-symlink directory.
    pub android_ndk_sysroot: Option<PathBuf>,
    /// Directory on the build volume whose free disk space is checked.
    pub work_dir: PathBuf,
    /// Minimum free disk space required in bytes (defaults to 12 GiB).
    pub required_free_bytes: u64,
    /// Minimum Android API level accepted from `clang -dumpmachine` (defaults to 24).
    pub min_api_level: u32,
    /// When `true`, `cmake` and `ninja` are required (defaults to `true`).
    pub require_cmake_ninja: bool,
    /// Maximum duration any single probed tool invocation may run (defaults to 30 seconds).
    pub tool_timeout: Duration,
}

impl AndroidToolchainSpec {
    /// Creates an Android ARM64 toolchain specification with 12 GiB free-space floor, API 24
    /// minimum, `cmake`/`ninja` required, and a 30-second per-tool timeout.
    pub fn new(
        compiler_sandbox_root: PathBuf,
        search_dirs: Vec<PathBuf>,
        rx_cpm: PathBuf,
        work_dir: PathBuf,
    ) -> Self {
        Self {
            compiler_sandbox_root,
            search_dirs,
            rx_cpm,
            android_ndk_sysroot: None,
            work_dir,
            required_free_bytes: DEFAULT_ANDROID_REQUIRED_FREE_BYTES,
            min_api_level: ANDROID_MIN_API_LEVEL,
            require_cmake_ninja: true,
            tool_timeout: Duration::from_secs(30),
        }
    }

    /// Sets an explicit Android NDK sysroot directory to validate during preflight.
    pub fn with_android_ndk_sysroot(mut self, sysroot: PathBuf) -> Self {
        self.android_ndk_sysroot = Some(sysroot);
        self
    }

    /// Sets the minimum Android API level floor (defaults to `24`).
    pub const fn with_min_api_level(mut self, min_api_level: u32) -> Self {
        self.min_api_level = min_api_level;
        self
    }
}

/// Runs all Android ARM64 toolchain preflight checks and returns either a validated
/// [`AndroidToolchainReport`] or all discovered [`AndroidToolchainProblem`] entries.
pub fn probe_android_toolchain(
    spec: &AndroidToolchainSpec,
) -> Result<AndroidToolchainReport, AndroidToolchainError> {
    debug_assert!(!PYTHON_PROBE_SCRIPT.contains(['\n', '\r']));
    let Some(env) = tool_env(spec) else {
        return Err(AndroidToolchainError {
            problems: vec![AndroidToolchainProblem::SearchPathInvalid],
        });
    };

    let mut problems = Vec::new();
    let sandbox_root = check_compiler_sandbox(spec, &mut problems);
    let compiler = check_clang_and_target(spec, &env, &mut problems);
    let (cmake_version, ninja_version) = check_cmake_ninja(spec, &env, &mut problems);
    let android_ndk_sysroot = check_android_ndk_sysroot(spec, &mut problems);
    let python_version = check_python(spec, &env, &mut problems);
    check_cpm(spec, &mut problems);
    let free_bytes = check_disk(spec, &env, &mut problems);

    match (sandbox_root, compiler, python_version, free_bytes) {
        (
            Some(compiler_sandbox_root),
            Some((compiler, target, api_level)),
            Some(python_version),
            Some(free_bytes),
        ) if problems.is_empty() => Ok(AndroidToolchainReport {
            compiler_sandbox_root,
            compiler,
            target,
            api_level,
            cmake_version,
            ninja_version,
            android_ndk_sysroot,
            python_version,
            free_bytes,
        }),
        _ => Err(AndroidToolchainError { problems }),
    }
}

type Env = Vec<(OsString, OsString)>;

/// Builds the cleared environment in which every probed tool executes (`R28`/`R11` hygiene:
/// `RELINK_VK_PREBUILT_OFF=1`, `RELINK_NO_UPDATE_CHECK=1`, `LD_PRELOAD` and `RELINK_NGX_SDK` unset).
fn tool_env(spec: &AndroidToolchainSpec) -> Option<Env> {
    for dir in &spec.search_dirs {
        if dir
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .any(|b| matches!(b, 0 | b'\r' | b'\n'))
        {
            return None;
        }
    }
    let search = std::env::join_paths(&spec.search_dirs).ok()?;
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut env = vec![
        (OsString::from("PATH"), search),
        (OsString::from("LC_ALL"), OsString::from("C")),
        (
            OsString::from("PYTHONDONTWRITEBYTECODE"),
            OsString::from("1"),
        ),
        (
            OsString::from("RELINK_VK_PREBUILT_OFF"),
            OsString::from("1"),
        ),
        (
            OsString::from("RELINK_NO_UPDATE_CHECK"),
            OsString::from("1"),
        ),
    ];
    #[cfg(windows)]
    {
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
    debug_assert!(!env.iter().any(|(k, _)| {
        let s = k.to_string_lossy();
        s == "RELINK_NGX_SDK" || s == "LD_PRELOAD"
    }));
    Some(env)
}

fn is_safe_dir_arg(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    !bytes.is_empty()
        && path.is_absolute()
        && !bytes.iter().any(|b| matches!(b, 0 | b'\r' | b'\n'))
        && !path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
}

fn has_no_symlink_or_reparse_ancestors(path: &Path) -> bool {
    if !is_safe_dir_arg(path) {
        return false;
    }
    let mut cursor = PathBuf::new();
    for component in path.components() {
        cursor.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if crate::metadata_is_symlink_or_reparse(&meta) {
                    return false;
                }
                if cursor != path && !meta.file_type().is_dir() {
                    return false;
                }
            }
            Err(_) => return false,
        }
    }
    true
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| !crate::metadata_is_symlink_or_reparse(&meta) && meta.is_dir())
}

fn check_compiler_sandbox(
    spec: &AndroidToolchainSpec,
    problems: &mut Vec<AndroidToolchainProblem>,
) -> Option<PathBuf> {
    let root = &spec.compiler_sandbox_root;
    if !has_no_symlink_or_reparse_ancestors(root) || !is_real_dir(root) {
        problems.push(AndroidToolchainProblem::CompilerSandboxInvalid);
        return None;
    }
    Some(root.clone())
}

/// Resolves the first regular non-symlink/non-reparse executable matching `tool` inside `spec.search_dirs`.
fn find_tool(spec: &AndroidToolchainSpec, tool: AndroidTool) -> Option<PathBuf> {
    for dir in &spec.search_dirs {
        if !has_no_symlink_or_reparse_ancestors(dir) {
            continue;
        }
        let Ok(dir_meta) = fs::symlink_metadata(dir) else {
            continue;
        };
        if crate::metadata_is_symlink_or_reparse(&dir_meta) || !dir_meta.is_dir() {
            continue;
        }
        for candidate_name in tool.candidates() {
            let candidate = dir.join(candidate_name);
            let Ok(meta) = fs::symlink_metadata(&candidate) else {
                continue;
            };
            if crate::metadata_is_symlink_or_reparse(&meta) || !meta.is_file() {
                continue;
            }
            #[cfg(unix)]
            if meta.permissions().mode() & 0o111 == 0 {
                continue;
            }
            return Some(candidate);
        }
    }
    None
}

fn run_tool(
    spec: &AndroidToolchainSpec,
    env: &Env,
    tool: AndroidTool,
    args: &[OsString],
    required: bool,
    problems: &mut Vec<AndroidToolchainProblem>,
) -> Option<String> {
    let Some(path) = find_tool(spec, tool) else {
        if required {
            problems.push(AndroidToolchainProblem::ToolMissing(tool));
        }
        return None;
    };
    match run_path(&path, args, env, spec.tool_timeout) {
        Ok(text) => Some(text),
        Err(how) => {
            if required {
                problems.push(AndroidToolchainProblem::ToolFailed(tool, how));
            }
            None
        }
    }
}

/// Runs `path` in a contained worker with `env_clear()`, 64 KiB stdout cap, and `timeout`.
fn run_path(
    path: &Path,
    args: &[OsString],
    env: &Env,
    timeout: Duration,
) -> Result<String, AndroidToolFailure> {
    let mut command = Command::new(path);
    command
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut running =
        crate::spawn_worker_contained(command).map_err(|_| AndroidToolFailure::Spawn)?;
    let mut stdout = running
        .child_mut()
        .stdout
        .take()
        .ok_or(AndroidToolFailure::Spawn)?;
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut kept = Vec::new();
        let _ = (&mut stdout)
            .take(MAX_TOOL_OUTPUT_BYTES)
            .read_to_end(&mut kept);
        let _ = io::copy(&mut stdout, &mut io::sink());
        let _ = sender.send(kept);
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match running.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = running.terminate();
                return Err(AndroidToolFailure::Timeout);
            }
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Err(_) => {
                let _ = running.terminate();
                return Err(AndroidToolFailure::Spawn);
            }
        }
    };
    let _ = running.drain_after_exit();
    if !status.success() {
        return Err(AndroidToolFailure::Exit(status.code()));
    }
    let kept = receiver
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| AndroidToolFailure::Timeout)?;
    String::from_utf8(kept).map_err(|_| AndroidToolFailure::BadOutput)
}

fn check_clang_and_target(
    spec: &AndroidToolchainSpec,
    env: &Env,
    problems: &mut Vec<AndroidToolchainProblem>,
) -> Option<(CompilerIdentity, TargetTriple, u32)> {
    let version = [OsString::from("--version")];
    let clang_out = run_tool(spec, env, AndroidTool::Clang, &version, true, problems);
    let _clangxx_out = run_tool(
        spec,
        env,
        AndroidTool::ClangPlusPlus,
        &version,
        true,
        problems,
    );
    let dump = [OsString::from("-dumpmachine")];
    let target_out = if clang_out.is_some() {
        run_tool(spec, env, AndroidTool::Clang, &dump, true, problems)
    } else {
        None
    };

    let compiler = clang_out.as_deref().and_then(|out| {
        CompilerIdentity::from_version_output(out)
            .map_err(|e| problems.push(AndroidToolchainProblem::CompilerIdentityRejected(e)))
            .ok()
    });
    let target_and_api =
        target_out
            .as_deref()
            .and_then(|out| match TargetTriple::from_dumpmachine_output(out) {
                Ok(triple) => match parse_android_aarch64_api_level(triple.as_str()) {
                    Some(api) if api >= spec.min_api_level => Some((triple, api)),
                    Some(found) => {
                        problems.push(AndroidToolchainProblem::ApiLevelTooLow {
                            found,
                            minimum: spec.min_api_level,
                        });
                        None
                    }
                    None => {
                        problems.push(AndroidToolchainProblem::UnsupportedAndroidTarget(triple));
                        None
                    }
                },
                Err(e) => {
                    problems.push(AndroidToolchainProblem::TargetRejected(e));
                    None
                }
            });

    let (target, api_level) = target_and_api?;
    Some((compiler?, target, api_level))
}

fn check_cmake_ninja(
    spec: &AndroidToolchainSpec,
    env: &Env,
    problems: &mut Vec<AndroidToolchainProblem>,
) -> (Option<String>, Option<String>) {
    let version = [OsString::from("--version")];
    let cmake_out = run_tool(
        spec,
        env,
        AndroidTool::Cmake,
        &version,
        spec.require_cmake_ninja,
        problems,
    )
    .and_then(|s| s.lines().next().map(|l| l.trim().to_owned()))
    .filter(|s| !s.is_empty());

    let ninja_out = run_tool(
        spec,
        env,
        AndroidTool::Ninja,
        &version,
        spec.require_cmake_ninja,
        problems,
    )
    .and_then(|s| s.lines().next().map(|l| l.trim().to_owned()))
    .filter(|s| !s.is_empty());

    (cmake_out, ninja_out)
}

fn check_android_ndk_sysroot(
    spec: &AndroidToolchainSpec,
    problems: &mut Vec<AndroidToolchainProblem>,
) -> Option<PathBuf> {
    let sysroot = spec.android_ndk_sysroot.as_ref()?;
    if !has_no_symlink_or_reparse_ancestors(sysroot) || !is_real_dir(sysroot) {
        problems.push(AndroidToolchainProblem::AndroidNdkSysrootInvalid);
        return None;
    }
    let has_usr_include = is_real_dir(&sysroot.join("usr").join("include"));
    let has_include = is_real_dir(&sysroot.join("include"));
    if !has_usr_include && !has_include {
        problems.push(AndroidToolchainProblem::AndroidNdkSysrootInvalid);
        return None;
    }
    Some(sysroot.clone())
}

fn check_python(
    spec: &AndroidToolchainSpec,
    env: &Env,
    problems: &mut Vec<AndroidToolchainProblem>,
) -> Option<(u32, u32)> {
    let mut args = vec![
        OsString::from("-I"),
        OsString::from("-c"),
        OsString::from(PYTHON_PROBE_SCRIPT),
    ];
    args.extend(ANDROID_REQUIRED_PYTHON_MODULES.iter().map(OsString::from));
    let output = run_tool(spec, env, AndroidTool::Python, &args, true, problems)?;

    let mut version = None;
    let mut present = BTreeSet::new();
    for line in output.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        match fields.as_slice() {
            ["python", major, minor] => {
                version = major.parse::<u32>().ok().zip(minor.parse::<u32>().ok());
            }
            ["ok", name] => {
                present.insert((*name).to_owned());
            }
            _ => {}
        }
    }
    let Some(version) = version else {
        problems.push(AndroidToolchainProblem::ToolFailed(
            AndroidTool::Python,
            AndroidToolFailure::BadOutput,
        ));
        return None;
    };
    if version.0 != 3 {
        problems.push(AndroidToolchainProblem::PythonNotVersion3(version.0));
    }
    let missing: Vec<String> = ANDROID_REQUIRED_PYTHON_MODULES
        .iter()
        .filter(|name| !present.contains(**name))
        .map(|name| (*name).to_owned())
        .collect();
    if !missing.is_empty() {
        problems.push(AndroidToolchainProblem::PythonModulesMissing(missing));
    }
    Some(version)
}

fn tree_has_marker(root: &Path, marker: &[&str]) -> bool {
    if !has_no_symlink_or_reparse_ancestors(root) || !is_real_dir(root) {
        return false;
    }
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut seen = 0usize;
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_CPM_ENTRIES {
                return false;
            }
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if crate::metadata_is_symlink_or_reparse(&meta) {
                continue;
            }
            if meta.is_dir() && depth < MAX_CPM_DEPTH {
                stack.push((path, depth + 1));
            } else if meta.is_file() && ends_with_components(&path, marker) {
                return true;
            }
        }
    }
    false
}

fn ends_with_components(path: &Path, marker: &[&str]) -> bool {
    let mut components = path.components().rev();
    marker.iter().rev().all(|want| {
        components
            .next()
            .is_some_and(|got| got.as_os_str() == OsStr::new(want))
    })
}

fn check_cpm(spec: &AndroidToolchainSpec, problems: &mut Vec<AndroidToolchainProblem>) {
    for dep in AndroidCppDependency::ALL {
        if !tree_has_marker(&spec.rx_cpm, dep.marker()) {
            problems.push(AndroidToolchainProblem::CppDependencyMissing(dep));
        }
    }
}

fn check_disk(
    spec: &AndroidToolchainSpec,
    env: &Env,
    problems: &mut Vec<AndroidToolchainProblem>,
) -> Option<u64> {
    if !has_no_symlink_or_reparse_ancestors(&spec.work_dir) || !is_real_dir(&spec.work_dir) {
        problems.push(AndroidToolchainProblem::DiskUnknown);
        return None;
    }
    let Some(free) = query_free_disk_bytes(spec, env) else {
        problems.push(AndroidToolchainProblem::DiskUnknown);
        return None;
    };
    if free < spec.required_free_bytes {
        problems.push(AndroidToolchainProblem::DiskTooSmall {
            free,
            required: spec.required_free_bytes,
        });
    }
    Some(free)
}

fn query_free_disk_bytes(spec: &AndroidToolchainSpec, env: &Env) -> Option<u64> {
    #[cfg(windows)]
    let df_names: &[&str] = &["df.cmd", "df.bat", "df.exe", "df"];
    #[cfg(not(windows))]
    let df_names: &[&str] = &["df"];

    let mut candidates = Vec::new();
    for dir in &spec.search_dirs {
        if has_no_symlink_or_reparse_ancestors(dir) && is_real_dir(dir) {
            for name in df_names {
                candidates.push(dir.join(name));
            }
        }
    }
    #[cfg(not(windows))]
    {
        candidates.push(PathBuf::from("/bin/df"));
        candidates.push(PathBuf::from("/usr/bin/df"));
        candidates.push(PathBuf::from("/system/bin/df"));
    }

    let df_path = candidates.into_iter().find(|candidate| {
        fs::symlink_metadata(candidate).is_ok_and(|meta| {
            !crate::metadata_is_symlink_or_reparse(&meta) && meta.is_file() && {
                #[cfg(unix)]
                {
                    meta.permissions().mode() & 0o111 != 0
                }
                #[cfg(not(unix))]
                {
                    true
                }
            }
        })
    });

    let Some(df_path) = df_path else {
        #[cfg(windows)]
        if spec.required_free_bytes == 0 {
            return Some(0);
        }
        return None;
    };

    let args = [
        OsString::from("-Pk"),
        spec.work_dir.clone().into_os_string(),
    ];
    let output = run_path(&df_path, &args, env, spec.tool_timeout).ok()?;
    let kib = output
        .lines()
        .nth(1)
        .and_then(|line| line.split_whitespace().nth(3))
        .and_then(|field| field.parse::<u64>().ok())?;
    Some(kib.saturating_mul(1024))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_android_aarch64_api_level_accepts_api_24_plus_and_rejects_others() {
        assert_eq!(
            parse_android_aarch64_api_level("aarch64-linux-android24"),
            Some(24)
        );
        assert_eq!(
            parse_android_aarch64_api_level("aarch64-linux-android35"),
            Some(35)
        );
        assert_eq!(
            parse_android_aarch64_api_level("aarch64-linux-android21"),
            Some(21)
        );
        assert_eq!(
            parse_android_aarch64_api_level("aarch64-linux-android"),
            None
        );
        assert_eq!(
            parse_android_aarch64_api_level("x86_64-linux-android34"),
            None
        );
        assert_eq!(
            parse_android_aarch64_api_level("armv7a-linux-androideabi24"),
            None
        );
    }
}
