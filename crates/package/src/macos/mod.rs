// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Deterministic macOS `.app` bundle packager, strict allowlist and manifest
//! verifier, and per-user save-backup-gated installer/rollback/uninstaller.
//!
//! Provisional ruling R28: `relink_metal.dylib`, `relink_vk.dylib`, and
//! `relink-game` are compiled on the owner's device and are never shipped
//! prebuilt inside an application bundle.

mod install;

pub use install::{
    install_macos, install_verified_macos_bundle, rollback_macos, status_macos, uninstall_macos,
    MacosFileRecord, MacosInstallError, MacosInstallOptions, MacosInstallOutcome,
    MacosInstallState, MacosInstallStatus, MacosRollbackOutcome, MacosUninstallOptions,
    MacosUninstallOutcome, MacosVersionRecord,
};

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use oot_platform_support::linux_install::{validate_version, LinuxInstallError};
use oot_platform_support::macos_build_platform::verify_macos_arm64_build_version;
use oot_platform_support::macos_paths::{
    verify_macos_release_dir, MacosReleaseAllowlist, MacosReleaseVerifyError,
};
use oot_platform_support::no_game_data::{scan_bytes_for_game_data, ContrabandKind};

use crate::fs_util::{is_safe_relative_ascii_path, read_regular_bounded, write_atomic_regular};
use crate::{
    sha256_hex, EMBEDDED_NOTICE, MAX_HELPER_BIN_BYTES, MAX_ICON_BYTES, MAX_LAUNCHER_BYTES,
    MAX_MANIFEST_BYTES, MAX_NOTICE_BYTES, PACKAGE_FORMAT_VERSION,
};

/// Canonical macOS `.app` bundle package format identifier embedded in `package.manifest`.
pub const MACOS_PACKAGE_FORMAT: &str = "oot-universal.macos-app.v1";

/// Provisional R28 note embedded in every macOS `package.manifest`.
pub const MACOS_R28_RENDERER_NOTE: &str =
    "relink_metal.dylib and relink_vk.dylib compiled on device; not shipped prebuilt (provisional R28)";

/// Relative path of `Info.plist` inside the macOS `.app` bundle.
pub const MACOS_INFO_PLIST_MEMBER: &str = "Contents/Info.plist";

/// Relative path of the primary macOS launcher binary inside the `.app` bundle.
pub const MACOS_LAUNCHER_MEMBER: &str = "Contents/MacOS/oot-universal";

/// Relative path of the optional macOS GUI launcher binary inside the `.app` bundle.
pub const MACOS_LAUNCHER_UI_MEMBER: &str = "Contents/MacOS/oot-launcher-ui";

/// Relative path of the optional `oot-install` CLI binary inside the `.app` bundle.
pub const MACOS_INSTALL_MEMBER: &str = "Contents/MacOS/oot-install";

/// Relative path of the optional `save-relay` companion binary inside the `.app` bundle.
pub const MACOS_SAVE_RELAY_MEMBER: &str = "Contents/MacOS/save-relay";

/// Relative path of the optional `save-relay.sha256` sidecar inside `Contents/Resources/`.
pub const MACOS_SAVE_RELAY_SHA256_MEMBER: &str = "Contents/Resources/save-relay.sha256";

/// Relative path of the embedded third-party `NOTICE.txt` inside the `.app` bundle.
pub const MACOS_NOTICE_MEMBER: &str = "Contents/Resources/NOTICE.txt";

/// Relative path of `package.manifest` inside the `.app` bundle.
pub const MACOS_MANIFEST_MEMBER: &str = "Contents/Resources/package.manifest";

/// Relative path of the optional `.icns` icon asset inside the `.app` bundle.
pub const MACOS_ICON_MEMBER: &str = "Contents/Resources/AppIcon.icns";

/// Default reverse-DNS macOS `CFBundleIdentifier`.
pub const DEFAULT_MACOS_BUNDLE_ID: &str = "io.github.iannitram.oot-universal";

/// Default `LSMinimumSystemVersion` recorded in `Contents/Info.plist`.
pub const DEFAULT_MACOS_MIN_SYSTEM_VERSION: &str = "13.0";

/// Maximum accepted byte size for `Contents/Info.plist` (64 KiB).
const MAX_INFO_PLIST_BYTES: usize = 64 * 1024;

/// Format version stored in `install-state.json` on macOS installations.
pub(super) const MACOS_STATE_FORMAT_VERSION: u32 = 1;

/// Maximum byte size accepted when reading `install-state.json` (1 MiB).
pub(super) const MAX_MACOS_STATE_BYTES: usize = 1024 * 1024;

