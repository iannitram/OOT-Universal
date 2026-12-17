// SPDX-License-Identifier: GPL-3.0-only
//! Typed Windows `x86_64` build-toolchain preflight.
//!
//! Probes an explicit Windows toolchain layout (such as `llvm-mingw` + Python 3 + SHA-pinned
//! `RX_CPM` headers + a non-Linux Windows FFmpeg prefix) before any staging starts, turning
//! missing or mismatched prerequisites into typed, path-free diagnostics.
//!
//! Every tool is resolved strictly inside `search_dirs` (rejecting symlinks and Win32 reparse
//! points such as `WindowsApps` `AppExecLink` stubs) without consulting ambient `PATH`, and runs
//! in a cleared environment (`COMSPEC` and `SystemRoot`/`SYSTEMROOT` propagated on Windows only
//! so `.cmd`/`.bat` wrappers and system runtime loading work), with a 64 KiB output cap and
//! per-tool deadline. Diagnostic `Display` implementations never echo host filesystem paths.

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

/// Default free space required on `work_dir` for a cold Windows production build (60 GiB).
pub const DEFAULT_WINDOWS_REQUIRED_FREE_BYTES: u64 = 60 * 1024 * 1024 * 1024;

/// Minimum LLVM major version required across `clang`, `clang++`, and `lld`.
pub const DEFAULT_WINDOWS_MIN_LLVM_MAJOR: u32 = 22;

/// Required Python 3 modules imported by pinned `nx2/make_game.py` and `nx2/build.py`.
pub const WINDOWS_REQUIRED_PYTHON_MODULES: [&str; 4] = ["capstone", "lz4", "numpy", "zstandard"];

/// Optional Python 3 modules reported when present but never treated as a failure.
pub const WINDOWS_OPTIONAL_PYTHON_MODULES: [&str; 1] = ["unicorn"];

/// Allowed Windows `x86_64` target triples accepted from `clang -dumpmachine`.
pub const ALLOWED_WINDOWS_X64_TARGETS: [&str; 4] = [
    "x86_64-w64-mingw32",
    "x86_64-w64-windows-gnu",
    "x86_64-pc-windows-msvc",
    "x86_64-pc-windows-gnu",
];

/// Required FFmpeg static/import libraries under `<ffmpeg_prefix>/lib`.
pub const WINDOWS_FFMPEG_LIBS: [&str; 4] = ["avcodec", "avutil", "swresample", "swscale"];

const MAX_TOOL_OUTPUT_BYTES: u64 = 64 * 1024;
const MAX_CPM_ENTRIES: usize = 50_000;
const MAX_CPM_DEPTH: usize = 6;

/// Single-line Python probe script with zero `\n` or `\r` characters so Windows
/// `CVE-2024-24576` `.cmd` batch argument escaping never rejects `python.cmd -I -c <script>`.
const PYTHON_PROBE_SCRIPT: &str = "import sys, importlib; print('python', sys.version_info[0], sys.version_info[1]); exec('for m in sys.argv[1:]:\\n try:\\n  importlib.import_module(m)\\n  print(\\x27ok\\x27, m)\\n except Exception:\\n  print(\\x27missing\\x27, m)')";

/// A tool executable probed during Windows toolchain preflight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WindowsTool {
    Clang,
    ClangPlusPlus,
    Lld,
    Python,
}

impl WindowsTool {
    /// Path-free logical tool name used in diagnostics.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Clang => "clang",
            Self::ClangPlusPlus => "clang++",
            Self::Lld => "lld",
            Self::Python => "python",
        }
    }

    #[cfg(windows)]
    fn candidates(self) -> &'static [&'static str] {
        match self {
            Self::Clang => &["clang.exe", "clang.cmd", "clang.bat", "clang"],
            Self::ClangPlusPlus => &["clang++.exe", "clang++.cmd", "clang++.bat", "clang++"],
            Self::Lld => &[
                "ld.lld.exe",
                "lld-link.exe",
                "lld.exe",
                "ld.lld.cmd",
                "lld-link.cmd",
                "lld.cmd",
                "ld.lld.bat",
                "lld-link.bat",
                "lld.bat",
                "ld.lld",
                "lld-link",
                "lld",
            ],
            Self::Python => &[
                "python.exe",
                "python3.exe",
                "python.cmd",
                "python3.cmd",
                "python.bat",
                "python3.bat",
                "python",
                "python3",
            ],
        }
    }

    #[cfg(not(windows))]
    fn candidates(self) -> &'static [&'static str] {
        match self {
            Self::Clang => &["clang.exe", "clang", "clang.cmd"],
            Self::ClangPlusPlus => &["clang++.exe", "clang++", "clang++.cmd"],
            Self::Lld => &[
                "ld.lld.exe",
                "lld-link.exe",
                "lld.exe",
                "ld.lld",
                "lld-link",
                "lld",
            ],
            Self::Python => &["python.exe", "python", "python3"],
        }
    }
}

