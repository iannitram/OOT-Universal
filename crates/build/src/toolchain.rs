//! Typed Linux build-toolchain preflight (Linux).
//!
//! Probes an explicit toolchain root before any staging starts, so a missing or wrong tool is a
//! typed problem instead of a build that fails an hour in. The Flatpak SDK case is the same as
//! any other: the caller names the directories that hold the tools
//! ([`ToolchainSpec::flatpak_user_dirs`] builds them for the user Flatpak layout).
//!
//! Every tool is found only in `search_dirs` (no ambient `PATH`) and runs with a cleared
//! environment, a deadline and a bounded output capture. Nothing here reads game data.
//!
//! The report carries a validated [`CompilerIdentity`] and [`TargetTriple`] for the cache key.
//! Problems and errors never echo a host path.

use crate::{CacheKeyError, CompilerIdentity, TargetTriple};
use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs;
use std::io::{self, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

/// About 60 GB: the free space a cold production build needs.
pub const DEFAULT_REQUIRED_FREE_BYTES: u64 = 60 * 1024 * 1024 * 1024;
/// The LLVM major version the owner ruled for the user Flatpak extension.
pub const DEFAULT_MIN_LLVM_MAJOR: u32 = 22;
/// Default Flatpak remote for user-level SDK provisioning (R5).
pub const DEFAULT_FLATPAK_REMOTE: &str = "flathub";
/// Default Freedesktop SDK branch ruled for Linux provisioning (R5).
pub const DEFAULT_FLATPAK_BRANCH: &str = "26.08";
/// User Flatpak SDK ref ruled for Linux provisioning (R5).
pub const FLATPAK_SDK_REF: &str = "org.freedesktop.Sdk//26.08";
/// User Flatpak LLVM 22 extension ref ruled for Linux provisioning (R5).
pub const FLATPAK_LLVM_EXTENSION_REF: &str = "org.freedesktop.Sdk.Extension.llvm22//26.08";
/// Python modules the pinned build needs.
pub const REQUIRED_PYTHON_MODULES: [&str; 4] = ["capstone", "lz4", "numpy", "zstandard"];
/// Named by the pinned README, but at the pinned commit only the `nx2/test_insn.py`,
/// `nx2/test_leaf.py` and `nx2/test_dll.py` test scripts import it; `make_game.py`, `build.py`,
/// `lift.py` and `kit.py` never do. So it is reported and never a problem.
pub const OPTIONAL_PYTHON_MODULES: [&str; 1] = ["unicorn"];
/// pkg-config packages that make up FFmpeg for the pinned build.
pub const FFMPEG_PACKAGES: [&str; 4] = ["libavcodec", "libavutil", "libswresample", "libswscale"];

const MAX_TOOL_OUTPUT_BYTES: u64 = 64 * 1024;
const MAX_CPM_ENTRIES: usize = 50_000;
const MAX_CPM_DEPTH: usize = 6;

const PYTHON_SCRIPT: &str = "import sys, importlib\n\
print('python', sys.version_info[0], sys.version_info[1])\n\
for name in sys.argv[1:]:\n\
    try:\n\
        importlib.import_module(name)\n\
        print('ok', name)\n\
    except Exception:\n\
        print('missing', name)\n";

/// A tool the preflight runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tool {
    Clang,
    ClangPlusPlus,
    Lld,
    Python3,
    PkgConfig,
    Df,
}

impl Tool {
    // Return the executable basename looked up inside `ToolchainSpec::search_dirs`.
    fn file_name(self) -> &'static str {
        match self {
            Self::Clang => "clang",
            Self::ClangPlusPlus => "clang++",
            Self::Lld => "ld.lld",
            Self::Python3 => "python3",
            Self::PkgConfig => "pkg-config",
            Self::Df => "df",
        }
    }
}

/// Why a found tool gave no usable answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolFailure {
    Spawn,
    Timeout,
    Exit(Option<i32>),
    BadOutput,
}

