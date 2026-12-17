// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Pure macOS `~/Library/Application Support/OOT-Universal` layout resolution,
//! deterministic `.app` bundle release allowlist verification, and fail-closed
//! ProjectReLink game executable resolution.
//!
//! ## Remaining / Implementation Guide (`U11`, `M17`, `M19`)
//! - **Implemented today:** Desktop macOS `~/Library/Application Support/OOT-Universal`
//!   layout resolution (`resolve_macos_layout`), iOS/iPadOS app-sandbox container layout
//!   resolution (`IosContainerLayout`, `resolve_ios_container_layout`), symlinkless macOS
//!   and flat iOS `.app` release allowlist verification (`verify_macos_release_dir`,
//!   `verify_ios_app_bundle_entries`, `verify_ios_app_bundle_dir`), and fail-closed macOS
//!   game executable resolution (`resolve_macos_game_executable`).
//! - **Remaining (`M17`):** Physical iPhone/iPad UIKit/Foundation container URL wiring and
//!   on-device hardware acceptance.
//! - **Invariants to preserve:** `R28`/`M10` (reject game dumps, keys, and prebuilt game or
//!   renderer dylibs; redact host paths in user-facing errors) and symlink-ancestor refusal.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::apple_metal::{audit_macos_app_bundle_dir, MacBundleViolation};

/// Canonical application folder name below `~/Library/Application Support`.
pub const MACOS_APP_DIR_NAME: &str = "OOT-Universal";

/// Canonical macOS application bundle directory name.
pub const MACOS_APP_BUNDLE_NAME: &str = "OOT-Universal.app";

/// Maximum number of entries inspected during a macOS `.app` release audit.
pub const MAX_MACOS_RELEASE_ENTRIES: usize = 512;

/// Maximum directory nesting depth traversed by [`verify_macos_release_dir`].
pub const MAX_MACOS_RELEASE_DEPTH: usize = 8;

/// Default required relative file paths inside a packaged macOS `.app` bundle.
pub const REQUIRED_MACOS_RELEASE_FILES: [&str; 4] = [
    "Contents/Info.plist",
    "Contents/MacOS/oot-universal",
    "Contents/Resources/NOTICE.txt",
    "Contents/Resources/package.manifest",
];

/// Default optional companion binaries and icon assets permitted inside a macOS `.app` bundle.
pub const OPTIONAL_MACOS_RELEASE_FILES: [&str; 3] = [
    "Contents/MacOS/oot-launcher-ui",
    "Contents/MacOS/oot-install",
    "Contents/Resources/AppIcon.icns",
];

/// Required directories inside a portable symlinkless macOS `.app` bundle.
pub const REQUIRED_MACOS_RELEASE_DIRS: [&str; 4] = [
    "Contents",
    "Contents/MacOS",
    "Contents/Frameworks",
    "Contents/Resources",
];

/// Required flat relative file paths inside a packaged iOS `OOT-Universal.app` bundle (`U11`, `M17`).
pub const IOS_REQUIRED_BUNDLE_FILES: [&str; 4] = [
    "Info.plist",
    "OOT-Universal",
    "NOTICE.txt",
    "package.manifest",
];

/// Optional flat relative file paths permitted inside a packaged iOS `OOT-Universal.app` bundle.
pub const IOS_OPTIONAL_BUNDLE_FILES: [&str; 3] = [
    "embedded.mobileprovision",
    "AppIcon60x60@2x.png",
    "AppIcon76x76@2x~ipad.png",
];

/// Forbidden extensions representing game dumps, keys, firmware, or user saves (`R28`, `M10`).
const FORBIDDEN_EXTS: [&str; 18] = [
    "nsp", "nsz", "xci", "xcz", "nca", "nup", "nro", "nso", "nacp", "npdm", "tik", "cert", "keys",
    "key", "sav", "z64", "n64", "v64",
];

/// Forbidden exact lowercase basenames barred from macOS release `.app` bundles (`R28`, `M10`).
const FORBIDDEN_NAMES: [&str; 19] = [
    "prod.keys",
    "title.keys",
    "dev.keys",
    "console.keys",
    "romfs.img",
    "romfs.bin",
    "firmware.zip",
    "image.bin",
    "relink",
    "relink-game",
    "relink_game.dylib",
    "librelink_game.dylib",
    "relink_vk.dylib",
    "librelink_vk.dylib",
    "relink_metal.dylib",
    "librelink_metal.dylib",
    "relink_vk.so",
    "relink_vk.dll",
    "oot_game.dll",
];

