// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Typed macOS Apple Silicon (`arm64`) build-toolchain preflight (`U04`, `U07`, `M16`).
//!
//! Probes an explicit macOS toolchain layout (`clang`, `clang++`, `cmake`, `ninja`, `xcrun`,
//! optional or required `metal`/`metallib`, `python3`, SHA-pinned `RX_CPM` headers, `ffmpeg`
//! prefix, optional macOS SDK directory, Apple Silicon M1 floor, and scratch free space) before
//! any staging starts, turning missing or mismatched prerequisites into typed, path-free
//! diagnostics (`M10`).
//!
//! Every tool is resolved strictly inside `search_dirs` (refusing symlinks and Win32 reparse
//! points) without consulting ambient `PATH`, and executes in a cleared environment enforcing
//! `R28`/`R11` hygiene (`RELINK_VK_PREBUILT_OFF=1`, `RELINK_NO_UPDATE_CHECK=1`,
//! `RELINK_NGX_SDK` unset, and `DYLD_*` scrubbed) with a 64 KiB output cap and per-tool deadline.
//!
//! ## Physical Hardware Gate (`M16`)
//! Authored/fake-toolchain tests validate preflight invariants cross-platform on Linux, macOS,
//! and Windows, but do **not** substitute for physical Apple Silicon M1+ acceptance (`M16`)
//! proving native `arm64` compilation (without Rosetta) and Metal presentation on owner hardware.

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

/// Default free space required on `work_dir` for a cold macOS production build (60 GiB).
pub const DEFAULT_MACOS_REQUIRED_FREE_BYTES: u64 = 60 * 1024 * 1024 * 1024;

/// Required Python 3 modules imported by pinned `nx2/make_game.py` and `nx2/build.py`.
pub const MACOS_REQUIRED_PYTHON_MODULES: [&str; 4] = ["capstone", "lz4", "numpy", "zstandard"];

/// Required FFmpeg libraries under `<ffmpeg_prefix>/lib`.
pub const MACOS_FFMPEG_LIBS: [&str; 4] = ["avcodec", "avutil", "swresample", "swscale"];

/// Allowed macOS Apple Silicon `arm64` target triple prefixes accepted from `clang -dumpmachine`.
pub const ALLOWED_MACOS_ARM64_PREFIXES: [&str; 2] = ["arm64-apple-darwin", "aarch64-apple-darwin"];

/// Required Clang predefined macros for the Apple Silicon M1 baseline floor.
///
/// Mirrors `oot_platform_support::apple_cpu::audit_m1_macros` while keeping `oot-build-probe`
/// dependency-minimal.
const M1_REQUIRED_MACROS: [&str; 3] = ["__APPLE__", "__aarch64__", "__ARM_FEATURE_ATOMICS"];

/// Forbidden post-M1 Clang predefined macros that would break Apple M1 compatibility.
const M1_FORBIDDEN_MACROS: [&str; 3] = [
    "__ARM_FEATURE_MATMUL_INT8",
    "__ARM_FEATURE_BF16_VECTOR_ARITHMETIC",
    "__ARM_FEATURE_SME",
];

const MAX_TOOL_OUTPUT_BYTES: u64 = 64 * 1024;
const MAX_CPM_ENTRIES: usize = 50_000;
const MAX_CPM_DEPTH: usize = 6;

/// Single-line Python probe script with zero `\n` or `\r` characters.
const PYTHON_PROBE_SCRIPT: &str = "import sys, importlib; print('python', sys.version_info[0], sys.version_info[1]); exec('for m in sys.argv[1:]:\\n try:\\n  importlib.import_module(m)\\n  print(\\x27ok\\x27, m)\\n except Exception:\\n  print(\\x27missing\\x27, m)')";

/// A tool executable probed during macOS Apple Silicon toolchain preflight.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum MacosTool {
    /// Apple/LLVM C compiler (`clang`).
    Clang,
    /// Apple/LLVM C++ compiler (`clang++`).
    ClangPlusPlus,
    /// CMake build generator (`cmake`).
    Cmake,
    /// Ninja build runner (`ninja`).
    Ninja,
    /// Xcode toolchain locator (`xcrun`).
    Xcrun,
    /// Apple Metal shader compiler (`metal`).
    Metal,
    /// Apple Metal library archiver (`metallib`).
    Metallib,
    /// Python 3 driver (`python3` / `python`).
    Python,
}

