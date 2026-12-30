// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Deterministic Android ARM64 staged APK/release directory packager, strict
//! allowlist and R28 contraband verifier, and per-app-sandbox save-backup-gated
//! installer/rollback/status/uninstaller.
//!
//! Provisional ruling R28: `librelink_game.so`, `librelink.so`, and
//! `librelink_vk.so` are compiled on the owner's device and are never shipped
//! prebuilt inside an Android application package.
//!
//! ## Remaining / Implementation Guide (`U12`, `M18`, `M10`)
//! - **Implemented today:**
//!   - Deterministic unpacked Android ARM64 APK directory staging and verification
//!     (`oot-universal.android-apk.v1`), strict allowlist, `R28` contraband rejection,
//!     `..` traversal refusal, and `M10` host-path redaction.
//!   - Pure-Rust deterministic stored `.apk` ZIP packager/verifier (`apk` submodule) with
//!     4 KiB native `.so` page alignment, `R28`/`M10` contraband & signing-key blocklist,
//!     `aapt2`/`zipalign`/`apksigner` tool runner hooks with secret/path scrubbing, and
//!     `M19`/`R14` verified-backup-gated `adb install -r` upgrade orchestration.
//! - **Remaining Physical Device Gate (`M18`) & Release Prerequisites (`U00`, `R30`):**
//!   1. Physical Android ARM64 device sideloading, live `aapt2`/`zipalign`/`apksigner`/`adb`
//!      verification against Android SDK build-tools, and Vulkan runtime launch (`M18`).
//!   2. Android NDK/APK runtime binary licence census in `licenses/NOTICE.txt` (`U00`, `R30`).
//! - **Invariants to preserve:** `R28` (never ship prebuilt `librelink_game.so`,
//!   `librelink.so`, `librelink_vk.so`, or `image.bin`), `M10` (`redact_host_path` and
//!   secret scrubbing on all errors), `M19`/`R14` verified save backup before upgrade, and
//!   zero symlink/reparse traversal.

pub mod apk;
mod install;
pub mod keystore;

pub use keystore::{
    keystore_env_prefix, resolve_android_keystore, resolve_android_keystore_for_os,
    resolve_android_keystore_path, validate_keystore_alias, validate_keystore_slug,
    AndroidKeystoreConfig, AndroidKeystoreError, AndroidKeystoreSource, HostConfigLayout,
    DEFAULT_ANDROID_KEYSTORE_SLUG, DEFAULT_DEBUG_KEY_ALIAS, DEFAULT_HANGAR_RELEASE_ALIAS,
    HANGAR_KEYSTORE_ENV, HANGAR_KEYSTORE_PASS_ENV, HANGAR_KEY_ALIAS_ENV, MAX_KEYSTORE_ALIAS_LEN,
    MAX_KEYSTORE_ENV_FILE_BYTES, MAX_KEYSTORE_SLUG_LEN, PER_APP_KEYSTORE_FILE,
    SHARED_HANGAR_ENV_FILE, SHARED_HANGAR_KEYSTORE_FILE, SHARED_HANGAR_KEY_SUBDIR,
};

pub use apk::{
    align_and_sign_android_apk, build_unsigned_android_apk_bytes, scrub_apk_tool_diagnostics,
    upgrade_android_apk_with_verified_backup, verify_android_apk_bytes, verify_android_apk_file,
    write_unsigned_android_apk_file, AndroidApkError, AndroidApkInput, AndroidApkManifest,
    AndroidApkSignReport, AndroidApkSignRequest, AndroidApkUpgradeReport, AndroidApkUpgradeRequest,
    ApkToolKind, ApkToolOutput, ApkToolRequest, ApkToolRunner, SystemApkToolRunner,
    VerifiedAndroidApk, ANDROID_APK_DEX_MEMBER, ANDROID_APK_FORMAT_ID, ANDROID_APK_MANIFEST_MEMBER,
    ANDROID_APK_NOTICE_MEMBER, APK_KEYSTORE_PASS_ENV, APK_KEY_PASS_ENV, APK_NATIVE_LIB_ALIGNMENT,
};

pub use install::{
    install_android, install_verified_android_bundle, resolve_android_layout, rollback_android,
    status_android, uninstall_android, AndroidFileRecord, AndroidInstallError,
    AndroidInstallLayout, AndroidInstallOptions, AndroidInstallOutcome, AndroidInstallState,
    AndroidInstallStatus, AndroidRollbackOutcome, AndroidUninstallOptions, AndroidUninstallOutcome,
    AndroidVersionRecord,
};

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Component, Path};
use std::sync::atomic::{AtomicU64, Ordering};

use oot_platform_support::android_driver_trial::verify_android_elf64_16k_alignment;
use oot_platform_support::linux_install::{validate_version, LinuxInstallError};
use oot_platform_support::no_game_data::{scan_bytes_for_game_data, ContrabandKind};
use serde::{Deserialize, Serialize};

use crate::fs_util::{is_safe_relative_ascii_path, read_regular_bounded, write_atomic_regular};
use crate::{
    sha256_hex, EMBEDDED_NOTICE, MAX_HELPER_BIN_BYTES, MAX_LAUNCHER_BYTES, MAX_MANIFEST_BYTES,
    MAX_NOTICE_BYTES, PACKAGE_FORMAT_VERSION,
};

/// Canonical Android ARM64 staged APK package format identifier embedded in `assets/manifest.json`.
pub const ANDROID_PACKAGE_FORMAT: &str = "oot-universal.android-apk.v1";

/// Provisional R28 note embedded in every Android `assets/manifest.json`.
pub const ANDROID_R28_RENDERER_NOTE: &str =
    "librelink_game.so and librelink_vk.so compiled on device; not shipped prebuilt (provisional R28)";

/// Relative path of `AndroidManifest.xml` inside a staged Android APK bundle.
pub const ANDROID_MANIFEST_XML_MEMBER: &str = "AndroidManifest.xml";

/// Relative path of the primary ARM64 launcher shared library inside a staged Android APK bundle.
pub const ANDROID_LAUNCHER_LIB_MEMBER: &str = "lib/arm64-v8a/liboot_launcher.so";

/// Relative path of the optional ARM64 installer helper shared library inside a staged Android APK bundle.
pub const ANDROID_INSTALL_LIB_MEMBER: &str = "lib/arm64-v8a/liboot_install.so";