/// A header-only dependency expected under `RX_CPM`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CppDependency {
    VulkanHeaders,
    SpirvHeaders,
    VulkanMemoryAllocator,
}

impl CppDependency {
    const ALL: [Self; 3] = [
        Self::VulkanHeaders,
        Self::SpirvHeaders,
        Self::VulkanMemoryAllocator,
    ];

    /// Path components a file of this dependency ends with, found anywhere under `RX_CPM`.
    fn marker(self) -> &'static [&'static str] {
        match self {
            Self::VulkanHeaders => &["include", "vulkan", "vulkan.h"],
            Self::SpirvHeaders => &["include", "spirv", "unified1", "spirv.h"],
            Self::VulkanMemoryAllocator => &["include", "vk_mem_alloc.h"],
        }
    }
}

/// One thing the preflight found wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolchainProblem {
    ToolMissing(Tool),
    ToolFailed(Tool, ToolFailure),
    LlvmTooOld {
        tool: Tool,
        found: u32,
        required: u32,
    },
    LlvmVersionMismatch {
        tool: Tool,
        found: u32,
        clang: u32,
    },
    /// A search or pkg-config directory cannot be put into a path list.
    SearchPathInvalid,
    CompilerIdentityRejected(CacheKeyError),
    TargetRejected(CacheKeyError),
    PythonNotVersion3(u32),
    PythonModulesMissing(Vec<String>),
    Sdl2Missing,
    FfmpegMissing(Vec<String>),
    FfmpegPrefixInvalid,
    CppDependencyMissing(CppDependency),
    CpuInfoUnreadable,
    Avx2Missing,
    DiskUnknown,
    DiskTooSmall {
        free: u64,
        required: u64,
    },
}

impl fmt::Display for ToolchainProblem {
    // Format a path-free diagnostic describing one missing or broken prerequisite.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ToolMissing(tool) => write!(f, "{} was not found", tool.file_name()),
            Self::ToolFailed(tool, how) => write!(f, "{} failed: {how:?}", tool.file_name()),
            Self::LlvmTooOld {
                tool,
                found,
                required,
            } => write!(
                f,
                "{} is LLVM {found}, need {required} or newer",
                tool.file_name()
            ),
            Self::LlvmVersionMismatch { tool, found, clang } => write!(
                f,
                "{} is LLVM {found} but clang is LLVM {clang}",
                tool.file_name()
            ),
            Self::SearchPathInvalid => {
                write!(
                    f,
                    "a tool or pkg-config directory cannot be used in a path list"
                )
            }
            Self::CompilerIdentityRejected(error) => {
                write!(f, "compiler identity rejected: {error}")
            }
            Self::TargetRejected(error) => write!(f, "target triple rejected: {error}"),
            Self::PythonNotVersion3(major) => write!(f, "python3 reports major version {major}"),
            Self::PythonModulesMissing(names) => {
                write!(f, "python modules missing: {}", names.join(", "))
            }
            Self::Sdl2Missing => write!(f, "SDL2 was not found by pkg-config"),
            Self::FfmpegMissing(names) => write!(f, "FFmpeg missing: {}", names.join(", ")),
            Self::FfmpegPrefixInvalid => {
                write!(f, "the FFmpeg prefix has no include and lib directories")
            }
            Self::CppDependencyMissing(dep) => write!(f, "{dep:?} not found under RX_CPM"),
            Self::CpuInfoUnreadable => write!(f, "the CPU feature list could not be read"),
            Self::Avx2Missing => write!(f, "the CPU does not report AVX2"),
            Self::DiskUnknown => write!(f, "free disk space could not be read"),
            Self::DiskTooSmall { free, required } => {
                write!(f, "{free} bytes free, {required} needed")
            }
        }
    }
}

/// Every problem the preflight found, in a stable order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainFailure {
    problems: Vec<ToolchainProblem>,
}