/// Errors returned while resolving macOS per-user application and save layouts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacosPathError {
    /// Supplied home directory path was empty.
    EmptyHome,
    /// Supplied home directory path was relative rather than absolute.
    RelativeHome(PathBuf),
    /// Supplied home directory path contained a NUL byte, newline, or ASCII control character.
    ControlOrNul(PathBuf),
    /// Supplied home directory path contained `.` or `..` traversal segments.
    Traversal(PathBuf),
    /// Supplied home directory path named a bare filesystem root (`/`).
    FilesystemRoot(PathBuf),
    /// Supplied home directory or one of its existing ancestors was a symlink or reparse point.
    SymlinkAncestor(PathBuf),
    /// An existing ancestor of the supplied home directory was not a directory.
    NotADirectory(PathBuf),
    /// Filesystem I/O error while inspecting ancestors of the supplied home directory.
    Io {
        /// Path that triggered the I/O failure.
        path: String,
        /// Error description.
        message: String,
    },
}

impl fmt::Display for MacosPathError {
    /// Formats a path-free plain-language diagnostic for macOS/iOS layout resolution errors (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyHome => f.write_str("Apple root directory path must not be empty"),
            Self::RelativeHome(_) => f.write_str("Apple root directory path must be absolute"),
            Self::ControlOrNul(_) => {
                f.write_str("Apple root directory path contains NUL, newline, or control byte")
            }
            Self::Traversal(_) => {
                f.write_str("Apple root directory path must not contain `.` or `..` traversal")
            }
            Self::FilesystemRoot(_) => f.write_str(
                "Apple root directory path must name a directory below the filesystem root",
            ),
            Self::SymlinkAncestor(_) => f.write_str("refusing symlink or reparse-point ancestor"),
            Self::NotADirectory(_) => f.write_str("expected real directory along Apple root path"),
            Self::Io { .. } => f.write_str("filesystem I/O error while inspecting Apple root path"),
        }
    }
}

impl std::error::Error for MacosPathError {}

/// Resolved per-user macOS directory layout derived from a validated user `home_dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosLayout {
    /// `<home>/Library/Application Support/OOT-Universal`.
    pub app_support_dir: PathBuf,
    /// `<home>/Library/Application Support/OOT-Universal/app`.
    pub install_root: PathBuf,
    /// `<home>/Applications/OOT-Universal.app`.
    pub applications_bundle: PathBuf,
    /// `<home>/Library/Application Support/OOT-Universal/saves`.
    pub saves_dir: PathBuf,
    /// `<home>/Library/Application Support/OOT-Universal/save-backups`.
    pub save_backups_dir: PathBuf,
    /// `<home>/Library/Application Support/OOT-Universal/builds`.
    pub builds_dir: PathBuf,
    /// `<home>/Library/Application Support/OOT-Universal/settings.json`.
    pub settings_file: PathBuf,
}

impl MacosLayout {
    /// Returns `<install_root>/versions`.
    pub fn versions_dir(&self) -> PathBuf {
        self.install_root.join("versions")
    }

    /// Returns `<install_root>/current`.
    pub fn current_dir(&self) -> PathBuf {
        self.install_root.join("current")
    }

    /// Returns `<install_root>/current/OOT-Universal.app`.
    pub fn current_bundle(&self) -> PathBuf {
        self.current_dir().join(MACOS_APP_BUNDLE_NAME)
    }

    /// Returns `<install_root>/install-state.json`.
    pub fn state_file(&self) -> PathBuf {
        self.install_root.join("install-state.json")
    }

    /// Returns `<install_root>/versions/<version>`.
    pub fn version_dir(&self, version: &str) -> PathBuf {
        self.versions_dir().join(version)
    }

    /// Returns `<install_root>/versions/<version>/OOT-Universal.app`.
    pub fn version_bundle(&self, version: &str) -> PathBuf {
        self.version_dir(version).join(MACOS_APP_BUNDLE_NAME)
    }
}

