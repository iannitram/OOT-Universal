// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Deterministic Windows release directory packager, strict allowlist and
//! manifest verifier, and per-user save-backup-gated installer, rollback,
//! status inspector, and save-preserving uninstaller.
//!
//! Provisional ruling R28: `relink_vk.dll` and `oot_game.dll` are compiled on
//! the owner's device and are never shipped prebuilt inside a release package.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use oot_platform_support::linux_install::{validate_version, LinuxInstallError};
use oot_platform_support::no_game_data::{scan_bytes_for_game_data, ContrabandKind};
use oot_platform_support::windows_paths::{
    has_win32_reparse_attribute, verify_windows_release_dir, WindowsAppLayout, WindowsPathError,
    WindowsReleaseAllowlist, WindowsReleaseVerifyError, WINDOWS_APP_DIR_NAME,
};
use oot_steam::AUTHORED_HICOLOR_ICONS;
use serde::{Deserialize, Serialize};

use crate::fs_util::{is_safe_relative_ascii_path, read_regular_bounded, write_atomic_regular};
use crate::{
    is_square_png, sha256_hex, EMBEDDED_NOTICE, MANIFEST_MEMBER, MAX_HELPER_BIN_BYTES,
    MAX_ICON_BYTES, MAX_LAUNCHER_BYTES, MAX_MANIFEST_BYTES, MAX_NOTICE_BYTES, NOTICE_MEMBER,
    PACKAGE_FORMAT_VERSION,
};

/// Canonical Windows release package identifier embedded in `package.manifest`.
pub const WINDOWS_PACKAGE_ARTIFACT_ID: &str = "oot-universal.windows-app.v1";

/// Provisional R28 note embedded in every Windows `package.manifest`.
pub const WINDOWS_R28_RENDERER_NOTE: &str =
    "relink_vk.dll and oot_game.dll compiled on device; not shipped prebuilt (provisional R28)";

/// Relative path of the primary Windows launcher executable.
pub const WINDOWS_LAUNCHER_MEMBER: &str = "oot-universal.exe";

/// Relative path of the optional Windows Slint GUI launcher executable.
pub const WINDOWS_LAUNCHER_UI_MEMBER: &str = "oot-launcher-ui.exe";

/// Relative path of the optional `oot-steam.exe` helper binary.
pub const WINDOWS_STEAM_MEMBER: &str = "oot-steam.exe";

/// Relative path of the optional `oot-install.exe` helper binary.
pub const WINDOWS_INSTALL_MEMBER: &str = "oot-install.exe";

/// Relative path of the optional `save-relay.exe` companion binary.
pub const WINDOWS_SAVE_RELAY_MEMBER: &str = "save-relay.exe";

/// Relative path of the optional `save-relay.exe.sha256` sidecar.
pub const WINDOWS_SAVE_RELAY_SHA256_MEMBER: &str = "save-relay.exe.sha256";

/// Relative path of the optional Windows `.ico` icon bundle.
pub const WINDOWS_ICO_MEMBER: &str = "icons/oot-universal.ico";

/// Allowed square PNG icon dimensions in a Windows release directory.
pub const WINDOWS_PNG_ICON_SIZES: [u32; 3] = [48, 128, 256];

/// Format version stored in `install-state.json` on Windows installations.
const WINDOWS_STATE_FORMAT_VERSION: u32 = 1;

/// Maximum byte size accepted when reading `install-state.json` (1 MiB).
const MAX_WINDOWS_STATE_BYTES: usize = 1024 * 1024;

/// Monotonic sequence counter for staging and swap directory names.
static WINDOWS_STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Returns the canonical relative release path for a Windows PNG icon of `size`.
pub fn windows_png_icon_member_path(size: u32) -> String {
    format!("icons/oot-universal-{size}.png")
}

/// Checks whether raw Win32 `file_attributes` carry the `0x0400` reparse-point bit.
pub const fn is_win32_reparse_attribute(file_attributes: u32) -> bool {
    has_win32_reparse_attribute(file_attributes)
}

/// Errors returned while staging or verifying a Windows release directory.
#[derive(Debug)]
pub enum WindowsPackageError {
    /// Filesystem I/O failure during staging or verification.
    Io(std::io::Error),
    /// Invalid application version label.
    InvalidVersion(LinuxInstallError),
    /// Release directory failed strict desktop allowlist verification.
    Allowlist(WindowsReleaseVerifyError),
    /// An input payload was empty (`0` bytes).
    EmptyPayload(&'static str),
    /// An input or on-disk file exceeded its maximum byte budget.
    OversizedEntry {
        /// Relative member name.
        name: String,
        /// Byte limit for that member.
        limit: usize,
    },
    /// Caller supplied a PNG icon dimension outside `48`, `128`, or `256`.
    UnsupportedIconSize(u32),
    /// A PNG icon failed square PNG signature/IHDR verification.
    InvalidIcon(u32),
    /// Two PNG icon entries used the same pixel size.
    DuplicateIcon(u32),
    /// Output or release path encountered a symlink or Win32 reparse point.
    ForbiddenLinkOrReparse(PathBuf),
    /// Output directory path was empty, rootless, or not a directory.
    InvalidOutputDir(PathBuf),
    /// `package.manifest` failed syntax or header validation.
    InvalidManifest(&'static str),
    /// `package.manifest` file set disagreed with on-disk allowlist files.
    ManifestFileSetMismatch(String),
    /// A file's byte count disagreed with its `package.manifest` entry.
    SizeMismatch {
        /// Relative member path.
        name: String,
        /// Byte size recorded in `package.manifest`.
        expected: u64,
        /// Actual byte size read from disk.
        actual: usize,
    },
    /// A file's SHA-256 digest disagreed with its `package.manifest` entry.
    DigestMismatch {
        /// Relative member path.
        name: String,
    },
    /// `licenses/NOTICE.txt` differed from the embedded `NOTICE.txt` bundle.
    NoticeMismatch,
    /// A release member matched a forbidden Switch ROM/key byte signature (`R28`).
    ForbiddenGameData {
        /// Relative member path.
        name: String,
        /// Matched `no_game_data` rule tag.
        rule: &'static str,
    },
}

impl fmt::Display for WindowsPackageError {
    /// Formats a user-facing description of the Windows packaging or verification failure.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "Windows package I/O error: {e}"),
            Self::InvalidVersion(e) => write!(f, "invalid Windows package version: {e}"),
            Self::Allowlist(e) => write!(f, "Windows release allowlist rejected directory: {e}"),
            Self::EmptyPayload(name) => write!(f, "Windows payload `{name}` must not be empty"),
            Self::OversizedEntry { name, limit } => {
                write!(
                    f,
                    "Windows package entry `{name}` exceeds limit of {limit} bytes"
                )
            }
            Self::UnsupportedIconSize(size) => {
                write!(
                    f,
                    "unsupported Windows PNG icon size {size} (expected 48, 128, or 256)"
                )
            }
            Self::InvalidIcon(size) => write!(f, "Windows icon is not a valid {size}x{size} PNG"),
            Self::DuplicateIcon(size) => write!(f, "duplicate Windows PNG icon size {size}"),
            Self::ForbiddenLinkOrReparse(p) => {
                write!(
                    f,
                    "refusing symlink or Win32 reparse point at {}",
                    p.display()
                )
            }
            Self::InvalidOutputDir(p) => {
                write!(
                    f,
                    "invalid Windows release output directory {}",
                    p.display()
                )
            }
            Self::InvalidManifest(reason) => {
                write!(f, "invalid Windows package.manifest: {reason}")
            }
            Self::ManifestFileSetMismatch(detail) => {
                write!(
                    f,
                    "Windows package.manifest file set does not match directory: {detail}"
                )
            }
            Self::SizeMismatch {
                name,
                expected,
                actual,
            } => write!(
                f,
                "size mismatch for `{name}`: manifest says {expected} bytes, file holds {actual}"
            ),
            Self::DigestMismatch { name } => write!(f, "SHA-256 mismatch for `{name}`"),
            Self::NoticeMismatch => {
                f.write_str("Windows licenses/NOTICE.txt does not match embedded NOTICE bundle")
            }
            Self::ForbiddenGameData { name, rule } => {
                write!(
                    f,
                    "forbidden game data detected in Windows member `{name}` ({rule}, R28)"
                )
            }
        }
    }
}

