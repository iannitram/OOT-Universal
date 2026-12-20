// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Pure Windows `%LOCALAPPDATA%` / `%APPDATA%` layout resolution and
//! deterministic release-directory allowlist verification.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

/// Canonical application folder name below `%LOCALAPPDATA%` and `%APPDATA%`.
pub const WINDOWS_APP_DIR_NAME: &str = "OOT-Universal";

/// Maximum number of entries inspected during a Windows release-directory audit.
pub const MAX_WINDOWS_RELEASE_ENTRIES: usize = 512;

/// Maximum directory nesting depth traversed by [`verify_windows_release_dir`].
pub const MAX_WINDOWS_RELEASE_DEPTH: usize = 8;

/// Default required relative file paths in a packaged Windows release directory.
pub const REQUIRED_WINDOWS_RELEASE_FILES: [&str; 3] = [
    "oot-universal.exe",
    "package.manifest",
    "licenses/NOTICE.txt",
];

/// Default optional companion binaries, runtime DLLs, and icon assets permitted.
pub const OPTIONAL_WINDOWS_RELEASE_FILES: [&str; 12] = [
    "oot-install.exe",
    "oot-steam.exe",
    "oot-launcher-ui.exe",
    "save-relay.exe",
    "save-relay.exe.sha256",
    "SDL2.dll",
    "SDL3.dll",
    "licenses/LICENSE.txt",
    "icons/oot-universal.ico",
    "icons/oot-universal-48.png",
    "icons/oot-universal-128.png",
    "icons/oot-universal-256.png",
];

/// Forbidden extensions representing game dumps, keys, firmware, or user saves.
const FORBIDDEN_EXTS: [&str; 14] = [
    "nsp", "nsz", "xci", "xcz", "nca", "nro", "nso", "nacp", "npdm", "tik", "cert", "keys", "key",
    "sav",
];

/// Forbidden exact lowercase basenames barred from Windows release packages (`R28`, `M10`).
const FORBIDDEN_NAMES: [&str; 12] = [
    "prod.keys",
    "title.keys",
    "dev.keys",
    "console.keys",
    "romfs.img",
    "romfs.bin",
    "image.bin",
    "relink_vk.dll",
    "relink_vk.so",
    "relink-game.exe",
    "relink.exe",
    "oot_game.dll",
];

/// Identifies which Windows environment variable failed validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsEnvVar {
    /// `%LOCALAPPDATA%`.
    LocalAppData,
    /// `%APPDATA%`.
    AppData,
}

impl fmt::Display for WindowsEnvVar {
    /// Formats the canonical Windows environment variable name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::LocalAppData => "LOCALAPPDATA",
            Self::AppData => "APPDATA",
        })
    }
}

/// Errors returned while resolving Windows application and save layouts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsPathError {
    /// Required environment variable was not supplied.
    MissingVar(WindowsEnvVar),
    /// Supplied environment variable was empty.
    EmptyRoot(WindowsEnvVar),
    /// Supplied environment variable was not valid UTF-8.
    NonUtf8(WindowsEnvVar),
    /// Supplied root contained a NUL byte or ASCII control character.
    ControlOrNul(WindowsEnvVar),
    /// Supplied root used a Win32 device or verbatim prefix (`\\?\` or `\\.\`).
    DeviceOrVerbatimPrefix(WindowsEnvVar),
    /// Supplied UNC root lacked a valid `\\server\share` prefix.
    MalformedUnc(WindowsEnvVar),
    /// Supplied root was relative.
    RelativeRoot(WindowsEnvVar),
    /// Supplied root named a bare drive (`C:\`) or bare UNC share (`\\server\share`).
    FilesystemRoot(WindowsEnvVar),
    /// Supplied root contained `.` or `..` traversal segments.
    Traversal(WindowsEnvVar),
    /// Supplied root contained an invalid directory name or reserved DOS device.
    InvalidComponent {
        /// Which environment binding held the rejected segment.
        var: WindowsEnvVar,
        /// Rejected path component text.
        component: String,
    },
    /// `%APPDATA%\OOT-Universal\saves` overlapped `%LOCALAPPDATA%\OOT-Universal` work folders.
    OverlappingRoots,
}