/// Relative path of the optional ARM64 `save-relay` shared library inside a staged Android APK bundle.
pub const ANDROID_SAVE_RELAY_LIB_MEMBER: &str = "lib/arm64-v8a/libsave_relay.so";

/// Relative path of the embedded third-party `NOTICE.txt` inside a staged Android APK bundle.
pub const ANDROID_NOTICE_MEMBER: &str = "assets/licenses/NOTICE.txt";

/// Relative path of the deterministic JSON manifest inside a staged Android APK bundle.
pub const ANDROID_MANIFEST_JSON_MEMBER: &str = "assets/manifest.json";

/// Default Android reverse-DNS `applicationId` written to `AndroidManifest.xml`.
pub const DEFAULT_ANDROID_APPLICATION_ID: &str = "io.github.iannitram.oot_universal";

/// Default Android `minSdkVersion` (Android 10 / API 29).
pub const DEFAULT_ANDROID_MIN_SDK: u32 = 29;

/// Default Android `targetSdkVersion` (Android 15 / API 35).
pub const DEFAULT_ANDROID_TARGET_SDK: u32 = 35;

/// Default Android integer `versionCode`.
pub const DEFAULT_ANDROID_VERSION_CODE: u32 = 1;

/// Maximum accepted byte size for `AndroidManifest.xml` (64 KiB).
const MAX_ANDROID_MANIFEST_XML_BYTES: usize = 64 * 1024;

/// Maximum directory traversal depth when auditing a staged Android APK bundle.
const MAX_ANDROID_RELEASE_DEPTH: usize = 8;

/// Maximum total filesystem entries inspected when auditing a staged Android APK bundle.
const MAX_ANDROID_RELEASE_ENTRIES: usize = 256;

/// Format version stored in `install-state.json` on Android installations.
pub(super) const ANDROID_STATE_FORMAT_VERSION: u32 = 1;

/// Maximum byte size accepted when reading `install-state.json` (1 MiB).
pub(super) const MAX_ANDROID_STATE_BYTES: usize = 1024 * 1024;

/// Monotonic sequence counter for staging and swap directory names.
pub(super) static ANDROID_STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Required files inside every staged Android ARM64 APK bundle.
const REQUIRED_ANDROID_FILES: [&str; 4] = [
    ANDROID_MANIFEST_XML_MEMBER,
    ANDROID_LAUNCHER_LIB_MEMBER,
    ANDROID_NOTICE_MEMBER,
    ANDROID_MANIFEST_JSON_MEMBER,
];

/// Optional files permitted inside a staged Android ARM64 APK bundle.
const OPTIONAL_ANDROID_FILES: [&str; 2] =
    [ANDROID_INSTALL_LIB_MEMBER, ANDROID_SAVE_RELAY_LIB_MEMBER];

/// Directories permitted inside a staged Android ARM64 APK bundle.
const ALLOWED_ANDROID_DIRS: [&str; 4] = ["lib", "lib/arm64-v8a", "assets", "assets/licenses"];

/// Forbidden lowercase basenames representing R28 prebuilt game/renderer binaries or ROM/key contraband.
const FORBIDDEN_CONTRABAND_NAMES: [&str; 18] = [
    "librelink_game.so",
    "librelink.so",
    "librelink_vk.so",
    "relink_vk.so",
    "relink-game",
    "relink",
    "image.bin",
    "romfs.img",
    "romfs.bin",
    "prod.keys",
    "title.keys",
    "dev.keys",
    "console.keys",
    "firmware.zip",
    "oot_game.dll",
    "relink_vk.dll",
    "relink_metal.dylib",
    "librelink_metal.dylib",
];

/// Forbidden lowercase extensions representing ROM dumps, firmware archives, keys, or saves (`R28`, `M10`).
const FORBIDDEN_CONTRABAND_EXTS: [&str; 19] = [
    "rom", "n64", "z64", "v64", "nup", "nsp", "nsz", "xci", "xcz", "nca", "nro", "nso", "nacp",
    "npdm", "tik", "cert", "keys", "key", "sav",
];

/// Redacts a host filesystem path for M10-compliant error messages.
///
/// If `path` is inside `anchor`, formats `<anchor_label>/<relative>`; otherwise emits
/// `<redacted>/<file_name>` so user home directories and host usernames are never exposed.
pub(super) fn redact_host_path(path: &Path, anchor: Option<&Path>, anchor_label: &str) -> String {
    if let Some(base) = anchor {
        if let Ok(rel) = path.strip_prefix(base) {
            if rel.as_os_str().is_empty() {
                return format!("<{anchor_label}>");
            }
            let rel_str = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            return format!("<{anchor_label}>/{rel_str}");
        }
    }
    let lossy = path.to_string_lossy();
    if lossy.as_bytes().iter().any(|&b| b < 0x20 || b == 0x7F) {
        return "<redacted>".to_owned();
    }
    let home_redacted = oot_platform_support::redact_host_paths(&lossy);
    let trimmed = home_redacted.trim_end_matches(['/', '\\']);
    if trimmed.is_empty()
        || trimmed == "~"
        || trimmed == "."
        || trimmed == ".."
        || (trimmed.len() == 2
            && trimmed.as_bytes()[0].is_ascii_alphabetic()
            && trimmed.as_bytes()[1] == b':')
    {
        return "<redacted>".to_owned();
    }
    let candidate = match trimmed.rsplit_once(['/', '\\']) {
        Some((_, tail)) => tail,
        None => {
            let b = trimmed.as_bytes();
            if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
                &trimmed[2..]
            } else {
                trimmed
            }
        }
    };
    if candidate.is_empty() || candidate == "~" || candidate == "." || candidate == ".." {
        "<redacted>".to_owned()
    } else {
        format!("<redacted>/{candidate}")
    }
}