/// Monotonic sequence counter for staging and swap directory names.
pub(super) static MACOS_STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Errors returned while staging or verifying a macOS `.app` bundle.
#[derive(Debug)]
pub enum MacosPackageError {
    /// Filesystem I/O failure during staging or verification.
    Io(std::io::Error),
    /// Invalid application version label.
    InvalidVersion(LinuxInstallError),
    /// Bundle failed strict allowlist or `apple_metal` portable bundle audit.
    Allowlist(MacosReleaseVerifyError),
    /// An input payload was empty (`0` bytes).
    EmptyPayload(&'static str),
    /// An input or on-disk file exceeded its maximum byte budget.
    OversizedEntry {
        /// Relative member name.
        name: String,
        /// Byte limit for that member.
        limit: usize,
    },
    /// Invalid `CFBundleIdentifier` or `LSMinimumSystemVersion` input.
    InvalidBundleMetadata(&'static str),
    /// `Contents/Info.plist` failed structural validation.
    InvalidInfoPlist(&'static str),
    /// Output or bundle path encountered a symlink or reparse point.
    ForbiddenLinkOrReparse(PathBuf),
    /// Output directory path was empty, rootless, or not a directory.
    InvalidOutputDir(PathBuf),
    /// `Contents/Resources/package.manifest` failed syntax or header validation.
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
    /// `Contents/Resources/NOTICE.txt` differed from the embedded `NOTICE.txt` bundle.
    NoticeMismatch,
    /// A bundle member matched a forbidden Switch ROM/key byte signature (`R28`).
    ForbiddenGameData {
        /// Relative member path inside the `.app` bundle.
        name: String,
        /// Matched `no_game_data` rule tag.
        rule: &'static str,
    },
    /// A Mach-O executable in `Contents/MacOS/` failed arm64 `PLATFORM_MACOS` verification (`M16`).
    InvalidMachOBinary {
        /// Relative executable path inside the `.app` bundle.
        name: String,
        /// Path-free diagnostic detail.
        detail: String,
    },
}

impl fmt::Display for MacosPackageError {
    /// Formats a user-facing description of the macOS packaging or verification failure.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "macOS package I/O error: {e}"),
            Self::InvalidVersion(e) => write!(f, "invalid macOS package version: {e}"),
            Self::Allowlist(e) => write!(f, "macOS bundle allowlist rejected directory: {e}"),
            Self::EmptyPayload(name) => write!(f, "macOS payload `{name}` must not be empty"),
            Self::OversizedEntry { name, limit } => {
                write!(
                    f,
                    "macOS package entry `{name}` exceeds limit of {limit} bytes"
                )
            }
            Self::InvalidBundleMetadata(reason) => {
                write!(f, "invalid macOS bundle metadata: {reason}")
            }
            Self::InvalidInfoPlist(reason) => {
                write!(f, "invalid macOS Contents/Info.plist: {reason}")
            }
            Self::ForbiddenLinkOrReparse(p) => {
                write!(f, "refusing symlink or reparse point at {}", p.display())
            }
            Self::InvalidOutputDir(p) => {
                write!(f, "invalid macOS bundle output directory {}", p.display())
            }
            Self::InvalidManifest(reason) => {
                write!(f, "invalid macOS package.manifest: {reason}")
            }
            Self::ManifestFileSetMismatch(detail) => {
                write!(
                    f,
                    "macOS package.manifest file set does not match bundle: {detail}"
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
                f.write_str("macOS Contents/Resources/NOTICE.txt does not match embedded NOTICE")
            }
            Self::ForbiddenGameData { name, rule } => {
                write!(
                    f,
                    "forbidden game data detected in macOS member `{name}` ({rule}, R28)"
                )
            }
            Self::InvalidMachOBinary { name, detail } => {
                write!(f, "invalid macOS Mach-O executable `{name}`: {detail}")
            }
        }
    }
}

impl std::error::Error for MacosPackageError {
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

impl From<std::io::Error> for MacosPackageError {
    /// Wraps a standard I/O error into `MacosPackageError::Io`.
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<LinuxInstallError> for MacosPackageError {
    /// Wraps a version-validation error into `MacosPackageError::InvalidVersion`.
    fn from(error: LinuxInstallError) -> Self {
        Self::InvalidVersion(error)
    }
}

impl From<MacosReleaseVerifyError> for MacosPackageError {
    /// Wraps a bundle allowlist error into `MacosPackageError::Allowlist`.
    fn from(error: MacosReleaseVerifyError) -> Self {
        Self::Allowlist(error)
    }
}

/// Inputs required to stage a deterministic macOS `.app` bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosPackageInputs {
    /// Validated application version label.
    pub version: String,
    /// Reverse-DNS `CFBundleIdentifier` written to `Contents/Info.plist`.
    pub bundle_identifier: String,
    /// `LSMinimumSystemVersion` written to `Contents/Info.plist`.
    pub minimum_system_version: String,
    /// Primary executable payload bytes for `Contents/MacOS/oot-universal`.
    pub launcher_bin: Vec<u8>,
    /// Optional GUI launcher executable bytes for `Contents/MacOS/oot-launcher-ui`.
    pub launcher_ui_bin: Option<Vec<u8>>,
    /// Optional installer CLI bytes for `Contents/MacOS/oot-install`.
    pub install_bin: Option<Vec<u8>>,
    /// Optional companion `save-relay` bytes for `Contents/MacOS/save-relay`.
    pub save_relay_bin: Option<Vec<u8>>,
    /// Optional `.icns` icon asset bytes for `Contents/Resources/AppIcon.icns`.
    pub app_icon_icns: Option<Vec<u8>>,
}

impl MacosPackageInputs {
    /// Creates macOS bundle inputs with default bundle identifier and minimum macOS version.
    pub fn new(version: impl Into<String>, launcher_bin: Vec<u8>) -> Self {
        Self {
            version: version.into(),
            bundle_identifier: DEFAULT_MACOS_BUNDLE_ID.to_owned(),
            minimum_system_version: DEFAULT_MACOS_MIN_SYSTEM_VERSION.to_owned(),
            launcher_bin,
            launcher_ui_bin: None,
            install_bin: None,
            save_relay_bin: None,
            app_icon_icns: None,
        }
    }

    /// Overrides the reverse-DNS `CFBundleIdentifier`.
    pub fn with_bundle_identifier(mut self, bundle_identifier: impl Into<String>) -> Self {
        self.bundle_identifier = bundle_identifier.into();
        self
    }

    /// Overrides `LSMinimumSystemVersion`.
    pub fn with_minimum_system_version(mut self, min_version: impl Into<String>) -> Self {
        self.minimum_system_version = min_version.into();
        self
    }

    /// Attaches optional `Contents/MacOS/oot-launcher-ui` bytes.
    pub fn with_launcher_ui_bin(mut self, launcher_ui_bin: Vec<u8>) -> Self {
        self.launcher_ui_bin = Some(launcher_ui_bin);
        self
    }

    /// Attaches optional `Contents/MacOS/oot-install` bytes.
    pub fn with_install_bin(mut self, install_bin: Vec<u8>) -> Self {
        self.install_bin = Some(install_bin);
        self
    }

    /// Attaches optional `Contents/MacOS/save-relay` bytes.
    pub fn with_save_relay_bin(mut self, save_relay_bin: Vec<u8>) -> Self {
        self.save_relay_bin = Some(save_relay_bin);
        self
    }

    /// Attaches optional `Contents/Resources/AppIcon.icns` bytes.
    pub fn with_app_icon_icns(mut self, app_icon_icns: Vec<u8>) -> Self {
        self.app_icon_icns = Some(app_icon_icns);
        self
    }
}

/// One pinned file record inside `Contents/Resources/package.manifest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosManifestEntry {
    /// Canonical `/`-separated relative path inside the `.app` bundle.
    pub path: String,
    /// Exact byte size of the file.
    pub size: u64,
    /// Lowercase 64-character hex SHA-256 digest of the file.
    pub sha256: String,
}

/// Parsed and validated macOS `Contents/Resources/package.manifest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosPackageManifest {
    /// Manifest format version (`1`).
    pub format_version: u32,
    /// Package format identifier (`oot-universal.macos-app.v1`).
    pub package_id: String,
    /// Validated application version string.
    pub app_version: String,
    /// Provisional R28 renderer note.
    pub r28_note: String,
    /// Sorted map of relative path to pinned file metadata.
    pub entries: BTreeMap<String, MacosManifestEntry>,
}

impl MacosPackageManifest {
    /// Encodes the macOS manifest deterministically with LF line endings and sorted `file` lines.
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