impl fmt::Display for WindowsPathError {
    /// Formats a plain-language diagnostic for Windows layout resolution errors.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingVar(v) => write!(f, "{v} is not set"),
            Self::EmptyRoot(v) => write!(f, "{v} is empty"),
            Self::NonUtf8(v) => write!(f, "{v} is not valid UTF-8"),
            Self::ControlOrNul(v) => write!(f, "{v} contains a NUL or control byte"),
            Self::DeviceOrVerbatimPrefix(v) => write!(f, "{v} uses a Win32 device/verbatim prefix"),
            Self::MalformedUnc(v) => write!(f, "{v} uses a malformed UNC root"),
            Self::RelativeRoot(v) => write!(f, "{v} must be an absolute Windows path"),
            Self::FilesystemRoot(v) => write!(f, "{v} must name a directory below the root"),
            Self::Traversal(v) => write!(f, "{v} contains `.` or `..` traversal"),
            Self::InvalidComponent { var, component } => {
                write!(f, "{var} contains invalid segment `{component}`")
            }
            Self::OverlappingRoots => f.write_str("Windows save root overlaps local work folders"),
        }
    }
}

impl std::error::Error for WindowsPathError {}

/// Resolved Windows directory layout derived from `%LOCALAPPDATA%` and `%APPDATA%`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsAppLayout {
    /// `%LOCALAPPDATA%\OOT-Universal`.
    pub local_root: String,
    /// `%LOCALAPPDATA%\OOT-Universal\install`.
    pub install: String,
    /// `%LOCALAPPDATA%\OOT-Universal\cache`.
    pub cache: String,
    /// `%LOCALAPPDATA%\OOT-Universal\toolchains`.
    pub toolchains: String,
    /// `%LOCALAPPDATA%\OOT-Universal\logs`.
    pub logs: String,
    /// `%LOCALAPPDATA%\OOT-Universal\staging`.
    pub staging: String,
    /// `%APPDATA%\OOT-Universal`.
    pub roaming_root: String,
    /// `%APPDATA%\OOT-Universal\saves`.
    pub saves: String,
    /// `%APPDATA%\OOT-Universal\save-backups`.
    pub save_backups: String,
}

impl WindowsAppLayout {
    /// Resolves the Windows directory layout from `LOCALAPPDATA` and `APPDATA`.
    pub fn resolve_from_env() -> Result<Self, WindowsPathError> {
        let l = std::env::var_os("LOCALAPPDATA");
        let r = std::env::var_os("APPDATA");
        let ls = l
            .as_deref()
            .map(|v| {
                v.to_str()
                    .ok_or(WindowsPathError::NonUtf8(WindowsEnvVar::LocalAppData))
            })
            .transpose()?;
        let rs = r
            .as_deref()
            .map(|v| {
                v.to_str()
                    .ok_or(WindowsPathError::NonUtf8(WindowsEnvVar::AppData))
            })
            .transpose()?;
        resolve_windows_layout(ls, rs)
    }
}