/// Errors returned while staging or verifying a staged Android ARM64 APK bundle.
#[derive(Debug)]
pub enum AndroidPackageError {
    /// Filesystem I/O failure during staging or verification.
    Io(std::io::Error),
    /// Invalid application version label.
    InvalidVersion(LinuxInstallError),
    /// An input payload was empty (`0` bytes).
    EmptyPayload(&'static str),
    /// An input or on-disk file exceeded its maximum byte budget.
    OversizedEntry {
        /// Relative member name.
        name: String,
        /// Byte limit for that member.
        limit: usize,
    },
    /// Invalid Android `applicationId`, `versionCode`, `minSdk`, or `targetSdk` input.
    InvalidBundleMetadata(&'static str),
    /// `AndroidManifest.xml` failed structural validation.
    InvalidAndroidManifestXml(&'static str),
    /// Output or bundle path encountered a symlink or reparse point (M10-redacted path).
    ForbiddenLinkOrReparse(String),
    /// Bundle contained forbidden R28 prebuilt game/renderer binary or ROM/key contraband.
    ForbiddenContraband {
        /// Relative path inside the bundle.
        path: String,
        /// Reason the file was rejected.
        reason: &'static str,
    },
    /// Bundle contained an unlisted file or directory outside the strict allowlist.
    UnexpectedMember(String),
    /// Bundle was missing a required allowlist file.
    MissingRequiredMember(&'static str),
    /// Bundle directory exceeded entry or nesting depth limits.
    BudgetExceeded(&'static str),
    /// Output directory path was empty, rootless, or not a directory (M10-redacted path).
    InvalidOutputDir(String),
    /// `assets/manifest.json` failed syntax or header validation.
    InvalidManifest(&'static str),
    /// `assets/manifest.json` file set disagreed with on-disk allowlist files.
    ManifestFileSetMismatch(String),
    /// A file's byte count disagreed with its `assets/manifest.json` entry.
    SizeMismatch {
        /// Relative member path.
        name: String,
        /// Byte size recorded in `assets/manifest.json`.
        expected: u64,
        /// Actual byte size read from disk.
        actual: usize,
    },
    /// A file's SHA-256 digest disagreed with its `assets/manifest.json` entry.
    DigestMismatch {
        /// Relative member path.
        name: String,
    },
    /// `assets/licenses/NOTICE.txt` differed from the embedded `NOTICE.txt` bundle.
    NoticeMismatch,
}

impl fmt::Display for AndroidPackageError {
    /// Formats a user-facing M10-redacted description of the Android packaging or verification failure.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "Android package I/O error: {e}"),
            Self::InvalidVersion(e) => write!(f, "invalid Android package version: {e}"),
            Self::EmptyPayload(name) => write!(f, "Android payload `{name}` must not be empty"),
            Self::OversizedEntry { name, limit } => {
                write!(
                    f,
                    "Android package entry `{name}` exceeds limit of {limit} bytes"
                )
            }
            Self::InvalidBundleMetadata(reason) => {
                write!(f, "invalid Android bundle metadata: {reason}")
            }
            Self::InvalidAndroidManifestXml(reason) => {
                write!(f, "invalid AndroidManifest.xml: {reason}")
            }
            Self::ForbiddenLinkOrReparse(p) => {
                write!(f, "refusing symlink or reparse point at {p}")
            }
            Self::ForbiddenContraband { path, reason } => {
                write!(f, "forbidden Android package contraband `{path}`: {reason}")
            }
            Self::UnexpectedMember(path) => {
                write!(f, "unlisted Android bundle member `{path}`")
            }
            Self::MissingRequiredMember(name) => {
                write!(f, "missing required Android bundle member `{name}`")
            }
            Self::BudgetExceeded(reason) => {
                write!(f, "Android bundle audit budget exceeded: {reason}")
            }
            Self::InvalidOutputDir(p) => {
                write!(f, "invalid Android bundle output directory {p}")
            }
            Self::InvalidManifest(reason) => {
                write!(f, "invalid Android assets/manifest.json: {reason}")
            }
            Self::ManifestFileSetMismatch(detail) => {
                write!(
                    f,
                    "Android assets/manifest.json file set does not match bundle: {detail}"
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
                f.write_str("Android assets/licenses/NOTICE.txt does not match embedded NOTICE")
            }
        }
    }
}

impl std::error::Error for AndroidPackageError {
    /// Returns the wrapped lower-level error when present.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::InvalidVersion(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for AndroidPackageError {
    /// Wraps a standard I/O error into [`AndroidPackageError::Io`].
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<LinuxInstallError> for AndroidPackageError {
    /// Wraps a version-validation error into [`AndroidPackageError::InvalidVersion`].
    fn from(error: LinuxInstallError) -> Self {
        Self::InvalidVersion(error)
    }
}

/// Inputs required to stage a deterministic Android ARM64 APK/release directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidPackageInputs {
    /// Validated application version name (`android:versionName`).
    pub version: String,
    /// Positive integer version code (`android:versionCode`).
    pub version_code: u32,
    /// Reverse-DNS Android `applicationId` (`package` attribute in `AndroidManifest.xml`).
    pub application_id: String,
    /// Android `minSdkVersion` (`>= 24`).
    pub min_sdk: u32,
    /// Android `targetSdkVersion` (`>= min_sdk`).
    pub target_sdk: u32,
    /// Primary ARM64 launcher shared library bytes (`lib/arm64-v8a/liboot_launcher.so`).
    pub launcher_lib: Vec<u8>,
    /// Optional ARM64 installer helper shared library bytes (`lib/arm64-v8a/liboot_install.so`).
    pub install_lib: Option<Vec<u8>>,
    /// Optional ARM64 `save-relay` shared library bytes (`lib/arm64-v8a/libsave_relay.so`).
    pub save_relay_lib: Option<Vec<u8>>,
}

impl AndroidPackageInputs {
    /// Creates Android package inputs with default `applicationId`, SDK levels, and `versionCode`.
    pub fn new(version: impl Into<String>, launcher_lib: Vec<u8>) -> Self {
        Self {
            version: version.into(),
            version_code: DEFAULT_ANDROID_VERSION_CODE,
            application_id: DEFAULT_ANDROID_APPLICATION_ID.to_owned(),
            min_sdk: DEFAULT_ANDROID_MIN_SDK,
            target_sdk: DEFAULT_ANDROID_TARGET_SDK,
            launcher_lib,
            install_lib: None,
            save_relay_lib: None,
        }
    }

    /// Overrides the integer `android:versionCode`.
    pub fn with_version_code(mut self, version_code: u32) -> Self {
        self.version_code = version_code;
        self
    }

    /// Overrides the reverse-DNS Android `applicationId`.
    pub fn with_application_id(mut self, application_id: impl Into<String>) -> Self {
        self.application_id = application_id.into();
        self
    }

    /// Overrides `minSdkVersion`.
    pub fn with_min_sdk(mut self, min_sdk: u32) -> Self {
        self.min_sdk = min_sdk;
        self
    }

    /// Overrides `targetSdkVersion`.
    pub fn with_target_sdk(mut self, target_sdk: u32) -> Self {
        self.target_sdk = target_sdk;
        self
    }

    /// Attaches optional `lib/arm64-v8a/liboot_install.so` bytes.
    pub fn with_install_lib(mut self, install_lib: Vec<u8>) -> Self {
        self.install_lib = Some(install_lib);
        self
    }

    /// Attaches optional `lib/arm64-v8a/libsave_relay.so` bytes.
    pub fn with_save_relay_lib(mut self, save_relay_lib: Vec<u8>) -> Self {
        self.save_relay_lib = Some(save_relay_lib);
        self
    }
}

/// One pinned file record inside `assets/manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AndroidManifestEntry {
    /// Canonical `/`-separated relative path inside the staged Android APK bundle.
    pub path: String,
    /// Exact byte size of the file.
    pub size: u64,
    /// Lowercase 64-character hex SHA-256 digest of the file.
    pub sha256: String,
}

/// Parsed and validated Android `assets/manifest.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AndroidPackageManifest {
    /// Manifest format version (`1`, matching [`PACKAGE_FORMAT_VERSION`]).
    pub format_version: u32,
    /// Package format identifier (`oot-universal.android-apk.v1`).
    pub package_id: String,
    /// Validated application version string.
    pub app_version: String,
    /// Positive integer `android:versionCode`.
    pub version_code: u32,
    /// Reverse-DNS Android `applicationId`.
    pub application_id: String,
    /// Provisional R28 renderer note.
    pub r28_note: String,
    /// Sorted map of relative path to pinned file metadata.
    pub entries: BTreeMap<String, AndroidManifestEntry>,
}

impl AndroidPackageManifest {
    /// Encodes the Android manifest deterministically as pretty UTF-8 JSON with a trailing LF.
    pub fn encode(&self) -> Result<Vec<u8>, AndroidPackageError> {
        let mut bytes = serde_json::to_vec_pretty(self)
            .map_err(|_| AndroidPackageError::InvalidManifest("failed to serialize manifest"))?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// Strictly parses and validates `assets/manifest.json` bytes against Android format v1 rules.
    pub fn parse(bytes: &[u8]) -> Result<Self, AndroidPackageError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(AndroidPackageError::OversizedEntry {
                name: ANDROID_MANIFEST_JSON_MEMBER.to_owned(),
                limit: MAX_MANIFEST_BYTES,
            });
        }
        let manifest: Self = serde_json::from_slice(bytes).map_err(|_| {
            AndroidPackageError::InvalidManifest("assets/manifest.json is not valid JSON")
        })?;

        if manifest.format_version != PACKAGE_FORMAT_VERSION {
            return Err(AndroidPackageError::InvalidManifest(
                "unsupported format_version",
            ));
        }
        if manifest.package_id != ANDROID_PACKAGE_FORMAT {
            return Err(AndroidPackageError::InvalidManifest(
                "unexpected package_id",
            ));
        }
        validate_version(&manifest.app_version)?;
        if manifest.version_code == 0 {
            return Err(AndroidPackageError::InvalidManifest(
                "version_code must be >= 1",
            ));
        }
        if !is_valid_android_application_id(&manifest.application_id) {
            return Err(AndroidPackageError::InvalidManifest(
                "invalid application_id in manifest",
            ));
        }
        if manifest.r28_note != ANDROID_R28_RENDERER_NOTE {
            return Err(AndroidPackageError::InvalidManifest("unexpected r28_note"));
        }

        for (key, entry) in &manifest.entries {
            if key != &entry.path
                || key == ANDROID_MANIFEST_JSON_MEMBER
                || !is_safe_relative_ascii_path(key)
            {
                return Err(AndroidPackageError::InvalidManifest(
                    "invalid or self-referential manifest entry path",
                ));
            }
            if !is_allowed_android_non_manifest_file(key) {
                return Err(AndroidPackageError::InvalidManifest(
                    "manifest lists unpermitted Android bundle path",
                ));
            }
            let max_bytes = android_member_limit(key).ok_or(
                AndroidPackageError::InvalidManifest("missing size rule for manifest member"),
            )?;
            if entry.size == 0 {
                return Err(AndroidPackageError::InvalidManifest(
                    "manifest file size must be non-zero",
                ));
            }
            if entry.size > max_bytes as u64 {
                return Err(AndroidPackageError::OversizedEntry {
                    name: key.clone(),
                    limit: max_bytes,
                });
            }
            if !is_lower_hex_sha256(&entry.sha256) {
                return Err(AndroidPackageError::InvalidManifest(
                    "invalid lowercase hex sha256 digest",
                ));
            }
        }

        if !manifest.entries.contains_key(ANDROID_MANIFEST_XML_MEMBER)
            || !manifest.entries.contains_key(ANDROID_LAUNCHER_LIB_MEMBER)
            || !manifest.entries.contains_key(ANDROID_NOTICE_MEMBER)
        {
            return Err(AndroidPackageError::InvalidManifest(
                "manifest missing required AndroidManifest.xml, launcher library, or NOTICE.txt entry",
            ));
        }

        Ok(manifest)
    }
}

/// One verified regular file inside a staged Android ARM64 APK bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedAndroidMember {
    /// Canonical `/`-separated relative path inside the staged APK bundle.
    pub path: String,
    /// Verified byte count of the file.
    pub size: u64,
    /// Verified lowercase hex SHA-256 digest.
    pub sha256: String,
    /// Verified raw file bytes.
    pub bytes: Vec<u8>,
}

/// Verified, non-executed representation of a staged Android ARM64 APK bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedAndroidBundle {
    /// Manifest format version (`1`).
    pub format_version: u32,
    /// Package format identifier (`oot-universal.android-apk.v1`).
    pub package_id: String,
    /// Validated application version string.
    pub app_version: String,
    /// Positive integer `android:versionCode`.
    pub version_code: u32,
    /// Reverse-DNS Android `applicationId`.
    pub application_id: String,
    /// Provisional R28 renderer note.
    pub r28_note: String,
    /// Lowercase hex SHA-256 digest of `assets/manifest.json`.
    pub manifest_sha256: String,
    /// Exact raw bytes of `assets/manifest.json`.
    pub manifest_bytes: Vec<u8>,
    /// Total verified byte size across all regular files in the bundle.
    pub total_bytes: u64,
    /// Verified non-manifest members indexed by canonical relative path.
    pub members: BTreeMap<String, VerifiedAndroidMember>,
}