impl MacosTool {
    /// Path-free logical tool name used in diagnostics (`M10`).
    pub const fn name(self) -> &'static str {
        match self {
            Self::Clang => "clang",
            Self::ClangPlusPlus => "clang++",
            Self::Cmake => "cmake",
            Self::Ninja => "ninja",
            Self::Xcrun => "xcrun",
            Self::Metal => "metal",
            Self::Metallib => "metallib",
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
            Self::Xcrun => &["xcrun.cmd", "xcrun.bat", "xcrun.exe", "xcrun"],
            Self::Metal => &["metal.cmd", "metal.bat", "metal.exe", "metal"],
            Self::Metallib => &["metallib.cmd", "metallib.bat", "metallib.exe", "metallib"],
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
            Self::Xcrun => &["xcrun"],
            Self::Metal => &["metal"],
            Self::Metallib => &["metallib"],
            Self::Python => &["python3", "python"],
        }
    }
}

/// Reason a discovered macOS preflight tool could not produce a valid response.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacosToolFailure {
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
pub enum MacosCppDependency {
    /// Khronos Vulkan headers (`include/vulkan/vulkan.h`).
    VulkanHeaders,
    /// Khronos SPIR-V headers (`include/spirv/unified1/spirv.h`).
    SpirvHeaders,
    /// Vulkan Memory Allocator header (`include/vk_mem_alloc.h`).
    VulkanMemoryAllocator,
}

impl MacosCppDependency {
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

/// Result of auditing Apple Silicon M1 baseline predefined macros and target triple.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppleSiliconCheck {
    /// Required M1 baseline macros missing from the compiler report.
    pub missing: Vec<&'static str>,
    /// Post-M1 feature macros present in the compiler report.
    pub forbidden: Vec<&'static str>,
}

impl AppleSiliconCheck {
    /// Audits Clang predefined macros (`clang -dM -E`) against the Apple Silicon M1 floor.
    ///
    /// Mirrors `oot_platform_support::apple_cpu::audit_m1_macros`. Passing proves compiler
    /// target promises only; physical Apple Silicon execution remains gated on `M16`.
    pub fn audit_predefined_macros(report: &str) -> Self {
        let macros: BTreeSet<&str> = report
            .lines()
            .filter_map(|line| {
                let mut words = line.split_ascii_whitespace();
                (words.next()? == "#define").then(|| words.next()).flatten()
            })
            .collect();
        Self {
            missing: M1_REQUIRED_MACROS
                .into_iter()
                .filter(|name| !macros.contains(name))
                .collect(),
            forbidden: M1_FORBIDDEN_MACROS
                .into_iter()
                .filter(|name| macros.contains(name))
                .collect(),
        }
    }

    /// Returns `true` when `triple` targets native Apple Silicon macOS (`arm64`/`aarch64-apple-darwin*`)
    /// without Rosetta (`x86_64`).
    pub fn is_supported_arm64_target(triple: &str) -> bool {
        ALLOWED_MACOS_ARM64_PREFIXES
            .iter()
            .any(|prefix| triple.starts_with(prefix))
    }

    /// Returns `true` when all required M1 baseline macros are present and no post-M1
    /// forbidden feature macros appear.
    pub fn passes(&self) -> bool {
        self.missing.is_empty() && self.forbidden.is_empty()
    }
}

/// High-level readiness status reported by [`MacosToolchainProbe`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacosToolchainStatus {
    /// All required macOS tools, Apple Silicon M1 floor, headers, FFmpeg, and disk space passed,
    /// including `metal` and `metallib` (`U07`).
    ReadyWithMetal,
    /// All required macOS build tools passed; optional `metal`/`metallib` tools were absent.
    ReadyWithoutMetal,
}