/// Reason a discovered Windows preflight tool could not produce a valid response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsToolFailure {
    Spawn,
    Timeout,
    Exit(Option<i32>),
    BadOutput,
}

/// SHA-pinned C/C++ header package expected under `RX_CPM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum WindowsCppDependency {
    VulkanHeaders,
    SpirvHeaders,
    VulkanMemoryAllocator,
}

impl WindowsCppDependency {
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

/// One path-free problem found by [`probe_windows_toolchain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsToolchainProblem {
    ToolMissing(WindowsTool),
    ToolFailed(WindowsTool, WindowsToolFailure),
    LlvmTooOld {
        tool: WindowsTool,
        found: u32,
        required: u32,
    },
    LlvmVersionMismatch {
        tool: WindowsTool,
        found: u32,
        clang: u32,
    },
    /// A `search_dirs` entry contains NUL/control bytes or cannot be joined into `PATH`.
    SearchPathInvalid,
    CompilerIdentityRejected(CacheKeyError),
    TargetRejected(CacheKeyError),
    UnsupportedWindowsTarget(TargetTriple),
    PythonNotVersion3(u32),
    PythonModulesMissing(Vec<String>),
    FfmpegPrefixInvalid,
    FfmpegLibrariesMissing(Vec<String>),
    CppDependencyMissing(WindowsCppDependency),
    CpuInfoUnreadable,
    Avx2Missing,
    DiskUnknown,
    DiskTooSmall {
        free: u64,
        required: u64,
    },
}

impl fmt::Display for WindowsToolchainProblem {
    /// Formats a strictly path-free diagnostic describing one missing or invalid prerequisite.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ToolMissing(tool) => write!(f, "{} was not found", tool.name()),
            Self::ToolFailed(tool, how) => write!(f, "{} failed: {how:?}", tool.name()),
            Self::LlvmTooOld {
                tool,
                found,
                required,
            } => write!(
                f,
                "{} is LLVM {found}, need {required} or newer",
                tool.name()
            ),
            Self::LlvmVersionMismatch { tool, found, clang } => write!(
                f,
                "{} is LLVM {found} but clang is LLVM {clang}",
                tool.name()
            ),
            Self::SearchPathInvalid => {
                f.write_str("a Windows tool search directory cannot be used in PATH")
            }
            Self::CompilerIdentityRejected(error) => {
                write!(f, "compiler identity rejected: {error}")
            }
            Self::TargetRejected(error) => write!(f, "target triple rejected: {error}"),
            Self::UnsupportedWindowsTarget(triple) => write!(
                f,
                "target triple {} is not a supported Windows x86_64 target",
                triple.as_str()
            ),
            Self::PythonNotVersion3(major) => write!(f, "python reports major version {major}"),
            Self::PythonModulesMissing(names) => {
                write!(f, "python modules missing: {}", names.join(", "))
            }
            Self::FfmpegPrefixInvalid => f.write_str(
                "Windows FFmpeg prefix is missing real include/libavcodec and lib directories",
            ),
            Self::FfmpegLibrariesMissing(names) => {
                write!(
                    f,
                    "Windows FFmpeg static/import libraries missing: {}",
                    names.join(", ")
                )
            }
            Self::CppDependencyMissing(dep) => write!(f, "{dep:?} not found under RX_CPM"),
            Self::CpuInfoUnreadable => f.write_str("the CPU feature list could not be read"),
            Self::Avx2Missing => f.write_str("the CPU does not report AVX2"),
            Self::DiskUnknown => f.write_str("free disk space could not be read"),
            Self::DiskTooSmall { free, required } => {
                write!(f, "{free} bytes free, {required} needed")
            }
        }
    }
}