impl VerifiedAndroidBundle {
    /// Looks up a verified bundle member by its canonical `/`-separated relative path.
    pub fn member(&self, path: &str) -> Option<&VerifiedAndroidMember> {
        self.members.get(path)
    }
}

/// Returns the maximum permitted byte size for an allowed Android bundle member path.
fn android_member_limit(path: &str) -> Option<usize> {
    match path {
        ANDROID_MANIFEST_JSON_MEMBER => Some(MAX_MANIFEST_BYTES),
        ANDROID_MANIFEST_XML_MEMBER => Some(MAX_ANDROID_MANIFEST_XML_BYTES),
        ANDROID_NOTICE_MEMBER => Some(MAX_NOTICE_BYTES),
        ANDROID_LAUNCHER_LIB_MEMBER => Some(MAX_LAUNCHER_BYTES),
        ANDROID_INSTALL_LIB_MEMBER | ANDROID_SAVE_RELAY_LIB_MEMBER => Some(MAX_HELPER_BIN_BYTES),
        _ => None,
    }
}

/// Returns `true` if `path` is a permitted non-manifest member file inside the Android bundle.
fn is_allowed_android_non_manifest_file(path: &str) -> bool {
    (REQUIRED_ANDROID_FILES.contains(&path) && path != ANDROID_MANIFEST_JSON_MEMBER)
        || OPTIONAL_ANDROID_FILES.contains(&path)
}