impl ToolchainFailure {
    /// Return every preflight problem discovered during [`probe_toolchain`], in check order.
    pub fn problems(&self) -> &[ToolchainProblem] {
        &self.problems
    }

    /// Whether any reported problem points to a missing or broken user Flatpak SDK.
    pub fn needs_flatpak_sdk(&self) -> bool {
        self.problems.iter().any(|problem| {
            matches!(
                problem,
                ToolchainProblem::ToolMissing(Tool::Python3 | Tool::PkgConfig)
                    | ToolchainProblem::ToolFailed(Tool::Python3 | Tool::PkgConfig, _)
                    | ToolchainProblem::PythonNotVersion3(_)
                    | ToolchainProblem::Sdl2Missing
                    | ToolchainProblem::FfmpegMissing(_)
            )
        })
    }

    /// Whether any reported problem points to a missing, outdated, or mismatched LLVM extension.
    pub fn needs_llvm_extension(&self) -> bool {
        self.problems.iter().any(|problem| {
            matches!(
                problem,
                ToolchainProblem::ToolMissing(Tool::Clang | Tool::ClangPlusPlus | Tool::Lld)
                    | ToolchainProblem::ToolFailed(
                        Tool::Clang | Tool::ClangPlusPlus | Tool::Lld,
                        _
                    )
                    | ToolchainProblem::LlvmTooOld { .. }
                    | ToolchainProblem::LlvmVersionMismatch { .. }
            )
        })
    }

    /// Whether any reported problem requires creating or populating the isolated Python venv.
    pub fn needs_python_venv(&self) -> bool {
        self.problems.iter().any(|problem| {
            matches!(
                problem,
                ToolchainProblem::PythonModulesMissing(_)
                    | ToolchainProblem::ToolMissing(Tool::Python3)
                    | ToolchainProblem::ToolFailed(Tool::Python3, _)
                    | ToolchainProblem::PythonNotVersion3(_)
            )
        })
    }

    /// Whether any reported problem points to missing C/C++ headers under `RX_CPM`.
    pub fn needs_cpm_headers(&self) -> bool {
        self.problems
            .iter()
            .any(|problem| matches!(problem, ToolchainProblem::CppDependencyMissing(_)))
    }
}

impl fmt::Display for ToolchainFailure {
    // Format a summary count followed by each path-free problem description.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} toolchain problem(s)", self.problems.len())?;
        for problem in &self.problems {
            write!(f, "; {problem}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ToolchainFailure {}

/// Where FFmpeg comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FfmpegSource {
    /// An explicit prefix (the `RELINK_FFMPEG` case).
    Prefix,
    /// All four libraries resolved through pkg-config.
    PkgConfig,
}

/// What a passing preflight learned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolchainReport {
    pub compiler: CompilerIdentity,
    pub target: TargetTriple,
    pub llvm_major: u32,
    pub python_version: (u32, u32),
    /// Informational only: see [`OPTIONAL_PYTHON_MODULES`].
    pub unicorn_present: bool,
    pub sdl2_version: String,
    pub ffmpeg: FfmpegSource,
    pub free_bytes: u64,
}

/// The explicit root and limits to probe.
#[derive(Debug, Clone)]
pub struct ToolchainSpec {
    /// Directories searched for every tool, in order. No other `PATH` is used.
    pub search_dirs: Vec<PathBuf>,
    /// Passed to pkg-config as `PKG_CONFIG_PATH` and `PKG_CONFIG_LIBDIR`, so when set only
    /// these directories answer.
    pub pkg_config_path: Vec<PathBuf>,
    /// An explicit FFmpeg prefix; when set pkg-config is not asked about FFmpeg.
    pub ffmpeg_prefix: Option<PathBuf>,
    /// The `RX_CPM` directory.
    pub rx_cpm: PathBuf,
    /// A directory on the filesystem the build will use; its free space is checked.
    pub work_dir: PathBuf,
    pub required_free_bytes: u64,
    pub min_llvm_major: u32,
    /// Text file in `/proc/cpuinfo` format.
    pub cpuinfo_path: PathBuf,
    /// Longest any one tool may run.
    pub tool_timeout: Duration,
}

impl ToolchainSpec {
    /// Construct a toolchain probe specification with R5 defaults (`60 GiB` free
    /// space, LLVM `22`, `/proc/cpuinfo`, and `30s` per-tool timeout).
    pub fn new(search_dirs: Vec<PathBuf>, rx_cpm: PathBuf, work_dir: PathBuf) -> Self {
        Self {
            search_dirs,
            pkg_config_path: Vec::new(),
            ffmpeg_prefix: None,
            rx_cpm,
            work_dir,
            required_free_bytes: DEFAULT_REQUIRED_FREE_BYTES,
            min_llvm_major: DEFAULT_MIN_LLVM_MAJOR,
            cpuinfo_path: PathBuf::from("/proc/cpuinfo"),
            tool_timeout: Duration::from_secs(30),
        }
    }