/// Aggregated failure holding every problem discovered during [`probe_windows_toolchain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsToolchainFailure {
    problems: Vec<WindowsToolchainProblem>,
}

impl WindowsToolchainFailure {
    /// Returns every preflight problem discovered, in deterministic check order.
    pub fn problems(&self) -> &[WindowsToolchainProblem] {
        &self.problems
    }

    /// Returns `true` when any problem points to a missing, broken, outdated, or non-Windows LLVM/llvm-mingw toolchain.
    pub fn needs_llvm_mingw(&self) -> bool {
        self.problems.iter().any(|problem| {
            matches!(
                problem,
                WindowsToolchainProblem::ToolMissing(
                    WindowsTool::Clang | WindowsTool::ClangPlusPlus | WindowsTool::Lld
                ) | WindowsToolchainProblem::ToolFailed(
                    WindowsTool::Clang | WindowsTool::ClangPlusPlus | WindowsTool::Lld,
                    _
                ) | WindowsToolchainProblem::LlvmTooOld { .. }
                    | WindowsToolchainProblem::LlvmVersionMismatch { .. }
                    | WindowsToolchainProblem::UnsupportedWindowsTarget(_)
                    | WindowsToolchainProblem::TargetRejected(_)
            )
        })
    }

    /// Returns `true` when Python 3 or one of the required Python packages is missing or broken.
    pub fn needs_python_packages(&self) -> bool {
        self.problems.iter().any(|problem| {
            matches!(
                problem,
                WindowsToolchainProblem::PythonModulesMissing(_)
                    | WindowsToolchainProblem::ToolMissing(WindowsTool::Python)
                    | WindowsToolchainProblem::ToolFailed(WindowsTool::Python, _)
                    | WindowsToolchainProblem::PythonNotVersion3(_)
            )
        })
    }

    /// Returns `true` when one or more SHA-pinned `RX_CPM` header packages are missing.
    pub fn needs_cpm_headers(&self) -> bool {
        self.problems
            .iter()
            .any(|problem| matches!(problem, WindowsToolchainProblem::CppDependencyMissing(_)))
    }

    /// Returns `true` when the Windows FFmpeg prefix or its `.a`/`.lib` libraries are missing or invalid.
    pub fn needs_ffmpeg(&self) -> bool {
        self.problems.iter().any(|problem| {
            matches!(
                problem,
                WindowsToolchainProblem::FfmpegPrefixInvalid
                    | WindowsToolchainProblem::FfmpegLibrariesMissing(_)
            )
        })
    }
}

impl fmt::Display for WindowsToolchainFailure {
    /// Formats a path-free summary of all Windows toolchain preflight problems.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} Windows toolchain problem(s)", self.problems.len())?;
        for problem in &self.problems {
            write!(f, "; {problem}")?;
        }
        Ok(())
    }
}

impl std::error::Error for WindowsToolchainFailure {}

/// Validated facts returned by a passing [`probe_windows_toolchain`] run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsToolchainReport {
    pub compiler: CompilerIdentity,
    pub target: TargetTriple,
    pub llvm_major: u32,
    pub python_version: (u32, u32),
    /// Informational only: see [`WINDOWS_OPTIONAL_PYTHON_MODULES`].
    pub has_unicorn: bool,
    pub ffmpeg_prefix: PathBuf,
    pub free_bytes: u64,
}

/// Explicit directories and thresholds probed by [`probe_windows_toolchain`].
#[derive(Debug, Clone)]
pub struct WindowsToolchainSpec {
    /// Explicit directories searched in order for `clang`, `clang++`, `lld`, and `python`.
    /// Ambient `PATH` is never consulted.
    pub search_dirs: Vec<PathBuf>,
    /// SHA-pinned `RX_CPM` header directory.
    pub rx_cpm: PathBuf,
    /// Non-Linux Windows FFmpeg prefix holding `include/libavcodec` and `lib/` `.a`/`.lib` archives.
    pub ffmpeg_prefix: PathBuf,
    /// Directory on the build volume whose free disk space is checked.
    pub work_dir: PathBuf,
    /// Minimum free disk space required in bytes (defaults to 60 GiB).
    pub required_free_bytes: u64,
    /// Minimum LLVM major version required across `clang`, `clang++`, and `lld` (defaults to 22).
    pub min_llvm_major: u32,
    /// Optional `/proc/cpuinfo`-formatted override file for deterministic AVX2 testing;
    /// when `None`, probes hardware `x86_64` AVX2 feature support directly.
    pub cpuinfo_path: Option<PathBuf>,
    /// Maximum duration any single probed tool invocation may run (defaults to 30 seconds).
    pub tool_timeout: Duration,
}

