// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Deterministic stored `.apk` ZIP packager, strict `R28`/`M10` contraband verifier,
//! `aapt2`/`zipalign`/`apksigner` tool runner hooks, and `M19` save-backup-gated
//! `adb install -r` upgrade helper.
//!
//! ## Physical Device Gate (`M18`)
//! Authoring and fake-runner tests in this crate verify deterministic ZIP layout,
//! 4 KiB native library page alignment, `R28`/`M10` contraband rejection, secret/path
//! scrubbing, and `M19`/`R14` backup-before-upgrade ordering. Physical Android ARM64
//! device sideloading, `PackageInstaller` / `adb install -r` acceptance, and Vulkan
//! runtime launch remain gated on physical hardware (`M18`).

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

use oot_platform_support::android_driver_trial::verify_android_elf64_16k_alignment;
use oot_platform_support::linux_install::{validate_version, LinuxInstallError};
use oot_platform_support::no_game_data::{scan_bytes_for_game_data, ContrabandKind};
use serde::{Deserialize, Serialize};

use super::{
    check_contraband_filename, is_lower_hex_sha256, is_symlink_or_reparse,
    is_valid_android_application_id, redact_host_path, render_android_manifest_xml,
    resolve_android_layout, AndroidManifestEntry, AndroidPackageError, VerifiedAndroidMember,
    ANDROID_INSTALL_LIB_MEMBER, ANDROID_LAUNCHER_LIB_MEMBER, ANDROID_MANIFEST_XML_MEMBER,
    ANDROID_PACKAGE_FORMAT, ANDROID_R28_RENDERER_NOTE, ANDROID_SAVE_RELAY_LIB_MEMBER,
    DEFAULT_ANDROID_APPLICATION_ID, DEFAULT_ANDROID_MIN_SDK, DEFAULT_ANDROID_TARGET_SDK,
    DEFAULT_ANDROID_VERSION_CODE,
};
use crate::fs_util::{is_safe_relative_ascii_path, read_regular_bounded, write_atomic_regular};
use crate::{
    sha256_hex, EMBEDDED_NOTICE, MAX_ARCHIVE_BYTES, MAX_HELPER_BIN_BYTES, MAX_LAUNCHER_BYTES,
    MAX_MANIFEST_BYTES, MAX_NOTICE_BYTES, PACKAGE_FORMAT_VERSION,
};

/// Relative path of `classes.dex` inside an Android `.apk` archive.
pub const ANDROID_APK_DEX_MEMBER: &str = "classes.dex";

/// Relative path of the embedded `NOTICE.txt` inside an Android `.apk` archive.
pub const ANDROID_APK_NOTICE_MEMBER: &str = "assets/NOTICE.txt";

/// Relative path of the pinned package manifest inside an Android `.apk` archive.
pub const ANDROID_APK_MANIFEST_MEMBER: &str = "assets/package.manifest";

/// Canonical format identifier embedded in `assets/package.manifest` inside an `.apk`.
pub const ANDROID_APK_FORMAT_ID: &str = ANDROID_PACKAGE_FORMAT;

/// Page alignment boundary (16 KiB) required for stored `.so` entries when
/// `android:extractNativeLibs="false"` on Android 15+ (`targetSdk 35`).
pub const APK_NATIVE_LIB_ALIGNMENT: usize = 16384;

/// Maximum accepted byte size for `AndroidManifest.xml` inside an `.apk` (64 KiB).
const MAX_APK_MANIFEST_XML_BYTES: usize = 64 * 1024;

/// Maximum accepted byte size for `classes.dex` inside an `.apk` (32 MiB).
const MAX_APK_DEX_BYTES: usize = 32 * 1024 * 1024;

/// Maximum accepted byte size for a single `META-INF/` signature entry (256 KiB).
const MAX_APK_META_INF_ENTRY_BYTES: usize = 256 * 1024;

/// Maximum number of entries permitted inside an `.apk` archive.
const MAX_APK_ENTRIES: usize = 64;

/// Maximum number of `META-INF/` entries permitted inside an `.apk` archive.
const MAX_APK_META_INF_ENTRIES: usize = 16;

/// Maximum captured stdout/stderr bytes from an external APK tool invocation (64 KiB).
const MAX_APK_TOOL_OUTPUT_BYTES: usize = 64 * 1024;

/// Binary Android XML (`AXML`) 4-byte header magic (`RES_XML_TYPE` = 0x0003, header size = 0x0008).
const AXML_HEADER_MAGIC: [u8; 4] = [0x03, 0x00, 0x08, 0x00];

/// ZIP local file header signature (`PK\x03\x04`).
const ZIP_LFH_SIG: [u8; 4] = [0x50, 0x4b, 0x03, 0x04];

/// ZIP central directory header signature (`PK\x01\x02`).
const ZIP_CDH_SIG: [u8; 4] = [0x50, 0x4b, 0x01, 0x02];

/// ZIP end-of-central-directory signature (`PK\x05\x06`).
const ZIP_EOCD_SIG: [u8; 4] = [0x50, 0x4b, 0x05, 0x06];

/// Android `zipalign` padding extra field header ID (`0xD935`).
const ZIP_ALIGN_EXTRA_ID: u16 = 0xd935;

/// Required members inside every `.apk` archive (excluding optional `META-INF/`).
const REQUIRED_APK_MEMBERS: [&str; 5] = [
    ANDROID_MANIFEST_XML_MEMBER,
    ANDROID_APK_DEX_MEMBER,
    ANDROID_LAUNCHER_LIB_MEMBER,
    ANDROID_APK_NOTICE_MEMBER,
    ANDROID_APK_MANIFEST_MEMBER,
];

/// Optional non-`META-INF` members permitted inside an `.apk` archive.
const OPTIONAL_APK_MEMBERS: [&str; 2] = [ANDROID_INSTALL_LIB_MEMBER, ANDROID_SAVE_RELAY_LIB_MEMBER];

/// Forbidden lowercase file extensions for signing keys and keystores (`M10`).
const FORBIDDEN_SIGNING_KEY_EXTS: [&str; 9] = [
    "jks", "keystore", "bks", "p12", "pfx", "pk8", "pem", "key", "keys",
];

/// Environment variable used to pass the keystore password to `apksigner` without CLI exposure.
pub const APK_KEYSTORE_PASS_ENV: &str = "OOT_APK_KS_PASS";

/// Environment variable used to pass the optional key password to `apksigner` without CLI exposure.
pub const APK_KEY_PASS_ENV: &str = "OOT_APK_KEY_PASS";