    /// Tool directories of the user Flatpak install of `org.freedesktop.Sdk` and its
    /// `llvm22` extension under `data_home` (normally `$XDG_DATA_HOME`), returning `None` if
    /// `arch` or `branch` is not a safe single path component. Provisional: the layout is the
    /// Flatpak on-disk one and is not yet checked on a device.
    pub fn try_flatpak_user_dirs(
        data_home: &Path,
        arch: &str,
        branch: &str,
    ) -> Option<Vec<PathBuf>> {
        if !is_safe_flatpak_component(arch) || !is_safe_flatpak_component(branch) {
            return None;
        }
        Some(
            [
                "org.freedesktop.Sdk.Extension.llvm22",
                "org.freedesktop.Sdk",
            ]
            .iter()
            .map(|id| {
                data_home
                    .join("flatpak/runtime")
                    .join(id)
                    .join(arch)
                    .join(branch)
                    .join("active/files/bin")
            })
            .collect(),
        )
    }

    /// Tool directories of the user Flatpak install of `org.freedesktop.Sdk` and its
    /// `llvm22` extension under `data_home` (normally `$XDG_DATA_HOME`). Returns an empty
    /// list if `arch` or `branch` is invalid (such as `.`, `..`, or path separators).
    /// Provisional: the layout is the Flatpak on-disk one and is not yet checked on a device.
    pub fn flatpak_user_dirs(data_home: &Path, arch: &str, branch: &str) -> Vec<PathBuf> {
        Self::try_flatpak_user_dirs(data_home, arch, branch).unwrap_or_default()
    }

    /// Prepends an isolated Python venv `bin` directory ahead of [`Self::try_flatpak_user_dirs`]
    /// so [`probe_toolchain`] resolves the venv's `python3` before the SDK's system `python3`.
    /// Returns `None` if `venv_bin` contains `..`/NUL/is empty or if `arch`/`branch` is invalid.
    pub fn flatpak_user_dirs_with_venv(
        venv_bin: &Path,
        data_home: &Path,
        arch: &str,
        branch: &str,
    ) -> Option<Vec<PathBuf>> {
        if !is_safe_dir_arg(venv_bin) || !is_safe_dir_arg(data_home) {
            return None;
        }
        let mut dirs = vec![venv_bin.to_path_buf()];
        dirs.extend(Self::try_flatpak_user_dirs(data_home, arch, branch)?);
        Some(dirs)
    }