    /// Strictly parses and validates `package.manifest` bytes against macOS format v1 rules.
    pub fn parse(bytes: &[u8]) -> Result<Self, MacosPackageError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(MacosPackageError::OversizedEntry {
                name: MACOS_MANIFEST_MEMBER.to_owned(),
                limit: MAX_MANIFEST_BYTES,
            });
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| MacosPackageError::InvalidManifest("manifest must be valid UTF-8"))?;
        if text.contains('\r') || !text.ends_with('\n') {
            return Err(MacosPackageError::InvalidManifest(
                "manifest must use LF line endings and end with a newline",
            ));
        }

        let mut lines = text.strip_suffix('\n').unwrap_or(text).split('\n');
        let format_version = parse_mac_kv(lines.next(), "format_version")?;
        if format_version != PACKAGE_FORMAT_VERSION.to_string() {
            return Err(MacosPackageError::InvalidManifest(
                "unsupported format_version",
            ));
        }

        let package_id = parse_mac_kv(lines.next(), "package_id")?;
        if package_id != MACOS_PACKAGE_FORMAT {
            return Err(MacosPackageError::InvalidManifest("unexpected package_id"));
        }

        let app_version = parse_mac_kv(lines.next(), "app_version")?;
        validate_version(app_version)?;

        let r28_note = parse_mac_kv(lines.next(), "r28_note")?;
        if r28_note != MACOS_R28_RENDERER_NOTE {
            return Err(MacosPackageError::InvalidManifest("unexpected r28_note"));
        }

        let allowlist = MacosReleaseAllowlist::app_bundle();
        let mut entries = BTreeMap::new();
        let mut prev_path: Option<String> = None;