/// Errors returned while building, verifying, signing, or upgrading an Android `.apk`.
///
/// All host paths and secrets are scrubbed per `M10`.
#[derive(Debug)]
pub enum AndroidApkError {
    /// Filesystem or process I/O error (path-free kind).
    Io(io::Error),
    /// Invalid application version label.
    InvalidVersion(LinuxInstallError),
    /// Wrapped Android package metadata/manifest error.
    Package(AndroidPackageError),
    /// An input payload was empty (`0` bytes).
    EmptyPayload(&'static str),
    /// An input or archive member exceeded its maximum byte limit.
    OversizedEntry {
        /// Relative archive member path.
        name: String,
        /// Maximum allowed byte size.
        limit: usize,
    },
    /// Archive exceeded `MAX_ARCHIVE_BYTES`.
    ArchiveTooLarge {
        /// Maximum allowed archive byte size.
        limit: usize,
    },
    /// Invalid ZIP container structure or unsupported ZIP feature.
    InvalidZip(&'static str),
    /// Path traversal or non-canonical archive path rejected.
    PathTraversal(String),
    /// Duplicate member name encountered in the `.apk` archive.
    DuplicateMember(String),
    /// Archive contained forbidden `R28` prebuilt binaries, ROMs/`.nup`, or `M10` signing keys.
    ForbiddenContraband {
        /// Relative archive path.
        path: String,
        /// Reason the entry was rejected.
        reason: &'static str,
    },
    /// Archive contained an unlisted member outside the strict `.apk` allowlist.
    UnexpectedMember(String),
    /// Archive was missing a required member.
    MissingRequiredMember(&'static str),
    /// `AndroidManifest.xml` failed text XML or binary AXML validation.
    InvalidAndroidManifest(&'static str),
    /// `assets/package.manifest` failed syntax or schema validation.
    InvalidManifest(&'static str),
    /// `assets/package.manifest` member set disagreed with archive contents.
    ManifestFileSetMismatch(String),
    /// A member's byte length disagreed with `assets/package.manifest`.
    SizeMismatch {
        /// Relative member path.
        name: String,
        /// Size recorded in `assets/package.manifest`.
        expected: u64,
        /// Actual byte size in the archive.
        actual: usize,
    },
    /// A member's SHA-256 digest disagreed with `assets/package.manifest`.
    DigestMismatch {
        /// Relative member path.
        name: String,
    },
    /// `assets/NOTICE.txt` differed from [`EMBEDDED_NOTICE`].
    NoticeMismatch,
    /// Native library `.so` entry was not 4 KiB page-aligned in the `.apk`.
    MisalignedNativeLib {
        /// Relative `.so` member path.
        name: String,
        /// Actual data offset inside the ZIP archive.
        offset: usize,
    },
    /// A symlink or Win32 reparse point was encountered (`M10`-redacted path).
    ForbiddenLinkOrReparse(String),
    /// Invalid output or input path (`M10`-redacted).
    InvalidPath(String),
    /// Invalid signing or upgrade request parameters.
    InvalidRequest(&'static str),
    /// External APK tool (`aapt2`, `zipalign`, `apksigner`, `adb`) failed (`M10`-scrubbed).
    ToolFailed {
        /// Which external tool failed.
        tool: ApkToolKind,
        /// Process exit code, if the process exited normally.
        exit_code: Option<i32>,
        /// Scrubbed diagnostic message (no secrets or host paths).
        detail: String,
    },
    /// Pre-upgrade `M19` verified save backup or save-root lock failed.
    SaveBackup(String),
    /// Post-upgrade `R14` backup retention pruning failed.
    Retention(String),
}

impl fmt::Display for AndroidApkError {
    /// Formats an `M10`-scrubbed, path-free and secret-free error message.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "Android APK I/O error: {}", e.kind()),
            Self::InvalidVersion(e) => write!(f, "invalid Android APK version: {e}"),
            Self::Package(e) => write!(f, "{e}"),
            Self::EmptyPayload(name) => write!(f, "Android APK payload `{name}` must not be empty"),
            Self::OversizedEntry { name, limit } => {
                write!(
                    f,
                    "Android APK entry `{name}` exceeds limit of {limit} bytes"
                )
            }
            Self::ArchiveTooLarge { limit } => {
                write!(f, "Android APK archive exceeds limit of {limit} bytes")
            }
            Self::InvalidZip(reason) => write!(f, "invalid Android APK ZIP structure: {reason}"),
            Self::PathTraversal(name) => {
                write!(f, "path traversal rejected in Android APK member `{name}`")
            }
            Self::DuplicateMember(name) => {
                write!(f, "duplicate Android APK member `{name}`")
            }
            Self::ForbiddenContraband { path, reason } => {
                write!(f, "forbidden Android APK contraband `{path}`: {reason}")
            }
            Self::UnexpectedMember(name) => {
                write!(f, "unlisted Android APK member `{name}`")
            }
            Self::MissingRequiredMember(name) => {
                write!(f, "missing required Android APK member `{name}`")
            }
            Self::InvalidAndroidManifest(reason) => {
                write!(f, "invalid AndroidManifest.xml in APK: {reason}")
            }
            Self::InvalidManifest(reason) => {
                write!(f, "invalid Android APK assets/package.manifest: {reason}")
            }
            Self::ManifestFileSetMismatch(detail) => {
                write!(
                    f,
                    "Android APK assets/package.manifest file set mismatch: {detail}"
                )
            }
            Self::SizeMismatch {
                name,
                expected,
                actual,
            } => write!(
                f,
                "size mismatch for `{name}`: manifest says {expected} bytes, APK holds {actual}"
            ),
            Self::DigestMismatch { name } => write!(f, "SHA-256 mismatch for `{name}`"),
            Self::NoticeMismatch => {
                f.write_str("Android APK assets/NOTICE.txt does not match embedded NOTICE")
            }
            Self::MisalignedNativeLib { name, offset } => write!(
                f,
                "Android APK native library `{name}` data offset {offset} is not {APK_NATIVE_LIB_ALIGNMENT}-byte aligned"
            ),
            Self::ForbiddenLinkOrReparse(p) => {
                write!(f, "refusing symlink or reparse point at {p}")
            }
            Self::InvalidPath(p) => write!(f, "invalid Android APK path {p}"),
            Self::InvalidRequest(reason) => write!(f, "invalid Android APK request: {reason}"),
            Self::ToolFailed {
                tool,
                exit_code,
                detail,
            } => match exit_code {
                Some(code) => write!(f, "{} failed (exit {code}): {detail}", tool.binary_name()),
                None => write!(f, "{} failed: {detail}", tool.binary_name()),
            },
            Self::SaveBackup(msg) => write!(f, "pre-upgrade M19 save backup failed: {msg}"),
            Self::Retention(msg) => write!(f, "post-upgrade R14 backup pruning failed: {msg}"),
        }
    }
}

impl std::error::Error for AndroidApkError {
    /// Returns the wrapped lower-level error when present.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::InvalidVersion(e) => Some(e),
            Self::Package(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for AndroidApkError {
    /// Wraps a standard I/O error into [`AndroidApkError::Io`].
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<LinuxInstallError> for AndroidApkError {
    /// Wraps a version validation error into [`AndroidApkError::InvalidVersion`].
    fn from(error: LinuxInstallError) -> Self {
        Self::InvalidVersion(error)
    }
}

impl From<AndroidPackageError> for AndroidApkError {
    /// Wraps an [`AndroidPackageError`] into [`AndroidApkError::Package`].
    fn from(error: AndroidPackageError) -> Self {
        Self::Package(error)
    }
}

/// Inputs required to build a deterministic unsigned stored Android `.apk` ZIP archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidApkInput {
    /// Validated application version name (`android:versionName`).
    pub version: String,
    /// Positive integer version code (`android:versionCode`).
    pub version_code: u32,
    /// Reverse-DNS Android `applicationId`.
    pub application_id: String,
    /// Android `minSdkVersion` (`>= 24`).
    pub min_sdk: u32,
    /// Android `targetSdkVersion` (`>= min_sdk`).
    pub target_sdk: u32,
    /// Optional pre-compiled binary AXML or custom `AndroidManifest.xml` bytes.
    /// When `None`, deterministic UTF-8 `AndroidManifest.xml` is rendered automatically.
    pub android_manifest_xml: Option<Vec<u8>>,
    /// Compiled Dalvik executable (`classes.dex`) bytes.
    pub classes_dex: Vec<u8>,
    /// Primary ARM64 launcher shared library (`lib/arm64-v8a/liboot_launcher.so`).
    pub launcher_lib: Vec<u8>,
    /// Optional ARM64 installer helper shared library (`lib/arm64-v8a/liboot_install.so`).
    pub install_lib: Option<Vec<u8>>,
    /// Optional ARM64 `save-relay` shared library (`lib/arm64-v8a/libsave_relay.so`).
    pub save_relay_lib: Option<Vec<u8>>,
    /// Optional `META-INF/` signature metadata entries (e.g. `META-INF/MANIFEST.MF`).
    pub meta_inf_entries: BTreeMap<String, Vec<u8>>,
}

impl AndroidApkInput {
    /// Creates APK inputs with default `applicationId`, SDK levels, and `versionCode`.
    pub fn new(version: impl Into<String>, classes_dex: Vec<u8>, launcher_lib: Vec<u8>) -> Self {
        Self {
            version: version.into(),
            version_code: DEFAULT_ANDROID_VERSION_CODE,
            application_id: DEFAULT_ANDROID_APPLICATION_ID.to_owned(),
            min_sdk: DEFAULT_ANDROID_MIN_SDK,
            target_sdk: DEFAULT_ANDROID_TARGET_SDK,
            android_manifest_xml: None,
            classes_dex,
            launcher_lib,
            install_lib: None,
            save_relay_lib: None,
            meta_inf_entries: BTreeMap::new(),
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

    /// Supplies custom UTF-8 or binary AXML `AndroidManifest.xml` bytes.
    pub fn with_android_manifest_xml(mut self, bytes: Vec<u8>) -> Self {
        self.android_manifest_xml = Some(bytes);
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

    /// Attaches an optional `META-INF/...` signature entry.
    pub fn with_meta_inf_entry(mut self, path: impl Into<String>, bytes: Vec<u8>) -> Self {
        self.meta_inf_entries.insert(path.into(), bytes);
        self
    }
}

/// Parsed and validated `assets/package.manifest` embedded inside an Android `.apk`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AndroidApkManifest {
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
    /// Provisional `R28` renderer note.
    pub r28_note: String,
    /// Sorted map of canonical relative member path to pinned size and SHA-256 digest.
    pub entries: BTreeMap<String, AndroidManifestEntry>,
}

impl AndroidApkManifest {
    /// Deterministically encodes the manifest as pretty UTF-8 JSON with a trailing LF.
    pub fn encode(&self) -> Result<Vec<u8>, AndroidApkError> {
        let mut bytes = serde_json::to_vec_pretty(self)
            .map_err(|_| AndroidApkError::InvalidManifest("failed to serialize manifest"))?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// Strictly parses and validates `assets/package.manifest` bytes.
    pub fn parse(bytes: &[u8]) -> Result<Self, AndroidApkError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(AndroidApkError::OversizedEntry {
                name: ANDROID_APK_MANIFEST_MEMBER.to_owned(),
                limit: MAX_MANIFEST_BYTES,
            });
        }
        let manifest: Self = serde_json::from_slice(bytes).map_err(|_| {
            AndroidApkError::InvalidManifest("assets/package.manifest is not valid JSON")
        })?;
        if manifest.format_version != PACKAGE_FORMAT_VERSION {
            return Err(AndroidApkError::InvalidManifest(
                "unsupported format_version",
            ));
        }
        if manifest.package_id != ANDROID_APK_FORMAT_ID {
            return Err(AndroidApkError::InvalidManifest("unexpected package_id"));
        }
        validate_version(&manifest.app_version)?;
        if manifest.version_code == 0 {
            return Err(AndroidApkError::InvalidManifest(
                "version_code must be >= 1",
            ));
        }
        if !is_valid_android_application_id(&manifest.application_id) {
            return Err(AndroidApkError::InvalidManifest(
                "invalid application_id in manifest",
            ));
        }
        if manifest.r28_note != ANDROID_R28_RENDERER_NOTE {
            return Err(AndroidApkError::InvalidManifest("unexpected r28_note"));
        }

        for (key, entry) in &manifest.entries {
            if key != &entry.path
                || key == ANDROID_APK_MANIFEST_MEMBER
                || !is_safe_relative_ascii_path(key)
            {
                return Err(AndroidApkError::InvalidManifest(
                    "invalid or self-referential manifest entry path",
                ));
            }
            if !is_allowed_apk_pinned_member(key) {
                return Err(AndroidApkError::InvalidManifest(
                    "manifest lists unpermitted Android APK member path",
                ));
            }
            let max_bytes = apk_member_limit(key).ok_or(AndroidApkError::InvalidManifest(
                "missing size rule for APK manifest member",
            ))?;
            if entry.size == 0 {
                return Err(AndroidApkError::InvalidManifest(
                    "manifest file size must be non-zero",
                ));
            }
            if entry.size > max_bytes as u64 {
                return Err(AndroidApkError::OversizedEntry {
                    name: key.clone(),
                    limit: max_bytes,
                });
            }
            if !is_lower_hex_sha256(&entry.sha256) {
                return Err(AndroidApkError::InvalidManifest(
                    "invalid lowercase hex sha256 digest",
                ));
            }
        }

        for req in [
            ANDROID_MANIFEST_XML_MEMBER,
            ANDROID_APK_DEX_MEMBER,
            ANDROID_LAUNCHER_LIB_MEMBER,
            ANDROID_APK_NOTICE_MEMBER,
        ] {
            if !manifest.entries.contains_key(req) {
                return Err(AndroidApkError::InvalidManifest(
                    "manifest missing required Android APK member entry",
                ));
            }
        }

        Ok(manifest)
    }
}

/// Verified, non-executed representation of an Android `.apk` ZIP archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedAndroidApk {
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
    /// Provisional `R28` renderer note.
    pub r28_note: String,
    /// Lowercase hex SHA-256 digest of `assets/package.manifest`.
    pub manifest_sha256: String,
    /// Exact raw bytes of `assets/package.manifest`.
    pub manifest_bytes: Vec<u8>,
    /// Lowercase hex SHA-256 digest of the entire `.apk` archive.
    pub apk_sha256: String,
    /// Total verified uncompressed payload bytes across all members.
    pub total_bytes: u64,
    /// `true` when one or more valid `META-INF/` signature metadata entries are present.
    pub has_meta_inf_signature: bool,
    /// Verified pinned members indexed by canonical relative path.
    pub members: BTreeMap<String, VerifiedAndroidMember>,
    /// Verified optional `META-INF/` signature entries indexed by canonical relative path.
    pub meta_inf_members: BTreeMap<String, VerifiedAndroidMember>,
}

impl VerifiedAndroidApk {
    /// Looks up a verified pinned APK member by its canonical `/`-separated path.
    pub fn member(&self, path: &str) -> Option<&VerifiedAndroidMember> {
        self.members.get(path)
    }
}

/// External Android SDK/platform tool invoked via [`ApkToolRunner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApkToolKind {
    /// Android Asset Packaging Tool 2 (`aapt2`).
    Aapt2,
    /// Android ZIP alignment tool (`zipalign`).
    Zipalign,
    /// Android APK Signature Scheme v2/v3 signer and verifier (`apksigner`).
    Apksigner,
    /// Android Debug Bridge (`adb`) for cable sideloading (`adb install -r`).
    Adb,
}

impl ApkToolKind {
    /// Returns the canonical base executable name for this tool.
    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::Aapt2 => "aapt2",
            Self::Zipalign => "zipalign",
            Self::Apksigner => "apksigner",
            Self::Adb => "adb",
        }
    }
}

/// One external tool invocation request passed to [`ApkToolRunner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApkToolRequest {
    /// Logical tool kind.
    pub tool: ApkToolKind,
    /// Executable path or command name to invoke.
    pub program: PathBuf,
    /// Command-line arguments (never containing keystore or key passwords).
    pub args: Vec<String>,
    /// Environment variable overrides (used for `OOT_APK_KS_PASS` / `OOT_APK_KEY_PASS`).
    pub env_overrides: BTreeMap<String, String>,
}

/// Captured bounded output from an external APK tool invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApkToolOutput {
    /// Process exit status code (`0` indicates success).
    pub exit_code: i32,
    /// Captured UTF-8 stdout (bounded).
    pub stdout: String,
    /// Captured UTF-8 stderr (bounded).
    pub stderr: String,
}

/// Injectable runner interface for `aapt2`, `zipalign`, `apksigner`, and `adb`.
///
/// Using a trait keeps unit and integration tests deterministic and hermetic without
/// requiring Android SDK build-tools or a physical Android device (`M18`).
pub trait ApkToolRunner {
    /// Executes `request` and returns its exit status and bounded stdout/stderr.
    fn run(&self, request: &ApkToolRequest) -> Result<ApkToolOutput, AndroidApkError>;
}

/// Production [`ApkToolRunner`] backed by [`std::process::Command`] with `env_clear()`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemApkToolRunner;

impl ApkToolRunner for SystemApkToolRunner {
    /// Spawns `request.program` with a cleared environment plus `request.env_overrides`.
    fn run(&self, request: &ApkToolRequest) -> Result<ApkToolOutput, AndroidApkError> {
        let mut cmd = Command::new(&request.program);
        cmd.env_clear();
        // Preserve minimal OS loader/runtime variables required by JDK/Android build-tools.
        for key in ["PATH", "JAVA_HOME", "SYSTEMROOT", "SystemRoot", "WINDIR"] {
            if let Some(val) = std::env::var_os(key) {
                cmd.env(key, val);
            }
        }
        for (k, v) in &request.env_overrides {
            cmd.env(k, v);
        }
        cmd.args(&request.args);

        let output = cmd.output().map_err(|err| AndroidApkError::ToolFailed {
            tool: request.tool,
            exit_code: None,
            detail: format!("failed to spawn process ({})", err.kind()),
        })?;
        let stdout_bytes = &output.stdout[..output.stdout.len().min(MAX_APK_TOOL_OUTPUT_BYTES)];
        let stderr_bytes = &output.stderr[..output.stderr.len().min(MAX_APK_TOOL_OUTPUT_BYTES)];
        Ok(ApkToolOutput {
            exit_code: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(stdout_bytes).into_owned(),
            stderr: String::from_utf8_lossy(stderr_bytes).into_owned(),
        })
    }
}

/// Request parameters for [`align_and_sign_android_apk`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidApkSignRequest {
    /// Path to the verified unsigned `.apk` input.
    pub unsigned_apk: PathBuf,
    /// Path where `zipalign` writes the 4 KiB-aligned intermediate `.apk`.
    pub aligned_apk: PathBuf,
    /// Path where `apksigner` writes the final signed `.apk`.
    pub signed_apk: PathBuf,
    /// Path to the owner's local signing keystore (never packaged into the `.apk`).
    pub keystore_path: PathBuf,
    /// Key alias inside `keystore_path`.
    pub key_alias: String,
    /// Keystore password (passed via environment variable and scrubbed from all diagnostics).
    pub keystore_password: String,
    /// Optional separate key password (passed via environment variable and scrubbed).
    pub key_password: Option<String>,
    /// Optional `aapt2` executable path for pre-sign manifest/badging verification.
    pub aapt2_bin: Option<PathBuf>,
    /// Path to `zipalign`.
    pub zipalign_bin: PathBuf,
    /// Path to `apksigner`.
    pub apksigner_bin: PathBuf,
    /// Minimum Android SDK level passed to `apksigner` (`>= 24`).
    pub min_sdk: u32,
}