    /// Inserts a directory at the front of `search_dirs`.
    pub fn prepend_search_dir(&mut self, dir: PathBuf) {
        self.search_dirs.insert(0, dir);
    }
}

// Reject empty, dot/dotdot, flag-like, or non-portable Flatpak arch/branch names.
fn is_safe_flatpak_component(value: &str) -> bool {
    !value.is_empty()
        && value != "."
        && value != ".."
        && !value.starts_with('-')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

// Reject empty, NUL-containing, or `..`-traversal directory arguments.
fn is_safe_dir_arg(path: &Path) -> bool {
    let bytes = path.as_os_str().as_encoded_bytes();
    !bytes.is_empty()
        && !bytes.contains(&0)
        && !path
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
}

/// Run every check. Returns the report, or all problems found.
pub fn probe_toolchain(spec: &ToolchainSpec) -> Result<ToolchainReport, ToolchainFailure> {
    let Some(env) = tool_env(spec) else {
        return Err(ToolchainFailure {
            problems: vec![ToolchainProblem::SearchPathInvalid],
        });
    };
    // Run every preflight check independently so all problems are collected in one pass.
    let mut problems = Vec::new();

    let compiler = check_llvm(spec, &env, &mut problems);
    let python = check_python(spec, &env, &mut problems);
    let sdl2_version = check_sdl2(spec, &env, &mut problems);
    let ffmpeg = check_ffmpeg(spec, &env, &mut problems);
    check_cpm(spec, &mut problems);
    check_avx2(spec, &mut problems);
    let free_bytes = check_disk(spec, &env, &mut problems);

    match (compiler, python, sdl2_version, ffmpeg, free_bytes) {
        (Some((compiler, target, llvm_major)), Some(py), Some(sdl2), Some(ffmpeg), Some(free))
            if problems.is_empty() =>
        {
            Ok(ToolchainReport {
                compiler,
                target,
                llvm_major,
                python_version: py.0,
                unicorn_present: py.1,
                sdl2_version: sdl2,
                ffmpeg,
                free_bytes: free,
            })
        }
        _ => Err(ToolchainFailure { problems }),
    }
}

type Env = Vec<(OsString, OsString)>;

/// The cleared environment every tool runs in. `None` when a directory cannot be put into a
/// path list (a name holding the list separator): dropping it, or the whole variable, would
/// let a tool answer from somewhere the caller did not name.
fn tool_env(spec: &ToolchainSpec) -> Option<Env> {
    let search = std::env::join_paths(&spec.search_dirs).ok()?;
    let mut env = vec![
        (OsString::from("PATH"), search),
        (OsString::from("LC_ALL"), OsString::from("C")),
    ];
    if !spec.pkg_config_path.is_empty() {
        let dirs = std::env::join_paths(&spec.pkg_config_path).ok()?;
        // LIBDIR replaces pkg-config's built-in directories, so only the named ones answer.
        env.push((OsString::from("PKG_CONFIG_LIBDIR"), dirs.clone()));
        env.push((OsString::from("PKG_CONFIG_PATH"), dirs));
    }
    Some(env)
}

// Locate the first executable regular file matching `tool` in `spec.search_dirs`
// without consulting ambient `PATH`.
fn find_tool(spec: &ToolchainSpec, tool: Tool) -> Option<PathBuf> {
    spec.search_dirs
        .iter()
        .map(|dir| dir.join(tool.file_name()))
        .find(|path| {
            fs::metadata(path)
                .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
        })
}

/// Run `tool`; a missing or failing tool records its problem and gives `None`.
fn run_tool(
    spec: &ToolchainSpec,
    env: &Env,
    tool: Tool,
    args: &[OsString],
    problems: &mut Vec<ToolchainProblem>,
) -> Option<String> {
    let Some(path) = find_tool(spec, tool) else {
        problems.push(ToolchainProblem::ToolMissing(tool));
        return None;
    };
    match run_path(&path, args, env, spec.tool_timeout) {
        Ok(text) => Some(text),
        Err(how) => {
            problems.push(ToolchainProblem::ToolFailed(tool, how));
            None
        }
    }
}

// Retry `spawn` briefly on Linux `ETXTBSY` (errno 26) caused by concurrent writer close races.
fn spawn_retrying(command: &mut Command) -> io::Result<std::process::Child> {
    // A script written a moment ago can still be open for writing in another thread's fork;
    // Linux reports that as ETXTBSY (26) for a short time.
    let mut tries = 0;
    loop {
        match command.spawn() {
            Err(error) if error.raw_os_error() == Some(26) && tries < 50 => {
                tries += 1;
                thread::sleep(Duration::from_millis(20));
            }
            other => return other,
        }
    }
}

// Execute `path` with a cleared environment (`env`), bounded 64 KiB stdout
// capture on a helper thread, and polling against `timeout`.
fn run_path(
    path: &Path,
    args: &[OsString],
    env: &Env,
    timeout: Duration,
) -> Result<String, ToolFailure> {
    let mut command = Command::new(path);
    command
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = spawn_retrying(&mut command).map_err(|_| ToolFailure::Spawn)?;
    let mut stdout = child.stdout.take().ok_or(ToolFailure::Spawn)?;
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut kept = Vec::new();
        let _ = (&mut stdout)
            .take(MAX_TOOL_OUTPUT_BYTES)
            .read_to_end(&mut kept);
        // Keep draining so a chatty tool never blocks on a full pipe.
        let _ = io::copy(&mut stdout, &mut io::sink());
        let _ = sender.send(kept);
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ToolFailure::Timeout);
            }
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ToolFailure::Spawn);
            }
        }
    };
    if !status.success() {
        return Err(ToolFailure::Exit(status.code()));
    }
    let kept = receiver
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| ToolFailure::Timeout)?;
    String::from_utf8(kept).map_err(|_| ToolFailure::BadOutput)
}