/// Returns `true` when `meta` is a symlink or any Win32 reparse point (`0x0400`).
fn is_symlink_or_reparse_meta(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if crate::windows_paths::has_win32_reparse_attribute(meta.file_attributes()) {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Resolves the per-user macOS application, install, save, backup, build, and settings layout
/// rooted at `home_dir`.
///
/// Rejects empty, relative, NUL/newline/control-containing, `..`/`.`-traversing, filesystem-root,
/// or symlink-ancestor paths.
pub fn resolve_macos_layout(home_dir: &Path) -> Result<MacosLayout, MacosPathError> {
    let raw = home_dir.as_os_str().as_encoded_bytes();
    if raw.is_empty() {
        return Err(MacosPathError::EmptyHome);
    }
    if raw.iter().any(|&b| b <= 0x1f) {
        return Err(MacosPathError::ControlOrNul(home_dir.to_path_buf()));
    }
    if !home_dir.is_absolute() {
        return Err(MacosPathError::RelativeHome(home_dir.to_path_buf()));
    }
    if raw
        .split(|&b| b == b'/' || b == b'\\')
        .any(|seg| seg == b"." || seg == b"..")
    {
        return Err(MacosPathError::Traversal(home_dir.to_path_buf()));
    }

    let mut saw_normal = false;
    let mut cursor = PathBuf::new();
    for component in home_dir.components() {
        match component {
            Component::Prefix(prefix) => {
                cursor.push(prefix.as_os_str());
                continue;
            }
            Component::RootDir => {
                cursor.push(component.as_os_str());
                continue;
            }
            Component::CurDir | Component::ParentDir => {
                return Err(MacosPathError::Traversal(home_dir.to_path_buf()));
            }
            Component::Normal(seg) => {
                if seg == "." || seg == ".." {
                    return Err(MacosPathError::Traversal(home_dir.to_path_buf()));
                }
                saw_normal = true;
                cursor.push(seg);
            }
        }
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if is_symlink_or_reparse_meta(&meta) {
                    return Err(MacosPathError::SymlinkAncestor(cursor));
                }
                if !meta.file_type().is_dir() {
                    return Err(MacosPathError::NotADirectory(cursor));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(MacosPathError::Io {
                    path: cursor.display().to_string(),
                    message: err.to_string(),
                });
            }
        }
    }

    if !saw_normal {
        return Err(MacosPathError::FilesystemRoot(home_dir.to_path_buf()));
    }

    let app_support_dir = home_dir
        .join("Library")
        .join("Application Support")
        .join(MACOS_APP_DIR_NAME);
    let install_root = app_support_dir.join("app");
    let applications_bundle = home_dir.join("Applications").join(MACOS_APP_BUNDLE_NAME);
    let saves_dir = app_support_dir.join("saves");
    let save_backups_dir = app_support_dir.join("save-backups");
    let builds_dir = app_support_dir.join("builds");
    let settings_file = app_support_dir.join("settings.json");

    Ok(MacosLayout {
        app_support_dir,
        install_root,
        applications_bundle,
        saves_dir,
        save_backups_dir,
        builds_dir,
        settings_file,
    })
}

/// Entry kind observed in a staged macOS `.app` release bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacosEntryKind {
    /// Regular file.
    RegularFile,
    /// Plain directory.
    Directory,
    /// Symbolic link or reparse point.
    Symlink,
    /// Special filesystem object.
    Other,
}

/// One filesystem observation inside a staged macOS `.app` release bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosReleaseEntry {
    /// Relative path from the `.app` bundle root.
    pub relative_path: String,
    /// Kind of filesystem entry observed.
    pub kind: MacosEntryKind,
    /// Size in bytes (`0` for directories).
    pub size_bytes: u64,
}

impl MacosReleaseEntry {
    /// Constructs a regular file entry observation.
    pub fn regular_file(relative_path: impl Into<String>, size_bytes: u64) -> Self {
        Self {
            relative_path: relative_path.into(),
            kind: MacosEntryKind::RegularFile,
            size_bytes,
        }
    }

    /// Constructs a plain directory entry observation.
    pub fn directory(relative_path: impl Into<String>) -> Self {
        Self {
            relative_path: relative_path.into(),
            kind: MacosEntryKind::Directory,
            size_bytes: 0,
        }
    }

    /// Constructs a symlink entry observation.
    pub fn symlink(relative_path: impl Into<String>) -> Self {
        Self {
            relative_path: relative_path.into(),
            kind: MacosEntryKind::Symlink,
            size_bytes: 0,
        }
    }
}

/// Deterministic allowlist policy for verifying a packaged macOS `.app` release bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosReleaseAllowlist {
    /// Required `/`-separated relative file paths.
    required_files: BTreeSet<String>,
    /// Optional `/`-separated relative file paths.
    optional_files: BTreeSet<String>,
    /// Permitted `/`-separated relative directory paths.
    allowed_dirs: BTreeSet<String>,
}

impl Default for MacosReleaseAllowlist {
    /// Returns the default macOS `.app` bundle release allowlist.
    fn default() -> Self {
        Self::app_bundle()
    }
}

impl MacosReleaseAllowlist {
    /// Builds the flat iOS `OOT-Universal.app` bundle release allowlist (`U11`, `M17`).
    pub fn ios_app_bundle() -> Self {
        Self::custom(IOS_REQUIRED_BUNDLE_FILES, IOS_OPTIONAL_BUNDLE_FILES)
    }

    /// Builds the standard macOS `.app` bundle release allowlist.
    pub fn app_bundle() -> Self {
        let mut allowlist =
            Self::custom(REQUIRED_MACOS_RELEASE_FILES, OPTIONAL_MACOS_RELEASE_FILES);
        for dir in REQUIRED_MACOS_RELEASE_DIRS {
            allowlist.allowed_dirs.insert(dir.to_owned());
        }
        allowlist
    }