/// Validates an Android reverse-DNS `applicationId` (`>= 2` dot-separated segments,
/// each starting with an ASCII letter and containing only `[A-Za-z0-9_]`).
pub fn is_valid_android_application_id(id: &str) -> bool {
    let mut count = 0usize;
    for seg in id.split('.') {
        let mut bytes = seg.bytes();
        let Some(first) = bytes.next() else {
            return false;
        };
        if !first.is_ascii_alphabetic() {
            return false;
        }
        if !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return false;
        }
        count += 1;
    }
    count >= 2
}

/// Renders a deterministic UTF-8 `AndroidManifest.xml` for the ARM64 Android package.
pub fn render_android_manifest_xml(
    application_id: &str,
    version: &str,
    version_code: u32,
    min_sdk: u32,
    target_sdk: u32,
) -> Result<Vec<u8>, AndroidPackageError> {
    if !is_valid_android_application_id(application_id) {
        return Err(AndroidPackageError::InvalidBundleMetadata(
            "application_id must be a valid Android reverse-DNS package name",
        ));
    }
    validate_version(version)?;
    if version_code == 0 {
        return Err(AndroidPackageError::InvalidBundleMetadata(
            "version_code must be >= 1",
        ));
    }
    if min_sdk < 24 || target_sdk < min_sdk {
        return Err(AndroidPackageError::InvalidBundleMetadata(
            "min_sdk must be >= 24 and target_sdk must be >= min_sdk",
        ));
    }

    let mut xml = String::new();
    let _ = writeln!(&mut xml, r#"<?xml version="1.0" encoding="utf-8"?>"#);
    let _ = writeln!(
        &mut xml,
        r#"<manifest xmlns:android="http://schemas.android.com/apk/res/android""#
    );
    let _ = writeln!(&mut xml, r#"    package="{application_id}""#);
    let _ = writeln!(&mut xml, r#"    android:versionCode="{version_code}""#);
    let _ = writeln!(&mut xml, r#"    android:versionName="{version}">"#);
    let _ = writeln!(
        &mut xml,
        r#"    <uses-sdk android:minSdkVersion="{min_sdk}" android:targetSdkVersion="{target_sdk}" />"#
    );
    let _ = writeln!(
        &mut xml,
        r#"    <uses-feature android:name="android.hardware.vulkan.level" android:version="1" android:required="true" />"#
    );
    let _ = writeln!(
        &mut xml,
        r#"    <application android:label="OOT-Universal" android:appCategory="game" android:isGame="true" android:hasFragileUserData="true" android:extractNativeLibs="false" android:allowBackup="false">"#
    );
    let _ = writeln!(
        &mut xml,
        r#"        <activity android:name="android.app.NativeActivity" android:exported="true">"#
    );
    let _ = writeln!(
        &mut xml,
        r#"            <meta-data android:name="android.app.lib_name" android:value="oot_launcher" />"#
    );
    let _ = writeln!(&mut xml, r#"        </activity>"#);
    let _ = writeln!(&mut xml, r#"    </application>"#);
    let _ = writeln!(&mut xml, r#"</manifest>"#);
    Ok(xml.into_bytes())
}

/// Validates structural invariants of `AndroidManifest.xml` against `manifest`.
fn validate_android_manifest_xml_bytes(
    bytes: &[u8],
    manifest: &AndroidPackageManifest,
) -> Result<(), AndroidPackageError> {
    let text = std::str::from_utf8(bytes).map_err(|_| {
        AndroidPackageError::InvalidAndroidManifestXml("AndroidManifest.xml must be valid UTF-8")
    })?;
    if !text.contains("<manifest") || !text.contains("</manifest>") {
        return Err(AndroidPackageError::InvalidAndroidManifestXml(
            "AndroidManifest.xml missing <manifest> root element",
        ));
    }
    let expected_pkg = format!(r#"package="{}""#, manifest.application_id);
    if !text.contains(&expected_pkg) {
        return Err(AndroidPackageError::InvalidAndroidManifestXml(
            "AndroidManifest.xml package attribute does not match manifest application_id",
        ));
    }
    let expected_ver = format!(r#"android:versionName="{}""#, manifest.app_version);
    if !text.contains(&expected_ver) {
        return Err(AndroidPackageError::InvalidAndroidManifestXml(
            "AndroidManifest.xml versionName does not match manifest app_version",
        ));
    }
    let expected_code = format!(r#"android:versionCode="{}""#, manifest.version_code);
    if !text.contains(&expected_code) {
        return Err(AndroidPackageError::InvalidAndroidManifestXml(
            "AndroidManifest.xml versionCode does not match manifest version_code",
        ));
    }
    if !text.contains(r#"android:value="oot_launcher""#) {
        return Err(AndroidPackageError::InvalidAndroidManifestXml(
            "AndroidManifest.xml missing oot_launcher NativeActivity metadata",
        ));
    }
    Ok(())
}

/// Checks that `raw` is a 64-character lowercase ASCII hexadecimal string.
pub(super) fn is_lower_hex_sha256(raw: &str) -> bool {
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

/// Checks whether a filename matches any R28 prebuilt renderer/game binary or ROM/key contraband rule.
pub(super) fn check_contraband_filename(
    rel_path: &str,
    file_name: &str,
) -> Result<(), AndroidPackageError> {
    let lower = file_name.to_ascii_lowercase();
    if FORBIDDEN_CONTRABAND_NAMES.contains(&lower.as_str()) {
        return Err(AndroidPackageError::ForbiddenContraband {
            path: rel_path.to_owned(),
            reason: "prebuilt game/renderer binary or copyrighted asset forbidden (R28)",
        });
    }
    if let Some((_, ext)) = lower.rsplit_once('.') {
        if FORBIDDEN_CONTRABAND_EXTS.contains(&ext) {
            return Err(AndroidPackageError::ForbiddenContraband {
                path: rel_path.to_owned(),
                reason: "ROM, firmware, key, or save file extension forbidden (R28/M10)",
            });
        }
    }
    Ok(())
}

/// Validates that a payload slice is non-empty and within `limit`.
fn check_android_payload_bounds(
    label: &'static str,
    member_name: &str,
    bytes: &[u8],
    limit: usize,
) -> Result<(), AndroidPackageError> {
    if bytes.is_empty() {
        return Err(AndroidPackageError::EmptyPayload(label));
    }
    if bytes.len() > limit {
        return Err(AndroidPackageError::OversizedEntry {
            name: member_name.to_owned(),
            limit,
        });
    }
    Ok(())
}

/// Ensures `dir` and any newly created parent directories exist as real non-symlink directories.
fn ensure_real_dir_package(dir: &Path) -> Result<(), AndroidPackageError> {
    if dir.as_os_str().is_empty() {
        return Err(AndroidPackageError::InvalidOutputDir(redact_host_path(
            dir, None, "output",
        )));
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
                    return Err(AndroidPackageError::ForbiddenLinkOrReparse(
                        redact_host_path(cur, None, "output"),
                    ));
                }
                if !meta.is_dir() {
                    return Err(AndroidPackageError::InvalidOutputDir(redact_host_path(
                        cur, None, "output",
                    )));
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
            return Err(AndroidPackageError::ForbiddenLinkOrReparse(
                redact_host_path(&to_create, None, "output"),
            ));
        }
        if !meta.is_dir() {
            return Err(AndroidPackageError::InvalidOutputDir(redact_host_path(
                &to_create, None, "output",
            )));
        }
    }
    Ok(())
}

/// Recursively verifies that `dir` contains no symlinks or reparse points.
fn check_dir_tree_no_links_package(dir: &Path, anchor: &Path) -> Result<(), AndroidPackageError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse(&meta) {
            return Err(AndroidPackageError::ForbiddenLinkOrReparse(
                redact_host_path(&path, Some(anchor), "bundle"),
            ));
        }
        if meta.is_dir() {
            check_dir_tree_no_links_package(&path, anchor)?;
        }
    }
    Ok(())
}

/// Ensures the required staged Android APK bundle directories exist under `stage_root`.
pub(super) fn create_required_android_bundle_dirs(
    stage_root: &Path,
) -> Result<(), AndroidPackageError> {
    for rel in ALLOWED_ANDROID_DIRS {
        let mut cursor = stage_root.to_path_buf();
        for seg in rel.split('/') {
            cursor.push(seg);
            match fs::symlink_metadata(&cursor) {
                Ok(meta) if is_symlink_or_reparse(&meta) => {
                    return Err(AndroidPackageError::ForbiddenLinkOrReparse(
                        redact_host_path(&cursor, Some(stage_root), "bundle"),
                    ));
                }
                Ok(meta) if !meta.is_dir() => {
                    return Err(AndroidPackageError::InvalidOutputDir(redact_host_path(
                        &cursor,
                        Some(stage_root),
                        "bundle",
                    )));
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

/// Writes one staged bundle file under `stage_root` without traversing symlinks.
pub(super) fn write_staged_android_file(
    stage_root: &Path,
    rel_path: &str,
    bytes: &[u8],
    mode: u32,
) -> Result<(), AndroidPackageError> {
    let mut cursor = stage_root.to_path_buf();
    let parts: Vec<&str> = rel_path.split('/').collect();
    for dir_part in &parts[..parts.len() - 1] {
        cursor.push(dir_part);
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if is_symlink_or_reparse(&meta) => {
                return Err(AndroidPackageError::ForbiddenLinkOrReparse(
                    redact_host_path(&cursor, Some(stage_root), "bundle"),
                ));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(AndroidPackageError::InvalidOutputDir(redact_host_path(
                    &cursor,
                    Some(stage_root),
                    "bundle",
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&cursor)?;
                let meta = fs::symlink_metadata(&cursor)?;
                if is_symlink_or_reparse(&meta) {
                    return Err(AndroidPackageError::ForbiddenLinkOrReparse(
                        redact_host_path(&cursor, Some(stage_root), "bundle"),
                    ));
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    let dest = cursor.join(parts[parts.len() - 1]);
    write_atomic_regular(&dest, bytes, mode)?;
    Ok(())
}

/// Reads a regular file at `rel_path` below `root` without following intermediate symlinks.
fn read_android_member_bounded(
    root: &Path,
    rel_path: &str,
    max_bytes: usize,
) -> Result<Vec<u8>, AndroidPackageError> {
    let mut cursor = root.to_path_buf();
    let parts: Vec<&str> = rel_path.split('/').collect();
    for dir_part in &parts[..parts.len() - 1] {
        cursor.push(dir_part);
        let meta = fs::symlink_metadata(&cursor)?;
        if is_symlink_or_reparse(&meta) {
            return Err(AndroidPackageError::ForbiddenLinkOrReparse(
                redact_host_path(&cursor, Some(root), "bundle"),
            ));
        }
        if !meta.is_dir() {
            return Err(AndroidPackageError::InvalidOutputDir(redact_host_path(
                &cursor,
                Some(root),
                "bundle",
            )));
        }
    }
    let target = cursor.join(parts[parts.len() - 1]);
    let meta = fs::symlink_metadata(&target)?;
    if is_symlink_or_reparse(&meta) {
        return Err(AndroidPackageError::ForbiddenLinkOrReparse(
            redact_host_path(&target, Some(root), "bundle"),
        ));
    }
    if meta.len() > max_bytes as u64 {
        return Err(AndroidPackageError::OversizedEntry {
            name: rel_path.to_owned(),
            limit: max_bytes,
        });
    }
    Ok(read_regular_bounded(&target, max_bytes)?)
}

/// Recursively audits a staged Android APK bundle directory against contraband rules,
/// symlink/reparse bans, and the strict file/directory allowlist.
fn audit_android_bundle_tree(
    root: &Path,
    dir: &Path,
    rel_prefix: &str,
    depth: usize,
    seen: &mut usize,
    files: &mut BTreeSet<String>,
    total_bytes: &mut u64,
) -> Result<(), AndroidPackageError> {
    if depth > MAX_ANDROID_RELEASE_DEPTH {
        return Err(AndroidPackageError::BudgetExceeded(
            "directory nesting depth exceeded",
        ));
    }
    let mut entries: Vec<fs::DirEntry> = Vec::new();
    for entry in fs::read_dir(dir)? {
        entries.push(entry?);
    }
    entries.sort_by_key(|e| e.file_name());

    for entry in entries {
        *seen += 1;
        if *seen > MAX_ANDROID_RELEASE_ENTRIES {
            return Err(AndroidPackageError::BudgetExceeded(
                "entry count budget exceeded",
            ));
        }
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            return Err(AndroidPackageError::UnexpectedMember(
                "<non-utf8-entry>".to_owned(),
            ));
        };
        let rel = if rel_prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{rel_prefix}/{name}")
        };
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse(&meta) {
            return Err(AndroidPackageError::ForbiddenLinkOrReparse(
                redact_host_path(&path, Some(root), "bundle"),
            ));
        }

        if meta.is_dir() {
            if !ALLOWED_ANDROID_DIRS.contains(&rel.as_str()) {
                return Err(AndroidPackageError::UnexpectedMember(rel));
            }
            audit_android_bundle_tree(root, &path, &rel, depth + 1, seen, files, total_bytes)?;
        } else if meta.is_file() {
            check_contraband_filename(&rel, name)?;
            if !REQUIRED_ANDROID_FILES.contains(&rel.as_str())
                && !OPTIONAL_ANDROID_FILES.contains(&rel.as_str())
            {
                return Err(AndroidPackageError::UnexpectedMember(rel));
            }
            *total_bytes = total_bytes.saturating_add(meta.len());
            files.insert(rel);
        } else {
            return Err(AndroidPackageError::ForbiddenLinkOrReparse(
                redact_host_path(&path, Some(root), "bundle"),
            ));
        }
    }
    Ok(())
}

/// Validates `input`, stages a deterministic symlinkless Android ARM64 APK/release directory
/// into a sibling temporary directory, atomically swaps it into `output_bundle_dir`, and
/// strictly verifies it.
pub fn stage_android_apk_bundle(
    input: &AndroidPackageInputs,
    output_bundle_dir: &Path,
) -> Result<VerifiedAndroidBundle, AndroidPackageError> {
    validate_version(&input.version)?;
    check_android_payload_bounds(
        ANDROID_LAUNCHER_LIB_MEMBER,
        ANDROID_LAUNCHER_LIB_MEMBER,
        &input.launcher_lib,
        MAX_LAUNCHER_BYTES,
    )?;
    if let Some(inst) = &input.install_lib {
        check_android_payload_bounds(
            ANDROID_INSTALL_LIB_MEMBER,
            ANDROID_INSTALL_LIB_MEMBER,
            inst,
            MAX_HELPER_BIN_BYTES,
        )?;
    }
    if let Some(relay) = &input.save_relay_lib {
        check_android_payload_bounds(
            ANDROID_SAVE_RELAY_LIB_MEMBER,
            ANDROID_SAVE_RELAY_LIB_MEMBER,
            relay,
            MAX_HELPER_BIN_BYTES,
        )?;
    }
    check_android_payload_bounds(
        ANDROID_NOTICE_MEMBER,
        ANDROID_NOTICE_MEMBER,
        EMBEDDED_NOTICE.as_bytes(),
        MAX_NOTICE_BYTES,
    )?;

    let manifest_xml = render_android_manifest_xml(
        &input.application_id,
        &input.version,
        input.version_code,
        input.min_sdk,
        input.target_sdk,
    )?;
    check_android_payload_bounds(
        ANDROID_MANIFEST_XML_MEMBER,
        ANDROID_MANIFEST_XML_MEMBER,
        &manifest_xml,
        MAX_ANDROID_MANIFEST_XML_BYTES,
    )?;

    if output_bundle_dir.as_os_str().is_empty()
        || output_bundle_dir
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(AndroidPackageError::InvalidOutputDir(redact_host_path(
            output_bundle_dir,
            None,
            "output",
        )));
    }
    let parent = output_bundle_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    ensure_real_dir_package(parent)?;

    let had_existing = match fs::symlink_metadata(output_bundle_dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(AndroidPackageError::ForbiddenLinkOrReparse(
                redact_host_path(output_bundle_dir, None, "output"),
            ));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(AndroidPackageError::InvalidOutputDir(redact_host_path(
                output_bundle_dir,
                None,
                "output",
            )));
        }
        Ok(_) => {
            check_dir_tree_no_links_package(output_bundle_dir, output_bundle_dir)?;
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };

    let mut staged_files: BTreeMap<String, (&[u8], u32)> = BTreeMap::new();
    staged_files.insert(
        ANDROID_MANIFEST_XML_MEMBER.to_owned(),
        (manifest_xml.as_slice(), 0o644),
    );
    staged_files.insert(
        ANDROID_LAUNCHER_LIB_MEMBER.to_owned(),
        (input.launcher_lib.as_slice(), 0o755),
    );
    if let Some(inst) = &input.install_lib {
        staged_files.insert(
            ANDROID_INSTALL_LIB_MEMBER.to_owned(),
            (inst.as_slice(), 0o755),
        );
    }
    if let Some(relay) = &input.save_relay_lib {
        staged_files.insert(
            ANDROID_SAVE_RELAY_LIB_MEMBER.to_owned(),
            (relay.as_slice(), 0o755),
        );
    }
    staged_files.insert(
        ANDROID_NOTICE_MEMBER.to_owned(),
        (EMBEDDED_NOTICE.as_bytes(), 0o644),
    );

    let mut manifest_entries = BTreeMap::new();
    for (rel_path, (bytes, _)) in &staged_files {
        manifest_entries.insert(
            rel_path.clone(),
            AndroidManifestEntry {
                path: rel_path.clone(),
                size: bytes.len() as u64,
                sha256: sha256_hex(bytes),
            },
        );
    }

    let manifest = AndroidPackageManifest {
        format_version: PACKAGE_FORMAT_VERSION,
        package_id: ANDROID_PACKAGE_FORMAT.to_owned(),
        app_version: input.version.clone(),
        version_code: input.version_code,
        application_id: input.application_id.clone(),
        r28_note: ANDROID_R28_RENDERER_NOTE.to_owned(),
        entries: manifest_entries,
    };
    let manifest_bytes = manifest.encode()?;
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(AndroidPackageError::OversizedEntry {
            name: ANDROID_MANIFEST_JSON_MEMBER.to_owned(),
            limit: MAX_MANIFEST_BYTES,
        });
    }

    let seq = ANDROID_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let stage_dir = parent.join(format!(".oot-android-bundle-stage-{pid}-{seq}"));
    let prev_dir = parent.join(format!(".oot-android-bundle-prev-{pid}-{seq}"));

    fs::create_dir(&stage_dir)?;
    let stage_res = (|| -> Result<(), AndroidPackageError> {
        create_required_android_bundle_dirs(&stage_dir)?;
        for (rel_path, (bytes, mode)) in &staged_files {
            write_staged_android_file(&stage_dir, rel_path, bytes, *mode)?;
        }
        write_staged_android_file(
            &stage_dir,
            ANDROID_MANIFEST_JSON_MEMBER,
            &manifest_bytes,
            0o644,
        )?;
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

    verify_android_apk_bundle(output_bundle_dir)
}

/// Strictly verifies a staged Android ARM64 APK/release directory against the strict
/// allowlist, R28 contraband rules, `assets/manifest.json`, SHA-256 digests, embedded
/// `NOTICE.txt`, and `AndroidManifest.xml` without executing any file.
pub fn verify_android_apk_bundle(
    bundle_dir: &Path,
) -> Result<VerifiedAndroidBundle, AndroidPackageError> {
    if bundle_dir.as_os_str().is_empty()
        || bundle_dir
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(AndroidPackageError::InvalidOutputDir(redact_host_path(
            bundle_dir, None, "bundle",
        )));
    }
    let root_meta = fs::symlink_metadata(bundle_dir)?;
    if is_symlink_or_reparse(&root_meta) {
        return Err(AndroidPackageError::ForbiddenLinkOrReparse(
            redact_host_path(bundle_dir, None, "bundle"),
        ));
    }
    if !root_meta.is_dir() {
        return Err(AndroidPackageError::InvalidOutputDir(redact_host_path(
            bundle_dir, None, "bundle",
        )));
    }

    let mut seen = 0usize;
    let mut on_disk_all = BTreeSet::new();
    let mut total_bytes = 0u64;
    audit_android_bundle_tree(
        bundle_dir,
        bundle_dir,
        "",
        0,
        &mut seen,
        &mut on_disk_all,
        &mut total_bytes,
    )?;

    for req in REQUIRED_ANDROID_FILES {
        if !on_disk_all.contains(req) {
            return Err(AndroidPackageError::MissingRequiredMember(req));
        }
    }

    let manifest_bytes =
        read_android_member_bounded(bundle_dir, ANDROID_MANIFEST_JSON_MEMBER, MAX_MANIFEST_BYTES)?;
    let manifest_sha256 = sha256_hex(&manifest_bytes);
    let manifest = AndroidPackageManifest::parse(&manifest_bytes)?;

    let on_disk_set: BTreeSet<String> = on_disk_all
        .into_iter()
        .filter(|p| p.as_str() != ANDROID_MANIFEST_JSON_MEMBER)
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
        return Err(AndroidPackageError::ManifestFileSetMismatch(format!(
            "unlisted_in_manifest=[{}], missing_on_disk=[{}]",
            extra_on_disk.join(", "),
            missing_on_disk.join(", ")
        )));
    }

    let mut members = BTreeMap::new();
    for (rel_path, entry) in &manifest.entries {
        let limit = android_member_limit(rel_path).ok_or(AndroidPackageError::InvalidManifest(
            "missing member rule during verification",
        ))?;
        let bytes = read_android_member_bounded(bundle_dir, rel_path, limit)?;
        if bytes.len() as u64 != entry.size {
            return Err(AndroidPackageError::SizeMismatch {
                name: rel_path.clone(),
                expected: entry.size,
                actual: bytes.len(),
            });
        }
        let actual_sha256 = sha256_hex(&bytes);
        if actual_sha256 != entry.sha256 {
            return Err(AndroidPackageError::DigestMismatch {
                name: rel_path.clone(),
            });
        }
        if rel_path == ANDROID_NOTICE_MEMBER && bytes.as_slice() != EMBEDDED_NOTICE.as_bytes() {
            return Err(AndroidPackageError::NoticeMismatch);
        }
        if rel_path == ANDROID_MANIFEST_XML_MEMBER {
            validate_android_manifest_xml_bytes(&bytes, &manifest)?;
        }
        if let Some(kind) = scan_bytes_for_game_data(&bytes) {
            let rule = match kind {
                ContrabandKind::ForbiddenFilename(r)
                | ContrabandKind::ForbiddenExtension(r)
                | ContrabandKind::ForbiddenMagic(r) => r,
            };
            return Err(AndroidPackageError::ForbiddenContraband {
                path: rel_path.clone(),
                reason: rule,
            });
        }
        if rel_path.starts_with("lib/")
            && rel_path.ends_with(".so")
            && bytes.starts_with(b"\x7fELF")
        {
            if let Some(phnum_bytes) = bytes.get(0x38..0x3a) {
                let phnum = u16::from_le_bytes([phnum_bytes[0], phnum_bytes[1]]);
                if phnum > 0 {
                    verify_android_elf64_16k_alignment(&bytes).map_err(|_| {
                        AndroidPackageError::ForbiddenContraband {
                            path: rel_path.clone(),
                            reason: "ELF64 PT_LOAD segment failed AArch64 16 KiB alignment check",
                        }
                    })?;
                }
            }
        }
        members.insert(
            rel_path.clone(),
            VerifiedAndroidMember {
                path: rel_path.clone(),
                size: entry.size,
                sha256: actual_sha256,
                bytes,
            },
        );
    }

    Ok(VerifiedAndroidBundle {
        format_version: manifest.format_version,
        package_id: manifest.package_id,
        app_version: manifest.app_version,
        version_code: manifest.version_code,
        application_id: manifest.application_id,
        r28_note: manifest.r28_note,
        manifest_sha256,
        manifest_bytes,
        total_bytes,
        members,
    })
}