/// Resolves `%LOCALAPPDATA%\OOT-Universal` and `%APPDATA%\OOT-Universal\saves` from injected bindings.
pub fn resolve_windows_layout(
    local_app_data: Option<&str>,
    app_data: Option<&str>,
) -> Result<WindowsAppLayout, WindowsPathError> {
    let lb = validate_windows_base_root(local_app_data, WindowsEnvVar::LocalAppData)?;
    let rb = validate_windows_base_root(app_data, WindowsEnvVar::AppData)?;
    let local_root = format!(r"{lb}\{WINDOWS_APP_DIR_NAME}");
    let roaming_root = format!(r"{rb}\{WINDOWS_APP_DIR_NAME}");
    let install = format!(r"{local_root}\install");
    let cache = format!(r"{local_root}\cache");
    let toolchains = format!(r"{local_root}\toolchains");
    let logs = format!(r"{local_root}\logs");
    let staging = format!(r"{local_root}\staging");
    let saves = format!(r"{roaming_root}\saves");
    let save_backups = format!(r"{roaming_root}\save-backups");

    let sl = saves.to_ascii_lowercase();
    for w in [&install, &cache, &toolchains, &logs, &staging] {
        let wl = w.to_ascii_lowercase();
        if wl == sl || sl.starts_with(&format!(r"{wl}\")) || wl.starts_with(&format!(r"{sl}\")) {
            return Err(WindowsPathError::OverlappingRoots);
        }
    }
    Ok(WindowsAppLayout {
        local_root,
        install,
        cache,
        toolchains,
        logs,
        staging,
        roaming_root,
        saves,
        save_backups,
    })
}

/// Validates and canonicalizes a single Windows base directory (`%LOCALAPPDATA%` or `%APPDATA%`).
pub fn validate_windows_base_root(
    raw: Option<&str>,
    var: WindowsEnvVar,
) -> Result<String, WindowsPathError> {
    let val = raw.ok_or(WindowsPathError::MissingVar(var))?;
    if val.is_empty() {
        return Err(WindowsPathError::EmptyRoot(var));
    }
    if val.chars().any(|c| c <= '\u{1f}') {
        return Err(WindowsPathError::ControlOrNul(var));
    }
    let b = val.as_bytes();
    let sep = |c: u8| c == b'\\' || c == b'/';

    if b.len() >= 2 && sep(b[0]) && sep(b[1]) {
        if b.len() >= 3 && (b[2] == b'?' || b[2] == b'.') && (b.len() == 3 || sep(b[3])) {
            return Err(WindowsPathError::DeviceOrVerbatimPrefix(var));
        }
        if b.len() >= 3 && sep(b[2]) {
            return Err(WindowsPathError::MalformedUnc(var));
        }
        let rest = val[2..].trim_end_matches(['\\', '/']);
        let segs: Vec<&str> = if rest.is_empty() {
            Vec::new()
        } else {
            rest.split(['\\', '/']).collect()
        };
        if segs.len() < 2 || !valid_win_seg(segs[0]) || !valid_win_seg(segs[1]) {
            return Err(WindowsPathError::MalformedUnc(var));
        }
        if segs.len() == 2 {
            return Err(WindowsPathError::FilesystemRoot(var));
        }
        let mut out = format!(r"\\{}\{}", segs[0], segs[1]);
        for &s in &segs[2..] {
            check_seg(s, var)?;
            out.push('\\');
            out.push_str(s);
        }
        return Ok(out);
    }
    if sep(b[0]) {
        return Err(WindowsPathError::RelativeRoot(var));
    }
    if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
        if b.len() < 3 || !sep(b[2]) {
            return Err(WindowsPathError::RelativeRoot(var));
        }
        let tail = val[3..].trim_end_matches(['\\', '/']);
        if tail.is_empty() {
            return Err(WindowsPathError::FilesystemRoot(var));
        }
        let mut out = format!("{}:", char::from(b[0].to_ascii_uppercase()));
        for s in tail.split(['\\', '/']) {
            check_seg(s, var)?;
            out.push('\\');
            out.push_str(s);
        }
        return Ok(out);
    }
    Err(WindowsPathError::RelativeRoot(var))
}

/// Validates a normal directory segment against traversal and Win32 naming rules.
fn check_seg(seg: &str, var: WindowsEnvVar) -> Result<(), WindowsPathError> {
    if matches!(seg, "." | "..") {
        Err(WindowsPathError::Traversal(var))
    } else if valid_win_seg(seg) {
        Ok(())
    } else {
        Err(WindowsPathError::InvalidComponent {
            var,
            component: seg.to_owned(),
        })
    }
}