impl std::error::Error for WindowsPackageError {
    /// Returns the wrapped lower-level error when present.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::InvalidVersion(e) => Some(e),
            Self::Allowlist(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for WindowsPackageError {
    /// Wraps a standard I/O error into `WindowsPackageError::Io`.
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<LinuxInstallError> for WindowsPackageError {
    /// Wraps a version-validation error into `WindowsPackageError::InvalidVersion`.
    fn from(error: LinuxInstallError) -> Self {
        Self::InvalidVersion(error)
    }
}

impl From<WindowsReleaseVerifyError> for WindowsPackageError {
    /// Wraps a release-directory allowlist error into `WindowsPackageError::Allowlist`.
    fn from(error: WindowsReleaseVerifyError) -> Self {
        Self::Allowlist(error)
    }
}

/// Inputs required to stage a deterministic Windows release directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsPackageInput {
    /// Validated application version label.
    pub version: String,
    /// Primary executable payload bytes for `oot-universal.exe`.
    pub launcher_exe: Vec<u8>,
    /// Optional GUI launcher executable payload bytes for `oot-launcher-ui.exe`.
    pub launcher_ui_exe: Option<Vec<u8>>,
    /// Optional Steam integration helper bytes for `oot-steam.exe`.
    pub steam_exe: Option<Vec<u8>>,
    /// Optional installer CLI bytes for `oot-install.exe`.
    pub install_exe: Option<Vec<u8>>,
    /// Optional companion `save-relay.exe` bytes.
    pub save_relay_exe: Option<Vec<u8>>,
    /// Optional `.ico` icon bundle bytes for `icons/oot-universal.ico`.
    pub ico_bytes: Option<Vec<u8>>,
    /// Square PNG icons `(size, png_bytes)` for `icons/oot-universal-{48,128,256}.png`.
    pub png_icons: Vec<(u32, Vec<u8>)>,
}

impl WindowsPackageInput {
    /// Creates Windows package inputs defaulting to the `48`, `128`, and `256` authored PNG icons.
    pub fn new(version: impl Into<String>, launcher_exe: Vec<u8>) -> Self {
        let png_icons = AUTHORED_HICOLOR_ICONS
            .iter()
            .filter(|(size, _)| WINDOWS_PNG_ICON_SIZES.contains(size))
            .map(|(size, bytes)| (*size, bytes.to_vec()))
            .collect();
        Self {
            version: version.into(),
            launcher_exe,
            launcher_ui_exe: None,
            steam_exe: None,
            install_exe: None,
            save_relay_exe: None,
            ico_bytes: None,
            png_icons,
        }
    }

    /// Attaches optional `oot-launcher-ui.exe` bytes to this package input.
    pub fn with_launcher_ui_exe(mut self, launcher_ui_exe: Vec<u8>) -> Self {
        self.launcher_ui_exe = Some(launcher_ui_exe);
        self
    }

    /// Attaches optional `oot-steam.exe` bytes to this package input.
    pub fn with_steam_exe(mut self, steam_exe: Vec<u8>) -> Self {
        self.steam_exe = Some(steam_exe);
        self
    }

    /// Attaches optional `oot-install.exe` bytes to this package input.
    pub fn with_install_exe(mut self, install_exe: Vec<u8>) -> Self {
        self.install_exe = Some(install_exe);
        self
    }

    /// Attaches optional `save-relay.exe` bytes to this package input.
    pub fn with_save_relay_exe(mut self, save_relay_exe: Vec<u8>) -> Self {
        self.save_relay_exe = Some(save_relay_exe);
        self
    }

    /// Attaches optional `icons/oot-universal.ico` bytes to this package input.
    pub fn with_ico_bytes(mut self, ico_bytes: Vec<u8>) -> Self {
        self.ico_bytes = Some(ico_bytes);
        self
    }
}

/// One pinned file record inside a Windows `package.manifest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsManifestEntry {
    /// Canonical `/`-separated relative path inside the Windows release directory.
    pub path: String,
    /// Exact byte size of the file.
    pub size: u64,
    /// Lowercase 64-character hex SHA-256 digest of the file.
    pub sha256: String,
}

/// Parsed and validated Windows `package.manifest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsPackageManifest {
    /// Manifest format version (`1`).
    pub format_version: u32,
    /// Package identifier (`oot-universal.windows-app.v1`).
    pub package_id: String,
    /// Validated application version string.
    pub app_version: String,
    /// Provisional R28 renderer note.
    pub r28_note: String,
    /// Sorted map of relative path to pinned file metadata.
    pub entries: BTreeMap<String, WindowsManifestEntry>,
}

impl WindowsPackageManifest {
    /// Encodes the Windows manifest deterministically with LF line endings and sorted `file` lines.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = String::new();
        let _ = writeln!(&mut out, "format_version={}", self.format_version);
        let _ = writeln!(&mut out, "package_id={}", self.package_id);
        let _ = writeln!(&mut out, "app_version={}", self.app_version);
        let _ = writeln!(&mut out, "r28_note={}", self.r28_note);
        for entry in self.entries.values() {
            let _ = writeln!(
                &mut out,
                "file {} {} {}",
                entry.size, entry.sha256, entry.path
            );
        }
        out.into_bytes()
    }

    /// Strictly parses and validates `package.manifest` bytes against Windows format v1 rules.
    pub fn parse(bytes: &[u8]) -> Result<Self, WindowsPackageError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(WindowsPackageError::OversizedEntry {
                name: MANIFEST_MEMBER.to_owned(),
                limit: MAX_MANIFEST_BYTES,
            });
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| WindowsPackageError::InvalidManifest("manifest must be valid UTF-8"))?;
        if text.contains('\r') || !text.ends_with('\n') {
            return Err(WindowsPackageError::InvalidManifest(
                "manifest must use LF line endings and end with a newline",
            ));
        }

        let mut lines = text.strip_suffix('\n').unwrap_or(text).split('\n');
        let format_version = parse_win_kv(lines.next(), "format_version")?;
        if format_version != PACKAGE_FORMAT_VERSION.to_string() {
            return Err(WindowsPackageError::InvalidManifest(
                "unsupported format_version",
            ));
        }

        let package_id = parse_win_kv(lines.next(), "package_id")?;
        if package_id != WINDOWS_PACKAGE_ARTIFACT_ID {
            return Err(WindowsPackageError::InvalidManifest(
                "unexpected package_id",
            ));
        }

        let app_version = parse_win_kv(lines.next(), "app_version")?;
        validate_version(app_version)?;

        let r28_note = parse_win_kv(lines.next(), "r28_note")?;
        if r28_note != WINDOWS_R28_RENDERER_NOTE {
            return Err(WindowsPackageError::InvalidManifest("unexpected r28_note"));
        }

        let allowlist = WindowsReleaseAllowlist::desktop_release();
        let mut entries = BTreeMap::new();
        let mut prev_path: Option<String> = None;

        for line in lines {
            let rest = line
                .strip_prefix("file ")
                .ok_or(WindowsPackageError::InvalidManifest(
                    "expected `file <size> <sha256> <relpath>`",
                ))?;
            let (size_str, tail) =
                rest.split_once(' ')
                    .ok_or(WindowsPackageError::InvalidManifest(
                        "malformed file entry size field",
                    ))?;
            let (sha256, relpath) =
                tail.split_once(' ')
                    .ok_or(WindowsPackageError::InvalidManifest(
                        "malformed file entry sha256/path fields",
                    ))?;

            if relpath == MANIFEST_MEMBER || !is_safe_relative_ascii_path(relpath) {
                return Err(WindowsPackageError::InvalidManifest(
                    "invalid or self-referential manifest file path",
                ));
            }
            if !allowlist.required_files().contains(relpath)
                && !allowlist.optional_files().contains(relpath)
            {
                return Err(WindowsPackageError::InvalidManifest(
                    "manifest lists unpermitted Windows release path",
                ));
            }
            if let Some(prev) = &prev_path {
                if relpath <= prev.as_str() {
                    return Err(WindowsPackageError::InvalidManifest(
                        "manifest file entries must be strictly sorted and unique",
                    ));
                }
            }
            prev_path = Some(relpath.to_owned());

            let rule = windows_member_rule(relpath).ok_or(WindowsPackageError::InvalidManifest(
                "missing size rule for manifest member",
            ))?;
            let size = parse_canonical_u64(size_str).ok_or(
                WindowsPackageError::InvalidManifest("invalid canonical decimal file size"),
            )?;
            if size == 0 {
                return Err(WindowsPackageError::InvalidManifest(
                    "manifest file size must be non-zero",
                ));
            }
            if size > rule.max_bytes as u64 {
                return Err(WindowsPackageError::OversizedEntry {
                    name: relpath.to_owned(),
                    limit: rule.max_bytes,
                });
            }
            if !is_lower_hex_sha256(sha256) {
                return Err(WindowsPackageError::InvalidManifest(
                    "invalid lowercase hex sha256 digest",
                ));
            }

            entries.insert(
                relpath.to_owned(),
                WindowsManifestEntry {
                    path: relpath.to_owned(),
                    size,
                    sha256: sha256.to_owned(),
                },
            );
        }

        if !entries.contains_key(WINDOWS_LAUNCHER_MEMBER) || !entries.contains_key(NOTICE_MEMBER) {
            return Err(WindowsPackageError::InvalidManifest(
                "manifest missing required launcher or NOTICE.txt entry",
            ));
        }

        Ok(Self {
            format_version: PACKAGE_FORMAT_VERSION,
            package_id: package_id.to_owned(),
            app_version: app_version.to_owned(),
            r28_note: r28_note.to_owned(),
            entries,
        })
    }
}

/// One verified regular file inside a Windows release directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedWindowsMember {
    /// Canonical `/`-separated relative path inside the release directory.
    pub path: String,
    /// Verified byte count of the file.
    pub size: u64,
    /// Verified lowercase hex SHA-256 digest.
    pub sha256: String,
    /// Verified raw file bytes.
    pub bytes: Vec<u8>,
}

/// Verified, non-executed representation of a Windows release directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedWindowsRelease {
    /// Manifest format version (`1`).
    pub format_version: u32,
    /// Package identifier (`oot-universal.windows-app.v1`).
    pub package_id: String,
    /// Validated application version string.
    pub app_version: String,
    /// Provisional R28 renderer note.
    pub r28_note: String,
    /// Lowercase hex SHA-256 digest of `package.manifest`.
    pub manifest_sha256: String,
    /// Exact raw bytes of `package.manifest`.
    pub manifest_bytes: Vec<u8>,
    /// Total verified byte size across all files reported by the allowlist check.
    pub total_bytes: u64,
    /// Verified non-manifest members indexed by canonical relative path.
    pub members: BTreeMap<String, VerifiedWindowsMember>,
}

impl VerifiedWindowsRelease {
    /// Looks up a verified release member by its canonical `/`-separated relative path.
    pub fn member(&self, path: &str) -> Option<&VerifiedWindowsMember> {
        self.members.get(path)
    }
}

/// Per-member byte limit and optional square PNG dimension constraint.
#[derive(Debug, Clone, Copy)]
struct WindowsMemberRule {
    /// Maximum permitted file size in bytes.
    max_bytes: usize,
    /// Expected square PNG icon dimension, if this path is a PNG icon.
    png_icon_size: Option<u32>,
}

/// Returns the byte-size cap and optional PNG dimension rule for an allowed Windows release path.
fn windows_member_rule(path: &str) -> Option<WindowsMemberRule> {
    match path {
        MANIFEST_MEMBER => Some(WindowsMemberRule {
            max_bytes: MAX_MANIFEST_BYTES,
            png_icon_size: None,
        }),
        NOTICE_MEMBER | "licenses/LICENSE.txt" => Some(WindowsMemberRule {
            max_bytes: MAX_NOTICE_BYTES,
            png_icon_size: None,
        }),
        WINDOWS_LAUNCHER_MEMBER | WINDOWS_LAUNCHER_UI_MEMBER => Some(WindowsMemberRule {
            max_bytes: MAX_LAUNCHER_BYTES,
            png_icon_size: None,
        }),
        WINDOWS_STEAM_MEMBER
        | WINDOWS_INSTALL_MEMBER
        | WINDOWS_SAVE_RELAY_MEMBER
        | "SDL2.dll"
        | "SDL3.dll" => Some(WindowsMemberRule {
            max_bytes: MAX_HELPER_BIN_BYTES,
            png_icon_size: None,
        }),
        WINDOWS_SAVE_RELAY_SHA256_MEMBER => Some(WindowsMemberRule {
            max_bytes: 65,
            png_icon_size: None,
        }),
        WINDOWS_ICO_MEMBER => Some(WindowsMemberRule {
            max_bytes: MAX_ICON_BYTES,
            png_icon_size: None,
        }),
        _ => {
            for size in WINDOWS_PNG_ICON_SIZES {
                if path == windows_png_icon_member_path(size) {
                    return Some(WindowsMemberRule {
                        max_bytes: MAX_ICON_BYTES,
                        png_icon_size: Some(size),
                    });
                }
            }
            None
        }
    }
}