/// The number at the start of the first token of `line` that begins with a digit, e.g. `22`
/// from `clang version 22.1.8 (...)` or `LLD 22.1.8 (...)`.
fn llvm_major(line: &str) -> Option<u32> {
    let token = line
        .split_whitespace()
        .find(|token| token.starts_with(|c: char| c.is_ascii_digit()))?;
    let digits: String = token.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

// Probe `clang`, `clang++`, and `ld.lld` versions plus `clang -dumpmachine`,
// validating minimum LLVM major version, cross-tool alignment, and cache-key safety.
fn check_llvm(
    spec: &ToolchainSpec,
    env: &Env,
    problems: &mut Vec<ToolchainProblem>,
) -> Option<(CompilerIdentity, TargetTriple, u32)> {
    let version = [OsString::from("--version")];
    let clang_out = run_tool(spec, env, Tool::Clang, &version, problems);
    let clangxx_out = run_tool(spec, env, Tool::ClangPlusPlus, &version, problems);
    let lld_out = run_tool(spec, env, Tool::Lld, &version, problems);
    let dump = [OsString::from("-dumpmachine")];
    // A missing clang is already recorded above; do not record it twice.
    let target_out = if clang_out.is_some() {
        run_tool(spec, env, Tool::Clang, &dump, problems)
    } else {
        None
    };

    let mut majors = Vec::new();
    for (tool, output) in [
        (Tool::Clang, &clang_out),
        (Tool::ClangPlusPlus, &clangxx_out),
        (Tool::Lld, &lld_out),
    ] {
        let Some(output) = output else { continue };
        match output.lines().next().and_then(llvm_major) {
            Some(found) => majors.push((tool, found)),
            None => problems.push(ToolchainProblem::ToolFailed(tool, ToolFailure::BadOutput)),
        }
    }
    let clang_major = majors.iter().find(|(t, _)| *t == Tool::Clang).map(|m| m.1);
    for (tool, found) in &majors {
        if *found < spec.min_llvm_major {
            problems.push(ToolchainProblem::LlvmTooOld {
                tool: *tool,
                found: *found,
                required: spec.min_llvm_major,
            });
        } else if let Some(clang) = clang_major.filter(|clang| clang != found) {
            problems.push(ToolchainProblem::LlvmVersionMismatch {
                tool: *tool,
                found: *found,
                clang,
            });
        }
    }

    let compiler = clang_out.as_deref().and_then(|out| {
        CompilerIdentity::from_version_output(out)
            .map_err(|e| problems.push(ToolchainProblem::CompilerIdentityRejected(e)))
            .ok()
    });
    let target = target_out.as_deref().and_then(|out| {
        TargetTriple::from_dumpmachine_output(out)
            .map_err(|e| problems.push(ToolchainProblem::TargetRejected(e)))
            .ok()
    });
    Some((compiler?, target?, clang_major?))
}

/// Returns `((major, minor), unicorn_present)`.
fn check_python(
    spec: &ToolchainSpec,
    env: &Env,
    problems: &mut Vec<ToolchainProblem>,
) -> Option<((u32, u32), bool)> {
    let mut args = vec![
        OsString::from("-I"),
        OsString::from("-c"),
        OsString::from(PYTHON_SCRIPT),
    ];
    args.extend(
        REQUIRED_PYTHON_MODULES
            .iter()
            .chain(OPTIONAL_PYTHON_MODULES.iter())
            .map(OsString::from),
    );
    let output = run_tool(spec, env, Tool::Python3, &args, problems)?;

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
        problems.push(ToolchainProblem::ToolFailed(
            Tool::Python3,
            ToolFailure::BadOutput,
        ));
        return None;
    };
    if version.0 != 3 {
        problems.push(ToolchainProblem::PythonNotVersion3(version.0));
    }
    let missing: Vec<String> = REQUIRED_PYTHON_MODULES
        .iter()
        .filter(|name| !present.contains(**name))
        .map(|name| (*name).to_owned())
        .collect();
    if !missing.is_empty() {
        problems.push(ToolchainProblem::PythonModulesMissing(missing));
    }
    Some((version, present.contains("unicorn")))
}