        for line in lines {
            let rest = line
                .strip_prefix("file ")
                .ok_or(MacosPackageError::InvalidManifest(
                    "expected `file <size> <sha256> <relpath>`",
                ))?;
            let (size_str, tail) =
                rest.split_once(' ')
                    .ok_or(MacosPackageError::InvalidManifest(
                        "malformed file entry size field",
                    ))?;
            let (sha256, relpath) =
                tail.split_once(' ')
                    .ok_or(MacosPackageError::InvalidManifest(
                        "malformed file entry sha256/path fields",
                    ))?;

            if relpath == MACOS_MANIFEST_MEMBER || !is_safe_relative_ascii_path(relpath) {
                return Err(MacosPackageError::InvalidManifest(
                    "invalid or self-referential manifest file path",
                ));
            }
            if !allowlist.required_files().contains(relpath)
                && !allowlist.optional_files().contains(relpath)
            {
                return Err(MacosPackageError::InvalidManifest(
                    "manifest lists unpermitted macOS bundle path",
                ));
            }
            if let Some(prev) = &prev_path {
                if relpath <= prev.as_str() {
                    return Err(MacosPackageError::InvalidManifest(
                        "manifest file entries must be strictly sorted and unique",
                    ));
                }
            }
            prev_path = Some(relpath.to_owned());

            let max_bytes = macos_member_limit(relpath).ok_or(
                MacosPackageError::InvalidManifest("missing size rule for manifest member"),
            )?;
            let size = parse_canonical_u64(size_str).ok_or(MacosPackageError::InvalidManifest(
                "invalid canonical decimal file size",
            ))?;
            if size == 0 {
                return Err(MacosPackageError::InvalidManifest(
                    "manifest file size must be non-zero",
                ));
            }
            if size > max_bytes as u64 {
                return Err(MacosPackageError::OversizedEntry {
                    name: relpath.to_owned(),
                    limit: max_bytes,
                });
            }
            if !is_lower_hex_sha256(sha256) {
                return Err(MacosPackageError::InvalidManifest(
                    "invalid lowercase hex sha256 digest",
                ));
            }

            entries.insert(
                relpath.to_owned(),
                MacosManifestEntry {
                    path: relpath.to_owned(),
                    size,
                    sha256: sha256.to_owned(),
                },
            );
        }

