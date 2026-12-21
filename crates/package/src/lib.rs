// SPDX-License-Identifier: GPL-3.0-only
//! Deterministic Linux, Windows, macOS, and Android application package builder,
//! strict verifier, and per-user/sandbox install/update/rollback/uninstall engine.
//!
//! Provisional ruling R28: `relink_vk.so`, `relink_vk.dll`, `oot_game.dll`,
//! `librelink_game.so`, and `librelink_vk.so` are compiled on the owner's device
//! and are never shipped prebuilt inside an application package.

pub mod android;
pub mod archive;
mod fs_util;
#[cfg(unix)]
pub mod install;
pub mod licence_preflight;
pub mod linkage_preflight;
pub mod macos;
pub mod macos_bundle_preflight;
pub mod manifest;
pub mod preflight_closure;
pub mod staged_backup_hook;
pub mod toolchain_preflight;
#[cfg(unix)]
pub mod uninstall;
pub mod version_preflight;
pub mod windows;

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use oot_platform_support::linux_install::LinuxInstallError;
use oot_platform_support::output_guard::{host_git, GitRun, OutputGuard, OutputGuardError};

/// Embedded Linux third-party notice bundle (`licenses/NOTICE.txt`).
pub const EMBEDDED_NOTICE: &str = include_str!("../../../licenses/NOTICE.txt");

/// Provisional R28 note embedded in every package manifest.
pub const R28_RENDERER_NOTE: &str =
    "relink_vk.so compiled on device; not shipped prebuilt (provisional R28)";

/// Current package manifest format version.
pub const PACKAGE_FORMAT_VERSION: u32 = 1;
/// Canonical package identifier.
pub const PACKAGE_ARTIFACT_ID: &str = "oot-universal.linux-app.v1";

/// Archive path of the pinned package manifest header file.
pub const MANIFEST_MEMBER: &str = "package.manifest";
/// Archive path of the embedded third-party notice bundle.
pub const NOTICE_MEMBER: &str = "licenses/NOTICE.txt";
/// Archive path of the primary launcher entrypoint (`bin/oot-universal`).
pub const LAUNCHER_MEMBER: &str = "bin/oot-universal";
/// Archive path of the optional desktop/SteamOS Slint GUI launcher binary (`bin/oot-launcher-ui`).
pub const LAUNCHER_UI_BIN_MEMBER: &str = "bin/oot-launcher-ui";
/// Archive path of the optional `oot-steam` helper binary.
pub const STEAM_BIN_MEMBER: &str = "bin/oot-steam";
/// Archive path of the optional `oot-install` helper binary.
pub const INSTALL_BIN_MEMBER: &str = "bin/oot-install";
/// Archive path of the optional `save-relay` companion binary (`bin/save-relay`).
pub const SAVE_RELAY_BIN_MEMBER: &str = "bin/save-relay";
/// Archive path of the optional `save-relay` SHA-256 sidecar (`bin/save-relay.sha256`).
pub const SAVE_RELAY_SHA256_MEMBER: &str = "bin/save-relay.sha256";

/// Maximum total archive size (512 MiB).
pub const MAX_ARCHIVE_BYTES: usize = 512 * 1024 * 1024;
/// Maximum manifest size (16 KiB).
pub const MAX_MANIFEST_BYTES: usize = 16 * 1024;
/// Maximum notice file size (256 KiB).
pub const MAX_NOTICE_BYTES: usize = 256 * 1024;
/// Maximum launcher binary size (128 MiB).
pub const MAX_LAUNCHER_BYTES: usize = 128 * 1024 * 1024;
/// Maximum helper binary size (128 MiB).
pub const MAX_HELPER_BIN_BYTES: usize = 128 * 1024 * 1024;
/// Maximum icon PNG size (4 MiB).
pub const MAX_ICON_BYTES: usize = 4 * 1024 * 1024;