/// Parses a required `key=value` header line in a Windows `package.manifest`.
fn parse_win_kv<'a>(
    line: Option<&'a str>,
    expected_key: &str,
) -> Result<&'a str, WindowsPackageError> {
    let line = line.ok_or(WindowsPackageError::InvalidManifest(
        "missing manifest header field",
    ))?;
    let (key, value) = line
        .split_once('=')
        .ok_or(WindowsPackageError::InvalidManifest(
            "malformed key=value header line",
        ))?;
    if key != expected_key {
        return Err(WindowsPackageError::InvalidManifest(
            "unexpected manifest header key",
        ));
    }
    Ok(value)
}

/// Parses an unsigned decimal integer without leading zeros or sign prefixes.
fn parse_canonical_u64(raw: &str) -> Option<u64> {
    if raw == "0" {
        return Some(0);
    }
    let first = raw.as_bytes().first()?;
    if !matches!(first, b'1'..=b'9') || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse().ok()
}

/// Checks that `raw` is a 64-character lowercase ASCII hexadecimal string.
fn is_lower_hex_sha256(raw: &str) -> bool {
    raw.len() == 64
        && raw
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Returns `true` when `meta` describes a symbolic link or any Win32 `0x0400` reparse point.
fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if is_win32_reparse_attribute(meta.file_attributes()) {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Validates that a binary payload is non-empty and does not exceed `limit` bytes.
fn check_windows_payload_bounds(
    label: &'static str,
    member_name: &str,
    bytes: &[u8],
    limit: usize,
) -> Result<(), WindowsPackageError> {
    if bytes.is_empty() {
        return Err(WindowsPackageError::EmptyPayload(label));
    }
    if bytes.len() > limit {
        return Err(WindowsPackageError::OversizedEntry {
            name: member_name.to_owned(),
            limit,
        });
    }
    Ok(())
}

/// Ensures `dir` and any newly created parent directories exist as real non-symlink directories.
fn ensure_real_dir_package(dir: &Path) -> Result<(), WindowsPackageError> {
    if dir.as_os_str().is_empty() {
        return Err(WindowsPackageError::InvalidOutputDir(dir.to_path_buf()));
    }
    let mut missing = Vec::new();
    let mut cursor = Some(dir);
    while let Some(cur) = cursor {
        if cur.as_os_str().is_empty() {
            break;
        }
        match fs::symlink_metadata(cur) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) {
                    return Err(WindowsPackageError::ForbiddenLinkOrReparse(
                        cur.to_path_buf(),
                    ));
                }
                if !meta.is_dir() {
                    return Err(WindowsPackageError::InvalidOutputDir(cur.to_path_buf()));
                }
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                missing.push(cur.to_path_buf());
                cursor = cur.parent();
            }
            Err(e) => return Err(e.into()),
        }
    }
    for to_create in missing.into_iter().rev() {
        match fs::create_dir(&to_create) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
        let meta = fs::symlink_metadata(&to_create)?;
        if is_symlink_or_reparse(&meta) {
            return Err(WindowsPackageError::ForbiddenLinkOrReparse(to_create));
        }
        if !meta.is_dir() {
            return Err(WindowsPackageError::InvalidOutputDir(to_create));
        }
    }
    Ok(())
}

/// Recursively checks that `dir` contains no symlinks or Win32 reparse points.
fn check_dir_tree_no_links_package(dir: &Path) -> Result<(), WindowsPackageError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse(&meta) {
            return Err(WindowsPackageError::ForbiddenLinkOrReparse(path));
        }
        if meta.is_dir() {
            check_dir_tree_no_links_package(&path)?;
        }
    }
    Ok(())
}