        if !entries.contains_key(MACOS_INFO_PLIST_MEMBER)
            || !entries.contains_key(MACOS_LAUNCHER_MEMBER)
            || !entries.contains_key(MACOS_NOTICE_MEMBER)
        {
            return Err(MacosPackageError::InvalidManifest(
                "manifest missing required Info.plist, launcher, or NOTICE.txt entry",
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

/// One verified regular file inside a macOS `.app` bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedMacosMember {
    /// Canonical `/`-separated relative path inside the `.app` bundle.
    pub path: String,
    /// Verified byte count of the file.
    pub size: u64,
    /// Verified lowercase hex SHA-256 digest.
    pub sha256: String,
    /// Verified raw file bytes.
    pub bytes: Vec<u8>,
}

/// Verified, non-executed representation of a macOS `.app` bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedMacosBundle {
    /// Manifest format version (`1`).
    pub format_version: u32,
    /// Package format identifier (`oot-universal.macos-app.v1`).
    pub package_id: String,
    /// Validated application version string.
    pub app_version: String,
    /// Provisional R28 renderer note.
    pub r28_note: String,
    /// Lowercase hex SHA-256 digest of `Contents/Resources/package.manifest`.
    pub manifest_sha256: String,
    /// Exact raw bytes of `Contents/Resources/package.manifest`.
    pub manifest_bytes: Vec<u8>,
    /// Total verified byte size across all regular files in the bundle.
    pub total_bytes: u64,
    /// Verified non-manifest members indexed by canonical relative path.
    pub members: BTreeMap<String, VerifiedMacosMember>,
}

impl VerifiedMacosBundle {
    /// Looks up a verified bundle member by its canonical `/`-separated relative path.
    pub fn member(&self, path: &str) -> Option<&VerifiedMacosMember> {
        self.members.get(path)
    }
}

/// Returns the maximum permitted byte size for an allowed macOS `.app` member path.
fn macos_member_limit(path: &str) -> Option<usize> {
    match path {
        MACOS_MANIFEST_MEMBER => Some(MAX_MANIFEST_BYTES),
        MACOS_INFO_PLIST_MEMBER => Some(MAX_INFO_PLIST_BYTES),
        MACOS_NOTICE_MEMBER => Some(MAX_NOTICE_BYTES),
        MACOS_LAUNCHER_MEMBER | MACOS_LAUNCHER_UI_MEMBER => Some(MAX_LAUNCHER_BYTES),
        MACOS_INSTALL_MEMBER | MACOS_SAVE_RELAY_MEMBER => Some(MAX_HELPER_BIN_BYTES),
        MACOS_SAVE_RELAY_SHA256_MEMBER => Some(65),
        MACOS_ICON_MEMBER => Some(MAX_ICON_BYTES),
        _ => None,
    }
}

/// Validates a reverse-DNS bundle identifier (`>= 2` `[A-Za-z0-9-]+` segments).
fn is_valid_bundle_id(id: &str) -> bool {
    let mut count = 0usize;
    for seg in id.split('.') {
        if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
            return false;
        }
        count += 1;
    }
    count >= 2
}

/// Validates a dotted numeric macOS deployment version string (e.g. `13.0` or `14.2.1`).
fn is_valid_min_system_version(ver: &str) -> bool {
    let mut parts = 0usize;
    for seg in ver.split('.') {
        if seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        parts += 1;
    }
    (2..=3).contains(&parts)
}

/// Renders a deterministic XML `Contents/Info.plist` for `OOT-Universal.app`.
pub fn render_macos_info_plist(
    bundle_identifier: &str,
    version: &str,
    minimum_system_version: &str,
    has_app_icon: bool,
) -> Result<Vec<u8>, MacosPackageError> {
    if !is_valid_bundle_id(bundle_identifier) {
        return Err(MacosPackageError::InvalidBundleMetadata(
            "bundle_identifier must be a valid reverse-DNS identifier",
        ));
    }
    validate_version(version)?;
    if !is_valid_min_system_version(minimum_system_version) {
        return Err(MacosPackageError::InvalidBundleMetadata(
            "minimum_system_version must be a dotted numeric macOS version (e.g. 13.0)",
        ));
    }

    let mut plist = String::new();
    let _ = writeln!(&mut plist, r#"<?xml version="1.0" encoding="UTF-8"?>"#);
    let _ = writeln!(
        &mut plist,
        r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#
    );
    let _ = writeln!(&mut plist, r#"<plist version="1.0">"#);
    let _ = writeln!(&mut plist, "<dict>");
    let _ = writeln!(&mut plist, "\t<key>CFBundleDevelopmentRegion</key>");
    let _ = writeln!(&mut plist, "\t<string>en</string>");
    let _ = writeln!(&mut plist, "\t<key>CFBundleDisplayName</key>");
    let _ = writeln!(&mut plist, "\t<string>OOT-Universal</string>");
    let _ = writeln!(&mut plist, "\t<key>CFBundleExecutable</key>");
    let _ = writeln!(&mut plist, "\t<string>oot-universal</string>");
    if has_app_icon {
        let _ = writeln!(&mut plist, "\t<key>CFBundleIconFile</key>");
        let _ = writeln!(&mut plist, "\t<string>AppIcon.icns</string>");
    }
    let _ = writeln!(&mut plist, "\t<key>CFBundleIdentifier</key>");
    let _ = writeln!(&mut plist, "\t<string>{bundle_identifier}</string>");
    let _ = writeln!(&mut plist, "\t<key>CFBundleInfoDictionaryVersion</key>");
    let _ = writeln!(&mut plist, "\t<string>6.0</string>");
    let _ = writeln!(&mut plist, "\t<key>CFBundleName</key>");
    let _ = writeln!(&mut plist, "\t<string>OOT-Universal</string>");
    let _ = writeln!(&mut plist, "\t<key>CFBundlePackageType</key>");
    let _ = writeln!(&mut plist, "\t<string>APPL</string>");
    let _ = writeln!(&mut plist, "\t<key>CFBundleShortVersionString</key>");
    let _ = writeln!(&mut plist, "\t<string>{version}</string>");
    let _ = writeln!(&mut plist, "\t<key>CFBundleVersion</key>");
    let _ = writeln!(&mut plist, "\t<string>{version}</string>");
    let _ = writeln!(&mut plist, "\t<key>LSMinimumSystemVersion</key>");
    let _ = writeln!(&mut plist, "\t<string>{minimum_system_version}</string>");
    let _ = writeln!(&mut plist, "\t<key>NSHighResolutionCapable</key>");
    let _ = writeln!(&mut plist, "\t<true/>");
    let _ = writeln!(&mut plist, "</dict>");
    let _ = writeln!(&mut plist, "</plist>");
    Ok(plist.into_bytes())
}

/// Validates structural invariants of `Contents/Info.plist`.
fn validate_info_plist_bytes(
    bytes: &[u8],
    expected_version: &str,
) -> Result<(), MacosPackageError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| MacosPackageError::InvalidInfoPlist("Info.plist must be valid UTF-8"))?;
    if !text.contains("<plist") || !text.contains("</plist>") || !text.contains("<dict>") {
        return Err(MacosPackageError::InvalidInfoPlist(
            "Info.plist missing <plist>/<dict> root structure",
        ));
    }
    if !text.contains("<key>CFBundleExecutable</key>")
        || !text.contains("<string>oot-universal</string>")
    {
        return Err(MacosPackageError::InvalidInfoPlist(
            "Info.plist missing CFBundleExecutable=oot-universal",
        ));
    }
    if !text.contains("<key>CFBundleIdentifier</key>") {
        return Err(MacosPackageError::InvalidInfoPlist(
            "Info.plist missing CFBundleIdentifier",
        ));
    }
    let expected_ver_tag = format!("<string>{expected_version}</string>");
    if !text.contains("<key>CFBundleShortVersionString</key>") || !text.contains(&expected_ver_tag)
    {
        return Err(MacosPackageError::InvalidInfoPlist(
            "Info.plist version does not match package.manifest app_version",
        ));
    }
    Ok(())
}

/// Parses a required `key=value` header line in a macOS `package.manifest`.
fn parse_mac_kv<'a>(
    line: Option<&'a str>,
    expected_key: &str,
) -> Result<&'a str, MacosPackageError> {
    let line = line.ok_or(MacosPackageError::InvalidManifest(
        "missing manifest header field",
    ))?;
    let (key, value) = line
        .split_once('=')
        .ok_or(MacosPackageError::InvalidManifest(
            "malformed key=value header line",
        ))?;
    if key != expected_key {
        return Err(MacosPackageError::InvalidManifest(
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
pub(super) fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if oot_platform_support::windows_paths::has_win32_reparse_attribute(meta.file_attributes())
        {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Validates that a payload slice is non-empty and within `limit`.
fn check_macos_payload_bounds(
    label: &'static str,
    member_name: &str,
    bytes: &[u8],
    limit: usize,
) -> Result<(), MacosPackageError> {
    if bytes.is_empty() {
        return Err(MacosPackageError::EmptyPayload(label));
    }
    if bytes.len() > limit {
        return Err(MacosPackageError::OversizedEntry {
            name: member_name.to_owned(),
            limit,
        });
    }
    Ok(())
}

/// Ensures `dir` and any newly created parent directories exist as real non-symlink directories.
fn ensure_real_dir_package(dir: &Path) -> Result<(), MacosPackageError> {
    if dir.as_os_str().is_empty() {
        return Err(MacosPackageError::InvalidOutputDir(dir.to_path_buf()));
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
                    return Err(MacosPackageError::ForbiddenLinkOrReparse(cur.to_path_buf()));
                }
                if !meta.is_dir() {
                    return Err(MacosPackageError::InvalidOutputDir(cur.to_path_buf()));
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
            return Err(MacosPackageError::ForbiddenLinkOrReparse(to_create));
        }
        if !meta.is_dir() {
            return Err(MacosPackageError::InvalidOutputDir(to_create));
        }
    }
    Ok(())
}

/// Recursively verifies that `dir` contains no symlinks or reparse points.
fn check_dir_tree_no_links_package(dir: &Path) -> Result<(), MacosPackageError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse(&meta) {
            return Err(MacosPackageError::ForbiddenLinkOrReparse(path));
        }
        if meta.is_dir() {
            check_dir_tree_no_links_package(&path)?;
        }
    }
    Ok(())
}

/// Writes one staged bundle file under `stage_root` without traversing symlinks.
pub(super) fn write_staged_bundle_file(
    stage_root: &Path,
    rel_path: &str,
    bytes: &[u8],
    mode: u32,
) -> Result<(), MacosPackageError> {
    let mut cursor = stage_root.to_path_buf();
    let parts: Vec<&str> = rel_path.split('/').collect();
    for dir_part in &parts[..parts.len() - 1] {
        cursor.push(dir_part);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if is_symlink_or_reparse(&meta) => {
                return Err(MacosPackageError::ForbiddenLinkOrReparse(cursor));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(MacosPackageError::InvalidOutputDir(cursor));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&cursor)?;
                let meta = fs::symlink_metadata(&cursor)?;
                if is_symlink_or_reparse(&meta) {
                    return Err(MacosPackageError::ForbiddenLinkOrReparse(cursor));
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    let dest = cursor.join(parts[parts.len() - 1]);
    write_atomic_regular(&dest, bytes, mode)?;
    Ok(())
}

/// Ensures the required portable symlinkless bundle directory structure exists under `stage_root`.
pub(super) fn create_required_bundle_dirs(stage_root: &Path) -> Result<(), MacosPackageError> {
    for rel in [
        "Contents",
        "Contents/MacOS",
        "Contents/Frameworks",
        "Contents/Resources",
    ] {
        let mut cursor = stage_root.to_path_buf();
        for seg in rel.split('/') {
            cursor.push(seg);
            match fs::symlink_metadata(&cursor) {
                Ok(meta) if is_symlink_or_reparse(&meta) => {
                    return Err(MacosPackageError::ForbiddenLinkOrReparse(cursor));
                }
                Ok(meta) if !meta.is_dir() => {
                    return Err(MacosPackageError::InvalidOutputDir(cursor));
                }
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    fs::create_dir(&cursor)?;
                }
                Err(e) => return Err(e.into()),
            }
        }
    }
    Ok(())
}

/// Reads a regular file at `rel_path` below `root` without following intermediate symlinks.
fn read_bundle_member_bounded(
    root: &Path,
    rel_path: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, MacosPackageError> {
    let mut cursor = root.to_path_buf();
    let parts: Vec<&str> = rel_path.split('/').collect();
    for dir_part in &parts[..parts.len() - 1] {
        cursor.push(dir_part);
        let meta = fs::symlink_metadata(&cursor)?;
        if is_symlink_or_reparse(&meta) {
            return Err(MacosPackageError::ForbiddenLinkOrReparse(cursor));
        }
        if !meta.is_dir() {
            return Err(MacosPackageError::InvalidOutputDir(cursor));
        }
    }
    let target = cursor.join(parts[parts.len() - 1]);
    let meta = fs::symlink_metadata(&target)?;
    if is_symlink_or_reparse(&meta) {
        return Err(MacosPackageError::ForbiddenLinkOrReparse(target));
    }
    if meta.len() > max_bytes as u64 {
        return Err(MacosPackageError::OversizedEntry {
            name: rel_path.to_owned(),
            limit: max_bytes,
        });
    }
    Ok(read_regular_bounded(&target, max_bytes)?)
}

/// Validates `input`, stages a deterministic symlinkless macOS `.app` bundle into a sibling
/// temporary directory, atomically swaps it into `output_bundle_dir`, and strictly verifies it.
pub fn stage_macos_app_bundle(
    input: &MacosPackageInputs,
    output_bundle_dir: &Path,
) -> Result<VerifiedMacosBundle, MacosPackageError> {
    validate_version(&input.version)?;
    check_macos_payload_bounds(
        MACOS_LAUNCHER_MEMBER,
        MACOS_LAUNCHER_MEMBER,
        &input.launcher_bin,
        MAX_LAUNCHER_BYTES,
    )?;
    if let Some(ui) = &input.launcher_ui_bin {
        check_macos_payload_bounds(
            MACOS_LAUNCHER_UI_MEMBER,
            MACOS_LAUNCHER_UI_MEMBER,
            ui,
            MAX_LAUNCHER_BYTES,
        )?;
    }
    if let Some(inst) = &input.install_bin {
        check_macos_payload_bounds(
            MACOS_INSTALL_MEMBER,
            MACOS_INSTALL_MEMBER,
            inst,
            MAX_HELPER_BIN_BYTES,
        )?;
    }
    if let Some(relay) = &input.save_relay_bin {
        check_macos_payload_bounds(
            MACOS_SAVE_RELAY_MEMBER,
            MACOS_SAVE_RELAY_MEMBER,
            relay,
            MAX_HELPER_BIN_BYTES,
        )?;
    }
    if let Some(icns) = &input.app_icon_icns {
        check_macos_payload_bounds(MACOS_ICON_MEMBER, MACOS_ICON_MEMBER, icns, MAX_ICON_BYTES)?;
    }
    check_macos_payload_bounds(
        MACOS_NOTICE_MEMBER,
        MACOS_NOTICE_MEMBER,
        EMBEDDED_NOTICE.as_bytes(),
        MAX_NOTICE_BYTES,
    )?;

    let info_plist = render_macos_info_plist(
        &input.bundle_identifier,
        &input.version,
        &input.minimum_system_version,
        input.app_icon_icns.is_some(),
    )?;
    check_macos_payload_bounds(
        MACOS_INFO_PLIST_MEMBER,
        MACOS_INFO_PLIST_MEMBER,
        &info_plist,
        MAX_INFO_PLIST_BYTES,
    )?;

    if output_bundle_dir.as_os_str().is_empty() {
        return Err(MacosPackageError::InvalidOutputDir(
            output_bundle_dir.to_path_buf(),
        ));
    }
    let parent = output_bundle_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure_real_dir_package(parent)?;

    let had_existing = match fs::symlink_metadata(output_bundle_dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(MacosPackageError::ForbiddenLinkOrReparse(
                output_bundle_dir.to_path_buf(),
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(MacosPackageError::InvalidOutputDir(
                output_bundle_dir.to_path_buf(),
            ));
        }
        Ok(_) => {
            check_dir_tree_no_links_package(output_bundle_dir)?;
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };

    let mut staged_files: BTreeMap<String, (&[u8], u32)> = BTreeMap::new();
    staged_files.insert(
        MACOS_INFO_PLIST_MEMBER.to_owned(),
        (info_plist.as_slice(), 0o644),
    );
    staged_files.insert(
        MACOS_LAUNCHER_MEMBER.to_owned(),
        (input.launcher_bin.as_slice(), 0o755),
    );
    if let Some(ui) = &input.launcher_ui_bin {
        staged_files.insert(MACOS_LAUNCHER_UI_MEMBER.to_owned(), (ui.as_slice(), 0o755));
    }
    if let Some(inst) = &input.install_bin {
        staged_files.insert(MACOS_INSTALL_MEMBER.to_owned(), (inst.as_slice(), 0o755));
    }
    let save_relay_sidecar: Option<Vec<u8>> = input
        .save_relay_bin
        .as_deref()
        .map(|relay| format!("{}\n", sha256_hex(relay)).into_bytes());
    if let (Some(relay), Some(sidecar)) = (&input.save_relay_bin, &save_relay_sidecar) {
        staged_files.insert(
            MACOS_SAVE_RELAY_MEMBER.to_owned(),
            (relay.as_slice(), 0o755),
        );
        staged_files.insert(
            MACOS_SAVE_RELAY_SHA256_MEMBER.to_owned(),
            (sidecar.as_slice(), 0o644),
        );
    }
    if let Some(icns) = &input.app_icon_icns {
        staged_files.insert(MACOS_ICON_MEMBER.to_owned(), (icns.as_slice(), 0o644));
    }
    staged_files.insert(
        MACOS_NOTICE_MEMBER.to_owned(),
        (EMBEDDED_NOTICE.as_bytes(), 0o644),
    );

    let mut manifest_entries = BTreeMap::new();
    for (rel_path, (bytes, _)) in &staged_files {
        manifest_entries.insert(
            rel_path.clone(),
            MacosManifestEntry {
                path: rel_path.clone(),
                size: bytes.len() as u64,
                sha256: sha256_hex(bytes),
            },
        );
    }

    let manifest = MacosPackageManifest {
        format_version: PACKAGE_FORMAT_VERSION,
        package_id: MACOS_PACKAGE_FORMAT.to_owned(),
        app_version: input.version.clone(),
        r28_note: MACOS_R28_RENDERER_NOTE.to_owned(),
        entries: manifest_entries,
    };
    let manifest_bytes = manifest.encode();
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(MacosPackageError::OversizedEntry {
            name: MACOS_MANIFEST_MEMBER.to_owned(),
            limit: MAX_MANIFEST_BYTES,
        });
    }

    let seq = MACOS_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let stage_dir = parent.join(format!(".oot-mac-bundle-stage-{pid}-{seq}"));
    let prev_dir = parent.join(format!(".oot-mac-bundle-prev-{pid}-{seq}"));

    fs::create_dir(&stage_dir)?;
    let stage_res = (|| -> Result<(), MacosPackageError> {
        create_required_bundle_dirs(&stage_dir)?;
        for (rel_path, (bytes, mode)) in &staged_files {
            write_staged_bundle_file(&stage_dir, rel_path, bytes, *mode)?;
        }
        write_staged_bundle_file(&stage_dir, MACOS_MANIFEST_MEMBER, &manifest_bytes, 0o644)?;
        Ok(())
    })();
    if let Err(err) = stage_res {
        let _ = fs::remove_dir_all(&stage_dir);
        return Err(err);
    }

    if had_existing {
        if let Err(err) = fs::rename(output_bundle_dir, &prev_dir) {
            let _ = fs::remove_dir_all(&stage_dir);
            return Err(err.into());
        }
    }
    if let Err(err) = fs::rename(&stage_dir, output_bundle_dir) {
        let _ = fs::remove_dir_all(&stage_dir);
        if had_existing {
            let _ = fs::rename(&prev_dir, output_bundle_dir);
        }
        return Err(err.into());
    }
    if had_existing {
        let _ = fs::remove_dir_all(&prev_dir);
    }

    verify_macos_app_bundle(output_bundle_dir)
}

/// Strictly verifies a macOS `.app` bundle directory against [`MacosReleaseAllowlist`],
/// `apple_metal::audit_macos_app_bundle_dir`, `Contents/Resources/package.manifest`, SHA-256
/// digests, embedded `NOTICE.txt`, and `Contents/Info.plist` without executing any file.
pub fn verify_macos_app_bundle(
    bundle_dir: &Path,
) -> Result<VerifiedMacosBundle, MacosPackageError> {
    let allowlist = MacosReleaseAllowlist::app_bundle();
    let allowlist_report = verify_macos_release_dir(bundle_dir, &allowlist)?;

    let manifest_bytes =
        read_bundle_member_bounded(bundle_dir, MACOS_MANIFEST_MEMBER, MAX_MANIFEST_BYTES)?;
    let manifest_sha256 = sha256_hex(&manifest_bytes);
    let manifest = MacosPackageManifest::parse(&manifest_bytes)?;

    let on_disk_set: BTreeSet<String> = allowlist_report
        .verified_files
        .iter()
        .filter(|p| p.as_str() != MACOS_MANIFEST_MEMBER)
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
        return Err(MacosPackageError::ManifestFileSetMismatch(format!(
            "unlisted_in_manifest=[{}], missing_on_disk=[{}]",
            extra_on_disk.join(", "),
            missing_on_disk.join(", ")
        )));
    }

    let mut members = BTreeMap::new();
    for (rel_path, entry) in &manifest.entries {
        let limit = macos_member_limit(rel_path).ok_or(MacosPackageError::InvalidManifest(
            "missing member rule during verification",
        ))?;
        let bytes = read_bundle_member_bounded(bundle_dir, rel_path, limit)?;
        if bytes.len() as u64 != entry.size {
            return Err(MacosPackageError::SizeMismatch {
                name: rel_path.clone(),
                expected: entry.size,
                actual: bytes.len(),
            });
        }
        let actual_sha256 = sha256_hex(&bytes);
        if actual_sha256 != entry.sha256 {
            return Err(MacosPackageError::DigestMismatch {
                name: rel_path.clone(),
            });
        }
        if rel_path == MACOS_NOTICE_MEMBER && bytes.as_slice() != EMBEDDED_NOTICE.as_bytes() {
            return Err(MacosPackageError::NoticeMismatch);
        }
        if rel_path == MACOS_INFO_PLIST_MEMBER {
            validate_info_plist_bytes(&bytes, &manifest.app_version)?;
        }
        if let Some(kind) = scan_bytes_for_game_data(&bytes) {
            let rule = match kind {
                ContrabandKind::ForbiddenFilename(r)
                | ContrabandKind::ForbiddenExtension(r)
                | ContrabandKind::ForbiddenMagic(r) => r,
            };
            return Err(MacosPackageError::ForbiddenGameData {
                name: rel_path.clone(),
                rule,
            });
        }
        if rel_path.starts_with("Contents/MacOS/")
            && (bytes.starts_with(&[0xcf, 0xfa, 0xed, 0xfe])
                || bytes.starts_with(&[0xfe, 0xed, 0xfa, 0xcf]))
        {
            verify_macos_arm64_build_version(&bytes).map_err(|err| {
                MacosPackageError::InvalidMachOBinary {
                    name: rel_path.clone(),
                    detail: err.to_string(),
                }
            })?;
        }
        members.insert(
            rel_path.clone(),
            VerifiedMacosMember {
                path: rel_path.clone(),
                size: entry.size,
                sha256: actual_sha256,
                bytes,
            },
        );
    }

    if let Some(bin_member) = members.get(MACOS_SAVE_RELAY_MEMBER) {
        let sidecar_member =
            members
                .get(MACOS_SAVE_RELAY_SHA256_MEMBER)
                .ok_or(MacosPackageError::InvalidManifest(
                "Contents/MacOS/save-relay requires Contents/Resources/save-relay.sha256 sidecar",
            ))?;
        let expected_sidecar = format!("{}\n", sha256_hex(&bin_member.bytes));
        if sidecar_member.bytes.as_slice() != expected_sidecar.as_bytes() {
            return Err(MacosPackageError::DigestMismatch {
                name: MACOS_SAVE_RELAY_SHA256_MEMBER.to_owned(),
            });
        }
    } else if members.contains_key(MACOS_SAVE_RELAY_SHA256_MEMBER) {
        return Err(MacosPackageError::InvalidManifest(
            "Contents/Resources/save-relay.sha256 sidecar present without Contents/MacOS/save-relay",
        ));
    }

    Ok(VerifiedMacosBundle {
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