/// Returns `true` when `name` is a legal Win32 path component.
fn valid_win_seg(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with(['.', ' '])
        || name
            .chars()
            .any(|c| c <= '\u{1f}' || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return false;
    }
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end_matches(' ')
        .to_ascii_uppercase();
    !matches!(
        stem.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) && !stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|s| {
            matches!(
                s,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
}

/// Entry kind observed in a staged Windows release directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsEntryKind {
    /// Regular file.
    RegularFile,
    /// Plain directory.
    Directory,
    /// Symbolic link, NTFS junction, or Win32 reparse point.
    SymlinkOrReparse,
    /// Special filesystem object.
    Other,
}

/// One filesystem observation inside a staged Windows release directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsReleaseEntry {
    /// Relative path from the release root.
    pub relative_path: String,
    /// Kind of filesystem entry observed.
    pub kind: WindowsEntryKind,
    /// Size in bytes (`0` for directories).
    pub size_bytes: u64,
}

impl WindowsReleaseEntry {
    /// Constructs a regular file entry observation.
    pub fn regular_file(relative_path: impl Into<String>, size_bytes: u64) -> Self {
        Self {
            relative_path: relative_path.into(),
            kind: WindowsEntryKind::RegularFile,
            size_bytes,
        }
    }

    /// Constructs a plain directory entry observation.
    pub fn directory(relative_path: impl Into<String>) -> Self {
        Self {
            relative_path: relative_path.into(),
            kind: WindowsEntryKind::Directory,
            size_bytes: 0,
        }
    }

    /// Constructs a symlink or NTFS reparse-point entry observation.
    pub fn symlink_or_reparse(relative_path: impl Into<String>) -> Self {
        Self {
            relative_path: relative_path.into(),
            kind: WindowsEntryKind::SymlinkOrReparse,
            size_bytes: 0,
        }
    }
}

/// Deterministic allowlist policy for verifying a packaged Windows release tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsReleaseAllowlist {
    /// Required `/`-separated relative file paths.
    required_files: BTreeSet<String>,
    /// Optional `/`-separated relative file paths.
    optional_files: BTreeSet<String>,
}

impl Default for WindowsReleaseAllowlist {
    /// Returns the default desktop Windows release allowlist.
    fn default() -> Self {
        Self::desktop_release()
    }
}

impl WindowsReleaseAllowlist {
    /// Builds the standard Windows desktop release allowlist.
    pub fn desktop_release() -> Self {
        Self::custom(
            REQUIRED_WINDOWS_RELEASE_FILES,
            OPTIONAL_WINDOWS_RELEASE_FILES,
        )
    }

    /// Builds a custom release allowlist from explicit required and optional paths.
    pub fn custom<'a>(
        required: impl IntoIterator<Item = &'a str>,
        optional: impl IntoIterator<Item = &'a str>,
    ) -> Self {
        Self {
            required_files: required.into_iter().map(str::to_owned).collect(),
            optional_files: optional.into_iter().map(str::to_owned).collect(),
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
}

/// Summary of a verified Windows release directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsReleaseReport {
    /// Canonical `/`-separated relative paths of verified regular files.
    pub verified_files: Vec<String>,
    /// Total byte count across all verified regular files.
    pub total_bytes: u64,
}

/// Verification failures for a packaged Windows release directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowsReleaseVerifyError {
    /// Entry count or directory depth exceeded bounds.
    TooManyEntries {
        /// Maximum entries allowed.
        limit: usize,
    },
    /// A relative entry path was empty, rooted, traversing, or invalid.
    InvalidRelativePath(String),
    /// A symlink, reparse point, or special file was present.
    ForbiddenNonRegularEntry(String),
    /// Two entries collided under case-insensitive matching.
    CaseCollision {
        /// First observed relative path.
        first: String,
        /// Second colliding relative path.
        second: String,
    },
    /// Game data, `.nsp`/`.xci`, keys, or prebuilt payloads were found.
    ForbiddenGameOrKeyMaterial(String),
    /// An unlisted stray file or directory was found.
    UnlistedEntry(String),
    /// A packaged file was empty (`0` bytes).
    EmptyRequiredFile(String),
    /// One or more required packaged files were missing.
    MissingRequiredFiles(Vec<String>),
    /// Filesystem I/O failure while reading a directory on disk.
    Io {
        /// Path that triggered the I/O failure.
        path: String,
        /// Error description.
        message: String,
    },
}

