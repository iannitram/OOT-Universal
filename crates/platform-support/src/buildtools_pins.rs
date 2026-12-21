// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! 4-platform build-tool pinning, discovery, stamp files, and Windows Visual
//! Studio C++ (`vswhere` / `vcvars`) environment parsing.
//!
//! Adapted from `iannitram/universal-libs` `v0.4.0` @
//! `b9766eba18fad132cf24f34225b66f62abd141dc` (`crates/universal-core/src/buildtools.rs`
//! and `crates/windows/src/lib.rs`, commit `cc2b9fe01c00ee4cc5161f312b50e64a27718adc`).
//!
//! Lineage: `iannitram/ACNH-Universal` `crates/core/src/prepare/tools.rs` @
//! `b7cc8f74405e32454a227ebd36d80239091b688a`.
//!
//! Pure `std`, zero `unsafe`, 4-platform scope (no retired mobile targets).

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Maximum number of trailing log lines returned on build-tool command failure.
pub const TAIL_LINES: usize = 20;

/// Default Windows `ProgramFiles(x86)` directory.
pub const DEFAULT_PROGRAM_FILES_X86: &str = r"C:\Program Files (x86)";

/// Visual Studio component ID for x86/x64 C++ build tools.
pub const VC_TOOLS_X86_X64_COMPONENT: &str = "Microsoft.VisualStudio.Component.VC.Tools.x86.x64";

/// Visual Studio component ID for ARM64 C++ build tools.
pub const VC_TOOLS_ARM64_COMPONENT: &str = "Microsoft.VisualStudio.Component.VC.Tools.ARM64";

/// Active 4-platform build-tool operating systems (1.0 scope).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildToolOs {
    /// Linux / SteamOS (`x86_64`).
    Linux,
    /// Windows 11 (`x86_64`).
    Windows,
    /// macOS Apple Silicon (`arm64`).
    Mac,
    /// Android (`arm64`).
    Android,
}

impl BuildToolOs {
    /// Return the current compile-time target OS, if inside the 4-platform 1.0 scope.
    pub fn current() -> Option<Self> {
        if cfg!(target_os = "android") {
            Some(Self::Android)
        } else if cfg!(target_os = "linux") {
            Some(Self::Linux)
        } else if cfg!(target_os = "windows") {
            Some(Self::Windows)
        } else if cfg!(target_os = "macos") {
            Some(Self::Mac)
        } else {
            None
        }
    }
}

/// Return `name` with `.exe` appended on Windows when not already present.
pub fn executable(name: &str, os: BuildToolOs) -> String {
    if os == BuildToolOs::Windows && !name.to_ascii_lowercase().ends_with(".exe") {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// Return `"curl.exe"` on Windows (bypassing the PowerShell alias) or `"curl"` elsewhere.
pub fn curl_program(os: BuildToolOs) -> &'static str {
    if os == BuildToolOs::Windows {
        "curl.exe"
    } else {
        "curl"
    }
}

/// Parsed SHA-256 pin manifest mapping exact URLs to 64-char lowercase hex digests.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Pins {
    entries: BTreeMap<String, String>,
}

impl Pins {
    /// Parse a pin manifest where each active line has the exact two-space format
    /// `<64-hex-sha256>  <url>`.
    ///
    /// Blank lines and lines starting with `'#'` are skipped. Duplicate URLs with
    /// conflicting digests are rejected.
    pub fn parse(manifest: &str) -> Result<Self, String> {
        let mut entries = BTreeMap::new();
        for (idx, raw) in manifest.lines().enumerate() {
            let line = raw.strip_suffix('\r').unwrap_or(raw);
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((hash, url)) = line.split_once("  ") else {
                return Err(format!("line {}: expected '<sha256>  <url>'", idx + 1));
            };
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("line {}: invalid 64-char hex sha256", idx + 1));
            }
            if url.is_empty() || url.chars().any(char::is_whitespace) {
                return Err(format!("line {}: invalid url", idx + 1));
            }
            let lower = hash.to_ascii_lowercase();
            if let Some(prev) = entries.get(url) {
                if prev != &lower {
                    return Err(format!(
                        "line {}: conflicting sha256 for duplicate url",
                        idx + 1
                    ));
                }
            } else {
                entries.insert(url.to_string(), lower);
            }
        }
        Ok(Self { entries })
    }

    /// Look up the pinned lowercase SHA-256 hex digest for `url`.
    pub fn sha256(&self, url: &str) -> Option<&str> {
        self.entries.get(url).map(String::as_str)
    }

    /// Return the number of unique pinned URLs.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Return `true` if no URLs are pinned.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Find `program` as a regular file inside the first matching directory in `dirs`.
