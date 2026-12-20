// SPDX-License-Identifier: MIT
//! Cross-platform build-machine toolchain probe and OS-specific install-hint resolver.
//!
//! Adapted from `iannitram/universal-libs` `v0.4.0`
//! (`b9766eba18fad132cf24f34225b66f62abd141dc`),
//! `crates/universal-core/src/toolchain.rs` + `tests/toolchain.rs`
//! (commit `f4e47bcb65a96cc15617c1153af1fcac54255f53`, ported from
//! `iannitram/ACNH-Universal` `crates/core/src/prepare/{toolchain,runner,build}.rs` @
//! `b7cc8f74405e32454a227ebd36d80239091b688a`, MIT), plus
//! `crates/{linux,windows,macos}/src/lib.rs` install hints.
//!
//! Upstream copyrights:
//! - Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
//! - Copyright (c) 2026 ACNHRecomp contributors
//! - Copyright (c) 2026 iannitram
//!
//! License text: `crates/platform-support/licenses/universal-libs-MIT.txt`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::ffi::OsStr;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Operating system of the build host being probed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuildHostOs {
    /// Linux host (including SteamOS).
    Linux,
    /// Windows host.
    Windows,
    /// macOS host.
    Mac,
    /// Android host (not supported for full build-host toolchain checks).
    Android,
    /// Mobile Apple host (not supported as a build host; use macOS cross-build).
    Ios,
}

impl BuildHostOs {
    /// Returns the compile-time build host OS.
    pub const fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::Mac
        } else if cfg!(target_os = "android") {
            Self::Android
        } else if cfg!(target_os = "ios") {
            Self::Ios
        } else {
            Self::Linux
        }
    }
}

/// Linux distribution family inferred from `/etc/os-release`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Distro {
    /// Debian, Ubuntu, and derivatives (`apt`).
    Debian,
    /// Fedora, RHEL, and derivatives (`dnf`).
    Fedora,
    /// Arch Linux and derivatives (`pacman`).
    Arch,
    /// SteamOS immutable root (`distrobox` build container).
    SteamOs,
    /// Unrecognized Linux distribution.
    Other,
}

/// Default Distrobox container name used for building on SteamOS.
pub const STEAMOS_CONTAINER: &str = "craft-build";
/// Official rustup installation command for POSIX hosts.
pub const RUSTUP_INSTALL: &str = "curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh";
/// Standard Homebrew installation prefixes on Apple Silicon and Intel Macs.
pub const HOMEBREW_PREFIXES: [&str; 2] = ["/opt/homebrew", "/usr/local"];
/// Official Homebrew installation command on macOS.
pub const HOMEBREW_INSTALL: &str =
    "/bin/bash -c \"$(curl -fsSL https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh)\"";
/// Command to install Apple Command Line Tools on macOS.
pub const XCODE_CLT_INSTALL: &str = "xcode-select --install";
/// Default filesystem path for Apple Command Line Tools on macOS.
pub const COMMAND_LINE_TOOLS: &str = "/Library/Developer/CommandLineTools";
/// Human-readable instruction to install full Xcode on macOS.
pub const XCODE_APP_INSTALL: &str =
    "install Xcode from the App Store, open it once, then `sudo xcode-select -s /Applications/Xcode.app`";
/// Tools provided by Xcode / Command Line Tools on macOS.
pub const XCODE_TOOLS: [&str; 5] = ["clang", "clang++", "git", "make", "xcode-select"];
/// Homebrew Vulkan formulas and their shared library filenames on macOS.
pub const MACOS_VULKAN_FORMULAS: [(&str, &str); 2] = [
    ("vulkan-loader", "libvulkan.1.dylib"),
    ("molten-vk", "libMoltenVK.dylib"),
];
/// Executable file extensions probed on Windows.
pub const EXECUTABLE_SUFFIXES: [&str; 3] = [".exe", ".cmd", ".bat"];
/// `winget` command to install Visual Studio 2022 C++ Build Tools on Windows.
pub const VS_BUILD_TOOLS_INSTALL: &str = "winget install Microsoft.VisualStudio.2022.BuildTools --override \"--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended\"";
/// `winget` package identifier for Git on Windows.
pub const WINGET_GIT: &str = "Git.Git";
/// `winget` package identifier for rustup on Windows.
pub const WINGET_RUSTUP: &str = "Rustlang.Rustup";
/// Rust target triple for 64-bit Apple mobile device builds.
pub const IOS_DEVICE_TARGET: &str = "aarch64-apple-ios";

/// Returns `true` if the `os-release` text identifies SteamOS.
pub fn is_steamos(os_release: &str) -> bool {
    os_release.lines().any(|line| {
        line.trim()
            .strip_prefix("ID=")
            .is_some_and(|v| v.trim_matches(['"', '\'']).eq_ignore_ascii_case("steamos"))
    })
}