/// Errors returned while building or verifying a Linux application package.
#[derive(Debug)]
pub enum PackageError {
    Io(std::io::Error),
    InvalidVersion(LinuxInstallError),
    EmptyPayload(&'static str),
    OversizedEntry {
        name: String,
        limit: usize,
    },
    ArchiveTooLarge {
        limit: usize,
    },
    InvalidIcon(u32),
    DuplicateIcon(u32),
    InvalidTar(&'static str),
    ForbiddenLinkOrSpecial(&'static str),
    PathTraversal(String),
    ForbiddenPrebuiltRenderer(String),
    ForbiddenGameData {
        name: String,
        rule: &'static str,
    },
    UnexpectedMember(String),
    DuplicateMember(String),
    MissingRequiredMember(&'static str),
    UnexpectedMode {
        name: String,
        expected: u32,
        actual: u32,
    },
    InvalidManifest(&'static str),
    DigestMismatch {
        name: String,
    },
    SizeMismatch {
        name: String,
        expected: u64,
        actual: usize,
    },
    NoticeMismatch,
    /// Output destination violated `output_guard` safety policy (`M10`-redacted).
    UnsafeOutputDestination(OutputGuardError),
}

impl fmt::Display for PackageError {
    /// Formats a user-facing description of the package build or verification error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "package I/O error: {e}"),
            Self::InvalidVersion(e) => write!(f, "invalid package version: {e}"),
            Self::EmptyPayload(name) => write!(f, "package payload `{name}` must not be empty"),
            Self::OversizedEntry { name, limit } => {
                write!(f, "package entry `{name}` exceeds limit of {limit} bytes")
            }
            Self::ArchiveTooLarge { limit } => {
                write!(f, "package archive exceeds limit of {limit} bytes")
            }
            Self::InvalidIcon(size) => write!(f, "icon is not a valid {size}x{size} PNG"),
            Self::DuplicateIcon(size) => write!(f, "duplicate icon size {size}"),
            Self::InvalidTar(reason) => write!(f, "invalid USTAR archive: {reason}"),
            Self::ForbiddenLinkOrSpecial(reason) => {
                write!(f, "forbidden non-regular archive entry: {reason}")
            }
            Self::PathTraversal(name) => write!(f, "path traversal rejected in `{name}`"),
            Self::ForbiddenPrebuiltRenderer(name) => write!(
                f,
                "forbidden prebuilt renderer `{name}` ({R28_RENDERER_NOTE})"
            ),
            Self::ForbiddenGameData { name, rule } => {
                write!(f, "forbidden game data detected in `{name}` ({rule}, R28)")
            }
            Self::UnexpectedMember(name) => write!(f, "unlisted package member `{name}`"),
            Self::DuplicateMember(name) => write!(f, "duplicate package member `{name}`"),
            Self::MissingRequiredMember(name) => {
                write!(f, "missing required package member `{name}`")
            }
            Self::UnexpectedMode {
                name,
                expected,
                actual,
            } => write!(
                f,
                "unexpected file mode for `{name}`: expected {expected:04o}, got {actual:04o}"
            ),
            Self::InvalidManifest(reason) => write!(f, "invalid package manifest: {reason}"),
            Self::DigestMismatch { name } => write!(f, "SHA-256 mismatch for `{name}`"),
            Self::SizeMismatch {
                name,
                expected,
                actual,
            } => write!(
                f,
                "size mismatch for `{name}`: manifest says {expected} bytes, archive holds {actual}"
            ),
            Self::NoticeMismatch => {
                f.write_str("package licenses/NOTICE.txt does not match embedded NOTICE bundle")
            }
            Self::UnsafeOutputDestination(e) => write!(f, "unsafe package output destination: {e}"),
        }
    }
}

impl std::error::Error for PackageError {
    /// Returns the underlying I/O, version-validation, or output-guard error when wrapped.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::InvalidVersion(e) => Some(e),
            Self::UnsafeOutputDestination(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for PackageError {
    /// Converts a standard I/O error into `PackageError::Io`.
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<LinuxInstallError> for PackageError {
    /// Converts a Linux install layout/version error into `PackageError::InvalidVersion`.
    fn from(error: LinuxInstallError) -> Self {
        Self::InvalidVersion(error)
    }
}

impl From<OutputGuardError> for PackageError {
    /// Converts an `OutputGuardError` into `PackageError::UnsafeOutputDestination`.
    fn from(error: OutputGuardError) -> Self {
        Self::UnsafeOutputDestination(error)
    }
}

/// Inputs required to build a deterministic Linux application package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageInput {
    /// Validated application version label.
    pub version: String,
    /// Executable payload bytes for `bin/oot-universal`.
    pub launcher: Vec<u8>,
    /// Optional executable payload bytes for `bin/oot-launcher-ui`.
    pub launcher_ui_bin: Option<Vec<u8>>,
    /// Optional executable payload bytes for `bin/oot-steam`.
    pub steam_bin: Option<Vec<u8>>,
    /// Optional executable payload bytes for `bin/oot-install`.
    pub install_bin: Option<Vec<u8>>,
    /// Optional executable payload bytes for `bin/save-relay`.
    pub save_relay_bin: Option<Vec<u8>>,
    /// Hicolor PNG icons `(size, png_bytes)`.
    pub icons: Vec<(u32, Vec<u8>)>,
}

impl PackageInput {
    /// Creates package inputs with the authored hicolor PNG icons from `oot-steam`.
    pub fn new(version: impl Into<String>, launcher: Vec<u8>) -> Self {
        let icons = oot_steam::AUTHORED_HICOLOR_ICONS
            .iter()
            .map(|(size, bytes)| (*size, bytes.to_vec()))
            .collect();
        Self {
            version: version.into(),
            launcher,
            launcher_ui_bin: None,
            steam_bin: None,
            install_bin: None,
            save_relay_bin: None,
            icons,
        }
    }

    /// Attaches optional `bin/oot-launcher-ui` executable bytes to this package input.
    pub fn with_launcher_ui_bin(mut self, launcher_ui_bin: Vec<u8>) -> Self {
        self.launcher_ui_bin = Some(launcher_ui_bin);
        self
    }

    /// Attaches optional `bin/save-relay` executable bytes to this package input.
    pub fn with_save_relay_bin(mut self, save_relay_bin: Vec<u8>) -> Self {
        self.save_relay_bin = Some(save_relay_bin);
        self
    }
}

/// One verified payload member extracted from a package archive in memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedMember {
    pub path: String,
    pub mode: u32,
    pub sha256: String,
    pub bytes: Vec<u8>,
}

/// Verified, non-executed contents of a Linux application package.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedPackage {
    pub format_version: u32,
    pub package_id: String,
    pub app_version: String,
    pub r28_note: String,
    pub manifest_sha256: String,
    pub manifest_bytes: Vec<u8>,
    pub members: BTreeMap<String, VerifiedMember>,
}

impl VerifiedPackage {
    /// Returns the verified member at `path`, if present.
    pub fn member(&self, path: &str) -> Option<&VerifiedMember> {
        self.members.get(path)
    }

    /// Returns verified hicolor icons `(size, bytes)` in ascending size order.
    pub fn icons(&self) -> Vec<(u32, &[u8])> {
        let mut out = Vec::new();
        for size in oot_platform_support::linux_install::ICON_SIZES {
            let path = icon_member_path(size);
            if let Some(member) = self.members.get(&path) {
                out.push((size, member.bytes.as_slice()));
            }
        }
        out
    }
}

/// Archive path for a hicolor icon of `size`.
pub fn icon_member_path(size: u32) -> String {
    format!("icons/hicolor/{size}x{size}/apps/oot-universal.png")
}

/// Checks that `bytes` begin with a PNG signature and IHDR of `size` x `size`.
pub(crate) fn is_square_png(bytes: &[u8], size: u32) -> bool {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let size = size.to_be_bytes();
    // Require the 8-byte PNG signature, IHDR chunk tag (bytes 12..16), and big-endian
    // width/height (bytes 16..24); bytes 8..12 are unchecked.
    bytes.len() >= 24
        && bytes[..8] == SIGNATURE
        && bytes[12..16] == *b"IHDR"
        && bytes[16..20] == size
        && bytes[20..24] == size
}

/// Lowercase hex encoding of a 32-byte digest.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Builds a deterministic USTAR package byte stream from `input`.
pub fn build_package_bytes(input: &PackageInput) -> Result<Vec<u8>, PackageError> {
    archive::build_package_bytes(input)
}

/// Builds and atomically writes a deterministic package archive to `output`,
/// returning its verified representation.
pub fn write_package_file(
    input: &PackageInput,
    output: &Path,
) -> Result<VerifiedPackage, PackageError> {
    archive::write_package_file(input, output)
}

/// Strictly verifies an in-memory USTAR package archive without executing it.
pub fn verify_package_bytes(data: &[u8]) -> Result<VerifiedPackage, PackageError> {
    archive::verify_package_bytes(data)
}

/// Strictly verifies an on-disk USTAR package archive without executing it.
pub fn verify_package_file(path: &Path) -> Result<VerifiedPackage, PackageError> {
    archive::verify_package_file(path)
}

/// Validates that a package output destination satisfies [`OutputGuard`] policy
/// (refusing git work trees, `.git` dirs, game folders, data roots, synced cloud folders,
/// and non-`RUNNER_TEMP` CI destinations) with `M10`-redacted diagnostics.
pub fn verify_package_output_destination(
    out_path: &Path,
    guard: &OutputGuard,
    git: GitRun<'_>,
) -> Result<(), PackageError> {
    guard.check_out_location(out_path, git)?;
    Ok(())
}

/// Validates a package output destination using the host `git` binary via [`host_git`].
pub fn verify_host_package_output_destination(
    out_path: &Path,
    guard: &OutputGuard,
) -> Result<(), PackageError> {
    let mut run = host_git;
    verify_package_output_destination(out_path, guard, &mut run)
}