/// Verification and signing summary returned by [`align_and_sign_android_apk`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidApkSignReport {
    /// SHA-256 digest of the verified unsigned `.apk` input.
    pub unsigned_apk_sha256: String,
    /// SHA-256 digest of the verified signed `.apk` output.
    pub signed_apk_sha256: String,
    /// Full verification result of the signed `.apk`.
    pub verified_apk: VerifiedAndroidApk,
    /// Whether optional `aapt2` inspection ran.
    pub aapt2_checked: bool,
    /// Whether `zipalign` completed successfully.
    pub zipalign_invoked: bool,
    /// Whether `apksigner verify` completed successfully.
    pub apksigner_verified: bool,
}

/// Request parameters for `M19` backup-gated [`upgrade_android_apk_with_verified_backup`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidApkUpgradeRequest {
    /// Path to the verified signed `.apk` to sideload via `adb install -r`.
    pub signed_apk: PathBuf,
    /// Android app-sandbox `<files_dir>` containing `oot-universal/saves` and `save-backups`.
    pub files_dir: PathBuf,
    /// Path to `adb`.
    pub adb_bin: PathBuf,
    /// Optional target Android device serial (`adb -s <serial> install -r ...`).
    pub device_serial: Option<String>,
    /// `R14` backup retention policy applied after a verified backup (default: keep 5).
    pub retention_policy: oot_saves::RetentionPolicy,
}