/// Classifies the Linux distribution family from `/etc/os-release` contents.
pub fn distro(os_release: &str) -> Distro {
    if is_steamos(os_release) {
        return Distro::SteamOs;
    }
    let value = |key: &str| {
        os_release
            .lines()
            .find_map(|line| line.trim().strip_prefix(key))
            .map(|v| v.trim_matches(['"', '\'']).to_ascii_lowercase())
            .unwrap_or_default()
    };
    let (id, like) = (value("ID="), value("ID_LIKE="));
    for ids in [id.as_str(), like.as_str()] {
        for word in ids.split_whitespace() {
            match word {
                "debian" | "ubuntu" => return Distro::Debian,
                "fedora" | "rhel" => return Distro::Fedora,
                "arch" => return Distro::Arch,
                _ => {}
            }
        }
    }
    Distro::Other
}

/// Maps a tool or library base name to its Linux distribution package name.
pub fn linux_package(piece: &str, dev: bool, family: Distro) -> String {
    let arch = matches!(family, Distro::Arch | Distro::SteamOs);
    if piece == "clang++" {
        return "clang".to_owned();
    }
    if !dev || arch {
        return piece.to_owned();
    }
    if piece.eq_ignore_ascii_case("sdl3") {
        return match family {
            Distro::Fedora => "SDL3-devel".to_owned(),
            _ => "libsdl3-dev".to_owned(),
        };
    }
    let name = piece.strip_prefix("lib").unwrap_or(piece);
    match family {
        Distro::Fedora => format!("lib{name}-devel"),
        _ => format!("lib{name}-dev"),
    }
}

/// Returns an OS-appropriate install command or hint for a missing Linux package.
pub fn linux_install_hint(piece: &str, dev: bool, family: Distro) -> String {
    if matches!(piece, "cargo" | "rustup" | "rustc") {
        return RUSTUP_INSTALL.to_owned();
    }
    let pkg = linux_package(piece, dev, family);
    match family {
        Distro::Debian => format!("sudo apt install {pkg}"),
        Distro::Fedora => format!("sudo dnf install {pkg}"),
        Distro::Arch => format!("sudo pacman -S {pkg}"),
        Distro::SteamOs => format!(
            "SteamOS resets its system folders on every update, so install it in the build \
             container instead: distrobox enter {STEAMOS_CONTAINER} -- sudo pacman -S {pkg} \
             (or use the copy the port's build fetches)"
        ),
        Distro::Other => format!(
            "your package manager; on Debian and Ubuntu: sudo apt install {}",
            linux_package(piece, dev, Distro::Debian)
        ),
    }
}

/// Computes the standard path to `vswhere.exe` under `ProgramFiles(x86)`.
pub fn vswhere_path(program_files_x86: &Path) -> PathBuf {
    program_files_x86
        .join("Microsoft Visual Studio")
        .join("Installer")
        .join("vswhere.exe")
}

/// Returns the Visual Studio MSVC tools component ID for the target host architecture.
pub fn vswhere_msvc_component(arch: &str) -> &'static str {
    if arch.eq_ignore_ascii_case("aarch64") || arch.eq_ignore_ascii_case("arm64") {
        "Microsoft.VisualStudio.Component.VC.Tools.ARM64"
    } else {
        "Microsoft.VisualStudio.Component.VC.Tools.x86.x64"
    }
}

/// Returns the `vswhere.exe` command-line arguments to locate an MSVC installation.
pub fn vswhere_args(arch: &str) -> [&'static str; 6] {
    [
        "-products",
        "*",
        "-requires",
        vswhere_msvc_component(arch),
        "-property",
        "installationPath",
    ]
}

/// Maps a Windows tool name to its `winget` package identifier, if known.
pub fn windows_winget_id(piece: &str) -> Option<&'static str> {
    match piece {
        "git" => Some(WINGET_GIT),
        "cargo" | "rustup" | "rustc" => Some(WINGET_RUSTUP),
        _ => None,
    }
}

/// Returns an install command or hint for a missing Windows tool or dependency.
pub fn windows_install_hint(piece: &str) -> String {
    match windows_winget_id(piece) {
        Some(id) => format!("winget install {id}"),
        None => format!(
            "no winget package is named for {piece} here: install it by hand, or use the copy \
             the port's build fetches"
        ),
    }
}

/// Returns an install command or hint for a missing macOS tool, formula, or SDK.
pub fn macos_install_hint(piece: &str) -> String {
    if XCODE_TOOLS.contains(&piece) {
        XCODE_CLT_INSTALL.to_owned()
    } else if matches!(piece, "cargo" | "rustup" | "rustc") {
        RUSTUP_INSTALL.to_owned()
    } else if piece == "brew" {
        HOMEBREW_INSTALL.to_owned()
    } else {
        format!("brew install {piece}")
    }
}