/// One path-free problem found by [`probe_macos_toolchain`] (`M10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacosToolchainProblem {
    /// Required tool was not found as a regular non-symlink executable in `search_dirs`.
    ToolMissing(MacosTool),
    /// Discovered tool failed to spawn, timed out, exited non-zero, or produced bad output.
    ToolFailed(MacosTool, MacosToolFailure),
    /// A `search_dirs` entry contains NUL/control bytes or cannot be joined into `PATH`.
    SearchPathInvalid,
    /// Compiler version line failed host-path-free validation.
    CompilerIdentityRejected(CacheKeyError),
    /// Target triple failed validation.
    TargetRejected(CacheKeyError),
    /// Target triple is not native Apple Silicon `arm64-apple-darwin*` (for example, `x86_64` Rosetta).
    UnsupportedMacosTarget(TargetTriple),
    /// Compiler predefined macros failed the Apple Silicon M1 floor check.
    AppleSiliconFloorFailed {
        /// Required M1 macros missing from compiler output.
        missing: Vec<&'static str>,
        /// Forbidden post-M1 feature macros present in compiler output.
        forbidden: Vec<&'static str>,
    },
    /// Configured `macos_sdk` path is missing, a symlink, or lacks `SDKSettings.plist`/`usr/include`.
    MacosSdkInvalid,
    /// `ffmpeg_prefix` is missing real `include/libavcodec` and `lib` directories.
    FfmpegPrefixInvalid,
    /// One or more required FFmpeg archives/dylibs are missing under `<ffmpeg_prefix>/lib`.
    FfmpegLibrariesMissing(Vec<String>),
    /// One or more SHA-pinned `RX_CPM` header packages are missing.
    CppDependencyMissing(MacosCppDependency),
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

impl fmt::Display for MacosToolchainProblem {
    /// Formats a strictly host-path-free diagnostic (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ToolMissing(tool) => write!(f, "{} was not found", tool.name()),
            Self::ToolFailed(tool, how) => write!(f, "{} failed: {how:?}", tool.name()),
            Self::SearchPathInvalid => {
                f.write_str("a macOS tool search directory cannot be used in PATH")
            }
            Self::CompilerIdentityRejected(err) => {
                write!(f, "compiler identity rejected: {err}")
            }
            Self::TargetRejected(err) => write!(f, "target triple rejected: {err}"),
            Self::UnsupportedMacosTarget(triple) => write!(
                f,
                "target triple {} is not a native Apple Silicon macOS arm64 target",
                triple.as_str()
            ),
            Self::AppleSiliconFloorFailed { missing, forbidden } => write!(
                f,
                "Apple Silicon M1 floor check failed (missing: [{}], forbidden: [{}])",
                missing.join(", "),
                forbidden.join(", ")
            ),
            Self::MacosSdkInvalid => {
                f.write_str("macOS SDK directory is missing or invalid (non-symlink dir required)")
            }
            Self::FfmpegPrefixInvalid => f.write_str(
                "macOS FFmpeg prefix is missing real include/libavcodec and lib directories",
            ),
            Self::FfmpegLibrariesMissing(names) => {
                write!(f, "macOS FFmpeg libraries missing: {}", names.join(", "))
            }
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

/// Aggregated path-free failure holding every problem discovered during [`probe_macos_toolchain`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosToolchainError {
    problems: Vec<MacosToolchainProblem>,
}

impl MacosToolchainError {
    /// Returns every preflight problem discovered, in deterministic check order.
    pub fn problems(&self) -> &[MacosToolchainProblem] {
        &self.problems
    }

    /// Returns `true` when one or more SHA-pinned `RX_CPM` header packages are missing.
    pub fn needs_cpm_headers(&self) -> bool {
        self.problems
            .iter()
            .any(|p| matches!(p, MacosToolchainProblem::CppDependencyMissing(_)))
    }

    /// Returns `true` when `metal` or `metallib` is missing or broken.
    pub fn needs_metal_toolchain(&self) -> bool {
        self.problems.iter().any(|p| {
            matches!(
                p,
                MacosToolchainProblem::ToolMissing(MacosTool::Metal | MacosTool::Metallib)
                    | MacosToolchainProblem::ToolFailed(MacosTool::Metal | MacosTool::Metallib, _)
            )
        })
    }

    /// Returns `true` when core Xcode/Clang/CMake/Ninja/SDK prerequisites are missing or broken.
    pub fn needs_xcode_cli_tools(&self) -> bool {
        self.problems.iter().any(|p| {
            matches!(
                p,
                MacosToolchainProblem::ToolMissing(
                    MacosTool::Clang
                        | MacosTool::ClangPlusPlus
                        | MacosTool::Cmake
                        | MacosTool::Ninja
                        | MacosTool::Xcrun
                ) | MacosToolchainProblem::ToolFailed(
                    MacosTool::Clang
                        | MacosTool::ClangPlusPlus
                        | MacosTool::Cmake
                        | MacosTool::Ninja
                        | MacosTool::Xcrun,
                    _
                ) | MacosToolchainProblem::UnsupportedMacosTarget(_)
                    | MacosToolchainProblem::TargetRejected(_)
                    | MacosToolchainProblem::AppleSiliconFloorFailed { .. }
                    | MacosToolchainProblem::MacosSdkInvalid
            )
        })
    }