    /// Builds a custom release allowlist from explicit required and optional file paths.
    pub fn custom<'a>(
        required: impl IntoIterator<Item = &'a str>,
        optional: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        let required_files: BTreeSet<String> = required.into_iter().map(str::to_owned).collect();
        let optional_files: BTreeSet<String> = optional.into_iter().map(str::to_owned).collect();
        let mut allowed_dirs = BTreeSet::new();
        for p in required_files.iter().chain(&optional_files) {
            let mut cur = p.as_str();
            while let Some((parent, _)) = cur.rsplit_once('/') {
                allowed_dirs.insert(parent.to_owned());
                cur = parent;
            }
        }
        Self {
            required_files,
            optional_files,
            allowed_dirs,
        }
    }

    /// Returns the required relative file paths.
    pub fn required_files(&self) -> &BTreeSet<String> {
        &self.required_files
    }

    /// Returns the optional relative file paths.
    pub fn optional_files(&self) -> &BTreeSet<String> {
        &self.optional_files
    }

    /// Returns the permitted relative directory paths.
    pub fn allowed_dirs(&self) -> &BTreeSet<String> {
        &self.allowed_dirs
    }
}

/// Summary of a verified macOS `.app` release bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosReleaseReport {
    /// Canonical `/`-separated relative paths of verified regular files.
    pub verified_files: Vec<String>,
    /// Total byte count across all verified regular files.
    pub total_bytes: u64,
}

/// Verification failures for a packaged macOS `.app` release bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacosReleaseVerifyError {
    /// Entry count or directory depth exceeded bounds.
    TooManyEntries {
        /// Maximum entries allowed.
        limit: usize,
    },
    /// A relative entry path was empty, rooted, traversing, or invalid.
    InvalidRelativePath(String),
    /// A symlink, reparse point, or special file was present.
    ForbiddenNonRegularEntry(String),
    /// Two entries collided under case-insensitive matching (default APFS is case-insensitive).
    CaseCollision {
        /// First observed relative path.
        first: String,
        /// Second colliding relative path.
        second: String,
    },
    /// Game data, `.nsp`/`.xci`/`.nup`/`.nro`, keys, or prebuilt `R28`/`M10` payloads were found.
    ForbiddenContraband(String),
    /// An unlisted stray file or directory was found.
    UnlistedEntry(String),
    /// A packaged file was empty (`0` bytes).
    EmptyRequiredFile(String),
    /// One or more required packaged files were missing.
    MissingRequiredFiles(Vec<String>),
    /// `apple_metal::audit_macos_app_bundle_dir` reported portable bundle violations.
    BundleAuditFailed(Vec<MacBundleViolation>),
    /// Filesystem I/O failure while reading a bundle directory on disk.
    Io {
        /// Path that triggered the I/O failure.
        path: String,
        /// Error description.
        message: String,
    },
}

impl fmt::Display for MacosReleaseVerifyError {
    /// Formats a plain-language diagnostic for a failed macOS `.app` release verification.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyEntries { limit } => write!(f, "macOS bundle exceeds {limit} entries"),
            Self::InvalidRelativePath(p) => write!(f, "invalid relative bundle path `{p}`"),
            Self::ForbiddenNonRegularEntry(p) => {
                write!(f, "forbidden non-regular bundle entry `{p}`")
            }
            Self::CaseCollision { first, second } => {
                write!(f, "case-insensitive collision `{first}` vs `{second}`")
            }
            Self::ForbiddenContraband(p) => {
                write!(f, "forbidden R28/M10 contraband entry `{p}`")
            }
            Self::UnlistedEntry(p) => write!(f, "unlisted stray bundle entry `{p}`"),
            Self::EmptyRequiredFile(p) => write!(f, "empty packaged bundle file `{p}`"),
            Self::MissingRequiredFiles(m) => {
                write!(f, "missing required bundle files: {}", m.join(", "))
            }
            Self::BundleAuditFailed(v) => {
                let rendered: Vec<String> = v.iter().map(ToString::to_string).collect();
                write!(f, "macOS bundle audit failed: {}", rendered.join("; "))
            }
            Self::Io { path, message } => write!(f, "I/O error at `{path}`: {message}"),
        }
    }
}

impl std::error::Error for MacosReleaseVerifyError {}