/// Error returned when a toolchain check is invoked on an unsupported build host.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolchainCheckError {
    /// The given build host OS is not supported for this check.
    UnsupportedBuildHost(BuildHostOs),
}

impl fmt::Display for ToolchainCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedBuildHost(os) => {
                write!(f, "toolchain check is not supported on build host {os:?}")
            }
        }
    }
}

impl std::error::Error for ToolchainCheckError {}

/// Category of a missing toolchain component.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Command-line executable tool (for example `clang`, `git`, `cargo`).
    Tool,
    /// Shared or static system library.
    Library,
    /// SDL3 development headers/library.
    Sdl3,
    /// Homebrew formula on macOS.
    Formula,
    /// Microsoft Visual C++ Build Tools on Windows.
    Msvc,
    /// Apple Xcode or Command Line Tools on macOS.
    Xcode,
}

/// A single prerequisite checked by [`check`] or [`ios_preflight`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    /// Logical identifier (for example `"clang"`, `"git"`, `"sdl3"`, `"vulkan-loader"`).
    pub name: String,
    /// Kind of prerequisite.
    pub kind: Kind,
    /// Optional explicit library filename (used for [`Kind::Library`] and [`Kind::Formula`]).
    pub file: Option<String>,
    /// Whether this requirement is a development (`-dev`/`-devel`) package on Linux.
    pub dev: bool,
}

impl Piece {
    /// Creates a command-line tool prerequisite.
    pub fn tool(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: Kind::Tool,
            file: None,
            dev: false,
        }
    }

    /// Creates a system library prerequisite with its expected library filename.
    pub fn library(name: impl Into<String>, file: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: Kind::Library,
            file: Some(file.into()),
            dev: true,
        }
    }

    /// Creates an SDL3 development prerequisite.
    pub fn sdl3() -> Self {
        Self {
            name: "sdl3".to_owned(),
            kind: Kind::Sdl3,
            file: None,
            dev: true,
        }
    }

    /// Creates a macOS Homebrew formula prerequisite.
    pub fn formula(name: impl Into<String>, file: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: Kind::Formula,
            file: Some(file.into()),
            dev: false,
        }
    }

    /// Creates a Windows MSVC Build Tools prerequisite.
    pub fn msvc() -> Self {
        Self {
            name: "msvc".to_owned(),
            kind: Kind::Msvc,
            file: None,
            dev: false,
        }
    }

    /// Creates a macOS Xcode / Command Line Tools prerequisite.
    pub fn xcode() -> Self {
        Self {
            name: "xcode".to_owned(),
            kind: Kind::Xcode,
            file: None,
            dev: false,
        }
    }
}

/// Diagnostic entry describing one missing toolchain prerequisite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    /// Name of the missing tool, library, formula, or SDK.
    pub name: String,
    /// Kind of prerequisite that was missing.
    pub kind: Kind,
    /// Actionable OS-specific installation hint.
    pub hint: String,
}

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "missing {} ({:?}): {}", self.name, self.kind, self.hint)
    }
}

/// Abstraction for executing external probe commands (such as `vswhere`, `xcode-select`, `rustc`).
pub trait Probe {
    /// Runs `program` with `args` and returns its stdout on exit status 0.
    fn run(&self, program: &OsStr, args: &[&OsStr]) -> Option<String>;
}

impl<F> Probe for F
where
    F: Fn(&OsStr, &[&OsStr]) -> Option<String>,
{
    fn run(&self, program: &OsStr, args: &[&OsStr]) -> Option<String> {
        self(program, args)
    }
}

/// Live process-spawning implementation of [`Probe`].
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessProbe;

impl Probe for ProcessProbe {
    fn run(&self, program: &OsStr, args: &[&OsStr]) -> Option<String> {
        let output = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        String::from_utf8(output.stdout).ok()
    }
}

/// Snapshot of environment variables and extra search paths used to probe a build host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolEnv {
    /// Build host OS.
    pub os: BuildHostOs,
    /// Host CPU architecture (defaults to `std::env::consts::ARCH`).
    pub host_arch: String,
    /// Directories parsed from `PATH`.
    pub path: Vec<PathBuf>,
    /// Extra directories prepended/appended when searching for tools.
    pub extra_dirs: Vec<PathBuf>,
    /// Value of `HOME` (or `USERPROFILE` on Windows).
    pub home: Option<PathBuf>,
    /// Value of `CARGO_HOME`.
    pub cargo_home: Option<PathBuf>,
    /// Value of `ProgramFiles(x86)` on Windows.
    pub program_files_x86: Option<PathBuf>,
    /// Value of `HOMEBREW_PREFIX` on macOS.
    pub homebrew_prefix: Option<PathBuf>,
    /// Contents of `/etc/os-release` on Linux.
    pub os_release: String,
}