/// Outcome returned by [`upgrade_android_apk_with_verified_backup`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidApkUpgradeReport {
    /// Verification result of the installed `.apk`.
    pub verified_apk: VerifiedAndroidApk,
    /// Root directory of the `M19` verified pre-upgrade save backup.
    pub save_backup_root: PathBuf,
    /// Summary of `R14` backup retention pruning executed after the backup.
    pub retention_report: oot_saves::RetentionReport,
    /// `M10`-scrubbed `adb` stdout output.
    pub adb_stdout: String,
}

/// Computes standard IEEE 802.3 CRC-32 for ZIP headers without external crate dependencies.
fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

/// Returns the maximum permitted byte size for a pinned APK member path.
fn apk_member_limit(path: &str) -> Option<usize> {
    match path {
        ANDROID_APK_MANIFEST_MEMBER => Some(MAX_MANIFEST_BYTES),
        ANDROID_MANIFEST_XML_MEMBER => Some(MAX_APK_MANIFEST_XML_BYTES),
        ANDROID_APK_DEX_MEMBER => Some(MAX_APK_DEX_BYTES),
        ANDROID_APK_NOTICE_MEMBER => Some(MAX_NOTICE_BYTES),
        ANDROID_LAUNCHER_LIB_MEMBER => Some(MAX_LAUNCHER_BYTES),
        ANDROID_INSTALL_LIB_MEMBER | ANDROID_SAVE_RELAY_LIB_MEMBER => Some(MAX_HELPER_BIN_BYTES),
        _ => None,
    }
}

/// Returns `true` when `path` is an allowed pinned non-manifest, non-`META-INF` APK member.
fn is_allowed_apk_pinned_member(path: &str) -> bool {
    (REQUIRED_APK_MEMBERS.contains(&path) && path != ANDROID_APK_MANIFEST_MEMBER)
        || OPTIONAL_APK_MEMBERS.contains(&path)
}

/// Returns `true` when `path` is a safe `META-INF/<filename>` signature metadata path.
fn is_valid_meta_inf_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("META-INF/") else {
        return false;
    };
    !rest.is_empty()
        && !rest.contains('/')
        && is_safe_relative_ascii_path(path)
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// Enforces `R28` prebuilt binary/ROM contraband rules and `M10` signing-key prohibition.
fn check_apk_contraband(rel_path: &str) -> Result<(), AndroidApkError> {
    let file_name = rel_path.rsplit('/').next().unwrap_or(rel_path);
    check_contraband_filename(rel_path, file_name).map_err(|err| match err {
        AndroidPackageError::ForbiddenContraband { path, reason } => {
            AndroidApkError::ForbiddenContraband { path, reason }
        }
        other => AndroidApkError::Package(other),
    })?;

    let lower = file_name.to_ascii_lowercase();
    if let Some((_, ext)) = lower.rsplit_once('.') {
        if FORBIDDEN_SIGNING_KEY_EXTS.contains(&ext) {
            return Err(AndroidApkError::ForbiddenContraband {
                path: rel_path.to_owned(),
                reason: "signing key or keystore file forbidden inside APK (M10)",
            });
        }
    }
    if lower.ends_with(".so")
        && rel_path != ANDROID_LAUNCHER_LIB_MEMBER
        && rel_path != ANDROID_INSTALL_LIB_MEMBER
        && rel_path != ANDROID_SAVE_RELAY_LIB_MEMBER
        && (lower.contains("relink") || lower.contains("game") || lower.contains("renderer"))
    {
        return Err(AndroidApkError::ForbiddenContraband {
            path: rel_path.to_owned(),
            reason: "prebuilt game/renderer shared library forbidden (R28)",
        });
    }
    Ok(())
}

/// Validates that a payload slice is non-empty and within `limit`.
fn check_apk_payload_bounds(
    label: &'static str,
    member_name: &str,
    bytes: &[u8],
    limit: usize,
) -> Result<(), AndroidApkError> {
    if bytes.is_empty() {
        return Err(AndroidApkError::EmptyPayload(label));
    }
    if bytes.len() > limit {
        return Err(AndroidApkError::OversizedEntry {
            name: member_name.to_owned(),
            limit,
        });
    }
    Ok(())
}

/// Validates `AndroidManifest.xml` bytes as either binary AXML or UTF-8 XML matching `manifest`.
fn validate_apk_android_manifest(
    bytes: &[u8],
    manifest: &AndroidApkManifest,
) -> Result<(), AndroidApkError> {
    if bytes.is_empty() {
        return Err(AndroidApkError::InvalidAndroidManifest(
            "AndroidManifest.xml is empty",
        ));
    }
    if bytes.len() >= 8 && bytes[..4] == AXML_HEADER_MAGIC {
        let declared_size = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
        if declared_size < 8 || declared_size > bytes.len() {
            return Err(AndroidApkError::InvalidAndroidManifest(
                "binary AXML header size is invalid",
            ));
        }
        return Ok(());
    }
    let text = std::str::from_utf8(bytes).map_err(|_| {
        AndroidApkError::InvalidAndroidManifest(
            "AndroidManifest.xml must be valid UTF-8 XML or binary AXML",
        )
    })?;
    if !text.contains("<manifest") || !text.contains("</manifest>") {
        return Err(AndroidApkError::InvalidAndroidManifest(
            "AndroidManifest.xml missing <manifest> root element",
        ));
    }
    let expected_pkg = format!(r#"package="{}""#, manifest.application_id);
    if !text.contains(&expected_pkg) {
        return Err(AndroidApkError::InvalidAndroidManifest(
            "AndroidManifest.xml package attribute does not match manifest application_id",
        ));
    }
    let expected_ver = format!(r#"android:versionName="{}""#, manifest.app_version);
    if !text.contains(&expected_ver) {
        return Err(AndroidApkError::InvalidAndroidManifest(
            "AndroidManifest.xml versionName does not match manifest app_version",
        ));
    }
    let expected_code = format!(r#"android:versionCode="{}""#, manifest.version_code);
    if !text.contains(&expected_code) {
        return Err(AndroidApkError::InvalidAndroidManifest(
            "AndroidManifest.xml versionCode does not match manifest version_code",
        ));
    }
    Ok(())
}

/// Computes the ZIP extra-field padding bytes needed so a stored `.so` payload begins
/// on a 16 KiB boundary (`APK_NATIVE_LIB_ALIGNMENT`).
fn compute_alignment_extra(current_offset: usize, name_len: usize, align: usize) -> Vec<u8> {
    let base_data_offset = current_offset + 30 + name_len;
    let rem = base_data_offset % align;
    if rem == 0 {
        return Vec::new();
    }
    let mut pad_total = align - rem;
    // Extra field header is 4 bytes (2-byte ID + 2-byte payload length).
    if pad_total < 4 {
        pad_total += align;
    }
    let payload_len = pad_total - 4;
    let mut extra = Vec::with_capacity(pad_total);
    extra.extend_from_slice(&ZIP_ALIGN_EXTRA_ID.to_le_bytes());
    extra.extend_from_slice(&(payload_len as u16).to_le_bytes());
    extra.resize(pad_total, 0u8);
    extra
}

/// Encodes a deterministic stored (method 0) ZIP archive from sorted `(path, bytes)` entries,
/// aligning `lib/arm64-v8a/*.so` payloads to 16 KiB boundaries.
fn encode_deterministic_stored_zip(
    entries: &BTreeMap<String, Vec<u8>>,
) -> Result<Vec<u8>, AndroidApkError> {
    if entries.len() > MAX_APK_ENTRIES {
        return Err(AndroidApkError::InvalidZip("APK entry count exceeds limit"));
    }

    struct CdRecord<'a> {
        name: &'a [u8],
        crc32: u32,
        size: u32,
        local_header_offset: u32,
    }

    let mut out = Vec::new();
    let mut cd_records = Vec::with_capacity(entries.len());

    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| AndroidApkError::InvalidZip("member name too long for ZIP"))?;
        let data_len = u32::try_from(data.len())
            .map_err(|_| AndroidApkError::InvalidZip("member payload too large for ZIP32"))?;
        let lfh_offset = u32::try_from(out.len())
            .map_err(|_| AndroidApkError::InvalidZip("archive offset exceeds ZIP32 limit"))?;
        let extra = if name.starts_with("lib/") && name.ends_with(".so") {
            compute_alignment_extra(out.len(), name_bytes.len(), APK_NATIVE_LIB_ALIGNMENT)
        } else {
            Vec::new()
        };
        let extra_len = u16::try_from(extra.len())
            .map_err(|_| AndroidApkError::InvalidZip("alignment extra field exceeds u16"))?;
        let crc = crc32_ieee(data);

        // Local file header (30 bytes + name + extra).
        out.extend_from_slice(&ZIP_LFH_SIG);
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed (2.0)
        out.extend_from_slice(&0u16.to_le_bytes()); // general purpose bit flag
        out.extend_from_slice(&0u16.to_le_bytes()); // compression method: 0 (stored)
        out.extend_from_slice(&0u16.to_le_bytes()); // fixed DOS mod time (00:00:00)
        out.extend_from_slice(&0x0021u16.to_le_bytes()); // fixed DOS mod date (1980-01-01)
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&data_len.to_le_bytes()); // compressed size
        out.extend_from_slice(&data_len.to_le_bytes()); // uncompressed size
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&extra_len.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(&extra);
        out.extend_from_slice(data);

        if out.len() > MAX_ARCHIVE_BYTES {
            return Err(AndroidApkError::ArchiveTooLarge {
                limit: MAX_ARCHIVE_BYTES,
            });
        }

        cd_records.push(CdRecord {
            name: name_bytes,
            crc32: crc,
            size: data_len,
            local_header_offset: lfh_offset,
        });
    }

    let cd_offset = u32::try_from(out.len())
        .map_err(|_| AndroidApkError::InvalidZip("central directory offset exceeds ZIP32"))?;

    for rec in &cd_records {
        let name_len = rec.name.len() as u16;
        out.extend_from_slice(&ZIP_CDH_SIG);
        out.extend_from_slice(&20u16.to_le_bytes()); // version made by
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // compression method: stored
        out.extend_from_slice(&0u16.to_le_bytes()); // fixed DOS time
        out.extend_from_slice(&0x0021u16.to_le_bytes()); // fixed DOS date
        out.extend_from_slice(&rec.crc32.to_le_bytes());
        out.extend_from_slice(&rec.size.to_le_bytes());
        out.extend_from_slice(&rec.size.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out.extend_from_slice(&0u16.to_le_bytes()); // disk number
        out.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        out.extend_from_slice(&0u32.to_le_bytes()); // external attrs (regular file)
        out.extend_from_slice(&rec.local_header_offset.to_le_bytes());
        out.extend_from_slice(rec.name);
    }

    let cd_size = u32::try_from(out.len() - cd_offset as usize)
        .map_err(|_| AndroidApkError::InvalidZip("central directory size exceeds ZIP32"))?;
    let entry_count = u16::try_from(cd_records.len())
        .map_err(|_| AndroidApkError::InvalidZip("entry count exceeds u16"))?;

    // End of Central Directory record (22 bytes).
    out.extend_from_slice(&ZIP_EOCD_SIG);
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&entry_count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len

    if out.len() > MAX_ARCHIVE_BYTES {
        return Err(AndroidApkError::ArchiveTooLarge {
            limit: MAX_ARCHIVE_BYTES,
        });
    }
    Ok(out)
}