/// Writes one staged release file under `stage_root` without traversing symlinks/reparse points.
fn write_staged_release_file(
    stage_root: &Path,
    rel_path: &str,
    bytes: &[u8],
    mode: u32,
) -> Result<(), WindowsPackageError> {
    let mut cursor = stage_root.to_path_buf();
    let parts: Vec<&str> = rel_path.split('/').collect();
    for dir_part in &parts[..parts.len() - 1] {
        cursor.push(dir_part);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if is_symlink_or_reparse(&meta) => {
                return Err(WindowsPackageError::ForbiddenLinkOrReparse(cursor));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(WindowsPackageError::InvalidOutputDir(cursor));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&cursor)?;
                let meta = fs::symlink_metadata(&cursor)?;
                if is_symlink_or_reparse(&meta) {
                    return Err(WindowsPackageError::ForbiddenLinkOrReparse(cursor));
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    let dest = cursor.join(parts[parts.len() - 1]);
    write_atomic_regular(&dest, bytes, mode)?;
    Ok(())
}

/// Reads a regular file at `rel_path` below `root` without following intermediate symlinks/reparse points.
fn read_release_member_bounded(
    root: &Path,
    rel_path: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, WindowsPackageError> {
    let mut cursor = root.to_path_buf();
    let parts: Vec<&str> = rel_path.split('/').collect();
    for dir_part in &parts[..parts.len() - 1] {
        cursor.push(dir_part);
        let meta = fs::symlink_metadata(&cursor)?;
        if is_symlink_or_reparse(&meta) {
            return Err(WindowsPackageError::ForbiddenLinkOrReparse(cursor));
        }
        if !meta.is_dir() {
            return Err(WindowsPackageError::InvalidOutputDir(cursor));
        }
    }
    let target = cursor.join(parts[parts.len() - 1]);
    let meta = fs::symlink_metadata(&target)?;
    if is_symlink_or_reparse(&meta) {
        return Err(WindowsPackageError::ForbiddenLinkOrReparse(target));
    }
    if meta.len() > max_bytes as u64 {
        return Err(WindowsPackageError::OversizedEntry {
            name: rel_path.to_owned(),
            limit: max_bytes,
        });
    }
    Ok(read_regular_bounded(&target, max_bytes)?)
}

/// Validates `input`, stages a deterministic Windows release tree in a clean sibling directory,
/// atomically places it at `output_dir`, and verifies `output_dir` before returning.
pub fn stage_windows_release_dir(
    input: &WindowsPackageInput,
    output_dir: &Path,
) -> Result<VerifiedWindowsRelease, WindowsPackageError> {
    validate_version(&input.version)?;
    check_windows_payload_bounds(
        WINDOWS_LAUNCHER_MEMBER,
        WINDOWS_LAUNCHER_MEMBER,
        &input.launcher_exe,
        MAX_LAUNCHER_BYTES,
    )?;
    if let Some(ui) = &input.launcher_ui_exe {
        check_windows_payload_bounds(
            WINDOWS_LAUNCHER_UI_MEMBER,
            WINDOWS_LAUNCHER_UI_MEMBER,
            ui,
            MAX_LAUNCHER_BYTES,
        )?;
    }
    if let Some(steam) = &input.steam_exe {
        check_windows_payload_bounds(
            WINDOWS_STEAM_MEMBER,
            WINDOWS_STEAM_MEMBER,
            steam,
            MAX_HELPER_BIN_BYTES,
        )?;
    }
    if let Some(inst) = &input.install_exe {
        check_windows_payload_bounds(
            WINDOWS_INSTALL_MEMBER,
            WINDOWS_INSTALL_MEMBER,
            inst,
            MAX_HELPER_BIN_BYTES,
        )?;
    }
    if let Some(relay) = &input.save_relay_exe {
        check_windows_payload_bounds(
            WINDOWS_SAVE_RELAY_MEMBER,
            WINDOWS_SAVE_RELAY_MEMBER,
            relay,
            MAX_HELPER_BIN_BYTES,
        )?;
    }
    if let Some(ico) = &input.ico_bytes {
        check_windows_payload_bounds(WINDOWS_ICO_MEMBER, WINDOWS_ICO_MEMBER, ico, MAX_ICON_BYTES)?;
    }
    check_windows_payload_bounds(
        NOTICE_MEMBER,
        NOTICE_MEMBER,
        EMBEDDED_NOTICE.as_bytes(),
        MAX_NOTICE_BYTES,
    )?;

    let mut seen_icon_sizes = BTreeSet::new();
    for (size, png_bytes) in &input.png_icons {
        if !WINDOWS_PNG_ICON_SIZES.contains(size) {
            return Err(WindowsPackageError::UnsupportedIconSize(*size));
        }
        if !seen_icon_sizes.insert(*size) {
            return Err(WindowsPackageError::DuplicateIcon(*size));
        }
        let icon_path = windows_png_icon_member_path(*size);
        check_windows_payload_bounds(
            "icons/oot-universal.png",
            &icon_path,
            png_bytes,
            MAX_ICON_BYTES,
        )?;
        if !is_square_png(png_bytes, *size) {
            return Err(WindowsPackageError::InvalidIcon(*size));
        }
    }

    if output_dir.as_os_str().is_empty() {
        return Err(WindowsPackageError::InvalidOutputDir(
            output_dir.to_path_buf(),
        ));
    }
    let parent = output_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure_real_dir_package(parent)?;

    let had_existing = match fs::symlink_metadata(output_dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(WindowsPackageError::ForbiddenLinkOrReparse(
                output_dir.to_path_buf(),
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(WindowsPackageError::InvalidOutputDir(
                output_dir.to_path_buf(),
            ));
        }
        Ok(_) => {
            check_dir_tree_no_links_package(output_dir)?;
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };

    let mut staged_files: BTreeMap<String, (&[u8], u32)> = BTreeMap::new();
    staged_files.insert(
        WINDOWS_LAUNCHER_MEMBER.to_owned(),
        (input.launcher_exe.as_slice(), 0o755),
    );
    if let Some(ui) = &input.launcher_ui_exe {
        staged_files.insert(
            WINDOWS_LAUNCHER_UI_MEMBER.to_owned(),
            (ui.as_slice(), 0o755),
        );
    }
    if let Some(steam) = &input.steam_exe {
        staged_files.insert(WINDOWS_STEAM_MEMBER.to_owned(), (steam.as_slice(), 0o755));
    }
    if let Some(inst) = &input.install_exe {
        staged_files.insert(WINDOWS_INSTALL_MEMBER.to_owned(), (inst.as_slice(), 0o755));
    }
    let save_relay_sidecar: Option<Vec<u8>> = input
        .save_relay_exe
        .as_deref()
        .map(|relay| format!("{}\n", sha256_hex(relay)).into_bytes());
    if let (Some(relay), Some(sidecar)) = (&input.save_relay_exe, &save_relay_sidecar) {
        staged_files.insert(
            WINDOWS_SAVE_RELAY_MEMBER.to_owned(),
            (relay.as_slice(), 0o755),
        );
        staged_files.insert(
            WINDOWS_SAVE_RELAY_SHA256_MEMBER.to_owned(),
            (sidecar.as_slice(), 0o644),
        );
    }
    if let Some(ico) = &input.ico_bytes {
        staged_files.insert(WINDOWS_ICO_MEMBER.to_owned(), (ico.as_slice(), 0o644));
    }
    for (size, png_bytes) in &input.png_icons {
        staged_files.insert(
            windows_png_icon_member_path(*size),
            (png_bytes.as_slice(), 0o644),
        );
    }
    staged_files.insert(
        NOTICE_MEMBER.to_owned(),
        (EMBEDDED_NOTICE.as_bytes(), 0o644),
    );

    let mut manifest_entries = BTreeMap::new();
    for (rel_path, (bytes, _)) in &staged_files {
        manifest_entries.insert(
            rel_path.clone(),
            WindowsManifestEntry {
                path: rel_path.clone(),
                size: bytes.len() as u64,
                sha256: sha256_hex(bytes),
            },
        );
    }

    let manifest = WindowsPackageManifest {
        format_version: PACKAGE_FORMAT_VERSION,
        package_id: WINDOWS_PACKAGE_ARTIFACT_ID.to_owned(),
        app_version: input.version.clone(),
        r28_note: WINDOWS_R28_RENDERER_NOTE.to_owned(),
        entries: manifest_entries,
    };
    let manifest_bytes = manifest.encode();
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(WindowsPackageError::OversizedEntry {
            name: MANIFEST_MEMBER.to_owned(),
            limit: MAX_MANIFEST_BYTES,
        });
    }

    let seq = WINDOWS_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let stage_dir = parent.join(format!(".oot-win-release-stage-{pid}-{seq}"));
    let prev_dir = parent.join(format!(".oot-win-release-prev-{pid}-{seq}"));

    fs::create_dir(&stage_dir)?;
    let stage_res = (|| -> Result<(), WindowsPackageError> {
        for (rel_path, (bytes, mode)) in &staged_files {
            write_staged_release_file(&stage_dir, rel_path, bytes, *mode)?;
        }
        write_staged_release_file(&stage_dir, MANIFEST_MEMBER, &manifest_bytes, 0o644)?;
        Ok(())
    })();
    if let Err(err) = stage_res {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(err);
    }

    if had_existing {
        if let Err(err) = fs::rename(output_dir, &prev_dir) {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(err.into());
        }
    }
    if let Err(err) = fs::rename(&stage_dir, output_dir) {
        let _ = fs::remove_dir_all(&stage_dir);
        if had_existing {
            let _ = fs::rename(&prev_dir, output_dir);
        }
        return Err(err.into());
    }
    if had_existing {
        let _ = fs::remove_dir_all(&prev_dir);
    }

    verify_windows_release(output_dir)
}

/// Strictly verifies a Windows release directory against the desktop allowlist, `package.manifest`,
/// SHA-256 digests, embedded `NOTICE.txt`, and PNG icon headers without executing any file.
pub fn verify_windows_release(
    release_dir: &Path,
) -> Result<VerifiedWindowsRelease, WindowsPackageError> {
    let allowlist = WindowsReleaseAllowlist::desktop_release();
    let allowlist_report = verify_windows_release_dir(release_dir, &allowlist)?;

    let manifest_bytes =
        read_release_member_bounded(release_dir, MANIFEST_MEMBER, MAX_MANIFEST_BYTES)?;
    let manifest_sha256 = sha256_hex(&manifest_bytes);
    let manifest = WindowsPackageManifest::parse(&manifest_bytes)?;

    let on_disk_set: BTreeSet<String> = allowlist_report
        .verified_files
        .iter()
        .filter(|p| p.as_str() != MANIFEST_MEMBER)
        .cloned()
        .collect();
    let manifest_set: BTreeSet<String> = manifest.entries.keys().cloned().collect();
    if on_disk_set != manifest_set {
        let extra_on_disk: Vec<&str> = on_disk_set
            .difference(&manifest_set)
            .map(String::as_str)
            .collect();
        let missing_on_disk: Vec<&str> = manifest_set
            .difference(&on_disk_set)
            .map(String::as_str)
            .collect();
        return Err(WindowsPackageError::ManifestFileSetMismatch(format!(
            "unlisted_in_manifest=[{}], missing_on_disk=[{}]",
            extra_on_disk.join(", "),
            missing_on_disk.join(", ")
        )));
    }

    let mut members = BTreeMap::new();
    for (rel_path, entry) in &manifest.entries {
        let rule = windows_member_rule(rel_path).ok_or(WindowsPackageError::InvalidManifest(
            "missing member rule during verification",
        ))?;
        let bytes = read_release_member_bounded(release_dir, rel_path, rule.max_bytes)?;
        if bytes.len() as u64 != entry.size {
            return Err(WindowsPackageError::SizeMismatch {
                name: rel_path.clone(),
                expected: entry.size,
                actual: bytes.len(),
            });
        }
        let actual_sha256 = sha256_hex(&bytes);
        if actual_sha256 != entry.sha256 {
            return Err(WindowsPackageError::DigestMismatch {
                name: rel_path.clone(),
            });
        }
        if rel_path == NOTICE_MEMBER && bytes.as_slice() != EMBEDDED_NOTICE.as_bytes() {
            return Err(WindowsPackageError::NoticeMismatch);
        }
        if let Some(size) = rule.png_icon_size {
            if !is_square_png(&bytes, size) {
                return Err(WindowsPackageError::InvalidIcon(size));
            }
        }
        if let Some(kind) = scan_bytes_for_game_data(&bytes) {
            let rule = match kind {
                ContrabandKind::ForbiddenFilename(r)
                | ContrabandKind::ForbiddenExtension(r)
                | ContrabandKind::ForbiddenMagic(r) => r,
            };
            return Err(WindowsPackageError::ForbiddenGameData {
                name: rel_path.clone(),
                rule,
            });
        }
        members.insert(
            rel_path.clone(),
            VerifiedWindowsMember {
                path: rel_path.clone(),
                size: entry.size,
                sha256: actual_sha256,
                bytes,
            },
        );
    }

    if let Some(bin_member) = members.get(WINDOWS_SAVE_RELAY_MEMBER) {
        let sidecar_member = members.get(WINDOWS_SAVE_RELAY_SHA256_MEMBER).ok_or(
            WindowsPackageError::InvalidManifest(
                "save-relay.exe requires save-relay.exe.sha256 sidecar",
            ),
        )?;
        let expected_sidecar = format!("{}\n", sha256_hex(&bin_member.bytes));
        if sidecar_member.bytes.as_slice() != expected_sidecar.as_bytes() {
            return Err(WindowsPackageError::DigestMismatch {
                name: WINDOWS_SAVE_RELAY_SHA256_MEMBER.to_owned(),
            });
        }
    } else if members.contains_key(WINDOWS_SAVE_RELAY_SHA256_MEMBER) {
        return Err(WindowsPackageError::InvalidManifest(
            "save-relay.exe.sha256 sidecar present without save-relay.exe",
        ));
    }

    Ok(VerifiedWindowsRelease {
        format_version: manifest.format_version,
        package_id: manifest.package_id,
        app_version: manifest.app_version,
        r28_note: manifest.r28_note,
        manifest_sha256,
        manifest_bytes,
        total_bytes: allowlist_report.total_bytes,
        members,
    })
}

/// Errors returned during per-user Windows install, update, rollback, status, or uninstall.
#[derive(Debug)]
pub enum WindowsInstallError {
    /// Release directory failed Windows package verification.
    Package(WindowsPackageError),
    /// Windows environment/path layout failed validation.
    PathLayout(WindowsPathError),
    /// Invalid application version label.
    InvalidVersion(LinuxInstallError),
    /// Filesystem I/O failure.
    Io(std::io::Error),
    /// An explicit `local_app_data` or `app_data` root was empty, relative, or parent-traversing.
    InvalidRootPath(PathBuf),
    /// Install/cache directories overlapped protected user `saves`, `save-backups`, or `settings.json`.
    OverlappingRoots,
    /// `install-state.json` was malformed, oversized, or had an unsupported schema.
    InvalidState(&'static str),
    /// A symlink or Win32 reparse point (`0x0400`) was encountered at an install or user-data path.
    SymlinkedPath(PathBuf),
    /// Expected a real directory at the given path.
    NotADirectory(PathBuf),
    /// Expected a regular file at the given path.
    NotARegularFile(PathBuf),
    /// Rollback was requested when no previous verified version exists.
    NoPreviousVersion,
    /// Retained previous version directory failed verification or disagreed with `install-state.json`.
    CorruptPreviousVersion {
        /// Version label that failed verification.
        version: String,
        /// Explanation of the verification failure.
        reason: String,
    },
    /// Pre-switch M19 verified save backup failed before modifying active installation state.
    SaveBackup(oot_saves::BackupError),
}

impl fmt::Display for WindowsInstallError {
    /// Formats a human-readable Windows install, rollback, status, or uninstall diagnostic.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Package(e) => write!(f, "{e}"),
            Self::PathLayout(e) => write!(f, "{e}"),
            Self::InvalidVersion(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "Windows install I/O error: {e}"),
            Self::InvalidRootPath(p) => {
                write!(
                    f,
                    "refusing invalid, relative, or parent-traversing Windows root {}",
                    p.display()
                )
            }
            Self::OverlappingRoots => {
                f.write_str("Windows install/cache folders overlap protected saves or settings")
            }
            Self::InvalidState(reason) => write!(f, "invalid Windows install state: {reason}"),
            Self::SymlinkedPath(p) => {
                write!(
                    f,
                    "refusing symlink or Win32 reparse point at {}",
                    p.display()
                )
            }
            Self::NotADirectory(p) => write!(f, "expected directory at {}", p.display()),
            Self::NotARegularFile(p) => write!(f, "expected regular file at {}", p.display()),
            Self::NoPreviousVersion => {
                f.write_str("no previous verified Windows version to roll back to")
            }
            Self::CorruptPreviousVersion { version, reason } => {
                write!(
                    f,
                    "previous Windows version `{version}` failed verification: {reason}"
                )
            }
            Self::SaveBackup(e) => write!(f, "pre-switch Windows save backup failed: {e}"),
        }
    }
}

impl std::error::Error for WindowsInstallError {
    /// Returns the underlying wrapped error when available.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Package(e) => Some(e),
            Self::PathLayout(e) => Some(e),
            Self::InvalidVersion(e) => Some(e),
            Self::Io(e) => Some(e),
            Self::SaveBackup(e) => Some(e),
            _ => None,
        }
    }
}

impl From<WindowsPackageError> for WindowsInstallError {
    /// Wraps a `WindowsPackageError` into `WindowsInstallError::Package`.
    fn from(error: WindowsPackageError) -> Self {
        Self::Package(error)
    }
}

impl From<WindowsPathError> for WindowsInstallError {
    /// Wraps a `WindowsPathError` into `WindowsInstallError::PathLayout`.
    fn from(error: WindowsPathError) -> Self {
        Self::PathLayout(error)
    }
}

impl From<LinuxInstallError> for WindowsInstallError {
    /// Wraps a `LinuxInstallError` version failure into `WindowsInstallError::InvalidVersion`.
    fn from(error: LinuxInstallError) -> Self {
        Self::InvalidVersion(error)
    }
}

impl From<std::io::Error> for WindowsInstallError {
    /// Wraps a standard I/O error into `WindowsInstallError::Io`.
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Resolved filesystem paths for a per-user Windows installation and its protected save/settings roots.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsInstallPaths {
    /// `%LOCALAPPDATA%\OOT-Universal`.
    pub local_root: PathBuf,
    /// `%LOCALAPPDATA%\OOT-Universal\install`.
    pub install_root: PathBuf,
    /// `%LOCALAPPDATA%\OOT-Universal\install\versions`.
    pub versions_dir: PathBuf,
    /// `%LOCALAPPDATA%\OOT-Universal\install\install-state.json`.
    pub state_file: PathBuf,
    /// `%LOCALAPPDATA%\OOT-Universal\install\current` (mirrored regular-file active directory).
    pub active_launcher_dir: PathBuf,
    /// `%LOCALAPPDATA%\OOT-Universal\cache`.
    pub cache_dir: PathBuf,
    /// `%LOCALAPPDATA%\OOT-Universal\staging`.
    pub staging_dir: PathBuf,
    /// `%LOCALAPPDATA%\OOT-Universal\settings.json`.
    pub settings_path: PathBuf,
    /// `%APPDATA%\OOT-Universal`.
    pub roaming_root: PathBuf,
    /// `%APPDATA%\OOT-Universal\saves`.
    pub saves_dir: PathBuf,
    /// `%APPDATA%\OOT-Universal\save-backups`.
    pub backups_dir: PathBuf,
}

impl WindowsInstallPaths {
    /// Derives per-user Windows installation paths from a validated [`WindowsAppLayout`].
    pub fn from_layout(layout: &WindowsAppLayout) -> Self {
        let local_root = PathBuf::from(&layout.local_root);
        let install_root = PathBuf::from(&layout.install);
        let versions_dir = install_root.join("versions");
        let state_file = install_root.join("install-state.json");
        let active_launcher_dir = install_root.join("current");
        let cache_dir = PathBuf::from(&layout.cache);
        let staging_dir = PathBuf::from(&layout.staging);
        let settings_path = local_root.join("settings.json");
        let roaming_root = PathBuf::from(&layout.roaming_root);
        let saves_dir = PathBuf::from(&layout.saves);
        let backups_dir = PathBuf::from(&layout.save_backups);
        Self {
            local_root,
            install_root,
            versions_dir,
            state_file,
            active_launcher_dir,
            cache_dir,
            staging_dir,
            settings_path,
            roaming_root,
            saves_dir,
            backups_dir,
        }
    }

    /// Derives per-user Windows installation paths from explicit `local_app_data` and `app_data`
    /// base directories, validating non-empty, absolute, non-traversing, non-overlapping roots
    /// portably across Windows and Unix hosts.
    pub fn from_roots(local_app_data: &Path, app_data: &Path) -> Result<Self, WindowsInstallError> {
        validate_explicit_base_root(local_app_data)?;
        validate_explicit_base_root(app_data)?;

        let local_root = local_app_data.join(WINDOWS_APP_DIR_NAME);
        let install_root = local_root.join("install");
        let versions_dir = install_root.join("versions");
        let state_file = install_root.join("install-state.json");
        let active_launcher_dir = install_root.join("current");
        let cache_dir = local_root.join("cache");
        let staging_dir = local_root.join("staging");
        let settings_path = local_root.join("settings.json");
        let roaming_root = app_data.join(WINDOWS_APP_DIR_NAME);
        let saves_dir = roaming_root.join("saves");
        let backups_dir = roaming_root.join("save-backups");

        let builds_dir = local_root.join("builds");
        let generations_dir = local_root.join("generations");
        let work_dirs = [
            &install_root,
            &cache_dir,
            &staging_dir,
            &builds_dir,
            &generations_dir,
        ];
        let protected_paths = [&saves_dir, &backups_dir, &settings_path];

        for work in &work_dirs {
            for protected in &protected_paths {
                if paths_overlap(work, protected) || paths_overlap_case_insensitive(work, protected)
                {
                    return Err(WindowsInstallError::OverlappingRoots);
                }
            }
        }

        Ok(Self {
            local_root,
            install_root,
            versions_dir,
            state_file,
            active_launcher_dir,
            cache_dir,
            staging_dir,
            settings_path,
            roaming_root,
            saves_dir,
            backups_dir,
        })
    }

    /// Returns the active regular launcher executable path `<install_root>/current/oot-universal.exe`.
    pub fn active_launcher_exe(&self) -> PathBuf {
        self.active_launcher_dir.join(WINDOWS_LAUNCHER_MEMBER)
    }

    /// Returns `<versions_dir>/<version>` after validating `version`.
    pub fn version_dir(&self, version: &str) -> Result<PathBuf, WindowsInstallError> {
        validate_version(version)?;
        Ok(self.versions_dir.join(version))
    }
}

/// Summary returned after installing or upgrading a Windows release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsInstallOutcome {
    /// Newly activated application version.
    pub installed_version: String,
    /// Retained previous version available for rollback, if any.
    pub previous_version: Option<String>,
    /// Version directory `<versions_dir>/<installed_version>`.
    pub version_dir: PathBuf,
    /// Active regular launcher executable path `<install_root>/current/oot-universal.exe`.
    pub active_launcher_exe: PathBuf,
    /// Verified pre-update save backup directory under `save-backups/`, if an M19 backup ran.
    pub save_backup_root: Option<PathBuf>,
}

/// Summary returned after rolling back a Windows installation to `previous_version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsRollbackOutcome {
    /// Restored active application version.
    pub active_version: String,
    /// Version that was active prior to rolling back.
    pub rolled_back_from: String,
    /// Active regular launcher executable path `<install_root>/current/oot-universal.exe`.
    pub active_launcher_exe: PathBuf,
    /// Verified pre-rollback save backup directory under `save-backups/`, if an M19 backup ran.
    pub save_backup_root: Option<PathBuf>,
}