impl WindowsToolchainSpec {
    /// Creates a Windows toolchain specification with 60 GiB free-space floor, LLVM 22 minimum,
    /// hardware AVX2 detection, and a 30-second per-tool timeout.
    pub fn new(
        search_dirs: Vec<PathBuf>,
        rx_cpm: PathBuf,
        ffmpeg_prefix: PathBuf,
        work_dir: PathBuf,
    ) -> Self {
        Self {
            search_dirs,
            rx_cpm,
            ffmpeg_prefix,
            work_dir,
            required_free_bytes: DEFAULT_WINDOWS_REQUIRED_FREE_BYTES,
            min_llvm_major: DEFAULT_WINDOWS_MIN_LLVM_MAJOR,
            cpuinfo_path: None,
            tool_timeout: Duration::from_secs(30),
        }
    }

    /// Builds ordered `search_dirs` (`[<mingw_root>/bin, <python_dir>]`) for an `llvm-mingw`
    /// root and Python directory, returning `None` if either argument is empty, contains NUL,
    /// or contains `..` traversal components.
    pub fn try_llvm_mingw_dirs(mingw_root: &Path, python_dir: &Path) -> Option<Vec<PathBuf>> {
        if !is_safe_dir_arg(mingw_root) || !is_safe_dir_arg(python_dir) {
            return None;
        }
        Some(vec![mingw_root.join("bin"), python_dir.to_path_buf()])
    }

    /// Builds ordered `search_dirs` (`[<mingw_root>/bin, <python_dir>]`) for an `llvm-mingw`
    /// root and Python directory, returning an empty list if either path argument is unsafe.
    pub fn llvm_mingw_dirs(mingw_root: &Path, python_dir: &Path) -> Vec<PathBuf> {
        Self::try_llvm_mingw_dirs(mingw_root, python_dir).unwrap_or_default()
    }

    /// Prepends `dir` to the front of `search_dirs`.
    pub fn prepend_search_dir(&mut self, dir: PathBuf) {
        self.search_dirs.insert(0, dir);
    }
}

fn is_safe_dir_arg(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    !bytes.is_empty()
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

/// Runs all Windows `x86_64` toolchain preflight checks and returns either a validated
/// [`WindowsToolchainReport`] or all discovered [`WindowsToolchainProblem`] entries.
pub fn probe_windows_toolchain(
    spec: &WindowsToolchainSpec,
) -> Result<WindowsToolchainReport, WindowsToolchainFailure> {
    debug_assert!(!PYTHON_PROBE_SCRIPT.contains(['\n', '\r']));
    let Some(env) = tool_env(spec) else {
        return Err(WindowsToolchainFailure {
            problems: vec![WindowsToolchainProblem::SearchPathInvalid],
        });
    };

    let mut problems = Vec::new();
    let compiler = check_llvm(spec, &env, &mut problems);
    let python = check_python(spec, &env, &mut problems);
    let ffmpeg_prefix = check_ffmpeg(spec, &mut problems);
    check_cpm(spec, &mut problems);
    check_avx2(spec, &mut problems);
    let free_bytes = check_disk(spec, &env, &mut problems);

    match (compiler, python, ffmpeg_prefix, free_bytes) {
        (Some((compiler, target, llvm_major)), Some(py), Some(ffmpeg_prefix), Some(free_bytes))
            if problems.is_empty() =>
        {
            Ok(WindowsToolchainReport {
                compiler,
                target,
                llvm_major,
                python_version: py.0,
                has_unicorn: py.1,
                ffmpeg_prefix,
                free_bytes,
            })
        }
        _ => Err(WindowsToolchainFailure { problems }),
    }
}

type Env = Vec<(OsString, OsString)>;

/// Builds the cleared environment in which every probed tool executes.
fn tool_env(spec: &WindowsToolchainSpec) -> Option<Env> {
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
    Some(env)
}

/// Resolves the first regular non-symlink/non-reparse executable matching `tool` inside `spec.search_dirs`.
fn find_tool(spec: &WindowsToolchainSpec, tool: WindowsTool) -> Option<PathBuf> {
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
    spec: &WindowsToolchainSpec,
    env: &Env,
    tool: WindowsTool,
    args: &[OsString],
    problems: &mut Vec<WindowsToolchainProblem>,
) -> Option<String> {
    let Some(path) = find_tool(spec, tool) else {
        problems.push(WindowsToolchainProblem::ToolMissing(tool));
        return None;
    };
    match run_path(&path, args, env, spec.tool_timeout) {
        Ok(text) => Some(text),
        Err(how) => {
            problems.push(WindowsToolchainProblem::ToolFailed(tool, how));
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
) -> Result<String, WindowsToolFailure> {
    let mut command = Command::new(path);
    command
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut running =
        crate::spawn_worker_contained(command).map_err(|_| WindowsToolFailure::Spawn)?;
    let mut stdout = running
        .child_mut()
        .stdout
        .take()
        .ok_or(WindowsToolFailure::Spawn)?;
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
                return Err(WindowsToolFailure::Timeout);
            }
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Err(_) => {
                let _ = running.terminate();
                return Err(WindowsToolFailure::Spawn);
            }
        }
    };
    let _ = running.drain_after_exit();
    if !status.success() {
        return Err(WindowsToolFailure::Exit(status.code()));
    }
    let kept = receiver
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| WindowsToolFailure::Timeout)?;
    String::from_utf8(kept).map_err(|_| WindowsToolFailure::BadOutput)
}