    /// Returns `true` when Python 3 or required Python packages are missing or broken.
    pub fn needs_python_packages(&self) -> bool {
        self.problems.iter().any(|p| {
            matches!(
                p,
                MacosToolchainProblem::PythonModulesMissing(_)
                    | MacosToolchainProblem::ToolMissing(MacosTool::Python)
                    | MacosToolchainProblem::ToolFailed(MacosTool::Python, _)
                    | MacosToolchainProblem::PythonNotVersion3(_)
            )
        })
    }

    /// Returns `true` when the macOS FFmpeg prefix or libraries are missing or invalid.
    pub fn needs_ffmpeg(&self) -> bool {
        self.problems.iter().any(|p| {
            matches!(
                p,
                MacosToolchainProblem::FfmpegPrefixInvalid
                    | MacosToolchainProblem::FfmpegLibrariesMissing(_)
            )
        })
    }
}

impl fmt::Display for MacosToolchainError {
    /// Formats a path-free summary of all macOS toolchain preflight problems (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} macOS toolchain problem(s)", self.problems.len())?;
        for problem in &self.problems {
            write!(f, "; {problem}")?;
        }
        Ok(())
    }
}

impl std::error::Error for MacosToolchainError {}

/// Validated facts returned by a passing [`probe_macos_toolchain`] run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosToolchainProbe {
    /// Readiness status indicating whether Metal `U07` shader tools were also verified.
    pub status: MacosToolchainStatus,
    /// Host-path-free compiler identity line from `clang --version`.
    pub compiler: CompilerIdentity,
    /// Validated native Apple Silicon `arm64-apple-darwin*` target triple.
    pub target: TargetTriple,
    /// `true` when both `metal` and `metallib` succeeded.
    pub has_metal_tools: bool,
    /// Scrubbed `metal --version` text (free of `InstalledDir:` / `Target:` host paths), if present.
    pub metal_version: Option<String>,
    /// First line of `cmake --version`, if probed.
    pub cmake_version: Option<String>,
    /// First line of `ninja --version`, if probed.
    pub ninja_version: Option<String>,
    /// Whether `xcrun` was verified.
    pub xcrun_present: bool,
    /// Validated macOS SDK directory, when configured.
    pub macos_sdk: Option<PathBuf>,
    /// Validated FFmpeg prefix directory.
    pub ffmpeg_prefix: PathBuf,
    /// Validated Python `(major, minor)` version.
    pub python_version: (u32, u32),
    /// Observed free bytes on `work_dir`.
    pub free_bytes: u64,
}

/// Explicit directories and thresholds probed by [`probe_macos_toolchain`].
#[derive(Debug, Clone)]
pub struct MacosToolchainSpec {
    /// Explicit directories searched in order for macOS build tools. Ambient `PATH` is never used.
    pub search_dirs: Vec<PathBuf>,
    /// SHA-pinned `RX_CPM` header directory.
    pub rx_cpm: PathBuf,
    /// macOS FFmpeg prefix holding `include/libavcodec` and `lib/` `.a`/`.dylib` libraries.
    pub ffmpeg_prefix: PathBuf,
    /// Optional explicit macOS SDK root (`SDKROOT`) validated as a non-symlink directory.
    pub macos_sdk: Option<PathBuf>,
    /// Directory on the build volume whose free disk space is checked.
    pub work_dir: PathBuf,
    /// Minimum free disk space required in bytes (defaults to 60 GiB).
    pub required_free_bytes: u64,
    /// When `true`, missing or failing `metal`/`metallib` tools fail preflight (`U07` strict mode).
    pub require_metal_tools: bool,
    /// When `true`, `cmake` and `ninja` are required (defaults to `true`).
    pub require_cmake_ninja: bool,
    /// When `true`, `xcrun` is required (defaults to `true`).
    pub require_xcrun: bool,
    /// Optional override file containing `#define` macro output for deterministic M1 floor testing;
    /// when `None`, invokes `clang -dM -E -x c -` with empty stdin.
    pub m1_macro_override: Option<PathBuf>,
    /// Maximum duration any single probed tool invocation may run (defaults to 30 seconds).
    pub tool_timeout: Duration,
}