/// Verifies observed entries of a macOS `.app` bundle against `allowlist`.
pub fn verify_macos_release_entries(
    entries: &[MacosReleaseEntry],
    allowlist: &MacosReleaseAllowlist,
) -> Result<MacosReleaseReport, MacosReleaseVerifyError> {
    if entries.len() > MAX_MACOS_RELEASE_ENTRIES {
        return Err(MacosReleaseVerifyError::TooManyEntries {
            limit: MAX_MACOS_RELEASE_ENTRIES,
        });
    }

    let allowed_dirs_ci: BTreeSet<String> = allowlist
        .allowed_dirs
        .iter()
        .map(|d| d.to_ascii_lowercase())
        .collect();

    let mut seen_ci = BTreeMap::new();
    let mut verified = BTreeSet::new();
    let mut total_bytes = 0u64;

    for e in entries {
        let norm = normalize_rel(&e.relative_path)?;
        let low = norm.to_ascii_lowercase();
        if let Some(first) = seen_ci.insert(low.clone(), norm.clone()) {
            return Err(MacosReleaseVerifyError::CaseCollision {
                first,
                second: norm,
            });
        }
        match e.kind {
            MacosEntryKind::Symlink | MacosEntryKind::Other => {
                return Err(MacosReleaseVerifyError::ForbiddenNonRegularEntry(norm));
            }
            MacosEntryKind::Directory => {
                if is_contraband(&low) {
                    return Err(MacosReleaseVerifyError::ForbiddenContraband(norm));
                }
                if !allowed_dirs_ci.contains(&low) {
                    return Err(MacosReleaseVerifyError::UnlistedEntry(norm));
                }
            }
            MacosEntryKind::RegularFile => {
                if is_contraband(&low) {
                    return Err(MacosReleaseVerifyError::ForbiddenContraband(norm));
                }
                if !allowlist.required_files.contains(&norm)
                    && !allowlist.optional_files.contains(&norm)
                {
                    return Err(MacosReleaseVerifyError::UnlistedEntry(norm));
                }
                if e.size_bytes == 0 {
                    return Err(MacosReleaseVerifyError::EmptyRequiredFile(norm));
                }
                total_bytes = total_bytes.saturating_add(e.size_bytes);
                verified.insert(norm);
            }
        }
    }

    let missing: Vec<String> = allowlist
        .required_files
        .iter()
        .filter(|r| !verified.contains(*r))
        .cloned()
        .collect();
    if !missing.is_empty() {
        return Err(MacosReleaseVerifyError::MissingRequiredFiles(missing));
    }

    Ok(MacosReleaseReport {
        verified_files: verified.into_iter().collect(),
        total_bytes,
    })
}

/// Walks a staged macOS `.app` bundle directory on disk without following symlinks, verifying
/// against `allowlist` and [`audit_macos_app_bundle_dir`].
pub fn verify_macos_release_dir(
    bundle_dir: &Path,
    allowlist: &MacosReleaseAllowlist,
) -> Result<MacosReleaseReport, MacosReleaseVerifyError> {
    let io_err = |p: &Path, e: io::Error| MacosReleaseVerifyError::Io {
        path: p.display().to_string(),
        message: e.to_string(),
    };
    let meta = std::fs::symlink_metadata(bundle_dir).map_err(|e| io_err(bundle_dir, e))?;
    if is_symlink_or_reparse_meta(&meta) || !meta.is_dir() {
        return Err(MacosReleaseVerifyError::ForbiddenNonRegularEntry(
            bundle_dir.display().to_string(),
        ));
    }

    let mut obs = Vec::new();
    walk_release_dir(bundle_dir, "", 0, &mut obs)?;
    let report = verify_macos_release_entries(&obs, allowlist)?;

    let audit = audit_macos_app_bundle_dir(bundle_dir).map_err(|e| io_err(bundle_dir, e))?;
    if !audit.passes() {
        return Err(MacosReleaseVerifyError::BundleAuditFailed(audit.violations));
    }

    Ok(report)
}

/// Recursively collects unfollowed directory entries below `dir`.
fn walk_release_dir(
    dir: &Path,
    prefix: &str,
    depth: usize,
    out: &mut Vec<MacosReleaseEntry>,
) -> Result<(), MacosReleaseVerifyError> {
    if depth > MAX_MACOS_RELEASE_DEPTH {
        return Err(MacosReleaseVerifyError::TooManyEntries {
            limit: MAX_MACOS_RELEASE_ENTRIES,
        });
    }
    let io_err = |p: &Path, e: io::Error| MacosReleaseVerifyError::Io {
        path: p.display().to_string(),
        message: e.to_string(),
    };
    let mut children: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| io_err(dir, e))?
        .collect::<Result<_, _>>()
        .map_err(|e| io_err(dir, e))?;
    children.sort_by_key(|e| e.file_name());

    for child in children {
        if out.len() >= MAX_MACOS_RELEASE_ENTRIES {
            return Err(MacosReleaseVerifyError::TooManyEntries {
                limit: MAX_MACOS_RELEASE_ENTRIES,
            });
        }
        let fname = child.file_name();
        let Some(name) = fname.to_str() else {
            return Err(MacosReleaseVerifyError::InvalidRelativePath(
                child.path().display().to_string(),
            ));
        };
        let rel = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        let meta = std::fs::symlink_metadata(child.path()).map_err(|e| io_err(&child.path(), e))?;
        let ft = meta.file_type();
        if is_symlink_or_reparse_meta(&meta) {
            out.push(MacosReleaseEntry::symlink(rel));
        } else if ft.is_dir() {
            out.push(MacosReleaseEntry::directory(rel.clone()));
            walk_release_dir(&child.path(), &rel, depth + 1, out)?;
        } else if ft.is_file() {
            out.push(MacosReleaseEntry::regular_file(rel, meta.len()));
        } else {
            out.push(MacosReleaseEntry {
                relative_path: rel,
                kind: MacosEntryKind::Other,
                size_bytes: 0,
            });
        }
    }
    Ok(())
}