/// `pkg-config --modversion <package>`: the trimmed version, `None` if the package is not
/// found, or `Err` if pkg-config itself is missing or broken.
fn pkg_version(spec: &ToolchainSpec, env: &Env, package: &str) -> Result<Option<String>, ()> {
    let Some(path) = find_tool(spec, Tool::PkgConfig) else {
        return Err(());
    };
    let args = [OsString::from("--modversion"), OsString::from(package)];
    match run_path(&path, &args, env, spec.tool_timeout) {
        Ok(text) => {
            let version = text.lines().next().unwrap_or("").trim().to_owned();
            Ok((!version.is_empty()).then_some(version))
        }
        Err(ToolFailure::Exit(_)) => Ok(None),
        Err(_) => Err(()),
    }
}

// Probe `sdl2` via `pkg-config --modversion`, deduplicating `pkg-config` failures.
fn check_sdl2(
    spec: &ToolchainSpec,
    env: &Env,
    problems: &mut Vec<ToolchainProblem>,
) -> Option<String> {
    match pkg_version(spec, env, "sdl2") {
        Ok(Some(version)) => Some(version),
        Ok(None) => {
            problems.push(ToolchainProblem::Sdl2Missing);
            None
        }
        Err(()) => {
            report_pkg_config_unusable(spec, env, problems);
            None
        }
    }
}

/// pkg-config itself is missing or broken: say so once, however many packages asked.
fn report_pkg_config_unusable(
    spec: &ToolchainSpec,
    env: &Env,
    problems: &mut Vec<ToolchainProblem>,
) {
    let problem = match find_tool(spec, Tool::PkgConfig) {
        None => ToolchainProblem::ToolMissing(Tool::PkgConfig),
        Some(path) => {
            let how = run_path(
                &path,
                &[OsString::from("--version")],
                env,
                spec.tool_timeout,
            )
            .err()
            .unwrap_or(ToolFailure::BadOutput);
            ToolchainProblem::ToolFailed(Tool::PkgConfig, how)
        }
    };
    if !problems.contains(&problem) {
        problems.push(problem);
    }
}