impl MacosToolchainSpec {
    /// Creates a macOS toolchain specification with 60 GiB free-space floor, `cmake`/`ninja`/`xcrun`
    /// required, optional Metal shader tools, and a 30-second per-tool timeout.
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
            macos_sdk: None,
            work_dir,
            required_free_bytes: DEFAULT_MACOS_REQUIRED_FREE_BYTES,
            require_metal_tools: false,
            require_cmake_ninja: true,
            require_xcrun: true,
            m1_macro_override: None,
            tool_timeout: Duration::from_secs(30),
        }
    }

    /// Requires `metal` and `metallib` to succeed during preflight (strict Metal `U07` mode).
    pub const fn with_require_metal_tools(mut self, require: bool) -> Self {
        self.require_metal_tools = require;
        self
    }

    /// Sets an explicit macOS SDK directory (`SDKROOT`) to validate during preflight.
    pub fn with_macos_sdk(mut self, sdk: PathBuf) -> Self {
        self.macos_sdk = Some(sdk);
        self
    }

    /// Sets an explicit `#define` macro report file for deterministic M1 floor testing.
    pub fn with_m1_macro_override(mut self, path: PathBuf) -> Self {
        self.m1_macro_override = Some(path);
        self
    }
}

/// Runs all macOS Apple Silicon toolchain preflight checks and returns either a validated
/// [`MacosToolchainProbe`] or all discovered [`MacosToolchainProblem`] entries.
pub fn probe_macos_toolchain(
    spec: &MacosToolchainSpec,
) -> Result<MacosToolchainProbe, MacosToolchainError> {
    debug_assert!(!PYTHON_PROBE_SCRIPT.contains(['\n', '\r']));
    let Some(env) = tool_env(spec) else {
        return Err(MacosToolchainError {
            problems: vec![MacosToolchainProblem::SearchPathInvalid],
        });
    };

    let mut problems = Vec::new();
    let compiler = check_clang_and_m1_floor(spec, &env, &mut problems);
    let (cmake_version, ninja_version) = check_cmake_ninja(spec, &env, &mut problems);
    let xcrun_present = check_xcrun(spec, &env, &mut problems);
    let (has_metal_tools, metal_version) = check_metal_tools(spec, &env, &mut problems);
    let macos_sdk = check_macos_sdk(spec, &mut problems);
    let python_version = check_python(spec, &env, &mut problems);
    let ffmpeg_prefix = check_ffmpeg(spec, &mut problems);
    check_cpm(spec, &mut problems);
    let free_bytes = check_disk(spec, &env, &mut problems);

    match (compiler, python_version, ffmpeg_prefix, free_bytes) {
        (Some((compiler, target)), Some(python_version), Some(ffmpeg_prefix), Some(free_bytes))
            if problems.is_empty() =>
        {
            let status = if has_metal_tools {
                MacosToolchainStatus::ReadyWithMetal
            } else {
                MacosToolchainStatus::ReadyWithoutMetal
            };
            Ok(MacosToolchainProbe {
                status,
                compiler,
                target,
                has_metal_tools,
                metal_version,
                cmake_version,
                ninja_version,
                xcrun_present,
                macos_sdk,
                ffmpeg_prefix,
                python_version,
                free_bytes,
            })
        }
        _ => Err(MacosToolchainError { problems }),
    }
}

type Env = Vec<(OsString, OsString)>;

/// Builds the cleared environment in which every probed tool executes (`R28`/`R11` hygiene:
/// `RELINK_VK_PREBUILT_OFF=1`, `RELINK_NO_UPDATE_CHECK=1`, `RELINK_NGX_SDK` unset, `DYLD_*` scrubbed).
fn tool_env(spec: &MacosToolchainSpec) -> Option<Env> {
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
        s == "RELINK_NGX_SDK" || s.starts_with("DYLD_")
    }));
    Some(env)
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

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| !crate::metadata_is_symlink_or_reparse(&meta) && meta.is_dir())
}

fn is_real_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|meta| !crate::metadata_is_symlink_or_reparse(&meta) && meta.is_file())
}