/// One decoded stored ZIP entry with its payload data offset.
struct DecodedZipEntry {
    name: String,
    data_offset: usize,
    data: Vec<u8>,
}

/// Reads a little-endian `u16` from `buf` at `offset`.
fn read_u16_le(buf: &[u8], offset: usize) -> Result<u16, AndroidApkError> {
    let slice = buf
        .get(offset..offset + 2)
        .ok_or(AndroidApkError::InvalidZip("truncated ZIP header"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

/// Reads a little-endian `u32` from `buf` at `offset`.
fn read_u32_le(buf: &[u8], offset: usize) -> Result<u32, AndroidApkError> {
    let slice = buf
        .get(offset..offset + 4)
        .ok_or(AndroidApkError::InvalidZip("truncated ZIP header"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Strictly parses a stored ZIP archive from `data`, validating central directory,
/// local headers, CRC-32, and absence of symlinks or compression mismatches.
fn decode_stored_zip(data: &[u8]) -> Result<Vec<DecodedZipEntry>, AndroidApkError> {
    if data.len() > MAX_ARCHIVE_BYTES {
        return Err(AndroidApkError::ArchiveTooLarge {
            limit: MAX_ARCHIVE_BYTES,
        });
    }
    if data.len() < 22 {
        return Err(AndroidApkError::InvalidZip("archive smaller than EOCD"));
    }

    // Locate EOCD scanning backwards within the maximum ZIP comment window (64 KiB + 22).
    let min_eocd_pos = data.len().saturating_sub(22 + 65_535);
    let mut eocd_pos = None;
    for pos in (min_eocd_pos..=data.len() - 22).rev() {
        if data[pos..pos + 4] == ZIP_EOCD_SIG {
            let comment_len = read_u16_le(data, pos + 20)? as usize;
            if pos + 22 + comment_len == data.len() {
                eocd_pos = Some(pos);
                break;
            }
        }
    }
    let eocd_pos = eocd_pos.ok_or(AndroidApkError::InvalidZip(
        "missing End of Central Directory record",
    ))?;

    let disk_num = read_u16_le(data, eocd_pos + 4)?;
    let cd_disk = read_u16_le(data, eocd_pos + 6)?;
    if disk_num != 0 || cd_disk != 0 {
        return Err(AndroidApkError::InvalidZip(
            "multi-disk ZIP archives are not supported",
        ));
    }
    let disk_entries = read_u16_le(data, eocd_pos + 8)? as usize;
    let total_entries = read_u16_le(data, eocd_pos + 10)? as usize;
    if disk_entries != total_entries || total_entries == 0 {
        return Err(AndroidApkError::InvalidZip(
            "empty or mismatched central directory entry count",
        ));
    }
    if total_entries > MAX_APK_ENTRIES {
        return Err(AndroidApkError::InvalidZip(
            "APK archive exceeds maximum entry count",
        ));
    }
    let cd_size = read_u32_le(data, eocd_pos + 12)? as usize;
    let cd_offset = read_u32_le(data, eocd_pos + 16)? as usize;
    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or(AndroidApkError::InvalidZip("central directory overflow"))?;
    if cd_end > eocd_pos {
        return Err(AndroidApkError::InvalidZip(
            "central directory extends past EOCD",
        ));
    }

    let mut entries = Vec::with_capacity(total_entries);
    let mut cursor = cd_offset;
    for _ in 0..total_entries {
        if cursor + 46 > cd_end || data[cursor..cursor + 4] != ZIP_CDH_SIG {
            return Err(AndroidApkError::InvalidZip(
                "invalid central directory header",
            ));
        }
        let flags = read_u16_le(data, cursor + 8)?;
        let method = read_u16_le(data, cursor + 10)?;
        if flags & 0x0001 != 0 {
            return Err(AndroidApkError::InvalidZip(
                "encrypted ZIP entries are forbidden",
            ));
        }
        if method != 0 {
            return Err(AndroidApkError::InvalidZip(
                "only uncompressed stored (method 0) APK entries are supported",
            ));
        }
        let cd_crc = read_u32_le(data, cursor + 16)?;
        let comp_size = read_u32_le(data, cursor + 20)? as usize;
        let uncomp_size = read_u32_le(data, cursor + 24)? as usize;
        if comp_size != uncomp_size {
            return Err(AndroidApkError::InvalidZip(
                "stored entry compressed and uncompressed sizes disagree",
            ));
        }
        let name_len = read_u16_le(data, cursor + 28)? as usize;
        let extra_len = read_u16_le(data, cursor + 30)? as usize;
        let comment_len = read_u16_le(data, cursor + 32)? as usize;
        let external_attrs = read_u32_le(data, cursor + 38)?;
        let unix_mode = (external_attrs >> 16) & 0o170_000;
        if unix_mode == 0o120_000 {
            return Err(AndroidApkError::InvalidZip(
                "symbolic links inside APK are forbidden",
            ));
        }
        let lfh_offset = read_u32_le(data, cursor + 42)? as usize;

        let name_start = cursor
            .checked_add(46)
            .ok_or(AndroidApkError::InvalidZip("central directory overflow"))?;
        let name_end = name_start
            .checked_add(name_len)
            .ok_or(AndroidApkError::InvalidZip("central directory overflow"))?;
        let next_cursor = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .ok_or(AndroidApkError::InvalidZip("central directory overflow"))?;
        if next_cursor > cd_end {
            return Err(AndroidApkError::InvalidZip(
                "truncated central directory entry",
            ));
        }
        let name = std::str::from_utf8(&data[name_start..name_end])
            .map_err(|_| AndroidApkError::InvalidZip("non-UTF-8 ZIP member name"))?
            .to_owned();
        cursor = next_cursor;

        // Validate matching local file header.
        let lfh_hdr_end = lfh_offset
            .checked_add(30)
            .ok_or(AndroidApkError::InvalidZip("local file header overflow"))?;
        if lfh_hdr_end > cd_offset || data[lfh_offset..lfh_offset + 4] != ZIP_LFH_SIG {
            return Err(AndroidApkError::InvalidZip("invalid local file header"));
        }
        let lfh_flags = read_u16_le(data, lfh_offset + 6)?;
        if lfh_flags & 0x0001 != 0 {
            return Err(AndroidApkError::InvalidZip(
                "encrypted ZIP entries are forbidden",
            ));
        }
        let lfh_method = read_u16_le(data, lfh_offset + 8)?;
        if lfh_method != 0 {
            return Err(AndroidApkError::InvalidZip(
                "local file header compression method must be stored (0)",
            ));
        }
        let lfh_name_len = read_u16_le(data, lfh_offset + 26)? as usize;
        let lfh_extra_len = read_u16_le(data, lfh_offset + 28)? as usize;
        let lfh_name_start = lfh_hdr_end;
        let lfh_name_end = lfh_name_start
            .checked_add(lfh_name_len)
            .ok_or(AndroidApkError::InvalidZip("local file header overflow"))?;
        let data_offset = lfh_name_end
            .checked_add(lfh_extra_len)
            .ok_or(AndroidApkError::InvalidZip("local file header overflow"))?;
        let data_end = data_offset
            .checked_add(uncomp_size)
            .ok_or(AndroidApkError::InvalidZip("entry payload size overflow"))?;
        if data_end > cd_offset {
            return Err(AndroidApkError::InvalidZip(
                "entry payload extends into central directory",
            ));
        }
        if &data[lfh_name_start..lfh_name_end] != name.as_bytes() {
            return Err(AndroidApkError::InvalidZip(
                "local file header name disagrees with central directory",
            ));
        }
        let payload = &data[data_offset..data_end];
        if crc32_ieee(payload) != cd_crc {
            return Err(AndroidApkError::InvalidZip("ZIP entry CRC-32 mismatch"));
        }

        entries.push(DecodedZipEntry {
            name,
            data_offset,
            data: payload.to_vec(),
        });
    }
    if cursor != cd_end {
        return Err(AndroidApkError::InvalidZip(
            "trailing bytes inside central directory",
        ));
    }

    Ok(entries)
}

/// Builds deterministic unsigned stored `.apk` ZIP bytes from `input`.
///
/// Native `.so` entries under `lib/arm64-v8a/` are 4 KiB page-aligned for
/// `android:extractNativeLibs="false"`, and all `R28`/`M10` contraband rules are enforced.
pub fn build_unsigned_android_apk_bytes(
    input: &AndroidApkInput,
) -> Result<Vec<u8>, AndroidApkError> {
    validate_version(&input.version)?;
    check_apk_payload_bounds(
        ANDROID_APK_DEX_MEMBER,
        ANDROID_APK_DEX_MEMBER,
        &input.classes_dex,
        MAX_APK_DEX_BYTES,
    )?;
    check_apk_payload_bounds(
        ANDROID_LAUNCHER_LIB_MEMBER,
        ANDROID_LAUNCHER_LIB_MEMBER,
        &input.launcher_lib,
        MAX_LAUNCHER_BYTES,
    )?;
    if let Some(inst) = &input.install_lib {
        check_apk_payload_bounds(
            ANDROID_INSTALL_LIB_MEMBER,
            ANDROID_INSTALL_LIB_MEMBER,
            inst,
            MAX_HELPER_BIN_BYTES,
        )?;
    }
    if let Some(relay) = &input.save_relay_lib {
        check_apk_payload_bounds(
            ANDROID_SAVE_RELAY_LIB_MEMBER,
            ANDROID_SAVE_RELAY_LIB_MEMBER,
            relay,
            MAX_HELPER_BIN_BYTES,
        )?;
    }
    check_apk_payload_bounds(
        ANDROID_APK_NOTICE_MEMBER,
        ANDROID_APK_NOTICE_MEMBER,
        EMBEDDED_NOTICE.as_bytes(),
        MAX_NOTICE_BYTES,
    )?;

    let manifest_xml = match &input.android_manifest_xml {
        Some(custom) => {
            check_apk_payload_bounds(
                ANDROID_MANIFEST_XML_MEMBER,
                ANDROID_MANIFEST_XML_MEMBER,
                custom,
                MAX_APK_MANIFEST_XML_BYTES,
            )?;
            custom.clone()
        }
        None => render_android_manifest_xml(
            &input.application_id,
            &input.version,
            input.version_code,
            input.min_sdk,
            input.target_sdk,
        )?,
    };

    if input.meta_inf_entries.len() > MAX_APK_META_INF_ENTRIES {
        return Err(AndroidApkError::InvalidRequest(
            "too many META-INF entries in APK input",
        ));
    }
    for (path, bytes) in &input.meta_inf_entries {
        if !is_valid_meta_inf_path(path) {
            return Err(AndroidApkError::UnexpectedMember(path.clone()));
        }
        check_apk_contraband(path)?;
        check_apk_payload_bounds("META-INF entry", path, bytes, MAX_APK_META_INF_ENTRY_BYTES)?;
    }

    let mut pinned: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    pinned.insert(ANDROID_MANIFEST_XML_MEMBER.to_owned(), manifest_xml);
    pinned.insert(ANDROID_APK_DEX_MEMBER.to_owned(), input.classes_dex.clone());
    pinned.insert(
        ANDROID_LAUNCHER_LIB_MEMBER.to_owned(),
        input.launcher_lib.clone(),
    );
    if let Some(inst) = &input.install_lib {
        pinned.insert(ANDROID_INSTALL_LIB_MEMBER.to_owned(), inst.clone());
    }
    if let Some(relay) = &input.save_relay_lib {
        pinned.insert(ANDROID_SAVE_RELAY_LIB_MEMBER.to_owned(), relay.clone());
    }
    pinned.insert(
        ANDROID_APK_NOTICE_MEMBER.to_owned(),
        EMBEDDED_NOTICE.as_bytes().to_vec(),
    );

    let mut manifest_entries = BTreeMap::new();
    for (rel_path, bytes) in &pinned {
        manifest_entries.insert(
            rel_path.clone(),
            AndroidManifestEntry {
                path: rel_path.clone(),
                size: bytes.len() as u64,
                sha256: sha256_hex(bytes),
            },
        );
    }

    let manifest = AndroidApkManifest {
        format_version: PACKAGE_FORMAT_VERSION,
        package_id: ANDROID_APK_FORMAT_ID.to_owned(),
        app_version: input.version.clone(),
        version_code: input.version_code,
        application_id: input.application_id.clone(),
        r28_note: ANDROID_R28_RENDERER_NOTE.to_owned(),
        entries: manifest_entries,
    };
    validate_apk_android_manifest(
        pinned
            .get(ANDROID_MANIFEST_XML_MEMBER)
            .map(Vec::as_slice)
            .unwrap_or(&[]),
        &manifest,
    )?;

    let manifest_bytes = manifest.encode()?;
    if manifest_bytes.len() > MAX_MANIFEST_BYTES {
        return Err(AndroidApkError::OversizedEntry {
            name: ANDROID_APK_MANIFEST_MEMBER.to_owned(),
            limit: MAX_MANIFEST_BYTES,
        });
    }

    let mut all_entries = pinned;
    all_entries.insert(ANDROID_APK_MANIFEST_MEMBER.to_owned(), manifest_bytes);
    for (path, bytes) in &input.meta_inf_entries {
        all_entries.insert(path.clone(), bytes.clone());
    }

    encode_deterministic_stored_zip(&all_entries)
}

/// Validates that `path` is non-empty, contains no `..` traversal, and is not a symlink/reparse point.
fn validate_apk_file_path(
    path: &Path,
    label: &str,
    must_exist_regular: bool,
) -> Result<(), AndroidApkError> {
    if path.as_os_str().is_empty() || path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(AndroidApkError::InvalidPath(redact_host_path(
            path, None, label,
        )));
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        match fs::symlink_metadata(parent) {
            Ok(meta) if is_symlink_or_reparse(&meta) => {
                return Err(AndroidApkError::ForbiddenLinkOrReparse(redact_host_path(
                    parent, None, label,
                )));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(AndroidApkError::InvalidPath(redact_host_path(
                    parent, None, label,
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound && !must_exist_regular => {}
            Err(e) => return Err(e.into()),
        }
    }
    match fs::symlink_metadata(path) {
        Ok(meta) if is_symlink_or_reparse(&meta) => Err(AndroidApkError::ForbiddenLinkOrReparse(
            redact_host_path(path, None, label),
        )),
        Ok(meta) if !meta.is_file() => Err(AndroidApkError::InvalidPath(redact_host_path(
            path, None, label,
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound && !must_exist_regular => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Builds and atomically writes a deterministic unsigned `.apk` file to `output`, then
/// strictly verifies it.
pub fn write_unsigned_android_apk_file(
    input: &AndroidApkInput,
    output: &Path,
) -> Result<VerifiedAndroidApk, AndroidApkError> {
    validate_apk_file_path(output, "apk", false)?;
    let bytes = build_unsigned_android_apk_bytes(input)?;
    if let Some(parent) = output.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    write_atomic_regular(output, &bytes, 0o644)?;
    verify_android_apk_file(output)
}

/// Strictly verifies an in-memory Android `.apk` archive against the strict allowlist,
/// `R28`/`M10` contraband blocklist, 4 KiB native library alignment, `assets/package.manifest`,
/// `assets/NOTICE.txt`, and `AndroidManifest.xml`.
pub fn verify_android_apk_bytes(data: &[u8]) -> Result<VerifiedAndroidApk, AndroidApkError> {
    let entries = decode_stored_zip(data)?;
    let mut seen_names = BTreeSet::new();
    let mut raw_map: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut meta_inf_raw: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut total_bytes = 0u64;

    for entry in entries {
        if !is_safe_relative_ascii_path(&entry.name) {
            return Err(AndroidApkError::PathTraversal(entry.name));
        }
        if !seen_names.insert(entry.name.clone()) {
            return Err(AndroidApkError::DuplicateMember(entry.name));
        }
        check_apk_contraband(&entry.name)?;

        if entry.name.starts_with("META-INF/") {
            if !is_valid_meta_inf_path(&entry.name) {
                return Err(AndroidApkError::UnexpectedMember(entry.name));
            }
            if meta_inf_raw.len() >= MAX_APK_META_INF_ENTRIES {
                return Err(AndroidApkError::InvalidZip(
                    "too many META-INF entries in APK",
                ));
            }
            check_apk_payload_bounds(
                "META-INF entry",
                &entry.name,
                &entry.data,
                MAX_APK_META_INF_ENTRY_BYTES,
            )?;
            total_bytes = total_bytes.saturating_add(entry.data.len() as u64);
            meta_inf_raw.insert(entry.name, entry.data);
            continue;
        }

        if !REQUIRED_APK_MEMBERS.contains(&entry.name.as_str())
            && !OPTIONAL_APK_MEMBERS.contains(&entry.name.as_str())
        {
            return Err(AndroidApkError::UnexpectedMember(entry.name));
        }
        if entry.name.starts_with("lib/")
            && entry.name.ends_with(".so")
            && entry.data_offset % APK_NATIVE_LIB_ALIGNMENT != 0
        {
            return Err(AndroidApkError::MisalignedNativeLib {
                name: entry.name,
                offset: entry.data_offset,
            });
        }
        let limit = apk_member_limit(&entry.name)
            .ok_or(AndroidApkError::InvalidManifest("missing member size rule"))?;
        check_apk_payload_bounds("APK member", &entry.name, &entry.data, limit)?;
        total_bytes = total_bytes.saturating_add(entry.data.len() as u64);
        raw_map.insert(entry.name, entry.data);
    }

    for req in REQUIRED_APK_MEMBERS {
        if !raw_map.contains_key(req) {
            return Err(AndroidApkError::MissingRequiredMember(req));
        }
    }

    let manifest_bytes = raw_map.remove(ANDROID_APK_MANIFEST_MEMBER).ok_or(
        AndroidApkError::MissingRequiredMember(ANDROID_APK_MANIFEST_MEMBER),
    )?;
    let manifest_sha256 = sha256_hex(&manifest_bytes);
    let manifest = AndroidApkManifest::parse(&manifest_bytes)?;

    let archive_set: BTreeSet<String> = raw_map.keys().cloned().collect();
    let manifest_set: BTreeSet<String> = manifest.entries.keys().cloned().collect();
    if archive_set != manifest_set {
        let extra: Vec<&str> = archive_set
            .difference(&manifest_set)
            .map(String::as_str)
            .collect();
        let missing: Vec<&str> = manifest_set
            .difference(&archive_set)
            .map(String::as_str)
            .collect();
        return Err(AndroidApkError::ManifestFileSetMismatch(format!(
            "unlisted_in_manifest=[{}], missing_in_apk=[{}]",
            extra.join(", "),
            missing.join(", ")
        )));
    }

    let mut members = BTreeMap::new();
    for (rel_path, entry) in &manifest.entries {
        let bytes = raw_map
            .remove(rel_path)
            .ok_or(AndroidApkError::InvalidManifest(
                "missing APK member during verification",
            ))?;
        if bytes.len() as u64 != entry.size {
            return Err(AndroidApkError::SizeMismatch {
                name: rel_path.clone(),
                expected: entry.size,
                actual: bytes.len(),
            });
        }
        let actual_sha256 = sha256_hex(&bytes);
        if actual_sha256 != entry.sha256 {
            return Err(AndroidApkError::DigestMismatch {
                name: rel_path.clone(),
            });
        }
        if rel_path == ANDROID_APK_NOTICE_MEMBER && bytes.as_slice() != EMBEDDED_NOTICE.as_bytes() {
            return Err(AndroidApkError::NoticeMismatch);
        }
        if rel_path == ANDROID_MANIFEST_XML_MEMBER {
            validate_apk_android_manifest(&bytes, &manifest)?;
        }
        if let Some(kind) = scan_bytes_for_game_data(&bytes) {
            let rule = match kind {
                ContrabandKind::ForbiddenFilename(r)
                | ContrabandKind::ForbiddenExtension(r)
                | ContrabandKind::ForbiddenMagic(r) => r,
            };
            return Err(AndroidApkError::ForbiddenContraband {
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
                        AndroidApkError::ForbiddenContraband {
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

    let mut meta_inf_members = BTreeMap::new();
    for (rel_path, bytes) in meta_inf_raw {
        let size = bytes.len() as u64;
        let digest = sha256_hex(&bytes);
        meta_inf_members.insert(
            rel_path.clone(),
            VerifiedAndroidMember {
                path: rel_path,
                size,
                sha256: digest,
                bytes,
            },
        );
    }

    Ok(VerifiedAndroidApk {
        format_version: manifest.format_version,
        package_id: manifest.package_id,
        app_version: manifest.app_version,
        version_code: manifest.version_code,
        application_id: manifest.application_id,
        r28_note: manifest.r28_note,
        manifest_sha256,
        manifest_bytes,
        apk_sha256: sha256_hex(data),
        total_bytes,
        has_meta_inf_signature: !meta_inf_members.is_empty(),
        members,
        meta_inf_members,
    })
}

/// Strictly verifies an on-disk Android `.apk` archive without following symlinks or reparse points.
pub fn verify_android_apk_file(path: &Path) -> Result<VerifiedAndroidApk, AndroidApkError> {
    validate_apk_file_path(path, "apk", true)?;
    let bytes = read_regular_bounded(path, MAX_ARCHIVE_BYTES)?;
    verify_android_apk_bytes(&bytes)
}

/// Scrubs keystore/key secrets and host filesystem paths from external tool diagnostics (`M10`).
pub fn scrub_apk_tool_diagnostics(raw: &str, secrets: &[&str], host_paths: &[&Path]) -> String {
    let mut scrubbed = raw.trim().to_owned();
    for secret in secrets {
        if !secret.is_empty() {
            scrubbed = scrubbed.replace(secret, "<redacted-secret>");
        }
    }
    for path in host_paths {
        let rendered = path.to_string_lossy();
        if !rendered.is_empty() {
            scrubbed = scrubbed.replace(rendered.as_ref(), "<redacted-path>");
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let parent_str = parent.to_string_lossy();
            if parent_str.len() > 1 {
                scrubbed = scrubbed.replace(parent_str.as_ref(), "<redacted-path>");
            }
        }
    }

    // Scrub any remaining inline password tokens or absolute Unix/Windows path tokens.
    let mut tokens = Vec::new();
    let mut redact_next_secret = false;
    for token in scrubbed.split_whitespace() {
        if redact_next_secret {
            tokens.push("<redacted-secret>".to_owned());
            redact_next_secret = false;
            continue;
        }
        if token == "--ks-pass" || token == "--key-pass" {
            tokens.push(token.to_owned());
            redact_next_secret = true;
            continue;
        }
        if token.starts_with("pass:")
            || token.starts_with("--ks-pass=")
            || token.starts_with("--key-pass=")
        {
            tokens.push("<redacted-secret>".to_owned());
            continue;
        }
        let looks_like_abs_unix = token.starts_with('/') && token.len() > 1;
        let b = token.as_bytes();
        let looks_like_windows_path = b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b[2] == b'\\' || b[2] == b'/');
        if looks_like_abs_unix || looks_like_windows_path {
            tokens.push("<redacted-path>".to_owned());
        } else {
            tokens.push(token.to_owned());
        }
    }
    let out = tokens.join(" ");
    if out.is_empty() {
        "no diagnostic output".to_owned()
    } else {
        out
    }
}

/// Runs a single [`ApkToolRequest`] through `runner` and fails with an `M10`-scrubbed
/// [`AndroidApkError::ToolFailed`] on non-zero exit.
fn run_checked_apk_tool(
    runner: &dyn ApkToolRunner,
    request: &ApkToolRequest,
    secrets: &[&str],
    host_paths: &[&Path],
) -> Result<ApkToolOutput, AndroidApkError> {
    let out = runner.run(request).map_err(|err| match err {
        AndroidApkError::ToolFailed {
            tool,
            exit_code,
            detail,
        } => AndroidApkError::ToolFailed {
            tool,
            exit_code,
            detail: scrub_apk_tool_diagnostics(&detail, secrets, host_paths),
        },
        other => other,
    })?;
    if out.exit_code != 0 {
        let combined = if out.stderr.trim().is_empty() {
            out.stdout.as_str()
        } else {
            out.stderr.as_str()
        };
        return Err(AndroidApkError::ToolFailed {
            tool: request.tool,
            exit_code: Some(out.exit_code),
            detail: scrub_apk_tool_diagnostics(combined, secrets, host_paths),
        });
    }
    Ok(out)
}

/// Verifies an unsigned `.apk`, optionally checks it with `aapt2`, aligns it via `zipalign`,
/// signs and verifies it via `apksigner` (passing passwords via environment variables only),
/// and re-verifies the resulting signed `.apk` against all `R28`/`M10` invariants.
pub fn align_and_sign_android_apk(
    runner: &dyn ApkToolRunner,
    request: &AndroidApkSignRequest,
) -> Result<AndroidApkSignReport, AndroidApkError> {
    if request.key_alias.trim().is_empty() {
        return Err(AndroidApkError::InvalidRequest(
            "key_alias must not be empty",
        ));
    }
    if request.keystore_password.is_empty() {
        return Err(AndroidApkError::InvalidRequest(
            "keystore_password must not be empty",
        ));
    }
    if request.min_sdk < 24 {
        return Err(AndroidApkError::InvalidRequest("min_sdk must be >= 24"));
    }

    validate_apk_file_path(&request.unsigned_apk, "unsigned_apk", true)?;
    validate_apk_file_path(&request.keystore_path, "keystore", true)?;
    validate_apk_file_path(&request.aligned_apk, "aligned_apk", false)?;
    validate_apk_file_path(&request.signed_apk, "signed_apk", false)?;

    // Reject contraband or corrupt unsigned APKs before invoking any external signing tool.
    let unsigned_verified = verify_android_apk_file(&request.unsigned_apk)?;

    let mut secrets: Vec<&str> = vec![request.keystore_password.as_str()];
    if let Some(kp) = request.key_password.as_deref() {
        if !kp.is_empty() {
            secrets.push(kp);
        }
    }
    let host_paths: Vec<&Path> = vec![
        request.unsigned_apk.as_path(),
        request.aligned_apk.as_path(),
        request.signed_apk.as_path(),
        request.keystore_path.as_path(),
        request.zipalign_bin.as_path(),
        request.apksigner_bin.as_path(),
    ];

    let mut aapt2_checked = false;
    if let Some(aapt2_bin) = &request.aapt2_bin {
        let aapt2_req = ApkToolRequest {
            tool: ApkToolKind::Aapt2,
            program: aapt2_bin.clone(),
            args: vec![
                "dump".to_owned(),
                "badging".to_owned(),
                request.unsigned_apk.to_string_lossy().into_owned(),
            ],
            env_overrides: BTreeMap::new(),
        };
        run_checked_apk_tool(runner, &aapt2_req, &secrets, &host_paths)?;
        aapt2_checked = true;
    }

    let zipalign_req = ApkToolRequest {
        tool: ApkToolKind::Zipalign,
        program: request.zipalign_bin.clone(),
        args: vec![
            "-P".to_owned(),
            "16".to_owned(),
            "-f".to_owned(),
            "-v".to_owned(),
            "4".to_owned(),
            request.unsigned_apk.to_string_lossy().into_owned(),
            request.aligned_apk.to_string_lossy().into_owned(),
        ],
        env_overrides: BTreeMap::new(),
    };
    run_checked_apk_tool(runner, &zipalign_req, &secrets, &host_paths)?;

    let mut sign_env = BTreeMap::new();
    sign_env.insert(
        APK_KEYSTORE_PASS_ENV.to_owned(),
        request.keystore_password.clone(),
    );
    let mut sign_args = vec![
        "sign".to_owned(),
        "--ks".to_owned(),
        request.keystore_path.to_string_lossy().into_owned(),
        "--ks-key-alias".to_owned(),
        request.key_alias.clone(),
        "--ks-pass".to_owned(),
        format!("env:{APK_KEYSTORE_PASS_ENV}"),
    ];
    if let Some(key_pass) = &request.key_password {
        if !key_pass.is_empty() {
            sign_env.insert(APK_KEY_PASS_ENV.to_owned(), key_pass.clone());
            sign_args.push("--key-pass".to_owned());
            sign_args.push(format!("env:{APK_KEY_PASS_ENV}"));
        }
    }
    sign_args.extend([
        "--min-sdk-version".to_owned(),
        request.min_sdk.to_string(),
        "--out".to_owned(),
        request.signed_apk.to_string_lossy().into_owned(),
        request.aligned_apk.to_string_lossy().into_owned(),
    ]);
    let sign_req = ApkToolRequest {
        tool: ApkToolKind::Apksigner,
        program: request.apksigner_bin.clone(),
        args: sign_args,
        env_overrides: sign_env,
    };
    run_checked_apk_tool(runner, &sign_req, &secrets, &host_paths)?;

    let verify_req = ApkToolRequest {
        tool: ApkToolKind::Apksigner,
        program: request.apksigner_bin.clone(),
        args: vec![
            "verify".to_owned(),
            "--min-sdk-version".to_owned(),
            request.min_sdk.to_string(),
            request.signed_apk.to_string_lossy().into_owned(),
        ],
        env_overrides: BTreeMap::new(),
    };
    run_checked_apk_tool(runner, &verify_req, &secrets, &host_paths)?;

    let signed_verified = verify_android_apk_file(&request.signed_apk)?;

    Ok(AndroidApkSignReport {
        unsigned_apk_sha256: unsigned_verified.apk_sha256,
        signed_apk_sha256: signed_verified.apk_sha256.clone(),
        verified_apk: signed_verified,
        aapt2_checked,
        zipalign_invoked: true,
        apksigner_verified: true,
    })
}

/// Ensures `dir` exists as a real non-symlink directory, rejecting symlinks and reparse points.
fn ensure_real_dir_apk(dir: &Path, anchor: &Path) -> Result<(), AndroidApkError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => Err(AndroidApkError::ForbiddenLinkOrReparse(
            redact_host_path(dir, Some(anchor), "files_dir"),
        )),
        Ok(meta) if !meta.is_dir() => Err(AndroidApkError::InvalidPath(redact_host_path(
            dir,
            Some(anchor),
            "files_dir",
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dir)?;
            let meta = fs::symlink_metadata(dir)?;
            if is_symlink_or_reparse(&meta) {
                return Err(AndroidApkError::ForbiddenLinkOrReparse(redact_host_path(
                    dir,
                    Some(anchor),
                    "files_dir",
                )));
            }
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

/// `M19` backup-gated Android `.apk` upgrade helper: verifies the `.apk`, completes a
/// verified save backup via [`oot_saves::run_after_verified_backup`], invokes `adb install -r`
/// through `runner`, and prunes old backups under `R14` via [`oot_saves::prune_backups`].
pub fn upgrade_android_apk_with_verified_backup(
    runner: &dyn ApkToolRunner,
    request: &AndroidApkUpgradeRequest,
) -> Result<AndroidApkUpgradeReport, AndroidApkError> {
    validate_apk_file_path(&request.signed_apk, "signed_apk", true)?;
    let verified_apk = verify_android_apk_file(&request.signed_apk)?;

    let layout = resolve_android_layout(&request.files_dir)
        .map_err(|err| AndroidApkError::SaveBackup(err.to_string()))?;
    ensure_real_dir_apk(&layout.app_dir, &request.files_dir)?;
    ensure_real_dir_apk(&layout.saves_dir, &request.files_dir)?;
    ensure_real_dir_apk(&layout.save_backups_dir, &request.files_dir)?;

    let lock_path = layout.app_dir.join(oot_saves::lock::LOCK_FILE_NAME);
    let lock = oot_saves::SaveRootLock::acquire(&lock_path, &layout.saves_dir).map_err(|err| {
        AndroidApkError::SaveBackup(scrub_apk_tool_diagnostics(
            &err.to_string(),
            &[],
            &[&request.files_dir, &lock_path],
        ))
    })?;

    let host_paths: Vec<&Path> = vec![
        request.signed_apk.as_path(),
        request.files_dir.as_path(),
        request.adb_bin.as_path(),
    ];

    let mut adb_args = Vec::new();
    if let Some(serial) = request
        .device_serial
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        adb_args.push("-s".to_owned());
        adb_args.push(serial.to_owned());
    }
    adb_args.extend([
        "install".to_owned(),
        "-r".to_owned(),
        request.signed_apk.to_string_lossy().into_owned(),
    ]);
    let adb_req = ApkToolRequest {
        tool: ApkToolKind::Adb,
        program: request.adb_bin.clone(),
        args: adb_args,
        env_overrides: BTreeMap::new(),
    };

    let limits = oot_saves::BackupLimits::default();
    let update_success = oot_saves::run_after_verified_backup(
        &layout.saves_dir,
        &layout.save_backups_dir,
        &limits,
        || run_checked_apk_tool(runner, &adb_req, &[], &host_paths),
    )
    .map_err(|err| match err {
        oot_saves::UpdateError::Backup(backup_err) => AndroidApkError::SaveBackup(
            scrub_apk_tool_diagnostics(&backup_err.to_string(), &[], &host_paths),
        ),
        oot_saves::UpdateError::Update { error, .. } => error,
    })?;

    let retention_report = oot_saves::prune_backups(
        &lock,
        &layout.save_backups_dir,
        Some(&update_success.backup_root),
        &[],
        &request.retention_policy,
        &limits,
        SystemTime::now(),
    )
    .map_err(|err| {
        AndroidApkError::Retention(scrub_apk_tool_diagnostics(
            &err.to_string(),
            &[],
            &host_paths,
        ))
    })?;

    Ok(AndroidApkUpgradeReport {
        verified_apk,
        save_backup_root: update_success.backup_root,
        retention_report,
        adb_stdout: scrub_apk_tool_diagnostics(&update_success.value.stdout, &[], &host_paths),
    })
}