/// Extracts the LLVM major version from `clang version 22.1.8 (...)` or `LLD 22.1.8 (...)`.
fn llvm_major(line: &str) -> Option<u32> {
    let search_in = line.split_once("version ").map_or(line, |(_, after)| after);
    let token = search_in
        .split_whitespace()
        .find(|token| token.starts_with(|c: char| c.is_ascii_digit()))?;
    let digits: String = token.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn check_llvm(
    spec: &WindowsToolchainSpec,
    env: &Env,
    problems: &mut Vec<WindowsToolchainProblem>,
) -> Option<(CompilerIdentity, TargetTriple, u32)> {
    let version = [OsString::from("--version")];
    let clang_out = run_tool(spec, env, WindowsTool::Clang, &version, problems);
    let clangxx_out = run_tool(spec, env, WindowsTool::ClangPlusPlus, &version, problems);
    let lld_out = run_tool(spec, env, WindowsTool::Lld, &version, problems);
    let dump = [OsString::from("-dumpmachine")];
    let target_out = if clang_out.is_some() {
        run_tool(spec, env, WindowsTool::Clang, &dump, problems)
    } else {
        None
    };

    let mut majors = Vec::new();
    for (tool, output) in [
        (WindowsTool::Clang, &clang_out),
        (WindowsTool::ClangPlusPlus, &clangxx_out),
        (WindowsTool::Lld, &lld_out),
    ] {
        let Some(output) = output else { continue };
        match output.lines().next().and_then(llvm_major) {
            Some(found) => majors.push((tool, found)),
            None => problems.push(WindowsToolchainProblem::ToolFailed(
                tool,
                WindowsToolFailure::BadOutput,
            )),
        }
    }

    let clang_major = majors
        .iter()
        .find(|(t, _)| *t == WindowsTool::Clang)
        .map(|m| m.1);
    for (tool, found) in &majors {
        if *found < spec.min_llvm_major {
            problems.push(WindowsToolchainProblem::LlvmTooOld {
                tool: *tool,
                found: *found,
                required: spec.min_llvm_major,
            });
        } else if let Some(clang) = clang_major.filter(|clang| clang != found) {
            problems.push(WindowsToolchainProblem::LlvmVersionMismatch {
                tool: *tool,
                found: *found,
                clang,
            });
        }
    }

    let compiler = clang_out.as_deref().and_then(|out| {
        CompilerIdentity::from_version_output(out)
            .map_err(|e| problems.push(WindowsToolchainProblem::CompilerIdentityRejected(e)))
            .ok()
    });
    let target = target_out
        .as_deref()
        .and_then(|out| match TargetTriple::from_dumpmachine_output(out) {
            Ok(triple) => {
                if ALLOWED_WINDOWS_X64_TARGETS.contains(&triple.as_str()) {
                    Some(triple)
                } else {
                    problems.push(WindowsToolchainProblem::UnsupportedWindowsTarget(triple));
                    None
                }
            }
            Err(e) => {
                problems.push(WindowsToolchainProblem::TargetRejected(e));
                None
            }
        });
    Some((compiler?, target?, clang_major?))
}

/// Probes Python 3 and required/optional Python modules via single-line `python -I -c`.
fn check_python(
    spec: &WindowsToolchainSpec,
    env: &Env,
    problems: &mut Vec<WindowsToolchainProblem>,
) -> Option<((u32, u32), bool)> {
    let mut args = vec![
        OsString::from("-I"),
        OsString::from("-c"),
        OsString::from(PYTHON_PROBE_SCRIPT),
    ];
    args.extend(
        WINDOWS_REQUIRED_PYTHON_MODULES
            .iter()
            .chain(WINDOWS_OPTIONAL_PYTHON_MODULES.iter())
            .map(OsString::from),
    );
    let output = run_tool(spec, env, WindowsTool::Python, &args, problems)?;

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
        problems.push(WindowsToolchainProblem::ToolFailed(
            WindowsTool::Python,
            WindowsToolFailure::BadOutput,
        ));
        return None;
    };
    if version.0 != 3 {
        problems.push(WindowsToolchainProblem::PythonNotVersion3(version.0));
    }
    let missing: Vec<String> = WINDOWS_REQUIRED_PYTHON_MODULES
        .iter()
        .filter(|name| !present.contains(**name))
        .map(|name| (*name).to_owned())
        .collect();
    if !missing.is_empty() {
        problems.push(WindowsToolchainProblem::PythonModulesMissing(missing));
    }
    Some((version, present.contains("unicorn")))
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| !crate::metadata_is_symlink_or_reparse(&meta) && meta.is_dir())
}