/// Resolves the first regular non-symlink/non-reparse executable matching `tool` inside `spec.search_dirs`.
fn find_tool(spec: &MacosToolchainSpec, tool: MacosTool) -> Option<PathBuf> {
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
    spec: &MacosToolchainSpec,
    env: &Env,
    tool: MacosTool,
    args: &[OsString],
    required: bool,
    problems: &mut Vec<MacosToolchainProblem>,
) -> Option<String> {
    let Some(path) = find_tool(spec, tool) else {
        if required {
            problems.push(MacosToolchainProblem::ToolMissing(tool));
        }
        return None;
    };
    match run_path(&path, args, env, spec.tool_timeout) {
        Ok(text) => Some(text),
        Err(how) => {
            if required {
                problems.push(MacosToolchainProblem::ToolFailed(tool, how));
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
) -> Result<String, MacosToolFailure> {
    let mut command = Command::new(path);
    command
        .args(args)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut running =
        crate::spawn_worker_contained(command).map_err(|_| MacosToolFailure::Spawn)?;
    let mut stdout = running
        .child_mut()
        .stdout
        .take()
        .ok_or(MacosToolFailure::Spawn)?;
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
                return Err(MacosToolFailure::Timeout);
            }
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Err(_) => {
                let _ = running.terminate();
                return Err(MacosToolFailure::Spawn);
            }
        }
    };
    let _ = running.drain_after_exit();
    if !status.success() {
        return Err(MacosToolFailure::Exit(status.code()));
    }
    let kept = receiver
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| MacosToolFailure::Timeout)?;
    String::from_utf8(kept).map_err(|_| MacosToolFailure::BadOutput)
}

fn check_clang_and_m1_floor(
    spec: &MacosToolchainSpec,
    env: &Env,
    problems: &mut Vec<MacosToolchainProblem>,
) -> Option<(CompilerIdentity, TargetTriple)> {
    let version = [OsString::from("--version")];
    let clang_out = run_tool(spec, env, MacosTool::Clang, &version, true, problems);
    let _clangxx_out = run_tool(
        spec,
        env,
        MacosTool::ClangPlusPlus,
        &version,
        true,
        problems,
    );
    let dump = [OsString::from("-dumpmachine")];
    let target_out = if clang_out.is_some() {
        run_tool(spec, env, MacosTool::Clang, &dump, true, problems)
    } else {
        None
    };

    let compiler = clang_out.as_deref().and_then(|out| {
        CompilerIdentity::from_version_output(out)
            .map_err(|e| problems.push(MacosToolchainProblem::CompilerIdentityRejected(e)))
            .ok()
    });
    let target = target_out
        .as_deref()
        .and_then(|out| match TargetTriple::from_dumpmachine_output(out) {
            Ok(triple) => {
                if AppleSiliconCheck::is_supported_arm64_target(triple.as_str()) {
                    Some(triple)
                } else {
                    problems.push(MacosToolchainProblem::UnsupportedMacosTarget(triple));
                    None
                }
            }
            Err(e) => {
                problems.push(MacosToolchainProblem::TargetRejected(e));
                None
            }
        });

    // Apple Silicon M1 predefined-macro floor check.
    let macro_report = if let Some(ref override_path) = spec.m1_macro_override {
        if !has_no_symlink_or_reparse_ancestors(override_path) {
            problems.push(MacosToolchainProblem::AppleSiliconFloorFailed {
                missing: M1_REQUIRED_MACROS.to_vec(),
                forbidden: Vec::new(),
            });
            None
        } else {
            match crate::open_regular_file(override_path) {
                Ok(mut file) => {
                    let mut text = String::new();
                    if (&mut file)
                        .take(MAX_TOOL_OUTPUT_BYTES)
                        .read_to_string(&mut text)
                        .is_ok()
                    {
                        Some(text)
                    } else {
                        problems.push(MacosToolchainProblem::AppleSiliconFloorFailed {
                            missing: M1_REQUIRED_MACROS.to_vec(),
                            forbidden: Vec::new(),
                        });
                        None
                    }
                }
                Err(_) => {
                    problems.push(MacosToolchainProblem::AppleSiliconFloorFailed {
                        missing: M1_REQUIRED_MACROS.to_vec(),
                        forbidden: Vec::new(),
                    });
                    None
                }
            }
        }
    } else if clang_out.is_some() {
        let m1_args = [
            OsString::from("-dM"),
            OsString::from("-E"),
            OsString::from("-x"),
            OsString::from("c"),
            OsString::from("-"),
        ];
        run_tool(spec, env, MacosTool::Clang, &m1_args, true, problems)
    } else {
        None
    };

    if let Some(report) = macro_report {
        let audit = AppleSiliconCheck::audit_predefined_macros(&report);
        if !audit.passes() {
            problems.push(MacosToolchainProblem::AppleSiliconFloorFailed {
                missing: audit.missing,
                forbidden: audit.forbidden,
            });
        }
    }

    Some((compiler?, target?))
}