/// Normalizes a relative bundle entry path to `/` separators and rejects traversal or controls.
fn normalize_rel(raw: &str) -> Result<String, MacosReleaseVerifyError> {
    let bad = || MacosReleaseVerifyError::InvalidRelativePath(raw.to_owned());
    if raw.is_empty()
        || raw.starts_with(['/', '\\'])
        || raw.ends_with(['/', '\\'])
        || raw.contains('\\')
        || raw.chars().any(char::is_control)
    {
        return Err(bad());
    }
    let mut parts = Vec::new();
    for seg in raw.split('/') {
        if matches!(seg, "" | "." | "..") {
            return Err(bad());
        }
        parts.push(seg);
    }
    Ok(parts.join("/"))
}

/// Checks lowercase normalized path against forbidden `R28`/`M10` game/key names and extensions.
fn is_contraband(lower: &str) -> bool {
    if lower
        .split('/')
        .any(|s| matches!(s, "romfs" | "exefs" | "firmware" | "nand" | "keys"))
    {
        return true;
    }
    let base = lower.rsplit('/').next().unwrap_or(lower);
    FORBIDDEN_NAMES.contains(&base)
        || base
            .rsplit_once('.')
            .is_some_and(|(_, ext)| FORBIDDEN_EXTS.contains(&ext))
}

/// Resolves the on-device compiled macOS ProjectReLink game executable inside `generation_dir`
/// in pinned ProjectReLink priority order:
///
/// 1. `generation_dir.join("relink-game")` (source/standalone build layout)
/// 2. `generation_dir.join("bin").join("relink-game")` (packaged `bin/` sublayout; verifies
///    `bin` is a real non-symlink directory)
/// 3. `generation_dir.join("relink")` (legacy fallback)
///
/// Rejects empty, NUL/newline/control-containing, `..`-traversing, non-directory, or
/// symlink/reparse `generation_dir` paths (and symlinked ancestors) with
/// [`io::ErrorKind::InvalidInput`]. If any candidate executable (or `generation_dir.join("bin")`)
/// exists as a symlink or non-regular entry, fails closed immediately with
/// [`io::ErrorKind::InvalidInput`] without falling through to lower-priority candidates. Returns
/// [`io::ErrorKind::NotFound`] when none of the three candidates exist.
pub fn resolve_macos_game_executable(generation_dir: &Path) -> io::Result<PathBuf> {
    let raw = generation_dir.as_os_str().as_encoded_bytes();
    if raw.is_empty() || raw.iter().any(|&b| b <= 0x1f) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "generation directory path must not be empty or contain NUL/control bytes",
        ));
    }
    if raw
        .split(|&b| b == b'/' || b == b'\\')
        .any(|seg| seg == b"..")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "generation directory path must not contain `..` traversal",
        ));
    }

    let mut cursor = PathBuf::new();
    for component in generation_dir.components() {
        match component {
            Component::Prefix(prefix) => {
                cursor.push(prefix.as_os_str());
                continue;
            }
            Component::RootDir | Component::CurDir => {
                cursor.push(component.as_os_str());
                continue;
            }
            Component::ParentDir => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "generation directory path must not contain `..` traversal",
                ));
            }
            Component::Normal(seg) => {
                if seg == ".." {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "generation directory path must not contain `..` traversal",
                    ));
                }
                cursor.push(seg);
            }
        }
        let meta = std::fs::symlink_metadata(&cursor)?;
        if is_symlink_or_reparse_meta(&meta) || !meta.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "generation directory and its ancestors must be real non-symlink directories",
            ));
        }
    }

    let root_meta = std::fs::symlink_metadata(generation_dir)?;
    if is_symlink_or_reparse_meta(&root_meta) || !root_meta.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "generation directory must be a real non-symlink directory",
        ));
    }

    // 1. Direct `<generation_dir>/relink-game`
    let direct = generation_dir.join("relink-game");
    if probe_regular_macos_exe_candidate(&direct)? {
        return Ok(direct);
    }

    // 2. Subdirectory `<generation_dir>/bin/relink-game`
    let bin_dir = generation_dir.join("bin");
    match std::fs::symlink_metadata(&bin_dir) {
        Ok(bin_meta) => {
            if is_symlink_or_reparse_meta(&bin_meta) || !bin_meta.file_type().is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "generation `bin` entry must be a real non-symlink directory",
                ));
            }
            let in_bin = bin_dir.join("relink-game");
            if probe_regular_macos_exe_candidate(&in_bin)? {
                return Ok(in_bin);
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    // 3. Legacy `<generation_dir>/relink`
    let legacy = generation_dir.join("relink");
    if probe_regular_macos_exe_candidate(&legacy)? {
        return Ok(legacy);
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no macOS game executable (relink-game, bin/relink-game, or relink) found in generation directory",
    ))
}