pub fn find_in(program: &str, dirs: &[PathBuf], os: BuildToolOs) -> Option<PathBuf> {
    let exe = executable(program, os);
    for dir in dirs {
        let candidate = dir.join(&exe);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Find `program` across entries of a `PATH`-formatted environment value.
pub fn find_on_path(program: &str, path_var: Option<&OsStr>, os: BuildToolOs) -> Option<PathBuf> {
    let path_var = path_var?;
    let dirs: Vec<PathBuf> = std::env::split_paths(path_var).collect();
    find_in(program, &dirs, os)
}

/// Return `true` when `a` has a strictly newer modification time than `b`.
///
/// Returns `false` if either file is missing or its metadata cannot be read.
pub fn mtime_newer(a: &Path, b: &Path) -> bool {
    let Ok(ta) = fs::metadata(a).and_then(|m| m.modified()) else {
        return false;
    };
    let Ok(tb) = fs::metadata(b).and_then(|m| m.modified()) else {
        return false;
    };
    ta > tb
}

/// Return pinned URLs matching `os` and `arch` tokens in deterministic order.
pub fn build_tool_urls(pins: &Pins, os: BuildToolOs, arch: &str) -> Vec<String> {
    let os_tokens: &[&str] = match os {
        BuildToolOs::Linux => &["linux"],
        BuildToolOs::Windows => &["windows", "win64", "win32", "msvc"],
        BuildToolOs::Mac => &["macos", "darwin", "osx"],
        BuildToolOs::Android => &["android"],
    };
    let arch_lower = arch.to_ascii_lowercase();
    pins.entries
        .keys()
        .filter(|url| {
            let u = url.to_ascii_lowercase();
            let os_ok = os_tokens.iter().any(|t| u.contains(t));
            let arch_ok = arch_lower.is_empty() || u.contains(&arch_lower);
            os_ok && arch_ok
        })
        .cloned()
        .collect()
}

/// Return standard executable search directories inside `tools_root` for `os`.
///
/// On [`BuildToolOs::Mac`], includes `CMake.app/Contents/bin`.
pub fn build_tool_dirs(tools_root: &Path, os: BuildToolOs) -> Vec<PathBuf> {
    let mut dirs = vec![tools_root.to_path_buf(), tools_root.join("bin")];
    if os == BuildToolOs::Mac {
        dirs.push(tools_root.join("CMake.app").join("Contents").join("bin"));
    }
    dirs
}

/// Return `true` if every executable in `required` is present under `tools_root`.
pub fn build_tools_present(tools_root: &Path, required: &[&str], os: BuildToolOs) -> bool {
    let dirs = build_tool_dirs(tools_root, os);
    required
        .iter()
        .all(|prog| find_in(prog, &dirs, os).is_some())
}

/// Read a trimmed stamp string from `stamp_path`, if it exists.
pub fn read_stamp(stamp_path: &Path) -> Option<String> {
    fs::read_to_string(stamp_path)
        .ok()
        .map(|s| s.trim().to_string())
}

/// Write `value` with a trailing newline to `stamp_path`, creating parent dirs.
pub fn write_stamp(stamp_path: &Path, value: &str) -> io::Result<()> {
    if let Some(parent) = stamp_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    fs::write(stamp_path, format!("{}\n", value.trim()))
}

/// Return `true` if `stamp_path` exists and its trimmed content equals `expected`.
pub fn stamp_matches(stamp_path: &Path, expected: &str) -> bool {
    read_stamp(stamp_path).as_deref() == Some(expected.trim())
}

/// Resolve `ProgramFiles(x86)` from an optional environment value.
pub fn program_files_x86(env_val: Option<&OsStr>) -> PathBuf {
    match env_val {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => PathBuf::from(DEFAULT_PROGRAM_FILES_X86),
    }
}

/// Return the standard `vswhere.exe` path beneath `prog_files_x86`.
pub fn vswhere_path(prog_files_x86: &Path) -> PathBuf {
    prog_files_x86
        .join("Microsoft Visual Studio")
        .join("Installer")
        .join("vswhere.exe")
}

/// Return the Visual Studio C++ Tools component ID for `host_or_target_arch`.
pub fn vc_tools_component(host_or_target_arch: &str) -> &'static str {
    match host_or_target_arch.to_ascii_lowercase().as_str() {
        "arm64" | "aarch64" => VC_TOOLS_ARM64_COMPONENT,
        _ => VC_TOOLS_X86_X64_COMPONENT,
    }
}

/// Return arguments for `vswhere.exe` locating the latest VS install with C++ tools.
pub fn vswhere_args(arch: &str) -> Vec<String> {
    vec![
        "-latest".to_string(),
        "-products".to_string(),
        "*".to_string(),
        "-requires".to_string(),
        vc_tools_component(arch).to_string(),
        "-property".to_string(),
        "installationPath".to_string(),
    ]
}

/// Return the `vcvars*.bat` script name for `arch`.
pub fn vcvars_script(arch: &str) -> &'static str {
    match arch.to_ascii_lowercase().as_str() {
        "arm64" | "aarch64" => "vcvarsarm64.bat",
        "x86" => "vcvars32.bat",
        _ => "vcvars64.bat",
    }
}

/// Return the path to `vcvars*.bat` inside a Visual Studio installation directory.
pub fn vcvars_path(vs_install_dir: &Path, arch: &str) -> PathBuf {
    vs_install_dir
        .join("VC")
        .join("Auxiliary")
        .join("Build")
        .join(vcvars_script(arch))
}

/// Parsed environment captured from `cmd /D /V:OFF /C "... && set"`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedVcEnv {
    /// Case-insensitively matched `PATH` value, if present.
    pub path: Option<String>,
    /// Remaining environment variables in deterministic order (excluding `PLATFORM`).
    pub vars: Vec<(String, String)>,
}

/// Parse `set` output from `vcvars*.bat`.
///
/// Skips empty keys, `cmd.exe` drive-cwd keys beginning with `'='`, and
/// `PLATFORM` (case-insensitive). Separates `PATH` (case-insensitive) into
/// [`ParsedVcEnv::path`].
pub fn parse_set_output(stdout: &str) -> ParsedVcEnv {
    let mut parsed = ParsedVcEnv::default();
    for raw in stdout.lines() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.is_empty() || key.starts_with('=') {
            continue;
        }
        if key.eq_ignore_ascii_case("PLATFORM") {
            continue;
        }
        if key.eq_ignore_ascii_case("PATH") {
            parsed.path = Some(value.to_string());
        } else {
            parsed.vars.push((key.to_string(), value.to_string()));
        }
    }
    parsed
}