fn check_cmake_ninja(
    spec: &MacosToolchainSpec,
    env: &Env,
    problems: &mut Vec<MacosToolchainProblem>,
) -> (Option<String>, Option<String>) {
    let version = [OsString::from("--version")];
    let cmake_out = run_tool(
        spec,
        env,
        MacosTool::Cmake,
        &version,
        spec.require_cmake_ninja,
        problems,
    )
    .and_then(|s| s.lines().next().map(|l| l.trim().to_owned()))
    .filter(|s| !s.is_empty());

    let ninja_out = run_tool(
        spec,
        env,
        MacosTool::Ninja,
        &version,
        spec.require_cmake_ninja,
        problems,
    )
    .and_then(|s| s.lines().next().map(|l| l.trim().to_owned()))
    .filter(|s| !s.is_empty());

    (cmake_out, ninja_out)
}

fn check_xcrun(
    spec: &MacosToolchainSpec,
    env: &Env,
    problems: &mut Vec<MacosToolchainProblem>,
) -> bool {
    let args = [OsString::from("--version")];
    run_tool(
        spec,
        env,
        MacosTool::Xcrun,
        &args,
        spec.require_xcrun,
        problems,
    )
    .is_some()
}

/// Strips host-specific `InstalledDir:` and `Target:` lines from `metal --version` output.
fn scrub_metal_version(raw: &str) -> String {
    raw.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("InstalledDir:") && !l.starts_with("Target:"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn check_metal_tools(
    spec: &MacosToolchainSpec,
    env: &Env,
    problems: &mut Vec<MacosToolchainProblem>,
) -> (bool, Option<String>) {
    let version = [OsString::from("--version")];
    let metal_out = run_tool(
        spec,
        env,
        MacosTool::Metal,
        &version,
        spec.require_metal_tools,
        problems,
    );
    let metallib_out = run_tool(
        spec,
        env,
        MacosTool::Metallib,
        &version,
        spec.require_metal_tools,
        problems,
    );
    let has_both = metal_out.is_some() && metallib_out.is_some();
    let scrubbed = metal_out
        .as_deref()
        .map(scrub_metal_version)
        .filter(|s| !s.is_empty());
    (has_both, scrubbed)
}

fn check_macos_sdk(
    spec: &MacosToolchainSpec,
    problems: &mut Vec<MacosToolchainProblem>,
) -> Option<PathBuf> {
    let sdk = spec.macos_sdk.as_ref()?;
    if !has_no_symlink_or_reparse_ancestors(sdk) || !is_real_dir(sdk) {
        problems.push(MacosToolchainProblem::MacosSdkInvalid);
        return None;
    }
    let has_plist = is_real_file(&sdk.join("SDKSettings.plist"));
    let has_include = is_real_dir(&sdk.join("usr").join("include"));
    if !has_plist && !has_include {
        problems.push(MacosToolchainProblem::MacosSdkInvalid);
        return None;
    }
    Some(sdk.clone())
}

fn check_python(
    spec: &MacosToolchainSpec,
    env: &Env,
    problems: &mut Vec<MacosToolchainProblem>,
) -> Option<(u32, u32)> {
    let mut args = vec![
        OsString::from("-I"),
        OsString::from("-c"),
        OsString::from(PYTHON_PROBE_SCRIPT),
    ];
    args.extend(MACOS_REQUIRED_PYTHON_MODULES.iter().map(OsString::from));
    let output = run_tool(spec, env, MacosTool::Python, &args, true, problems)?;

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
        problems.push(MacosToolchainProblem::ToolFailed(
            MacosTool::Python,
            MacosToolFailure::BadOutput,
        ));
        return None;
    };
    if version.0 != 3 {
        problems.push(MacosToolchainProblem::PythonNotVersion3(version.0));
    }
    let missing: Vec<String> = MACOS_REQUIRED_PYTHON_MODULES
        .iter()
        .filter(|name| !present.contains(**name))
        .map(|name| (*name).to_owned())
        .collect();
    if !missing.is_empty() {
        problems.push(MacosToolchainProblem::PythonModulesMissing(missing));
    }
    Some(version)
}

fn check_ffmpeg(
    spec: &MacosToolchainSpec,
    problems: &mut Vec<MacosToolchainProblem>,
) -> Option<PathBuf> {
    let prefix = &spec.ffmpeg_prefix;
    if !has_no_symlink_or_reparse_ancestors(prefix)
        || !is_real_dir(prefix)
        || !is_real_dir(&prefix.join("include"))
        || !is_real_dir(&prefix.join("include").join("libavcodec"))
        || !is_real_dir(&prefix.join("lib"))
    {
        problems.push(MacosToolchainProblem::FfmpegPrefixInvalid);
        return None;
    }
    let avcodec_h = prefix.join("include").join("libavcodec").join("avcodec.h");
    if let Ok(meta) = fs::symlink_metadata(&avcodec_h) {
        if crate::metadata_is_symlink_or_reparse(&meta) || !meta.is_file() {
            problems.push(MacosToolchainProblem::FfmpegPrefixInvalid);
            return None;
        }
    }

    let lib_dir = prefix.join("lib");
    let mut missing = Vec::new();
    for lib in MACOS_FFMPEG_LIBS {
        let candidates = [format!("lib{lib}.a"), format!("lib{lib}.dylib")];
        let found = candidates
            .iter()
            .any(|file_name| is_real_file(&lib_dir.join(file_name)));
        if !found {
            missing.push(lib.to_owned());
        }
    }
    if !missing.is_empty() {
        problems.push(MacosToolchainProblem::FfmpegLibrariesMissing(missing));
        return None;
    }
    Some(prefix.clone())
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

fn check_cpm(spec: &MacosToolchainSpec, problems: &mut Vec<MacosToolchainProblem>) {
    for dep in MacosCppDependency::ALL {
        if !tree_has_marker(&spec.rx_cpm, dep.marker()) {
            problems.push(MacosToolchainProblem::CppDependencyMissing(dep));
        }
    }
}

fn check_disk(
    spec: &MacosToolchainSpec,
    env: &Env,
    problems: &mut Vec<MacosToolchainProblem>,
) -> Option<u64> {
    if !has_no_symlink_or_reparse_ancestors(&spec.work_dir) || !is_real_dir(&spec.work_dir) {
        problems.push(MacosToolchainProblem::DiskUnknown);
        return None;
    }
    let Some(free) = query_free_disk_bytes(spec, env) else {
        problems.push(MacosToolchainProblem::DiskUnknown);
        return None;
    };
    if free < spec.required_free_bytes {
        problems.push(MacosToolchainProblem::DiskTooSmall {
            free,
            required: spec.required_free_bytes,
        });
    }
    Some(free)
}

fn query_free_disk_bytes(spec: &MacosToolchainSpec, env: &Env) -> Option<u64> {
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
        // On Windows hosts running cross-platform tests with `required_free_bytes == 0`
        // without a fake `df` shim, avoid `unsafe` Win32 FFI while still reporting `0` free.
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
    fn apple_silicon_check_validates_m1_floor_and_rejects_post_m1_and_x86_64() {
        let m1 = "#define __APPLE__ 1\n#define __aarch64__ 1\n#define __ARM_FEATURE_ATOMICS 1\n";
        assert!(AppleSiliconCheck::audit_predefined_macros(m1).passes());
        assert!(AppleSiliconCheck::is_supported_arm64_target(
            "arm64-apple-darwin23.5.0"
        ));
        assert!(AppleSiliconCheck::is_supported_arm64_target(
            "aarch64-apple-darwin"
        ));
        assert!(!AppleSiliconCheck::is_supported_arm64_target(
            "x86_64-apple-darwin23.5.0"
        ));

        let m2_plus = format!("{m1}#define __ARM_FEATURE_BF16_VECTOR_ARITHMETIC 1\n");
        let audit = AppleSiliconCheck::audit_predefined_macros(&m2_plus);
        assert!(!audit.passes());
        assert_eq!(audit.forbidden, ["__ARM_FEATURE_BF16_VECTOR_ARITHMETIC"]);
    }
}