impl ToolEnv {
    /// Builds a [`ToolEnv`] from explicit environment values (useful for deterministic tests).
    pub fn from_vars(
        os: BuildHostOs,
        path_var: Option<&str>,
        home: Option<PathBuf>,
        cargo_home: Option<PathBuf>,
        program_files_x86: Option<PathBuf>,
        homebrew_prefix: Option<PathBuf>,
        os_release: impl Into<String>,
    ) -> Self {
        let sep = if os == BuildHostOs::Windows { ';' } else { ':' };
        let path = path_var
            .map(|raw| {
                raw.split(sep)
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            os,
            host_arch: std::env::consts::ARCH.to_owned(),
            path,
            extra_dirs: Vec::new(),
            home,
            cargo_home,
            program_files_x86,
            homebrew_prefix,
            os_release: os_release.into(),
        }
    }

    /// Captures a [`ToolEnv`] from the current process environment.
    pub fn from_process() -> Self {
        let os = BuildHostOs::current();
        let path_var = std::env::var("PATH").ok();
        let home = std::env::var_os("HOME")
            .or_else(|| std::env::var_os("USERPROFILE"))
            .map(PathBuf::from);
        let cargo_home = std::env::var_os("CARGO_HOME").map(PathBuf::from);
        let program_files_x86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from);
        let homebrew_prefix = std::env::var_os("HOMEBREW_PREFIX").map(PathBuf::from);
        let os_release = if os == BuildHostOs::Linux {
            std::fs::read_to_string("/etc/os-release").unwrap_or_default()
        } else {
            String::new()
        };
        Self::from_vars(
            os,
            path_var.as_deref(),
            home,
            cargo_home,
            program_files_x86,
            homebrew_prefix,
            os_release,
        )
    }

    /// Returns a copy of this environment with additional tool search directories.
    pub fn with_extra_dirs<I, P>(mut self, dirs: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.extra_dirs.extend(dirs.into_iter().map(Into::into));
        self
    }

    /// Overrides the host architecture string (for example `"x86_64"` or `"aarch64"`).
    pub fn with_host_arch(mut self, arch: impl Into<String>) -> Self {
        self.host_arch = arch.into();
        self
    }

    /// Returns standard fallback bin directories outside `PATH` for this OS.
    pub fn fallback_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(cargo) = cargo_dir(self) {
            dirs.push(cargo);
        }
        match self.os {
            BuildHostOs::Mac => {
                if let Some(prefix) = &self.homebrew_prefix {
                    dirs.push(prefix.join("bin"));
                }
                for prefix in HOMEBREW_PREFIXES {
                    dirs.push(Path::new(prefix).join("bin"));
                }
                dirs.push(PathBuf::from("/usr/bin"));
            }
            BuildHostOs::Linux => {
                if let Some(home) = &self.home {
                    dirs.push(home.join(".local").join("bin"));
                }
                dirs.push(PathBuf::from("/usr/local/bin"));
                dirs.push(PathBuf::from("/usr/bin"));
            }
            BuildHostOs::Windows | BuildHostOs::Android | BuildHostOs::Ios => {}
        }
        dirs
    }

    /// Searches `PATH`, extra directories, and OS fallback directories for `name`.
    pub fn find_tool(&self, name: &str) -> Option<PathBuf> {
        find_tool(self, name)
    }

    /// Returns candidate library search prefixes (Homebrew, `/usr/local`, `/usr`).
    pub fn prefixes(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        match self.os {
            BuildHostOs::Mac => {
                if let Some(prefix) = &self.homebrew_prefix {
                    out.push(prefix.clone());
                }
                for prefix in HOMEBREW_PREFIXES {
                    let p = PathBuf::from(prefix);
                    if !out.contains(&p) {
                        out.push(p);
                    }
                }
            }
            BuildHostOs::Linux => {
                out.push(PathBuf::from("/usr/local"));
                out.push(PathBuf::from("/usr"));
            }
            BuildHostOs::Windows | BuildHostOs::Android | BuildHostOs::Ios => {}
        }
        for dir in &self.extra_dirs {
            if let Some(prefix) = prefix_of(dir) {
                if !out.contains(&prefix) {
                    out.push(prefix);
                }
            }
        }
        out
    }
}

/// Returns candidate executable filenames for `name` on `os`.
pub fn executables(name: &str, os: BuildHostOs) -> Vec<String> {
    if os != BuildHostOs::Windows {
        return vec![name.to_owned()];
    }
    let lower = name.to_ascii_lowercase();
    if EXECUTABLE_SUFFIXES.iter().any(|ext| lower.ends_with(ext)) {
        return vec![name.to_owned()];
    }
    EXECUTABLE_SUFFIXES
        .iter()
        .map(|ext| format!("{name}{ext}"))
        .collect()
}