/// Probes one candidate macOS game executable path without following symlinks, returning
/// `Ok(true)` for a real regular file, `Ok(false)` when absent, and `Err(InvalidInput)` for
/// symlinks, reparse points, directories, or special filesystem entries.
fn probe_regular_macos_exe_candidate(candidate: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(candidate) {
        Ok(meta) => {
            if is_symlink_or_reparse_meta(&meta) || !meta.file_type().is_file() {
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "macOS game executable candidate must be a real non-symlink regular file",
                ))
            } else {
                Ok(true)
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Resolved iOS / iPadOS app-sandbox container layout (`U11`, `M17`).
///
/// Maps Foundation/UIKit container roots (`<AppContainer>/Documents`,
/// `<AppContainer>/Library/Application Support/OOT-Universal`, and
/// `<AppContainer>/Library/Caches/OOT-Universal/metal-shader-cache`) plus an optional
/// validated `AppGroup` shared container root. Physical iPhone/iPad UIKit URL wiring
/// remains gated on `M17` hardware verification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IosContainerLayout {
    /// Validated iOS app sandbox container root (`<AppContainer>`).
    pub app_container: PathBuf,
    /// `<app_container>/Documents`.
    pub documents: PathBuf,
    /// `<app_container>/Library/Application Support/OOT-Universal`.
    pub app_support: PathBuf,
    /// `<app_support>/saves`.
    pub saves: PathBuf,
    /// `<app_support>/save-backups`.
    pub backups: PathBuf,
    /// `<app_support>` directory holding `settings.json`.
    pub settings_dir: PathBuf,
    /// `<app_container>/Library/Caches/OOT-Universal/metal-shader-cache`.
    pub metal_cache: PathBuf,
    /// `<app_support>/builds`.
    pub builds: PathBuf,
    /// `<app_support>/save.lock`.
    pub lock_file: PathBuf,
    /// `<app_support>/relay-session.json`.
    pub session_state: PathBuf,
    /// Optional validated `AppGroup` shared container root.
    pub app_group_root: Option<PathBuf>,
}

impl IosContainerLayout {
    /// Returns `<settings_dir>/settings.json`.
    pub fn settings_file(&self) -> PathBuf {
        self.settings_dir.join("settings.json")
    }
}

/// Validates a root directory path (non-empty, absolute, no control/NUL bytes, no `.` or `..`,
/// below filesystem root, and no symlink/reparse or non-directory existing ancestors).
fn validate_apple_root_dir(root: &Path) -> Result<(), MacosPathError> {
    let raw = root.as_os_str().as_encoded_bytes();
    if raw.is_empty() {
        return Err(MacosPathError::EmptyHome);
    }
    if raw.iter().any(|&b| b <= 0x1f) {
        return Err(MacosPathError::ControlOrNul(root.to_path_buf()));
    }
    if !root.is_absolute() {
        return Err(MacosPathError::RelativeHome(root.to_path_buf()));
    }
    if raw
        .split(|&b| b == b'/' || b == b'\\')
        .any(|seg| seg == b"." || seg == b"..")
    {
        return Err(MacosPathError::Traversal(root.to_path_buf()));
    }

    let mut saw_normal = false;
    let mut cursor = PathBuf::new();
    for component in root.components() {
        match component {
            Component::Prefix(prefix) => {
                cursor.push(prefix.as_os_str());
                continue;
            }
            Component::RootDir => {
                cursor.push(component.as_os_str());
                continue;
            }
            Component::CurDir | Component::ParentDir => {
                return Err(MacosPathError::Traversal(root.to_path_buf()));
            }
            Component::Normal(seg) => {
                if seg == "." || seg == ".." {
                    return Err(MacosPathError::Traversal(root.to_path_buf()));
                }
                saw_normal = true;
                cursor.push(seg);
            }
        }
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if is_symlink_or_reparse_meta(&meta) {
                    return Err(MacosPathError::SymlinkAncestor(cursor));
                }
                if !meta.file_type().is_dir() {
                    return Err(MacosPathError::NotADirectory(cursor));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(MacosPathError::Io {
                    path: "<redacted>".to_owned(),
                    message: err.kind().to_string(),
                });
            }
        }
    }

    if !saw_normal {
        return Err(MacosPathError::FilesystemRoot(root.to_path_buf()));
    }
    Ok(())
}