fn is_real_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| !crate::metadata_is_symlink_or_reparse(&meta) && meta.is_file())
}

/// Validates `<ffmpeg_prefix>/include/libavcodec` and Windows `.a`/`.dll.a`/`.lib` archives under `lib/`.
fn check_ffmpeg(
    spec: &WindowsToolchainSpec,
    problems: &mut Vec<WindowsToolchainProblem>,
) -> Option<PathBuf> {
    let prefix = &spec.ffmpeg_prefix;
    if !has_no_symlink_or_reparse_ancestors(prefix)
        || !is_real_dir(prefix)
        || !is_real_dir(&prefix.join("include"))
        || !is_real_dir(&prefix.join("include").join("libavcodec"))
        || !is_real_dir(&prefix.join("lib"))
    {
        problems.push(WindowsToolchainProblem::FfmpegPrefixInvalid);
        return None;
    }
    let avcodec_h = prefix.join("include").join("libavcodec").join("avcodec.h");
    if let Ok(meta) = fs::symlink_metadata(&avcodec_h) {
        if crate::metadata_is_symlink_or_reparse(&meta) || !meta.is_file() {
            problems.push(WindowsToolchainProblem::FfmpegPrefixInvalid);
            return None;
        }
    }

    let lib_dir = prefix.join("lib");
    let mut missing = Vec::new();
    for lib in WINDOWS_FFMPEG_LIBS {
        let candidates = [
            format!("lib{lib}.a"),
            format!("lib{lib}.dll.a"),
            format!("{lib}.lib"),
            format!("lib{lib}.lib"),
        ];
        let found = candidates
            .iter()
            .any(|file_name| is_real_file(&lib_dir.join(file_name)));
        if !found {
            missing.push(lib.to_owned());
        }
    }
    if !missing.is_empty() {
        problems.push(WindowsToolchainProblem::FfmpegLibrariesMissing(missing));
        return None;
    }
    Some(prefix.clone())
}

/// Bounded walk of `root` refusing symlinks and Win32 reparse points.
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

fn check_cpm(spec: &WindowsToolchainSpec, problems: &mut Vec<WindowsToolchainProblem>) {
    for dep in WindowsCppDependency::ALL {
        if !tree_has_marker(&spec.rx_cpm, dep.marker()) {
            problems.push(WindowsToolchainProblem::CppDependencyMissing(dep));
        }
    }
}