/// Locates an executable `name` inside `env`'s search directories.
pub fn find_tool(env: &ToolEnv, name: &str) -> Option<PathBuf> {
    let candidates = executables(name, env.os);
    for dir in env
        .path
        .iter()
        .chain(env.extra_dirs.iter())
        .chain(env.fallback_dirs().iter())
    {
        for exe in &candidates {
            let path = dir.join(exe);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

/// Extracts the prefix directory above a `bin` directory (for example `/opt/homebrew/bin` -> `/opt/homebrew`).
pub fn prefix_of(bin_dir: &Path) -> Option<PathBuf> {
    let name = bin_dir.file_name()?.to_str()?;
    if name.eq_ignore_ascii_case("bin") {
        bin_dir.parent().map(Path::to_path_buf)
    } else {
        None
    }
}

/// Verifies that `name` is present on disk and optionally responds cleanly to `--version`.
pub fn probe_tool(env: &ToolEnv, name: &str, probe: &dyn Probe) -> bool {
    let Some(path) = find_tool(env, name) else {
        return false;
    };
    probe
        .run(path.as_os_str(), &[OsStr::new("--version")])
        .is_some()
}

/// Returns the Cargo bin directory inferred from `CARGO_HOME` or `HOME/.cargo/bin`.
pub fn cargo_dir(env: &ToolEnv) -> Option<PathBuf> {
    if let Some(cargo_home) = &env.cargo_home {
        return Some(cargo_home.join("bin"));
    }
    env.home.as_ref().map(|h| h.join(".cargo").join("bin"))
}

/// Locates the `brew` binary on macOS.
pub fn find_brew(env: &ToolEnv) -> Option<PathBuf> {
    find_tool(env, "brew")
}

/// Resolves the active Homebrew prefix on macOS.
pub fn homebrew_prefix(env: &ToolEnv) -> Option<PathBuf> {
    if let Some(prefix) = &env.homebrew_prefix {
        if prefix.is_dir() {
            return Some(prefix.clone());
        }
    }
    if let Some(brew) = find_brew(env) {
        if let Some(parent) = brew.parent().and_then(prefix_of) {
            return Some(parent);
        }
    }
    HOMEBREW_PREFIXES
        .iter()
        .map(PathBuf::from)
        .find(|p| p.is_dir())
}

/// Checks whether a Homebrew formula's library file is installed under the active prefix.
pub fn formula_installed(env: &ToolEnv, formula: &str, file: &str) -> bool {
    let Some(prefix) = homebrew_prefix(env) else {
        return false;
    };
    let opt_lib = prefix.join("opt").join(formula).join("lib").join(file);
    let root_lib = prefix.join("lib").join(file);
    opt_lib.is_file() || root_lib.is_file()
}

/// Checks whether Visual Studio MSVC Build Tools are available on Windows via `vswhere.exe`.
pub fn has_msvc_tools(env: &ToolEnv, probe: &dyn Probe) -> bool {
    if env.os != BuildHostOs::Windows {
        return false;
    }
    let Some(pf86) = &env.program_files_x86 else {
        return false;
    };
    let vswhere = vswhere_path(pf86);
    if !vswhere.is_file() {
        return false;
    }
    let args = vswhere_args(&env.host_arch);
    let os_args: Vec<&OsStr> = args.iter().map(OsStr::new).collect();
    probe
        .run(vswhere.as_os_str(), &os_args)
        .is_some_and(|out| out.lines().any(|line| !line.trim().is_empty()))
}

/// Checks whether Apple Xcode / Command Line Tools are installed on macOS.
pub fn has_xcode(env: &ToolEnv, probe: &dyn Probe) -> bool {
    if env.os != BuildHostOs::Mac {
        return false;
    }
    if Path::new(COMMAND_LINE_TOOLS).is_dir() {
        return true;
    }
    probe
        .run(OsStr::new("xcode-select"), &[OsStr::new("-p")])
        .is_some_and(|out| !out.trim().is_empty())
}

/// Checks whether SDL3 headers/library are present under any search prefix.
pub fn has_sdl3(env: &ToolEnv) -> bool {
    let candidates: &[&str] = match env.os {
        BuildHostOs::Mac => &["libSDL3.dylib", "libSDL3.a"],
        BuildHostOs::Linux => &["libSDL3.so", "libSDL3.a"],
        BuildHostOs::Windows => &["SDL3.lib", "SDL3.dll"],
        BuildHostOs::Android | BuildHostOs::Ios => &[],
    };
    env.prefixes()
        .iter()
        .any(|prefix| candidates.iter().any(|file| library_in(prefix, file)))
}

/// Checks whether a library file exists under any of `env`'s search prefixes.
pub fn has_library(env: &ToolEnv, file: &str) -> bool {
    env.prefixes().iter().any(|prefix| library_in(prefix, file))
}

/// Checks standard library subdirectories inside `prefix` for `file`.
pub fn library_in(prefix: &Path, file: &str) -> bool {
    const SUBDIRS: [&str; 4] = [
        "lib",
        "lib64",
        "lib/x86_64-linux-gnu",
        "lib/aarch64-linux-gnu",
    ];
    SUBDIRS
        .iter()
        .any(|sub| prefix.join(sub).join(file).is_file())
}

/// Returns the OS-appropriate installation hint for `piece` under `env`.
pub fn install_hint(env: &ToolEnv, piece: &Piece) -> String {
    match env.os {
        BuildHostOs::Linux => {
            let family = distro(&env.os_release);
            linux_install_hint(&piece.name, piece.dev, family)
        }
        BuildHostOs::Windows => match piece.kind {
            Kind::Msvc => VS_BUILD_TOOLS_INSTALL.to_owned(),
            _ => windows_install_hint(&piece.name),
        },
        BuildHostOs::Mac => match piece.kind {
            Kind::Xcode => XCODE_CLT_INSTALL.to_owned(),
            _ => macos_install_hint(&piece.name),
        },
        BuildHostOs::Android | BuildHostOs::Ios => {
            format!("install {} on a supported desktop build host", piece.name)
        }
    }
}

/// Checks all requested `pieces` against `env` and `probe`, returning any missing items.
pub fn check(
    env: &ToolEnv,
    pieces: &[Piece],
    probe: &dyn Probe,
) -> Result<Vec<Missing>, ToolchainCheckError> {
    if matches!(env.os, BuildHostOs::Android | BuildHostOs::Ios) {
        return Err(ToolchainCheckError::UnsupportedBuildHost(env.os));
    }
    let mut missing = Vec::new();
    for piece in pieces {
        let ok = match piece.kind {
            Kind::Tool => find_tool(env, &piece.name).is_some(),
            Kind::Library => piece
                .file
                .as_deref()
                .is_some_and(|file| has_library(env, file)),
            Kind::Sdl3 => has_sdl3(env),
            Kind::Formula => piece
                .file
                .as_deref()
                .is_some_and(|file| formula_installed(env, &piece.name, file)),
            Kind::Msvc => has_msvc_tools(env, probe),
            Kind::Xcode => has_xcode(env, probe),
        };
        if !ok {
            missing.push(Missing {
                name: piece.name.clone(),
                kind: piece.kind,
                hint: install_hint(env, piece),
            });
        }
    }
    Ok(missing)
}

/// Checks macOS prerequisites for cross-compiling to [`IOS_DEVICE_TARGET`].
pub fn ios_preflight(
    env: &ToolEnv,
    probe: &dyn Probe,
) -> Result<Vec<Missing>, ToolchainCheckError> {
    if env.os != BuildHostOs::Mac {
        return Err(ToolchainCheckError::UnsupportedBuildHost(env.os));
    }
    let mut missing = Vec::new();
    let dev_dir = probe
        .run(OsStr::new("xcode-select"), &[OsStr::new("-p")])
        .unwrap_or_default();
    let has_full_xcode = !dev_dir.trim().is_empty()
        && !dev_dir.trim().starts_with(COMMAND_LINE_TOOLS)
        && dev_dir.contains("Xcode");
    if !has_full_xcode {
        missing.push(Missing {
            name: "xcode".to_owned(),
            kind: Kind::Xcode,
            hint: XCODE_APP_INSTALL.to_owned(),
        });
    }
    let targets = probe
        .run(
            OsStr::new("rustup"),
            &[
                OsStr::new("target"),
                OsStr::new("list"),
                OsStr::new("--installed"),
            ],
        )
        .unwrap_or_default();
    if !targets.lines().any(|line| line.trim() == IOS_DEVICE_TARGET) {
        missing.push(Missing {
            name: IOS_DEVICE_TARGET.to_owned(),
            kind: Kind::Tool,
            hint: format!("rustup target add {IOS_DEVICE_TARGET}"),
        });
    }
    Ok(missing)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

    fn temp_dir(label: &str) -> PathBuf {
        let base = std::env::temp_dir()
            .canonicalize()
            .unwrap_or_else(|_| std::env::temp_dir());
        let id = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!("oot-tc-{label}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, b"").unwrap();
    }

    #[test]
    fn distro_detects_steamos_before_arch() {
        let os_release = "ID=steamos\nID_LIKE=arch\nPRETTY_NAME=\"SteamOS\"\n";
        assert!(is_steamos(os_release));
        assert_eq!(distro(os_release), Distro::SteamOs);
    }

    #[test]
    fn distro_detects_debian_fedora_arch_and_other() {
        assert_eq!(distro("ID=ubuntu\nID_LIKE=debian\n"), Distro::Debian);
        assert_eq!(distro("ID=\"fedora\"\n"), Distro::Fedora);
        assert_eq!(distro("ID=endeavouros\nID_LIKE=\"arch\"\n"), Distro::Arch);
        assert_eq!(distro("ID=alpine\n"), Distro::Other);
    }

    #[test]
    fn linux_package_maps_dev_and_clangpp() {
        assert_eq!(linux_package("clang++", false, Distro::Debian), "clang");
        assert_eq!(linux_package("sdl3", true, Distro::Debian), "libsdl3-dev");
        assert_eq!(linux_package("sdl3", true, Distro::Fedora), "SDL3-devel");
        assert_eq!(linux_package("sdl3", true, Distro::Arch), "sdl3");
        assert_eq!(
            linux_package("libvulkan", true, Distro::Debian),
            "libvulkan-dev"
        );
        assert_eq!(
            linux_package("libvulkan", true, Distro::Fedora),
            "libvulkan-devel"
        );
    }

    #[test]
    fn linux_install_hint_formats_steamos_distrobox() {
        let hint = linux_install_hint("cmake", false, Distro::SteamOs);
        assert!(hint.contains("distrobox enter craft-build -- sudo pacman -S cmake"));
        assert_eq!(
            linux_install_hint("cargo", false, Distro::SteamOs),
            RUSTUP_INSTALL
        );
    }

    #[test]
    fn vswhere_path_and_component_selection() {
        let pf = Path::new("C:\\Program Files (x86)");
        assert!(vswhere_path(pf).ends_with("vswhere.exe"));
        assert_eq!(
            vswhere_msvc_component("x86_64"),
            "Microsoft.VisualStudio.Component.VC.Tools.x86.x64"
        );
        assert_eq!(
            vswhere_msvc_component("aarch64"),
            "Microsoft.VisualStudio.Component.VC.Tools.ARM64"
        );
        assert_eq!(
            vswhere_args("arm64")[3],
            "Microsoft.VisualStudio.Component.VC.Tools.ARM64"
        );
    }

    #[test]
    fn windows_install_hints_use_winget_when_known() {
        assert_eq!(windows_winget_id("git"), Some(WINGET_GIT));
        assert_eq!(windows_winget_id("cargo"), Some(WINGET_RUSTUP));
        assert_eq!(windows_install_hint("git"), "winget install Git.Git");
        assert!(windows_install_hint("ninja").contains("no winget package"));
    }

    #[test]
    fn macos_install_hints_cover_xcode_rustup_brew_and_formula() {
        assert_eq!(macos_install_hint("clang"), XCODE_CLT_INSTALL);
        assert_eq!(macos_install_hint("cargo"), RUSTUP_INSTALL);
        assert_eq!(macos_install_hint("brew"), HOMEBREW_INSTALL);
        assert_eq!(macos_install_hint("cmake"), "brew install cmake");
    }

    #[test]
    fn executables_adds_windows_suffixes() {
        assert_eq!(executables("git", BuildHostOs::Linux), vec!["git"]);
        assert_eq!(
            executables("git", BuildHostOs::Windows),
            vec!["git.exe", "git.cmd", "git.bat"]
        );
        assert_eq!(
            executables("git.EXE", BuildHostOs::Windows),
            vec!["git.EXE"]
        );
    }

    #[test]
    fn find_tool_and_probe_tool_work_in_temp_dir() {
        let dir = temp_dir("find-tool");
        let bin = dir.join("bin");
        let fake_git = bin.join("git");
        touch(&fake_git);
        let env = ToolEnv::from_vars(
            BuildHostOs::Linux,
            Some(bin.to_str().unwrap()),
            Some(dir.clone()),
            None,
            None,
            None,
            "ID=debian",
        );
        assert_eq!(find_tool(&env, "git"), Some(fake_git.clone()));
        assert_eq!(prefix_of(&bin), Some(dir.clone()));
        assert!(probe_tool(&env, "git", &|_: &OsStr, args: &[&OsStr]| {
            (args == [OsStr::new("--version")]).then(|| "git version 2.40".to_owned())
        }));
        assert!(!probe_tool(&env, "missing", &|_: &OsStr, _: &[&OsStr]| {
            Some(String::new())
        }));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn has_msvc_tools_uses_vswhere_probe() {
        let dir = temp_dir("msvc");
        touch(&vswhere_path(&dir));
        let env = ToolEnv::from_vars(
            BuildHostOs::Windows,
            None,
            None,
            None,
            Some(dir.clone()),
            None,
            "",
        )
        .with_host_arch("x86_64");
        assert!(has_msvc_tools(&env, &|prog: &OsStr, args: &[&OsStr]| {
            assert!(prog.to_string_lossy().ends_with("vswhere.exe"));
            assert_eq!(
                args[3],
                OsStr::new("Microsoft.VisualStudio.Component.VC.Tools.x86.x64")
            );
            Some("C:\\VS\\2022\\BuildTools\n".to_owned())
        }));
        assert!(!has_msvc_tools(&env, &|_: &OsStr, _: &[&OsStr]| Some(
            "   \n".to_owned()
        )));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formula_installed_and_library_in_detect_temp_prefix() {
        let dir = temp_dir("brew");
        let formula_lib = dir
            .join("opt")
            .join("molten-vk")
            .join("lib")
            .join("libMoltenVK.dylib");
        let sdl = dir.join("lib").join("libSDL3.dylib");
        touch(&formula_lib);
        touch(&sdl);
        let env = ToolEnv::from_vars(
            BuildHostOs::Mac,
            None,
            None,
            None,
            None,
            Some(dir.clone()),
            "",
        );
        assert!(formula_installed(&env, "molten-vk", "libMoltenVK.dylib"));
        assert!(!formula_installed(
            &env,
            "vulkan-loader",
            "libvulkan.1.dylib"
        ));
        assert!(has_sdl3(&env));
        assert!(library_in(&dir, "libSDL3.dylib"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn check_reports_missing_and_rejects_mobile_hosts() {
        let env = ToolEnv::from_vars(
            BuildHostOs::Linux,
            Some("/nonexistent-oot-bin"),
            None,
            None,
            None,
            None,
            "ID=debian",
        );
        let missing = check(
            &env,
            &[Piece::tool("cmake"), Piece::sdl3()],
            &|_: &OsStr, _: &[&OsStr]| None,
        )
        .unwrap();
        assert_eq!(missing.len(), 2);
        assert!(missing[0].hint.contains("sudo apt install cmake"));
        assert!(missing[1].hint.contains("libsdl3-dev"));

        let android = ToolEnv::from_vars(BuildHostOs::Android, None, None, None, None, None, "");
        assert_eq!(
            check(&android, &[], &|_: &OsStr, _: &[&OsStr]| None),
            Err(ToolchainCheckError::UnsupportedBuildHost(
                BuildHostOs::Android
            ))
        );
    }

    #[test]
    fn ios_preflight_requires_mac_full_xcode_and_target() {
        let linux = ToolEnv::from_vars(BuildHostOs::Linux, None, None, None, None, None, "");
        assert_eq!(
            ios_preflight(&linux, &|_: &OsStr, _: &[&OsStr]| None),
            Err(ToolchainCheckError::UnsupportedBuildHost(
                BuildHostOs::Linux
            ))
        );

        let mac = ToolEnv::from_vars(BuildHostOs::Mac, None, None, None, None, None, "");
        let missing = ios_preflight(&mac, &|prog: &OsStr, _: &[&OsStr]| {
            if prog == OsStr::new("xcode-select") {
                Some(format!("{COMMAND_LINE_TOOLS}\n"))
            } else {
                Some("aarch64-apple-darwin\n".to_owned())
            }
        })
        .unwrap();
        assert_eq!(missing.len(), 2);
        assert_eq!(missing[0].hint, XCODE_APP_INSTALL);
        assert!(missing[1].hint.contains(IOS_DEVICE_TARGET));

        let ready = ios_preflight(&mac, &|prog: &OsStr, _: &[&OsStr]| {
            if prog == OsStr::new("xcode-select") {
                Some("/Applications/Xcode.app/Contents/Developer\n".to_owned())
            } else {
                Some(format!("{IOS_DEVICE_TARGET}\n"))
            }
        })
        .unwrap();
        assert!(ready.is_empty());
    }

    #[test]
    fn simulated_windows_path_semicolon_and_no_unix_hints() {
        let dir = temp_dir("win-sim");
        let dir_a = dir.join("a");
        let dir_b = dir.join("b");
        let fake_git = dir_b.join("git.cmd");
        touch(&fake_git);
        let path_var = format!("{};{}", dir_a.display(), dir_b.display());
        let env = ToolEnv::from_vars(
            BuildHostOs::Windows,
            Some(&path_var),
            None,
            None,
            None,
            None,
            "",
        );
        assert_eq!(find_tool(&env, "git"), Some(fake_git));
        let missing = check(
            &env,
            &[Piece::tool("cargo"), Piece::tool("ninja"), Piece::msvc()],
            &|_: &OsStr, _: &[&OsStr]| None,
        )
        .unwrap();
        assert_eq!(missing.len(), 3);
        for m in &missing {
            let lower = m.hint.to_ascii_lowercase();
            assert!(
                !lower.contains("sudo"),
                "unexpected sudo in hint: {}",
                m.hint
            );
            assert!(
                !lower.contains("apt "),
                "unexpected apt in hint: {}",
                m.hint
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