/// Read-only inspection summary of a per-user Windows installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsInstallStatus {
    /// Active installed version recorded in `install-state.json`, if present.
    pub active_version: Option<String>,
    /// Retained previous rollback version recorded in `install-state.json`, if present.
    pub previous_version: Option<String>,
    /// Sorted list of all recorded installed versions.
    pub installed_versions: Vec<String>,
    /// Active regular launcher executable path `<install_root>/current/oot-universal.exe`.
    pub active_launcher_exe: PathBuf,
    /// `true` when `current/` and its recorded digests in `install-state.json` verify cleanly.
    pub active_verified: bool,
}

/// Summary of removed application/cache files and preserved user data after Windows uninstall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsUninstallOutcome {
    /// Sorted version directories removed from `<install_root>/versions`.
    pub removed_versions: Vec<String>,
    /// Whether `<install_root>/current` existed and was removed.
    pub removed_current_dir: bool,
    /// Whether `<install_root>/install-state.json` existed and was removed.
    pub removed_state_file: bool,
    /// Cached build paths removed when `purge_builds` was enabled.
    pub removed_builds: Vec<PathBuf>,
    /// Preserved user save directory (`%APPDATA%\OOT-Universal\saves`).
    pub saves_dir: PathBuf,
    /// Preserved save-backups directory (`%APPDATA%\OOT-Universal\save-backups`).
    pub backups_dir: PathBuf,
    /// Preserved settings file path (`%LOCALAPPDATA%\OOT-Universal\settings.json`).
    pub settings_path: PathBuf,
}

/// Persisted JSON schema for `<install_root>/install-state.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WindowsInstallState {
    /// State schema version (`1`).
    format_version: u32,
    /// Currently active application version.
    active_version: String,
    /// Immediate previous rollback version, if available.
    previous_version: Option<String>,
    /// Stack of prior active versions for rollback tracking.
    #[serde(default)]
    history: Vec<String>,
    /// Per-version recorded manifest and file digests.
    versions: BTreeMap<String, WindowsVersionRecord>,
}

/// Recorded manifest and member digests for one installed Windows version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WindowsVersionRecord {
    /// Application version string.
    version: String,
    /// Lowercase hex SHA-256 of `package.manifest`.
    manifest_sha256: String,
    /// Sorted per-file size and SHA-256 records.
    files: Vec<WindowsFileRecord>,
}

/// Recorded size and SHA-256 digest for one installed regular file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WindowsFileRecord {
    /// Canonical `/`-separated relative path.
    path: String,
    /// Exact file size in bytes.
    size: u64,
    /// Lowercase hex SHA-256 digest.
    sha256: String,
}