fn check_avx2(spec: &WindowsToolchainSpec, problems: &mut Vec<WindowsToolchainProblem>) {
    if let Some(ref cpuinfo) = spec.cpuinfo_path {
        if !has_no_symlink_or_reparse_ancestors(cpuinfo) {
            problems.push(WindowsToolchainProblem::CpuInfoUnreadable);
            return;
        }
        let Ok(mut file) = crate::open_regular_file(cpuinfo) else {
            problems.push(WindowsToolchainProblem::CpuInfoUnreadable);
            return;
        };
        let mut text = String::new();
        if (&mut file)
            .take(MAX_TOOL_OUTPUT_BYTES)
            .read_to_string(&mut text)
            .is_err()
        {
            problems.push(WindowsToolchainProblem::CpuInfoUnreadable);
            return;
        }
        let has_avx2 = text.lines().any(|line| {
            line.split_once(':').is_some_and(|(key, value)| {
                key.trim() == "flags" && value.split_whitespace().any(|flag| flag == "avx2")
            })
        });
        if !has_avx2 {
            problems.push(WindowsToolchainProblem::Avx2Missing);
        }
        return;
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    {
        if !std::arch::is_x86_feature_detected!("avx2") {
            problems.push(WindowsToolchainProblem::Avx2Missing);
        }
    }
    #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
    {
        problems.push(WindowsToolchainProblem::Avx2Missing);
    }
}

fn check_disk(
    spec: &WindowsToolchainSpec,
    env: &Env,
    problems: &mut Vec<WindowsToolchainProblem>,
) -> Option<u64> {
    if !has_no_symlink_or_reparse_ancestors(&spec.work_dir) || !is_real_dir(&spec.work_dir) {
        problems.push(WindowsToolchainProblem::DiskUnknown);
        return None;
    }
    let Some(free) = query_free_disk_bytes(spec, env) else {
        problems.push(WindowsToolchainProblem::DiskUnknown);
        return None;
    };
    if free < spec.required_free_bytes {
        problems.push(WindowsToolchainProblem::DiskTooSmall {
            free,
            required: spec.required_free_bytes,
        });
    }
    Some(free)
}

#[cfg(windows)]
fn query_free_disk_bytes(spec: &WindowsToolchainSpec, _env: &Env) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetDiskFreeSpaceExW(
            directory_name: *const u16,
            free_bytes_available_to_caller: *mut u64,
            total_number_of_bytes: *mut u64,
            total_number_of_free_bytes: *mut u64,
        ) -> i32;
    }

    let mut wide: Vec<u16> = spec.work_dir.as_os_str().encode_wide().collect();
    if wide.contains(&0) {
        return None;
    }
    wide.push(0);
    let mut free_available = 0_u64;
    let mut total_bytes = 0_u64;
    let mut total_free = 0_u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_available,
            &mut total_bytes,
            &mut total_free,
        )
    };
    (ok != 0).then_some(free_available)
}

#[cfg(not(windows))]
fn query_free_disk_bytes(spec: &WindowsToolchainSpec, env: &Env) -> Option<u64> {
    let df_path = spec
        .search_dirs
        .iter()
        .filter(|dir| has_no_symlink_or_reparse_ancestors(dir) && is_real_dir(dir))
        .map(|dir| dir.join("df"))
        .chain([PathBuf::from("/bin/df"), PathBuf::from("/usr/bin/df")])
        .find(|candidate| {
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
        })?;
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
    fn python_probe_script_is_single_line_without_newlines_or_batch_metachars() {
        assert!(!PYTHON_PROBE_SCRIPT.contains('\n'));
        assert!(!PYTHON_PROBE_SCRIPT.contains('\r'));
        assert!(!PYTHON_PROBE_SCRIPT.contains('"'));
        assert!(!PYTHON_PROBE_SCRIPT.contains('%'));
    }

    #[test]
    fn llvm_mingw_dirs_validates_arguments() {
        let dirs =
            WindowsToolchainSpec::llvm_mingw_dirs(Path::new("/sdk/mingw"), Path::new("/sdk/py"));
        assert_eq!(
            dirs,
            vec![PathBuf::from("/sdk/mingw/bin"), PathBuf::from("/sdk/py")]
        );
        assert!(
            WindowsToolchainSpec::llvm_mingw_dirs(Path::new("../bad"), Path::new("/sdk/py"))
                .is_empty()
        );
        assert!(
            WindowsToolchainSpec::llvm_mingw_dirs(Path::new(""), Path::new("/sdk/py")).is_empty()
        );
    }
}