/// Checks every existing component of `path` below a validated root for symlinks or non-directories.
fn verify_existing_subpath_chain(path: &Path, expect_file: bool) -> Result<(), MacosPathError> {
    let mut cursor = PathBuf::new();
    let comps: Vec<_> = path.components().collect();
    for (idx, component) in comps.iter().enumerate() {
        let is_last = idx + 1 == comps.len();
        match component {
            Component::Prefix(prefix) => {
                cursor.push(prefix.as_os_str());
                continue;
            }
            Component::RootDir => {
                cursor.push(component.as_os_str());
                continue;
            }
            Component::CurDir | Component::ParentDir => {
                return Err(MacosPathError::Traversal(path.to_path_buf()));
            }
            Component::Normal(seg) => cursor.push(seg),
        }
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if is_symlink_or_reparse_meta(&meta) {
                    return Err(MacosPathError::SymlinkAncestor(cursor));
                }
                if is_last && expect_file {
                    if !meta.file_type().is_file() {
                        return Err(MacosPathError::NotADirectory(cursor));
                    }
                } else if !meta.file_type().is_dir() {
                    return Err(MacosPathError::NotADirectory(cursor));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => {
                return Err(MacosPathError::Io {
                    path: "<redacted>".to_owned(),
                    message: err.kind().to_string(),
                });
            }
        }
    }
    Ok(())
}

/// Resolves the iOS / iPadOS app-sandbox container layout rooted at `container_root`
/// (plus an optional `app_group_root` shared container).
///
/// Enforces absolute non-root paths, rejects `.`/`..` traversal and control/NUL bytes,
/// refuses symlinks or Win32 reparse points on any existing ancestor or child slot, and
/// returns path-free `M10` diagnostics via [`MacosPathError`].
pub fn resolve_ios_container_layout(
    container_root: &Path,
    app_group_root: Option<&Path>,
) -> Result<IosContainerLayout, MacosPathError> {
    validate_apple_root_dir(container_root)?;
    let validated_group = if let Some(group) = app_group_root {
        validate_apple_root_dir(group)?;
        Some(group.to_path_buf())
    } else {
        None
    };

    let documents = container_root.join("Documents");
    let app_support = container_root
        .join("Library")
        .join("Application Support")
        .join(MACOS_APP_DIR_NAME);
    let saves = app_support.join("saves");
    let backups = app_support.join("save-backups");
    let settings_dir = app_support.clone();
    let metal_cache = container_root
        .join("Library")
        .join("Caches")
        .join(MACOS_APP_DIR_NAME)
        .join("metal-shader-cache");
    let builds = app_support.join("builds");
    let lock_file = app_support.join("save.lock");
    let session_state = app_support.join("relay-session.json");

    for dir in [
        &documents,
        &app_support,
        &saves,
        &backups,
        &metal_cache,
        &builds,
    ] {
        verify_existing_subpath_chain(dir, false)?;
    }
    for file in [&lock_file, &session_state] {
        verify_existing_subpath_chain(file, true)?;
    }

    Ok(IosContainerLayout {
        app_container: container_root.to_path_buf(),
        documents,
        app_support,
        saves,
        backups,
        settings_dir,
        metal_cache,
        builds,
        lock_file,
        session_state,
        app_group_root: validated_group,
    })
}

/// Verifies observed entries of a flat iOS `OOT-Universal.app` bundle against
/// [`IOS_REQUIRED_BUNDLE_FILES`] and [`IOS_OPTIONAL_BUNDLE_FILES`].
///
/// Enforces symlink rejection, APFS case-collision detection, non-empty regular files,
/// flat bundle structure (no unlisted subdirectories), and the `R28`/`M10` contraband
/// blocklist (rejecting prebuilt `relink-game`, `librelink_game.dylib`, `relink_metal.dylib`,
/// `relink_vk.dylib`, ROMs, and cryptographic keys).
pub fn verify_ios_app_bundle_entries(
    entries: &[MacosReleaseEntry],
) -> Result<MacosReleaseReport, MacosReleaseVerifyError> {
    let allowlist = MacosReleaseAllowlist::ios_app_bundle();
    verify_macos_release_entries(entries, &allowlist)
}

/// Walks a staged flat iOS `OOT-Universal.app` bundle directory on disk without following
/// symlinks or Win32 reparse points and verifies it via [`verify_ios_app_bundle_entries`].
pub fn verify_ios_app_bundle_dir(
    bundle_dir: &Path,
) -> Result<MacosReleaseReport, MacosReleaseVerifyError> {
    let io_err = |e: io::Error| MacosReleaseVerifyError::Io {
        path: "<redacted>".to_owned(),
        message: e.kind().to_string(),
    };
    let meta = std::fs::symlink_metadata(bundle_dir).map_err(io_err)?;
    if is_symlink_or_reparse_meta(&meta) || !meta.is_dir() {
        return Err(MacosReleaseVerifyError::ForbiddenNonRegularEntry(
            "OOT-Universal.app".to_owned(),
        ));
    }

    let mut obs = Vec::new();
    walk_release_dir(bundle_dir, "", 0, &mut obs)?;
    verify_ios_app_bundle_entries(&obs)
}