/// Validates that `root` is a non-empty, absolute, non-root, non-traversing base path with no
/// NUL/control characters or Win32 device prefixes.
fn validate_explicit_base_root(root: &Path) -> Result<(), WindowsInstallError> {
    let bad = || WindowsInstallError::InvalidRootPath(root.to_path_buf());
    let raw_bytes = root.as_os_str().as_encoded_bytes();
    if raw_bytes.is_empty() || raw_bytes.iter().any(|&b| b <= 0x1f) {
        return Err(bad());
    }
    if raw_bytes.starts_with(br"\\?\")
        || raw_bytes.starts_with(br"\\.\")
        || raw_bytes.starts_with(b"//?/")
        || raw_bytes.starts_with(b"//./")
    {
        return Err(bad());
    }
    if !root.is_absolute() {
        return Err(bad());
    }
    if let Some(s) = root.to_str() {
        if s.split(['/', '\\']).any(|seg| matches!(seg, "." | "..")) {
            return Err(bad());
        }
    }
    let mut saw_normal = false;
    for comp in root.components() {
        match comp {
            Component::Prefix(_) | Component::RootDir => {}
            Component::CurDir | Component::ParentDir => return Err(bad()),
            Component::Normal(seg) => {
                if seg == "." || seg == ".." {
                    return Err(bad());
                }
                saw_normal = true;
            }
        }
    }
    if !saw_normal {
        return Err(bad());
    }
    Ok(())
}

/// Returns `true` when `path` contains NUL/control bytes or `..` / `.` traversal segments.
fn has_forbidden_components(path: &Path) -> bool {
    let raw = path.as_os_str().as_encoded_bytes();
    if raw.is_empty() || raw.iter().any(|&b| b <= 0x1f) {
        return true;
    }
    if let Some(s) = path.to_str() {
        if s.split(['/', '\\']).any(|seg| matches!(seg, "." | "..")) {
            return true;
        }
    }
    path.components().any(|c| {
        matches!(c, Component::CurDir | Component::ParentDir)
            || matches!(c, Component::Normal(s) if s == "." || s == "..")
    })
}

/// Returns `true` when `a` is an ancestor of `b` or `b` is an ancestor of `a`.
fn paths_overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Normalizes path segments to lowercase ASCII for cross-platform case-insensitive overlap checks.
fn lowercase_segments(path: &Path) -> Vec<String> {
    path.components()
        .filter_map(|c| match c {
            Component::Prefix(p) => Some(p.as_os_str().to_string_lossy().to_ascii_lowercase()),
            Component::Normal(s) => Some(s.to_string_lossy().to_ascii_lowercase()),
            Component::RootDir | Component::CurDir | Component::ParentDir => None,
        })
        .collect()
}

/// Returns `true` when `a` and `b` overlap under ASCII case-insensitive component matching.
fn paths_overlap_case_insensitive(a: &Path, b: &Path) -> bool {
    let sa = lowercase_segments(a);
    let sb = lowercase_segments(b);
    if sa.is_empty() || sb.is_empty() {
        return false;
    }
    let min_len = sa.len().min(sb.len());
    sa[..min_len] == sb[..min_len]
}

/// Checks that `path`, if present on disk, is a real directory (not a symlink/reparse point or file).
fn check_real_dir_if_present(path: &Path) -> Result<(), WindowsInstallError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            Err(WindowsInstallError::SymlinkedPath(path.to_path_buf()))
        }
        Ok(meta) if !meta.is_dir() => Err(WindowsInstallError::NotADirectory(path.to_path_buf())),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Checks that `path`, if present on disk, is a regular file (not a symlink/reparse point or dir).
fn check_regular_file_if_present(path: &Path) -> Result<(), WindowsInstallError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            Err(WindowsInstallError::SymlinkedPath(path.to_path_buf()))
        }
        Ok(meta) if !meta.is_file() => {
            Err(WindowsInstallError::NotARegularFile(path.to_path_buf()))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Ensures `dir` exists as a real non-symlink/non-reparse directory, creating missing components.
fn ensure_real_dir_install(dir: &Path) -> Result<(), WindowsInstallError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(WindowsInstallError::SymlinkedPath(dir.to_path_buf()));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(WindowsInstallError::NotADirectory(dir.to_path_buf()));
        }
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    if let Some(parent) = dir.parent() {
        if !parent.as_os_str().is_empty() && parent != dir {
            check_real_dir_if_present(parent)?;
        }
    }
    fs::create_dir_all(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if is_symlink_or_reparse(&meta) {
        return Err(WindowsInstallError::SymlinkedPath(dir.to_path_buf()));
    }
    if !meta.is_dir() {
        return Err(WindowsInstallError::NotADirectory(dir.to_path_buf()));
    }
    Ok(())
}

/// Recursively verifies that an existing directory tree contains no symlinks or Win32 reparse points.
fn check_tree_no_links_install(dir: &Path) -> Result<(), WindowsInstallError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse(&meta) {
            return Err(WindowsInstallError::SymlinkedPath(path));
        }
        if meta.is_dir() {
            check_tree_no_links_install(&path)?;
        }
    }
    Ok(())
}