// Validate either an explicit `RELINK_FFMPEG` prefix (`include/` + `lib/`) or
// all four required FFmpeg `pkg-config` packages.
fn check_ffmpeg(
    spec: &ToolchainSpec,
    env: &Env,
    problems: &mut Vec<ToolchainProblem>,
) -> Option<FfmpegSource> {
    if let Some(prefix) = &spec.ffmpeg_prefix {
        if prefix.join("include").is_dir() && prefix.join("lib").is_dir() {
            return Some(FfmpegSource::Prefix);
        }
        problems.push(ToolchainProblem::FfmpegPrefixInvalid);
        return None;
    }
    let mut missing = Vec::new();
    for package in FFMPEG_PACKAGES {
        match pkg_version(spec, env, package) {
            Ok(Some(_)) => {}
            Ok(None) => missing.push(package.to_owned()),
            Err(()) => {
                report_pkg_config_unusable(spec, env, problems);
                return None;
            }
        }
    }
    if missing.is_empty() {
        Some(FfmpegSource::PkgConfig)
    } else {
        problems.push(ToolchainProblem::FfmpegMissing(missing));
        None
    }
}

/// Bounded walk that does not follow symlinks; true when a regular file whose trailing path
/// components equal `marker` exists below `root`.
fn tree_has_marker(root: &Path, marker: &[&str]) -> bool {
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
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() && depth < MAX_CPM_DEPTH {
                stack.push((path, depth + 1));
            } else if kind.is_file() && ends_with_components(&path, marker) {
                return true;
            }
        }
    }
    false
}

// Return true if `path`'s trailing path components match `marker` exactly.
fn ends_with_components(path: &Path, marker: &[&str]) -> bool {
    let mut components = path.components().rev();
    marker.iter().rev().all(|want| {
        components
            .next()
            .is_some_and(|got| got.as_os_str() == OsStr::new(want))
    })
}

// Verify all required header-only C++ dependencies exist under `spec.rx_cpm`.
fn check_cpm(spec: &ToolchainSpec, problems: &mut Vec<ToolchainProblem>) {
    for dep in CppDependency::ALL {
        if !tree_has_marker(&spec.rx_cpm, dep.marker()) {
            problems.push(ToolchainProblem::CppDependencyMissing(dep));
        }
    }
}

// Check `/proc/cpuinfo`-formatted flags for `avx2` support required by the lifted code.
fn check_avx2(spec: &ToolchainSpec, problems: &mut Vec<ToolchainProblem>) {
    let Ok(text) = fs::read_to_string(&spec.cpuinfo_path) else {
        problems.push(ToolchainProblem::CpuInfoUnreadable);
        return;
    };
    let has = text.lines().any(|line| {
        line.split_once(':').is_some_and(|(key, value)| {
            key.trim() == "flags" && value.split_whitespace().any(|flag| flag == "avx2")
        })
    });
    if !has {
        problems.push(ToolchainProblem::Avx2Missing);
    }
}

// Check POSIX `df -Pk` output for `spec.work_dir` against `spec.required_free_bytes`.
fn check_disk(
    spec: &ToolchainSpec,
    env: &Env,
    problems: &mut Vec<ToolchainProblem>,
) -> Option<u64> {
    let args = [
        OsString::from("-Pk"),
        spec.work_dir.clone().into_os_string(),
    ];
    let output = run_tool(spec, env, Tool::Df, &args, problems)?;
    let available_kib = output
        .lines()
        .nth(1)
        .and_then(|line| line.split_whitespace().nth(3))
        .and_then(|field| field.parse::<u64>().ok());
    let Some(kib) = available_kib else {
        problems.push(ToolchainProblem::DiskUnknown);
        return None;
    };
    let free = kib.saturating_mul(1024);
    if free < spec.required_free_bytes {
        problems.push(ToolchainProblem::DiskTooSmall {
            free,
            required: spec.required_free_bytes,
        });
    }
    Some(free)
}