impl fmt::Display for WindowsReleaseVerifyError {
    /// Formats a plain-language diagnostic for a failed Windows release verification.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyEntries { limit } => write!(f, "release exceeds {limit} entries"),
            Self::InvalidRelativePath(p) => write!(f, "invalid relative path `{p}`"),
            Self::ForbiddenNonRegularEntry(p) => write!(f, "forbidden non-regular entry `{p}`"),
            Self::CaseCollision { first, second } => {
                write!(f, "case-insensitive collision `{first}` vs `{second}`")
            }
            Self::ForbiddenGameOrKeyMaterial(p) => write!(f, "forbidden game/key material `{p}`"),
            Self::UnlistedEntry(p) => write!(f, "unlisted stray entry `{p}`"),
            Self::EmptyRequiredFile(p) => write!(f, "empty packaged file `{p}`"),
            Self::MissingRequiredFiles(m) => write!(f, "missing required files: {}", m.join(", ")),
            Self::Io { path, message } => write!(f, "I/O error at `{path}`: {message}"),
        }
    }
}

impl std::error::Error for WindowsReleaseVerifyError {}

/// Verifies observed entries of a Windows release directory against `allowlist`.
pub fn verify_windows_release_entries(
    entries: &[WindowsReleaseEntry],
    allowlist: &WindowsReleaseAllowlist,
) -> Result<WindowsReleaseReport, WindowsReleaseVerifyError> {
    if entries.len() > MAX_WINDOWS_RELEASE_ENTRIES {
        return Err(WindowsReleaseVerifyError::TooManyEntries {
            limit: MAX_WINDOWS_RELEASE_ENTRIES,
        });
    }
    let mut allowed_dirs = BTreeSet::new();
    for p in allowlist
        .required_files
        .iter()
        .chain(&allowlist.optional_files)
    {
        let mut cur = p.as_str();
        while let Some((parent, _)) = cur.rsplit_once('/') {
            allowed_dirs.insert(parent.to_ascii_lowercase());
            cur = parent;
        }
    }

    let mut seen_ci = BTreeMap::new();
    let mut verified = BTreeSet::new();
    let mut total_bytes = 0u64;

    for e in entries {
        let norm = normalize_rel(&e.relative_path)?;
        let low = norm.to_ascii_lowercase();
        if let Some(first) = seen_ci.insert(low.clone(), norm.clone()) {
            return Err(WindowsReleaseVerifyError::CaseCollision {
                first,
                second: norm,
            });
        }
        match e.kind {
            WindowsEntryKind::SymlinkOrReparse | WindowsEntryKind::Other => {
                return Err(WindowsReleaseVerifyError::ForbiddenNonRegularEntry(norm));
            }
            WindowsEntryKind::Directory => {
                if is_contraband(&low) {
                    return Err(WindowsReleaseVerifyError::ForbiddenGameOrKeyMaterial(norm));
                }
                if !allowed_dirs.contains(&low) {
                    return Err(WindowsReleaseVerifyError::UnlistedEntry(norm));
                }
            }
            WindowsEntryKind::RegularFile => {
                if is_contraband(&low) {
                    return Err(WindowsReleaseVerifyError::ForbiddenGameOrKeyMaterial(norm));
                }
                if !allowlist.required_files.contains(&norm)
                    && !allowlist.optional_files.contains(&norm)
                {
                    return Err(WindowsReleaseVerifyError::UnlistedEntry(norm));
                }
                if e.size_bytes == 0 {
                    return Err(WindowsReleaseVerifyError::EmptyRequiredFile(norm));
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
        return Err(WindowsReleaseVerifyError::MissingRequiredFiles(missing));
    }
    Ok(WindowsReleaseReport {
        verified_files: verified.into_iter().collect(),
        total_bytes,
    })
}

/// Win32 `FILE_ATTRIBUTE_REPARSE_POINT` bit mask (`0x0400`).
pub const WIN32_FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// Returns `true` when raw Win32 `file_attributes` carry [`WIN32_FILE_ATTRIBUTE_REPARSE_POINT`]
/// (including non-surrogate reparse tags such as `IO_REPARSE_TAG_APPEXECLINK`,
/// `IO_REPARSE_TAG_CLOUD`, and `IO_REPARSE_TAG_AF_UNIX`).
pub const fn has_win32_reparse_attribute(file_attributes: u32) -> bool {
    (file_attributes & WIN32_FILE_ATTRIBUTE_REPARSE_POINT) != 0
}

/// Returns `true` when `meta` is a symlink or any Win32 reparse point.
fn is_symlink_or_reparse_meta(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if has_win32_reparse_attribute(meta.file_attributes()) {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Walks a staged Windows release directory on disk without following symlinks.
pub fn verify_windows_release_dir(
    release_dir: &Path,
    allowlist: &WindowsReleaseAllowlist,
) -> Result<WindowsReleaseReport, WindowsReleaseVerifyError> {
    let io_err = |p: &Path, e: std::io::Error| WindowsReleaseVerifyError::Io {
        path: p.display().to_string(),
        message: e.to_string(),
    };
    let meta = std::fs::symlink_metadata(release_dir).map_err(|e| io_err(release_dir, e))?;
    if is_symlink_or_reparse_meta(&meta) || !meta.is_dir() {
        return Err(WindowsReleaseVerifyError::ForbiddenNonRegularEntry(
            release_dir.display().to_string(),
        ));
    }
    let mut obs = Vec::new();
    walk_release_dir(release_dir, "", 0, &mut obs)?;
    verify_windows_release_entries(&obs, allowlist)
}

/// Recursively collects unfollowed directory entries below `dir`.
fn walk_release_dir(
    dir: &Path,
    prefix: &str,
    depth: usize,
    out: &mut Vec<WindowsReleaseEntry>,
) -> Result<(), WindowsReleaseVerifyError> {
    if depth > MAX_WINDOWS_RELEASE_DEPTH {
        return Err(WindowsReleaseVerifyError::TooManyEntries {
            limit: MAX_WINDOWS_RELEASE_ENTRIES,
        });
    }
    let io_err = |p: &Path, e: std::io::Error| WindowsReleaseVerifyError::Io {
        path: p.display().to_string(),
        message: e.to_string(),
    };
    let mut children: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| io_err(dir, e))?
        .collect::<Result<_, _>>()
        .map_err(|e| io_err(dir, e))?;
    children.sort_by_key(|e| e.file_name());

    for child in children {
        if out.len() >= MAX_WINDOWS_RELEASE_ENTRIES {
            return Err(WindowsReleaseVerifyError::TooManyEntries {
                limit: MAX_WINDOWS_RELEASE_ENTRIES,
            });
        }
        let fname = child.file_name();
        let Some(name) = fname.to_str() else {
            return Err(WindowsReleaseVerifyError::InvalidRelativePath(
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
            out.push(WindowsReleaseEntry::symlink_or_reparse(rel));
        } else if ft.is_dir() {
            out.push(WindowsReleaseEntry::directory(rel.clone()));
            walk_release_dir(&child.path(), &rel, depth + 1, out)?;
        } else if ft.is_file() {
            out.push(WindowsReleaseEntry::regular_file(rel, meta.len()));
        } else {
            out.push(WindowsReleaseEntry {
                relative_path: rel,
                kind: WindowsEntryKind::Other,
                size_bytes: 0,
            });
        }
    }
    Ok(())
}

/// Normalizes a relative entry path to `/` separators and validates Win32 components.
fn normalize_rel(raw: &str) -> Result<String, WindowsReleaseVerifyError> {
    let bad = || WindowsReleaseVerifyError::InvalidRelativePath(raw.to_owned());
    let b = raw.as_bytes();
    if raw.is_empty()
        || raw.starts_with(['/', '\\'])
        || raw.ends_with(['/', '\\'])
        || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
    {
        return Err(bad());
    }
    let mut parts = Vec::new();
    for seg in raw.split(['/', '\\']) {
        if matches!(seg, "" | "." | "..") || !valid_win_seg(seg) {
            return Err(bad());
        }
        parts.push(seg);
    }
    Ok(parts.join("/"))
}

/// Checks lowercase normalized path against forbidden game/key names and extensions.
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

/// Resolves the on-device compiled Windows ProjectReLink game executable inside `generation_dir`
/// in pinned ProjectReLink priority order:
///
/// 1. `generation_dir.join("relink-game.exe")` (source/standalone build layout)
/// 2. `generation_dir.join("bin").join("relink-game.exe")` (packaged `bin\` sublayout; verifies
///    `bin` is a real non-symlink, non-reparse directory)
/// 3. `generation_dir.join("relink.exe")` (legacy fallback)
///
/// Rejects empty, NUL-containing, `..`-traversing, non-directory, or symlink/Win32-reparse
/// `generation_dir` paths with [`io::ErrorKind::InvalidInput`]. If any candidate executable (or
/// `generation_dir.join("bin")`) exists as a symlink, Win32 reparse point (`0x0400`), or
/// non-regular entry, fails closed immediately with [`io::ErrorKind::InvalidInput`] without
/// falling through to lower-priority candidates. Returns [`io::ErrorKind::NotFound`] when none
/// of the three candidates exist.
pub fn resolve_windows_game_executable(generation_dir: &Path) -> Result<PathBuf, io::Error> {
    let raw = generation_dir.as_os_str().as_encoded_bytes();
    if raw.is_empty() || raw.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "generation directory path must not be empty or contain NUL bytes",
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
            "generation directory must be a real non-symlink, non-reparse directory",
        ));
    }

    // 1. Direct `<generation_dir>/relink-game.exe`
    let direct = generation_dir.join("relink-game.exe");
    if probe_regular_windows_exe_candidate(&direct)? {
        return Ok(direct);
    }

    // 2. Subdirectory `<generation_dir>/bin/relink-game.exe`
    let bin_dir = generation_dir.join("bin");
    match std::fs::symlink_metadata(&bin_dir) {
        Ok(bin_meta) => {
            if is_symlink_or_reparse_meta(&bin_meta) || !bin_meta.file_type().is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "generation `bin` entry must be a real non-symlink, non-reparse directory",
                ));
            }
            let in_bin = bin_dir.join("relink-game.exe");
            if probe_regular_windows_exe_candidate(&in_bin)? {
                return Ok(in_bin);
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    // 3. Legacy `<generation_dir>/relink.exe`
    let legacy = generation_dir.join("relink.exe");
    if probe_regular_windows_exe_candidate(&legacy)? {
        return Ok(legacy);
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no Windows game executable (relink-game.exe, bin/relink-game.exe, or relink.exe) found in generation directory",
    ))
}

/// Probes one candidate game executable path without following symlinks, returning `Ok(true)` for
/// a real regular file, `Ok(false)` when absent, and `Err(InvalidInput)` for symlinks, Win32
/// reparse points, directories, or special filesystem entries.
fn probe_regular_windows_exe_candidate(candidate: &Path) -> Result<bool, io::Error> {
    match std::fs::symlink_metadata(candidate) {
        Ok(meta) => {
            if is_symlink_or_reparse_meta(&meta) || !meta.file_type().is_file() {
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Windows game executable candidate must be a real non-symlink regular file",
                ))
            } else {
                Ok(true)
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
mod save_relay_allowlist_tests {
    use super::OPTIONAL_WINDOWS_RELEASE_FILES;

    #[test]
    fn windows_allowlist_includes_save_relay_binary_and_sidecar() {
        assert!(OPTIONAL_WINDOWS_RELEASE_FILES.contains(&"save-relay.exe"));
        assert!(OPTIONAL_WINDOWS_RELEASE_FILES.contains(&"save-relay.exe.sha256"));
    }
}