/// Canonicalizes the deepest existing ancestor of `path` (after rejecting symlinks/reparse points)
/// and appends non-existent trailing segments so canonical overlap checks catch aliased roots.
fn canonicalize_for_overlap(path: &Path) -> Result<PathBuf, WindowsInstallError> {
    if !path.is_absolute() || has_forbidden_components(path) {
        return Err(WindowsInstallError::InvalidRootPath(path.to_path_buf()));
    }
    let mut tail = Vec::new();
    let mut cur = path;
    loop {
        match fs::symlink_metadata(cur) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) {
                    return Err(WindowsInstallError::SymlinkedPath(cur.to_path_buf()));
                }
                let mut resolved = fs::canonicalize(cur)?;
                for seg in tail.into_iter().rev() {
                    resolved.push(seg);
                }
                return Ok(resolved);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(name) = cur.file_name() {
                    tail.push(name.to_os_string());
                }
                match cur.parent() {
                    Some(parent) if parent != cur => cur = parent,
                    _ => return Ok(path.to_path_buf()),
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Pre-validates core install and protected user paths against symlinks/reparse points and overlap.
fn validate_paths_safety(paths: &WindowsInstallPaths) -> Result<(), WindowsInstallError> {
    if let Some(local_base) = paths.local_root.parent() {
        check_real_dir_if_present(local_base)?;
    }
    if let Some(roaming_base) = paths.roaming_root.parent() {
        check_real_dir_if_present(roaming_base)?;
    }
    check_real_dir_if_present(&paths.local_root)?;
    check_real_dir_if_present(&paths.install_root)?;
    check_real_dir_if_present(&paths.versions_dir)?;
    check_real_dir_if_present(&paths.active_launcher_dir)?;
    check_regular_file_if_present(&paths.state_file)?;

    check_real_dir_if_present(&paths.roaming_root)?;
    check_real_dir_if_present(&paths.saves_dir)?;
    check_real_dir_if_present(&paths.backups_dir)?;
    check_regular_file_if_present(&paths.settings_path)?;

    let canon_install = canonicalize_for_overlap(&paths.install_root)?;
    let canon_saves = canonicalize_for_overlap(&paths.saves_dir)?;
    let canon_backups = canonicalize_for_overlap(&paths.backups_dir)?;
    let canon_settings = canonicalize_for_overlap(&paths.settings_path)?;

    if paths_overlap(&canon_install, &canon_saves)
        || paths_overlap(&canon_install, &canon_backups)
        || paths_overlap(&canon_install, &canon_settings)
        || paths_overlap_case_insensitive(&canon_install, &canon_saves)
        || paths_overlap_case_insensitive(&canon_install, &canon_backups)
        || paths_overlap_case_insensitive(&canon_install, &canon_settings)
    {
        return Err(WindowsInstallError::OverlappingRoots);
    }

    Ok(())
}

/// Converts a [`VerifiedWindowsRelease`] into the persisted [`WindowsVersionRecord`].
fn build_windows_version_record(release: &VerifiedWindowsRelease) -> WindowsVersionRecord {
    let files = release
        .members
        .values()
        .map(|m| WindowsFileRecord {
            path: m.path.clone(),
            size: m.size,
            sha256: m.sha256.clone(),
        })
        .collect();
    WindowsVersionRecord {
        version: release.app_version.clone(),
        manifest_sha256: release.manifest_sha256.clone(),
        files,
    }
}

/// Verifies that a [`VerifiedWindowsRelease`] matches a stored [`WindowsVersionRecord`] byte-for-byte.
fn release_matches_version_record(
    release: &VerifiedWindowsRelease,
    record: &WindowsVersionRecord,
) -> bool {
    if release.app_version != record.version
        || release.manifest_sha256 != record.manifest_sha256
        || release.members.len() != record.files.len()
    {
        return false;
    }
    for file in &record.files {
        let Some(member) = release.members.get(&file.path) else {
            return false;
        };
        if member.size != file.size || member.sha256 != file.sha256 {
            return false;
        }
    }
    true
}

/// Reads and validates `<install_root>/install-state.json` if present.
fn read_windows_state_optional(
    state_path: &Path,
) -> Result<Option<WindowsInstallState>, WindowsInstallError> {
    match fs::symlink_metadata(state_path) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(WindowsInstallError::SymlinkedPath(state_path.to_path_buf()));
        }
        Ok(meta) if !meta.is_file() => {
            return Err(WindowsInstallError::NotARegularFile(
                state_path.to_path_buf(),
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }

    let bytes = read_regular_bounded(state_path, MAX_WINDOWS_STATE_BYTES).map_err(|_| {
        WindowsInstallError::InvalidState("install-state.json is unreadable or oversized")
    })?;
    let state: WindowsInstallState = serde_json::from_slice(&bytes)
        .map_err(|_| WindowsInstallError::InvalidState("install-state.json is not valid JSON"))?;
    if state.format_version != WINDOWS_STATE_FORMAT_VERSION {
        return Err(WindowsInstallError::InvalidState(
            "unsupported install-state.json format_version",
        ));
    }
    validate_version(&state.active_version)?;
    if let Some(prev) = &state.previous_version {
        validate_version(prev)?;
    }
    for hist in &state.history {
        validate_version(hist)?;
    }
    for (ver, rec) in &state.versions {
        validate_version(ver)?;
        if ver != &rec.version || !is_lower_hex_sha256(&rec.manifest_sha256) {
            return Err(WindowsInstallError::InvalidState(
                "corrupt version record in install-state.json",
            ));
        }
        for file in &rec.files {
            if !is_safe_relative_ascii_path(&file.path) || !is_lower_hex_sha256(&file.sha256) {
                return Err(WindowsInstallError::InvalidState(
                    "corrupt file digest entry in install-state.json",
                ));
            }
        }
    }
    Ok(Some(state))
}

/// Serializes `state` as pretty JSON and writes it atomically via temp file + rename.
fn write_windows_state_atomic(
    state_path: &Path,
    state: &WindowsInstallState,
) -> Result<(), WindowsInstallError> {
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|_| WindowsInstallError::InvalidState("failed to serialize install-state.json"))?;
    write_atomic_regular(state_path, &bytes, 0o644)?;
    Ok(())
}

/// Stages all verified members and `package.manifest` from `release` into a fresh `stage_dir`.
fn stage_verified_release_copy(
    stage_dir: &Path,
    release: &VerifiedWindowsRelease,
) -> Result<(), WindowsInstallError> {
    fs::create_dir(stage_dir)?;
    let write_res = (|| -> Result<(), WindowsPackageError> {
        for member in release.members.values() {
            let mode = if member.path.ends_with(".exe") {
                0o755
            } else {
                0o644
            };
            write_staged_release_file(stage_dir, &member.path, &member.bytes, mode)?;
        }
        write_staged_release_file(stage_dir, MANIFEST_MEMBER, &release.manifest_bytes, 0o644)?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_dir_all(stage_dir);
        return Err(err.into());
    }
    Ok(())
}

/// Returns `true` when `dir` exists as a real non-symlink directory containing at least one entry.
fn real_dir_has_any_entry(dir: &Path) -> Result<bool, WindowsInstallError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            Err(WindowsInstallError::SymlinkedPath(dir.to_path_buf()))
        }
        Ok(meta) if !meta.is_dir() => Err(WindowsInstallError::NotADirectory(dir.to_path_buf())),
        Ok(_) => Ok(fs::read_dir(dir)?.next().is_some()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Recursively inspects `saves_dir` without following symlinks/reparse points to determine whether
/// it contains at least one regular save file (or a forbidden non-regular entry that `oot_saves`
/// must reject).
fn saves_tree_needs_backup(
    dir: &Path,
    depth: usize,
    seen: &mut usize,
) -> Result<bool, WindowsInstallError> {
    let limits = oot_saves::BackupLimits::default();
    if depth > limits.max_depth || *seen > limits.max_entries {
        // Delegate limit enforcement to `oot_saves::run_after_verified_backup`.
        return Ok(true);
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        *seen += 1;
        if *seen > limits.max_entries {
            return Ok(true);
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse(&meta) {
            // Force the M19 backup gate to run or fail immediately on any symlink/reparse point.
            return Err(WindowsInstallError::SaveBackup(
                oot_saves::BackupError::Unsupported {
                    path: path.display().to_string(),
                    kind: "symlink or reparse point",
                },
            ));
        }
        let ft = meta.file_type();
        if ft.is_file() {
            return Ok(true);
        }
        if ft.is_dir() {
            if saves_tree_needs_backup(&path, depth + 1, seen)? {
                return Ok(true);
            }
        } else {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Returns `true` when `saves_dir` exists and contains at least one regular save file (rejecting
/// any symlink or Win32 reparse point encountered inside `saves_dir` before switching versions).
fn saves_dir_requires_m19_backup(saves_dir: &Path) -> Result<bool, WindowsInstallError> {
    match fs::symlink_metadata(saves_dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            Err(WindowsInstallError::SymlinkedPath(saves_dir.to_path_buf()))
        }
        Ok(meta) if !meta.is_dir() => {
            Err(WindowsInstallError::NotADirectory(saves_dir.to_path_buf()))
        }
        Ok(_) => {
            let mut seen = 0usize;
            saves_tree_needs_backup(saves_dir, 1, &mut seen)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Executes `op` behind [`oot_saves::run_after_verified_backup`] whenever `saves_dir` exists and
/// holds at least one regular save file (SPEC M19).
fn gate_with_windows_save_backup<T>(
    paths: &WindowsInstallPaths,
    op: impl FnOnce() -> Result<T, WindowsInstallError>,
) -> Result<(T, Option<PathBuf>), WindowsInstallError> {
    if !saves_dir_requires_m19_backup(&paths.saves_dir)? {
        return Ok((op()?, None));
    }
    if let Some(roaming_base) = paths.roaming_root.parent() {
        ensure_real_dir_install(roaming_base)?;
    }
    ensure_real_dir_install(&paths.roaming_root)?;
    ensure_real_dir_install(&paths.backups_dir)?;

    match oot_saves::run_after_verified_backup(
        &paths.saves_dir,
        &paths.backups_dir,
        &oot_saves::BackupLimits::default(),
        op,
    ) {
        Ok(success) => Ok((success.value, Some(success.backup_root))),
        Err(oot_saves::UpdateError::Backup(err)) => Err(WindowsInstallError::SaveBackup(err)),
        Err(oot_saves::UpdateError::Update { error, .. }) => Err(error),
    }
}

/// Verifies `release_dir` and installs or upgrades it into `paths`, gating updates on a verified
/// M19 save backup when user saves are present.
pub fn install_windows(
    paths: &WindowsInstallPaths,
    release_dir: &Path,
) -> Result<WindowsInstallOutcome, WindowsInstallError> {
    let verified = verify_windows_release(release_dir)?;
    install_verified_windows_release(paths, &verified)
}

/// Installs or upgrades an already verified Windows release into `paths`.
pub fn install_verified_windows_release(
    paths: &WindowsInstallPaths,
    release: &VerifiedWindowsRelease,
) -> Result<WindowsInstallOutcome, WindowsInstallError> {
    validate_version(&release.app_version)?;
    validate_paths_safety(paths)?;

    if let Some(local_base) = paths.local_root.parent() {
        ensure_real_dir_install(local_base)?;
    }
    ensure_real_dir_install(&paths.local_root)?;
    ensure_real_dir_install(&paths.install_root)?;
    ensure_real_dir_install(&paths.versions_dir)?;

    let existing_state = read_windows_state_optional(&paths.state_file)?;
    let had_current = real_dir_has_any_entry(&paths.active_launcher_dir)?
        || fs::symlink_metadata(&paths.active_launcher_dir).is_ok();
    if had_current {
        check_tree_no_links_install(&paths.active_launcher_dir)?;
    }

    let target_version_dir = paths.version_dir(&release.app_version)?;
    let had_target_version = match fs::symlink_metadata(&target_version_dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(WindowsInstallError::SymlinkedPath(target_version_dir));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(WindowsInstallError::NotADirectory(target_version_dir));
        }
        Ok(_) => {
            check_tree_no_links_install(&target_version_dir)?;
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };

    let seq = WINDOWS_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let version_stage_dir = paths.versions_dir.join(format!(
        ".version-stage-{}-{pid}-{seq}",
        release.app_version
    ));
    let version_prev_dir = paths
        .versions_dir
        .join(format!(".version-prev-{}-{pid}-{seq}", release.app_version));
    let current_stage_dir = paths
        .install_root
        .join(format!(".current-stage-{pid}-{seq}"));
    let current_prev_dir = paths
        .install_root
        .join(format!(".current-prev-{pid}-{seq}"));

    stage_verified_release_copy(&version_stage_dir, release)?;
    if let Err(err) = stage_verified_release_copy(&current_stage_dir, release) {
        let _ = fs::remove_dir_all(&version_stage_dir);
        return Err(err);
    }

    let previous_active = existing_state.as_ref().map(|s| s.active_version.clone());
    let mut new_state = existing_state
        .clone()
        .unwrap_or_else(|| WindowsInstallState {
            format_version: WINDOWS_STATE_FORMAT_VERSION,
            active_version: release.app_version.clone(),
            previous_version: None,
            history: Vec::new(),
            versions: BTreeMap::new(),
        });
    if let Some(prev) = &previous_active {
        if prev != &release.app_version {
            new_state.history.push(prev.clone());
            new_state.previous_version = Some(prev.clone());
        }
    }
    new_state.active_version = release.app_version.clone();
    new_state.versions.insert(
        release.app_version.clone(),
        build_windows_version_record(release),
    );

    let is_update = existing_state.is_some() || had_current;
    let commit_switch = || -> Result<(), WindowsInstallError> {
        if had_target_version {
            fs::rename(&target_version_dir, &version_prev_dir)?;
        }
        if let Err(err) = fs::rename(&version_stage_dir, &target_version_dir) {
            if had_target_version {
                let _ = fs::rename(&version_prev_dir, &target_version_dir);
            }
            return Err(err.into());
        }

        if had_current {
            if let Err(err) = fs::rename(&paths.active_launcher_dir, &current_prev_dir) {
                restore_swapped_dir(&target_version_dir, &version_prev_dir, had_target_version);
                return Err(err.into());
            }
        }
        if let Err(err) = fs::rename(&current_stage_dir, &paths.active_launcher_dir) {
            if had_current {
                let _ = fs::rename(&current_prev_dir, &paths.active_launcher_dir);
            }
            restore_swapped_dir(&target_version_dir, &version_prev_dir, had_target_version);
            return Err(err.into());
        }

        if let Err(err) = write_windows_state_atomic(&paths.state_file, &new_state) {
            restore_swapped_dir(&paths.active_launcher_dir, &current_prev_dir, had_current);
            restore_swapped_dir(&target_version_dir, &version_prev_dir, had_target_version);
            return Err(err);
        }

        if had_current {
            let _ = fs::remove_dir_all(&current_prev_dir);
        }
        if had_target_version {
            let _ = fs::remove_dir_all(&version_prev_dir);
        }
        Ok(())
    };

    let switch_res = if is_update {
        gate_with_windows_save_backup(paths, commit_switch)
    } else {
        commit_switch().map(|()| ((), None))
    };

    let ((), save_backup_root) = match switch_res {
        Ok(ok) => ok,
        Err(err) => {
            let _ = fs::remove_dir_all(&version_stage_dir);
            let _ = fs::remove_dir_all(&current_stage_dir);
            return Err(err);
        }
    };

    Ok(WindowsInstallOutcome {
        installed_version: release.app_version.clone(),
        previous_version: new_state.previous_version,
        version_dir: target_version_dir,
        active_launcher_exe: paths.active_launcher_exe(),
        save_backup_root,
    })
}

/// Restores `target_dir` from `prev_dir` (or removes `target_dir` if newly created) on error.
fn restore_swapped_dir(target_dir: &Path, prev_dir: &Path, had_prev: bool) {
    let _ = fs::remove_dir_all(target_dir);
    if had_prev {
        let _ = fs::rename(prev_dir, target_dir);
    }
}

/// Atomically rolls a Windows installation back to `previous_version` after re-verifying
/// `<versions_dir>/<previous_version>`, cross-checking digests recorded in `install-state.json`,
/// and gating the switch on a verified M19 save backup when user saves exist.
pub fn rollback_windows(
    paths: &WindowsInstallPaths,
) -> Result<WindowsRollbackOutcome, WindowsInstallError> {
    validate_paths_safety(paths)?;

    let mut state = read_windows_state_optional(&paths.state_file)?
        .ok_or(WindowsInstallError::NoPreviousVersion)?;
    let previous = match state.previous_version.take() {
        Some(prev) => {
            if state.history.last().map(String::as_str) == Some(prev.as_str()) {
                state.history.pop();
            }
            prev
        }
        None => state
            .history
            .pop()
            .ok_or(WindowsInstallError::NoPreviousVersion)?,
    };
    let rolled_back_from = state.active_version.clone();

    let record = state.versions.get(&previous).ok_or_else(|| {
        WindowsInstallError::CorruptPreviousVersion {
            version: previous.clone(),
            reason: "previous version has no recorded digests in install-state.json".to_owned(),
        }
    })?;

    let prev_dir = paths.version_dir(&previous)?;
    let verified_prev = verify_windows_release(&prev_dir).map_err(|err| {
        WindowsInstallError::CorruptPreviousVersion {
            version: previous.clone(),
            reason: err.to_string(),
        }
    })?;
    if !release_matches_version_record(&verified_prev, record) {
        return Err(WindowsInstallError::CorruptPreviousVersion {
            version: previous,
            reason: "verified files do not match digests recorded in install-state.json".to_owned(),
        });
    }

    let had_current = fs::symlink_metadata(&paths.active_launcher_dir).is_ok();
    if had_current {
        check_real_dir_if_present(&paths.active_launcher_dir)?;
        check_tree_no_links_install(&paths.active_launcher_dir)?;
    }

    let seq = WINDOWS_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let current_stage_dir = paths
        .install_root
        .join(format!(".current-stage-{pid}-{seq}"));
    let current_prev_dir = paths
        .install_root
        .join(format!(".current-prev-{pid}-{seq}"));

    stage_verified_release_copy(&current_stage_dir, &verified_prev)?;

    state.active_version = previous.clone();
    state.previous_version = state.history.last().cloned();

    let switch_res = gate_with_windows_save_backup(paths, || {
        if had_current {
            fs::rename(&paths.active_launcher_dir, &current_prev_dir)?;
        }
        if let Err(err) = fs::rename(&current_stage_dir, &paths.active_launcher_dir) {
            if had_current {
                let _ = fs::rename(&current_prev_dir, &paths.active_launcher_dir);
            }
            return Err(err.into());
        }
        if let Err(err) = write_windows_state_atomic(&paths.state_file, &state) {
            restore_swapped_dir(&paths.active_launcher_dir, &current_prev_dir, had_current);
            return Err(err);
        }
        if had_current {
            let _ = fs::remove_dir_all(&current_prev_dir);
        }
        Ok(())
    });

    let ((), save_backup_root) = match switch_res {
        Ok(ok) => ok,
        Err(err) => {
            let _ = fs::remove_dir_all(&current_stage_dir);
            return Err(err);
        }
    };

    Ok(WindowsRollbackOutcome {
        active_version: previous,
        rolled_back_from,
        active_launcher_exe: paths.active_launcher_exe(),
        save_backup_root,
    })
}

/// Inspects the current per-user Windows installation status and verifies `<install_root>/current`
/// without mutating the filesystem.
pub fn status_windows(
    paths: &WindowsInstallPaths,
) -> Result<WindowsInstallStatus, WindowsInstallError> {
    validate_paths_safety(paths)?;
    let state = read_windows_state_optional(&paths.state_file)?;
    let active_launcher_exe = paths.active_launcher_exe();

    let Some(state) = state else {
        return Ok(WindowsInstallStatus {
            active_version: None,
            previous_version: None,
            installed_versions: Vec::new(),
            active_launcher_exe,
            active_verified: false,
        });
    };

    let previous_version = state
        .previous_version
        .clone()
        .or_else(|| state.history.last().cloned());
    let installed_versions: Vec<String> = state.versions.keys().cloned().collect();

    let active_verified = match (
        state.versions.get(&state.active_version),
        verify_windows_release(&paths.active_launcher_dir),
    ) {
        (Some(record), Ok(verified)) => {
            release_matches_version_record(&verified, record)
                && fs::symlink_metadata(&active_launcher_exe)
                    .map(|m| !is_symlink_or_reparse(&m) && m.is_file())
                    .unwrap_or(false)
        }
        _ => false,
    };

    Ok(WindowsInstallStatus {
        active_version: Some(state.active_version),
        previous_version,
        installed_versions,
        active_launcher_exe,
        active_verified,
    })
}

/// Removes `<install_root>/current`, `<install_root>/versions`, `install-state.json`, and
/// optionally build cache directories (`cache`, `builds`, `generations`) while strictly preserving
/// user `saves`, `save-backups`, and `settings.json`.
pub fn uninstall_windows(
    paths: &WindowsInstallPaths,
    purge_builds: bool,
) -> Result<WindowsUninstallOutcome, WindowsInstallError> {
    validate_paths_safety(paths)?;

    if fs::symlink_metadata(&paths.active_launcher_dir).is_ok() {
        check_tree_no_links_install(&paths.active_launcher_dir)?;
    }
    if fs::symlink_metadata(&paths.versions_dir).is_ok() {
        check_tree_no_links_install(&paths.versions_dir)?;
    }

    let canon_saves = canonicalize_for_overlap(&paths.saves_dir)?;
    let canon_backups = canonicalize_for_overlap(&paths.backups_dir)?;
    let canon_settings = canonicalize_for_overlap(&paths.settings_path)?;

    let build_roots = [
        paths.cache_dir.clone(),
        paths.local_root.join("builds"),
        paths.local_root.join("generations"),
    ];
    if purge_builds {
        for root in &build_roots {
            check_real_dir_if_present(root)?;
            if fs::symlink_metadata(root).is_ok() {
                check_tree_no_links_install(root)?;
            }
            let canon_root = canonicalize_for_overlap(root)?;
            if paths_overlap(&canon_root, &canon_saves)
                || paths_overlap(&canon_root, &canon_backups)
                || paths_overlap(&canon_root, &canon_settings)
                || paths_overlap_case_insensitive(&canon_root, &canon_saves)
                || paths_overlap_case_insensitive(&canon_root, &canon_backups)
                || paths_overlap_case_insensitive(&canon_root, &canon_settings)
            {
                return Err(WindowsInstallError::OverlappingRoots);
            }
        }
    }

    let removed_current_dir = match fs::symlink_metadata(&paths.active_launcher_dir) {
        Ok(_) => {
            fs::remove_dir_all(&paths.active_launcher_dir)?;
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };

    let removed_state_file = match fs::symlink_metadata(&paths.state_file) {
        Ok(_) => {
            fs::remove_file(&paths.state_file)?;
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };

    let removed_versions = remove_windows_versions_dir(&paths.versions_dir)?;
    cleanup_windows_install_temps(&paths.install_root)?;
    remove_empty_dir_ignore_missing(&paths.install_root)?;

    let mut removed_builds = Vec::new();
    if purge_builds {
        for root in &build_roots {
            purge_windows_build_root(root, &mut removed_builds)?;
        }
        removed_builds.sort();
    }

    Ok(WindowsUninstallOutcome {
        removed_versions,
        removed_current_dir,
        removed_state_file,
        removed_builds,
        saves_dir: paths.saves_dir.clone(),
        backups_dir: paths.backups_dir.clone(),
        settings_path: paths.settings_path.clone(),
    })
}

/// Removes `<install_root>/versions` and returns the sorted list of valid version labels removed.
fn remove_windows_versions_dir(versions_dir: &Path) -> Result<Vec<String>, WindowsInstallError> {
    match fs::symlink_metadata(versions_dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(WindowsInstallError::SymlinkedPath(
                versions_dir.to_path_buf(),
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(WindowsInstallError::NotADirectory(
                versions_dir.to_path_buf(),
            ));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    }

    let mut versions = Vec::new();
    for entry in fs::read_dir(versions_dir)? {
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str() {
            if validate_version(name).is_ok() {
                versions.push(name.to_owned());
            }
        }
    }
    versions.sort();
    fs::remove_dir_all(versions_dir)?;
    Ok(versions)
}

/// Removes leftover staging or atomic-write temp entries inside `<install_root>`.
fn cleanup_windows_install_temps(install_root: &Path) -> Result<(), WindowsInstallError> {
    match fs::symlink_metadata(install_root) {
        Ok(meta) if !is_symlink_or_reparse(&meta) && meta.is_dir() => {}
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    for entry in fs::read_dir(install_root)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse(&meta) {
            continue;
        }
        if (name.starts_with(".current-stage-") || name.starts_with(".current-prev-"))
            && meta.is_dir()
        {
            check_tree_no_links_install(&path)?;
            fs::remove_dir_all(&path)?;
        } else if name.starts_with(".install-state.json.")
            && name.ends_with(".tmp")
            && meta.is_file()
        {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// Removes all regular/directory entries inside a pre-validated build cache root and removes the
/// root directory itself when empty.
fn purge_windows_build_root(
    root: &Path,
    removed: &mut Vec<PathBuf>,
) -> Result<(), WindowsInstallError> {
    match fs::symlink_metadata(root) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(WindowsInstallError::SymlinkedPath(root.to_path_buf()));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(WindowsInstallError::NotADirectory(root.to_path_buf()));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }

    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse(&meta) {
            return Err(WindowsInstallError::SymlinkedPath(path));
        }
        if meta.is_dir() {
            check_tree_no_links_install(&path)?;
            fs::remove_dir_all(&path)?;
            removed.push(path);
        } else if meta.is_file() {
            fs::remove_file(&path)?;
            removed.push(path);
        }
    }
    remove_empty_dir_ignore_missing(root)?;
    Ok(())
}

/// Removes `dir` only if it is empty, ignoring `NotFound` and `DirectoryNotEmpty`.
fn remove_empty_dir_ignore_missing(dir: &Path) -> Result<(), WindowsInstallError> {
    match fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}
