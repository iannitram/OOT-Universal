// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! iOS sideload `.mobileprovision` renewal & 3-step signing retry planner,
//! deterministic `.ipa` ZIP packager & verifier, and `M19` save-backup-gated
//! 7-day re-sign orchestration (`U11`, `M17`, `M19`, `R14`, `R28`).
//!
//! ## Physical Device Gate (`M17`)
//! Host-side tests validate deterministic `.ipa` assembly/verification, `R28`/`M10`
//! contraband rejection, `M19` verified save backup gating + `R14` retention, and
//! fake-runner 3-step signing/rollback. Physical iPhone/iPad `devicectl` installation
//! and 7-day renewal on real hardware remain gated on `M17`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::{self, Write as _};
use std::fs;
use std::path::{Path, PathBuf};

use oot_platform_support::apple_provisioning::{
    classify_expiration_health, MobileProvisionProfile, ProfileRenewalHealth, ProvisioningError,
    FRESH_PROFILE_THRESHOLD_SECS,
};
use oot_platform_support::apple_signing::{
    build_signing_retry_plan, classify_apple_signing_error, decide_next_signing_step,
    run_ios_signing_and_install, AppleSigningDiagnosis, AppleSigningFailureKind, IosResignReport,
    IosResignRequest, SigningAttemptSpec, SigningCommandRunner, SigningPlanError,
    SigningRetryDecision, SigningRetryStep, SigningRunnerError,
};
use oot_platform_support::linux_install::{validate_version, LinuxInstallError};
use oot_platform_support::macos_paths::{
    resolve_ios_container_layout, verify_ios_app_bundle_entries, MacosPathError, MacosReleaseEntry,
    MacosReleaseVerifyError, IOS_OPTIONAL_BUNDLE_FILES, IOS_REQUIRED_BUNDLE_FILES,
};
use oot_saves::{
    prune_backups, run_after_verified_backup, BackupLimits, RetentionPolicy, SaveRootLock,
};

use crate::fs_util::{is_safe_relative_ascii_path, read_regular_bounded, write_atomic_regular};
use crate::macos::{
    is_lower_hex_sha256, is_valid_bundle_id, is_valid_min_system_version, parse_canonical_u64,
    VerifiedMacosMember, DEFAULT_MACOS_BUNDLE_ID,
};
use crate::{
    sha256_hex, EMBEDDED_NOTICE, MAX_ICON_BYTES, MAX_LAUNCHER_BYTES, MAX_MANIFEST_BYTES,
    MAX_NOTICE_BYTES, PACKAGE_FORMAT_VERSION,
};

/// Canonical iOS `.ipa` package format identifier embedded in `package.manifest`.
pub const IOS_IPA_PACKAGE_FORMAT: &str = "oot-universal.ios-ipa.v1";

/// Provisional R28 note embedded in every iOS `package.manifest`.
pub const IOS_R28_RENDERER_NOTE: &str =
    "relink-game and renderer dylibs compiled on device; not shipped prebuilt (provisional R28)";

/// Required ZIP path prefix for every file inside an iOS `.ipa` archive.
pub const IOS_IPA_BUNDLE_PREFIX: &str = "Payload/OOT-Universal.app/";

/// Default `MinimumOSVersion` recorded in the iOS `Info.plist`.
pub const DEFAULT_IOS_MIN_OS_VERSION: &str = "16.0";

/// Relative bundle path of `Info.plist` inside `Payload/OOT-Universal.app/`.
pub const IOS_INFO_PLIST_MEMBER: &str = "Info.plist";

/// Relative bundle path of the primary iOS executable inside `Payload/OOT-Universal.app/`.
pub const IOS_BINARY_MEMBER: &str = "OOT-Universal";

/// Relative bundle path of the embedded `NOTICE.txt` inside `Payload/OOT-Universal.app/`.
pub const IOS_NOTICE_MEMBER: &str = "NOTICE.txt";

/// Relative bundle path of `package.manifest` inside `Payload/OOT-Universal.app/`.
pub const IOS_MANIFEST_MEMBER: &str = "package.manifest";

/// Relative bundle path of optional `embedded.mobileprovision`.
pub const IOS_MOBILEPROVISION_MEMBER: &str = "embedded.mobileprovision";

/// Relative bundle path of optional iPhone `@2x` icon.
pub const IOS_ICON_IPHONE_MEMBER: &str = "AppIcon60x60@2x.png";

/// Relative bundle path of optional iPad `@2x` icon.
pub const IOS_ICON_IPAD_MEMBER: &str = "AppIcon76x76@2x~ipad.png";

/// Maximum accepted byte size for `Info.plist` (64 KiB).
const MAX_IOS_INFO_PLIST_BYTES: usize = 64 * 1024;

/// Maximum accepted byte size for `embedded.mobileprovision` (1 MiB).
pub const MAX_IOS_MOBILEPROVISION_BYTES: usize = 1024 * 1024;

/// Maximum accepted byte size for an entire `.ipa` archive.
pub const MAX_IOS_IPA_BYTES: usize = MAX_LAUNCHER_BYTES
    + MAX_IOS_MOBILEPROVISION_BYTES
    + (MAX_ICON_BYTES * 2)
    + MAX_NOTICE_BYTES
    + MAX_MANIFEST_BYTES
    + 1024 * 1024;

/// Maximum ZIP entries accepted in a single `.ipa` archive.
const MAX_IOS_ZIP_ENTRIES: usize = 32;

/// Fixed DOS modification time `00:00:00` for deterministic `.ipa` ZIP headers.
const DETERMINISTIC_DOS_TIME: u16 = 0x0000;

/// Fixed DOS modification date `1980-01-01` for deterministic `.ipa` ZIP headers.
const DETERMINISTIC_DOS_DATE: u16 = 0x0021;

/// Errors returned while constructing an iOS sideload & signing retry plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IosSideloadError {
    /// Embedded `.mobileprovision` CMS payload failed bounded parsing.
    Provisioning(ProvisioningError),
    /// Base bundle identifier or Apple Team Identifier was invalid.
    SigningPlan(SigningPlanError),
}

impl fmt::Display for IosSideloadError {
    /// Formats a plain-language diagnostic for iOS sideload preflight errors.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Provisioning(e) => write!(f, "iOS provisioning profile error: {e}"),
            Self::SigningPlan(e) => write!(f, "iOS signing retry plan error: {e}"),
        }
    }
}

impl std::error::Error for IosSideloadError {
    /// Returns the wrapped lower-level error.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Provisioning(e) => Some(e),
            Self::SigningPlan(e) => Some(e),
        }
    }
}

impl From<ProvisioningError> for IosSideloadError {
    /// Wraps a `ProvisioningError` into `IosSideloadError::Provisioning`.
    fn from(error: ProvisioningError) -> Self {
        Self::Provisioning(error)
    }
}

impl From<SigningPlanError> for IosSideloadError {
    /// Wraps a `SigningPlanError` into `IosSideloadError::SigningPlan`.
    fn from(error: SigningPlanError) -> Self {
        Self::SigningPlan(error)
    }
}

/// Inputs to [`plan_ios_sideload_signing`] for pure, testable iOS sideload preflight and
/// 7-day `.mobileprovision` renewal / signing retry orchestration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IosSideloadPreflightInput {
    /// Primary reverse-DNS bundle identifier (e.g. `io.github.iannitram.oot-universal`).
    pub base_bundle_id: String,
    /// Apple Developer `DEVELOPMENT_TEAM` identifier.
    pub team_id: String,
    /// Current Unix timestamp in UTC seconds for 7-day profile health evaluation.
    pub now_unix_secs: i64,
    /// Optional raw CMS-wrapped `.mobileprovision` bytes to inspect.
    pub mobileprovision_bytes: Option<Vec<u8>>,
    /// Optional UUID of the currently embedded profile on device.
    pub embedded_profile_uuid: Option<String>,
    /// Optional stdout/stderr log from a prior failed `xcodebuild`/`codesign`/`devicectl` attempt.
    pub prior_signing_failure_log: Option<String>,
    /// Retry step that produced `prior_signing_failure_log` (defaults to Step 1).
    pub current_retry_step: SigningRetryStep,
    /// Age threshold (seconds) after which a cached 7-day profile is considered stale.
    pub fresh_profile_threshold_secs: i64,
}

impl IosSideloadPreflightInput {
    /// Constructs a default preflight input at `now_unix_secs` starting at Step 1.
    pub fn new(
        base_bundle_id: impl Into<String>,
        team_id: impl Into<String>,
        now_unix_secs: i64,
    ) -> Self {
        Self {
            base_bundle_id: base_bundle_id.into(),
            team_id: team_id.into(),
            now_unix_secs,
            mobileprovision_bytes: None,
            embedded_profile_uuid: None,
            prior_signing_failure_log: None,
            current_retry_step: SigningRetryStep::Step1PrimaryWithMemoryEntitlement,
            fresh_profile_threshold_secs: FRESH_PROFILE_THRESHOLD_SECS,
        }
    }

    /// Attaches CMS-wrapped `.mobileprovision` bytes for parsing and health classification.
    pub fn with_mobileprovision_bytes(mut self, bytes: Vec<u8>) -> Self {
        self.mobileprovision_bytes = Some(bytes);
        self
    }

    /// Attaches a prior signing failure log and the step that failed.
    pub fn with_prior_failure(mut self, step: SigningRetryStep, log: impl Into<String>) -> Self {
        self.current_retry_step = step;
        self.prior_signing_failure_log = Some(log.into());
        self
    }
}

/// Recommended high-level orchestration action produced by [`plan_ios_sideload_signing`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IosSideloadAction {
    /// Provisioning profile is healthy, matches the app, and no prior failure occurred.
    ReadyToInstall,
    /// Provisioning profile is missing, mismatched, stale, expiring (`<= 7d`), or expired.
    RenewProfileAndInstall,
    /// Advance to `next_step` in the deterministic 3-step signing retry plan.
    RetrySigning {
        /// Next step to execute from `IosSideloadPlan::retry_plan`.
        next_step: SigningRetryStep,
        /// Classified diagnosis of the prior signing failure.
        diagnosis: AppleSigningDiagnosis,
    },
    /// Stop immediately and roll back staged provisioning profiles.
    AbortAndRollback {
        /// Root failure category precluding further retries (e.g. `9120` or `-36607`).
        reason: AppleSigningFailureKind,
        /// Classified diagnosis of the prior signing failure.
        diagnosis: AppleSigningDiagnosis,
    },
}

/// Structured, deterministic iOS sideload preflight and signing retry plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IosSideloadPlan {
    /// Parsed `.mobileprovision` metadata when bytes were supplied.
    pub profile: Option<MobileProvisionProfile>,
    /// Classified 7-day renewal health of `profile` at `now_unix_secs`.
    pub profile_health: Option<ProfileRenewalHealth>,
    /// Remaining seconds before profile expiration (`<= 0` when expired).
    pub seconds_remaining: Option<i64>,
    /// Whether `profile` matches `base_bundle_id` and `team_id` (or `embedded_profile_uuid`).
    pub profile_matches_app: bool,
    /// Whether a fresh provisioning profile must be requested before installation.
    pub needs_profile_renewal: bool,
    /// Deterministic 3-step Apple signing retry progression.
    pub retry_plan: [SigningAttemptSpec; 3],
    /// Structured diagnosis of `prior_signing_failure_log`, if supplied.
    pub prior_diagnosis: Option<AppleSigningDiagnosis>,
    /// Retry/abort decision from [`decide_next_signing_step`], if a prior failure log was supplied.
    pub retry_decision: Option<SigningRetryDecision>,
    /// Consolidated next action for the sideload orchestrator.
    pub recommended_action: IosSideloadAction,
}

/// Orchestrates pure iOS sideload preflight, 7-day `.mobileprovision` expiration health
/// classification, and 3-step Apple signing retry planning without invoking external Xcode tools
/// or requiring real Apple credentials.
pub fn plan_ios_sideload_signing(
    input: &IosSideloadPreflightInput,
) -> Result<IosSideloadPlan, IosSideloadError> {
    let retry_plan = build_signing_retry_plan(&input.base_bundle_id, &input.team_id)?;

    let (profile, profile_health, seconds_remaining, profile_matches_app, needs_profile_renewal) =
        if let Some(bytes) = &input.mobileprovision_bytes {
            let parsed = MobileProvisionProfile::parse_cms_bytes(bytes)?;
            let health =
                classify_expiration_health(parsed.expiration_timestamp, input.now_unix_secs);
            let remaining = parsed.seconds_remaining(input.now_unix_secs);
            let matches_app = parsed.matches_app(
                &input.base_bundle_id,
                &input.team_id,
                input.embedded_profile_uuid.as_deref(),
            );
            let stale =
                parsed.needs_fresh_profile(input.now_unix_secs, input.fresh_profile_threshold_secs);
            let needs_renewal = !matches_app || health != ProfileRenewalHealth::Healthy || stale;
            (
                Some(parsed),
                Some(health),
                Some(remaining),
                matches_app,
                needs_renewal,
            )
        } else {
            (None, None, None, false, true)
        };

    let (prior_diagnosis, retry_decision) = if let Some(log) = &input.prior_signing_failure_log {
        let diagnosis = classify_apple_signing_error(log);
        let decision = decide_next_signing_step(input.current_retry_step, &diagnosis);
        (Some(diagnosis), Some(decision))
    } else {
        (None, None)
    };

    let recommended_action = match (&retry_decision, &prior_diagnosis) {
        (Some(SigningRetryDecision::RetryWithStep(next_step)), Some(diagnosis)) => {
            IosSideloadAction::RetrySigning {
                next_step: *next_step,
                diagnosis: diagnosis.clone(),
            }
        }
        (Some(SigningRetryDecision::AbortAndRollback { reason }), Some(diagnosis)) => {
            IosSideloadAction::AbortAndRollback {
                reason: *reason,
                diagnosis: diagnosis.clone(),
            }
        }
        _ if needs_profile_renewal => IosSideloadAction::RenewProfileAndInstall,
        _ => IosSideloadAction::ReadyToInstall,
    };

    Ok(IosSideloadPlan {
        profile,
        profile_health,
        seconds_remaining,
        profile_matches_app,
        needs_profile_renewal,
        retry_plan,
        prior_diagnosis,
        retry_decision,
        recommended_action,
    })
}

/// Errors returned while building or verifying a deterministic iOS `.ipa` archive.
#[derive(Debug)]
pub enum IosIpaError {
    /// Filesystem I/O failure while reading or writing `.ipa` files.
    Io(std::io::Error),
    /// Invalid application version label.
    InvalidVersion(LinuxInstallError),
    /// Bundle failed strict flat iOS allowlist or `R28`/`M10` contraband verification.
    Allowlist(MacosReleaseVerifyError),
    /// A required or optional payload was empty (`0` bytes).
    EmptyPayload(&'static str),
    /// An entry or the entire archive exceeded its bounded size limit.
    OversizedEntry {
        /// Entry or archive label.
        name: String,
        /// Maximum permitted byte count.
        limit: usize,
    },
    /// Invalid `CFBundleIdentifier` or `MinimumOSVersion`.
    InvalidBundleMetadata(&'static str),
    /// `Info.plist` failed structural validation.
    InvalidInfoPlist(&'static str),
    /// ZIP archive framing, CRC-32, compression method, or entry path failed validation.
    InvalidZip(&'static str),
    /// `package.manifest` failed syntax or header validation.
    InvalidManifest(&'static str),
    /// `package.manifest` file set disagreed with the `.ipa` payload members.
    ManifestFileSetMismatch(String),
    /// A member's byte size disagreed with `package.manifest`.
    SizeMismatch {
        /// Relative bundle path.
        name: String,
        /// Size recorded in `package.manifest`.
        expected: u64,
        /// Actual byte size in the archive.
        actual: usize,
    },
    /// A member's SHA-256 digest disagreed with `package.manifest`.
    DigestMismatch {
        /// Relative bundle path.
        name: String,
    },
    /// `NOTICE.txt` differed from the embedded `NOTICE.txt` bytes.
    NoticeMismatch,
}

impl fmt::Display for IosIpaError {
    /// Formats a plain-language diagnostic for iOS `.ipa` packaging/verification errors.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "iOS .ipa I/O error ({})", e.kind()),
            Self::InvalidVersion(e) => write!(f, "invalid iOS .ipa version: {e}"),
            Self::Allowlist(e) => write!(f, "iOS .ipa allowlist rejected archive: {e}"),
            Self::EmptyPayload(name) => write!(f, "iOS .ipa payload `{name}` must not be empty"),
            Self::OversizedEntry { name, limit } => {
                write!(f, "iOS .ipa entry `{name}` exceeds limit of {limit} bytes")
            }
            Self::InvalidBundleMetadata(reason) => {
                write!(f, "invalid iOS bundle metadata: {reason}")
            }
            Self::InvalidInfoPlist(reason) => write!(f, "invalid iOS Info.plist: {reason}"),
            Self::InvalidZip(reason) => write!(f, "invalid iOS .ipa ZIP archive: {reason}"),
            Self::InvalidManifest(reason) => {
                write!(f, "invalid iOS package.manifest: {reason}")
            }
            Self::ManifestFileSetMismatch(detail) => {
                write!(f, "iOS package.manifest file set mismatch: {detail}")
            }
            Self::SizeMismatch {
                name,
                expected,
                actual,
            } => write!(
                f,
                "iOS .ipa size mismatch for `{name}`: manifest says {expected} bytes, archive holds {actual}"
            ),
            Self::DigestMismatch { name } => write!(f, "iOS .ipa SHA-256 mismatch for `{name}`"),
            Self::NoticeMismatch => {
                f.write_str("iOS NOTICE.txt does not match embedded NOTICE")
            }
        }
    }
}

impl std::error::Error for IosIpaError {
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

impl From<std::io::Error> for IosIpaError {
    /// Wraps an I/O error into `IosIpaError::Io`.
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<LinuxInstallError> for IosIpaError {
    /// Wraps a version validation error into `IosIpaError::InvalidVersion`.
    fn from(error: LinuxInstallError) -> Self {
        Self::InvalidVersion(error)
    }
}

impl From<MacosReleaseVerifyError> for IosIpaError {
    /// Wraps a flat iOS bundle allowlist error into `IosIpaError::Allowlist`.
    fn from(error: MacosReleaseVerifyError) -> Self {
        Self::Allowlist(error)
    }
}

/// Inputs required to assemble a deterministic iOS `.ipa` ZIP archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IosIpaInput {
    /// Validated application version label (e.g. `0.1.0`).
    pub version: String,
    /// Reverse-DNS `CFBundleIdentifier` written into `Info.plist`.
    pub bundle_identifier: String,
    /// Dotted numeric `MinimumOSVersion` (e.g. `16.0`).
    pub minimum_os_version: String,
    /// Primary iOS executable bytes for `Payload/OOT-Universal.app/OOT-Universal`.
    pub launcher_bin: Vec<u8>,
    /// Optional `embedded.mobileprovision` bytes.
    pub mobileprovision: Option<Vec<u8>>,
    /// Optional `AppIcon60x60@2x.png` bytes.
    pub icon_iphone: Option<Vec<u8>>,
    /// Optional `AppIcon76x76@2x~ipad.png` bytes.
    pub icon_ipad: Option<Vec<u8>>,
}

impl IosIpaInput {
    /// Creates iOS `.ipa` inputs with default bundle identifier and `MinimumOSVersion = 16.0`.
    pub fn new(version: impl Into<String>, launcher_bin: Vec<u8>) -> Self {
        Self {
            version: version.into(),
            bundle_identifier: DEFAULT_MACOS_BUNDLE_ID.to_owned(),
            minimum_os_version: DEFAULT_IOS_MIN_OS_VERSION.to_owned(),
            launcher_bin,
            mobileprovision: None,
            icon_iphone: None,
            icon_ipad: None,
        }
    }

    /// Overrides the reverse-DNS `CFBundleIdentifier`.
    pub fn with_bundle_identifier(mut self, bundle_identifier: impl Into<String>) -> Self {
        self.bundle_identifier = bundle_identifier.into();
        self
    }

    /// Overrides `MinimumOSVersion`.
    pub fn with_minimum_os_version(mut self, min_os: impl Into<String>) -> Self {
        self.minimum_os_version = min_os.into();
        self
    }

    /// Attaches optional `embedded.mobileprovision` bytes.
    pub fn with_mobileprovision(mut self, bytes: Vec<u8>) -> Self {
        self.mobileprovision = Some(bytes);
        self
    }

    /// Attaches optional `AppIcon60x60@2x.png` bytes.
    pub fn with_icon_iphone(mut self, bytes: Vec<u8>) -> Self {
        self.icon_iphone = Some(bytes);
        self
    }

    /// Attaches optional `AppIcon76x76@2x~ipad.png` bytes.
    pub fn with_icon_ipad(mut self, bytes: Vec<u8>) -> Self {
        self.icon_ipad = Some(bytes);
        self
    }
}

/// One pinned file record inside an iOS `.ipa`'s `package.manifest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IosIpaManifestEntry {
    /// Canonical relative path inside `Payload/OOT-Universal.app/`.
    pub path: String,
    /// Exact byte size of the file.
    pub size: u64,
    /// Lowercase 64-character hex SHA-256 digest of the file.
    pub sha256: String,
}

/// Parsed and validated iOS `package.manifest` (`oot-universal.ios-ipa.v1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IosIpaManifest {
    /// Manifest format version (`1`).
    pub format_version: u32,
    /// Package format identifier (`oot-universal.ios-ipa.v1`).
    pub package_id: String,
    /// Validated application version string.
    pub app_version: String,
    /// Provisional R28 renderer note.
    pub r28_note: String,
    /// Sorted map of relative path to pinned file metadata.
    pub entries: BTreeMap<String, IosIpaManifestEntry>,
}

impl IosIpaManifest {
    /// Encodes the iOS manifest deterministically with LF line endings and sorted `file` lines.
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

    /// Strictly parses and validates iOS `package.manifest` bytes.
    pub fn parse(bytes: &[u8]) -> Result<Self, IosIpaError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(IosIpaError::OversizedEntry {
                name: IOS_MANIFEST_MEMBER.to_owned(),
                limit: MAX_MANIFEST_BYTES,
            });
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| IosIpaError::InvalidManifest("manifest must be valid UTF-8"))?;
        if text.contains('\r') || !text.ends_with('\n') {
            return Err(IosIpaError::InvalidManifest(
                "manifest must use LF line endings and end with a newline",
            ));
        }

        let mut lines = text.strip_suffix('\n').unwrap_or(text).split('\n');
        let format_version = parse_ios_kv(lines.next(), "format_version")?;
        if format_version != PACKAGE_FORMAT_VERSION.to_string() {
            return Err(IosIpaError::InvalidManifest("unsupported format_version"));
        }

        let package_id = parse_ios_kv(lines.next(), "package_id")?;
        if package_id != IOS_IPA_PACKAGE_FORMAT {
            return Err(IosIpaError::InvalidManifest("unexpected package_id"));
        }

        let app_version = parse_ios_kv(lines.next(), "app_version")?;
        validate_version(app_version)?;

        let r28_note = parse_ios_kv(lines.next(), "r28_note")?;
        if r28_note != IOS_R28_RENDERER_NOTE {
            return Err(IosIpaError::InvalidManifest("unexpected r28_note"));
        }

        let mut entries = BTreeMap::new();
        let mut prev_path: Option<String> = None;
        for line in lines {
            let rest = line
                .strip_prefix("file ")
                .ok_or(IosIpaError::InvalidManifest(
                    "expected `file <size> <sha256> <relpath>`",
                ))?;
            let (size_str, tail) = rest.split_once(' ').ok_or(IosIpaError::InvalidManifest(
                "malformed file entry size field",
            ))?;
            let (sha256, relpath) = tail.split_once(' ').ok_or(IosIpaError::InvalidManifest(
                "malformed file entry sha256/path fields",
            ))?;
            if relpath == IOS_MANIFEST_MEMBER || !is_safe_relative_ascii_path(relpath) {
                return Err(IosIpaError::InvalidManifest(
                    "invalid or self-referential manifest file path",
                ));
            }
            if !IOS_REQUIRED_BUNDLE_FILES.contains(&relpath)
                && !IOS_OPTIONAL_BUNDLE_FILES.contains(&relpath)
            {
                return Err(IosIpaError::InvalidManifest(
                    "manifest lists unpermitted iOS bundle path",
                ));
            }
            if let Some(prev) = &prev_path {
                if relpath <= prev.as_str() {
                    return Err(IosIpaError::InvalidManifest(
                        "manifest file entries must be strictly sorted and unique",
                    ));
                }
            }
            prev_path = Some(relpath.to_owned());

            let max_bytes = ios_member_limit(relpath).ok_or(IosIpaError::InvalidManifest(
                "missing size rule for manifest member",
            ))?;
            let size = parse_canonical_u64(size_str).ok_or(IosIpaError::InvalidManifest(
                "invalid canonical decimal file size",
            ))?;
            if size == 0 {
                return Err(IosIpaError::InvalidManifest(
                    "manifest file size must be non-zero",
                ));
            }
            if size > max_bytes as u64 {
                return Err(IosIpaError::OversizedEntry {
                    name: relpath.to_owned(),
                    limit: max_bytes,
                });
            }
            if !is_lower_hex_sha256(sha256) {
                return Err(IosIpaError::InvalidManifest(
                    "invalid lowercase hex sha256 digest",
                ));
            }
            entries.insert(
                relpath.to_owned(),
                IosIpaManifestEntry {
                    path: relpath.to_owned(),
                    size,
                    sha256: sha256.to_owned(),
                },
            );
        }

        if !entries.contains_key(IOS_INFO_PLIST_MEMBER)
            || !entries.contains_key(IOS_BINARY_MEMBER)
            || !entries.contains_key(IOS_NOTICE_MEMBER)
        {
            return Err(IosIpaError::InvalidManifest(
                "manifest missing required Info.plist, OOT-Universal, or NOTICE.txt entry",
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

/// Verified, non-executed representation of a deterministic iOS `.ipa` archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedIosIpa {
    /// Manifest format version (`1`).
    pub format_version: u32,
    /// Package format identifier (`oot-universal.ios-ipa.v1`).
    pub package_id: String,
    /// Validated application version string.
    pub app_version: String,
    /// Provisional R28 renderer note.
    pub r28_note: String,
    /// Lowercase hex SHA-256 digest of `package.manifest`.
    pub manifest_sha256: String,
    /// Exact raw bytes of `package.manifest`.
    pub manifest_bytes: Vec<u8>,
    /// Total verified byte count across all bundle files.
    pub total_bytes: u64,
    /// Verified non-manifest members indexed by relative path inside `OOT-Universal.app`.
    pub members: BTreeMap<String, VerifiedMacosMember>,
}

/// Returns the maximum permitted byte size for an allowed flat iOS bundle member.
fn ios_member_limit(path: &str) -> Option<usize> {
    match path {
        IOS_MANIFEST_MEMBER => Some(MAX_MANIFEST_BYTES),
        IOS_INFO_PLIST_MEMBER => Some(MAX_IOS_INFO_PLIST_BYTES),
        IOS_NOTICE_MEMBER => Some(MAX_NOTICE_BYTES),
        IOS_BINARY_MEMBER => Some(MAX_LAUNCHER_BYTES),
        IOS_MOBILEPROVISION_MEMBER => Some(MAX_IOS_MOBILEPROVISION_BYTES),
        IOS_ICON_IPHONE_MEMBER | IOS_ICON_IPAD_MEMBER => Some(MAX_ICON_BYTES),
        _ => None,
    }
}

/// Parses a required `key=value` header line in an iOS `package.manifest`.
fn parse_ios_kv<'a>(line: Option<&'a str>, expected_key: &str) -> Result<&'a str, IosIpaError> {
    let line = line.ok_or(IosIpaError::InvalidManifest(
        "missing manifest header field",
    ))?;
    let (key, value) = line.split_once('=').ok_or(IosIpaError::InvalidManifest(
        "malformed key=value header line",
    ))?;
    if key != expected_key {
        return Err(IosIpaError::InvalidManifest(
            "unexpected manifest header key",
        ));
    }
    Ok(value)
}

/// Renders a deterministic XML `Info.plist` for the flat iOS `OOT-Universal.app` bundle.
pub fn render_ios_info_plist(
    bundle_identifier: &str,
    version: &str,
    minimum_os_version: &str,
) -> Result<Vec<u8>, IosIpaError> {
    if !is_valid_bundle_id(bundle_identifier) {
        return Err(IosIpaError::InvalidBundleMetadata(
            "bundle_identifier must be a valid reverse-DNS identifier",
        ));
    }
    validate_version(version)?;
    if !is_valid_min_system_version(minimum_os_version) {
        return Err(IosIpaError::InvalidBundleMetadata(
            "minimum_os_version must be a dotted numeric iOS version (e.g. 16.0)",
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
    let _ = writeln!(&mut plist, "\t<string>{IOS_BINARY_MEMBER}</string>");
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
    let _ = writeln!(&mut plist, "\t<key>LSRequiresIPhoneOS</key>");
    let _ = writeln!(&mut plist, "\t<true/>");
    let _ = writeln!(&mut plist, "\t<key>MinimumOSVersion</key>");
    let _ = writeln!(&mut plist, "\t<string>{minimum_os_version}</string>");
    let _ = writeln!(&mut plist, "\t<key>UIDeviceFamily</key>");
    let _ = writeln!(&mut plist, "\t<array>");
    let _ = writeln!(&mut plist, "\t\t<integer>1</integer>");
    let _ = writeln!(&mut plist, "\t\t<integer>2</integer>");
    let _ = writeln!(&mut plist, "\t</array>");
    let _ = writeln!(&mut plist, "</dict>");
    let _ = writeln!(&mut plist, "</plist>");
    Ok(plist.into_bytes())
}

/// Validates structural invariants of an iOS `Info.plist`.
fn validate_ios_info_plist_bytes(bytes: &[u8], expected_version: &str) -> Result<(), IosIpaError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| IosIpaError::InvalidInfoPlist("Info.plist must be valid UTF-8"))?;
    if !text.contains("<plist") || !text.contains("</plist>") || !text.contains("<dict>") {
        return Err(IosIpaError::InvalidInfoPlist(
            "Info.plist missing <plist>/<dict> root structure",
        ));
    }
    if !text.contains("<key>CFBundleExecutable</key>")
        || !text.contains(&format!("<string>{IOS_BINARY_MEMBER}</string>"))
    {
        return Err(IosIpaError::InvalidInfoPlist(
            "Info.plist missing CFBundleExecutable=OOT-Universal",
        ));
    }
    if !text.contains("<key>CFBundleIdentifier</key>") {
        return Err(IosIpaError::InvalidInfoPlist(
            "Info.plist missing CFBundleIdentifier",
        ));
    }
    if !text.contains("<key>LSRequiresIPhoneOS</key>") {
        return Err(IosIpaError::InvalidInfoPlist(
            "Info.plist missing LSRequiresIPhoneOS",
        ));
    }
    let expected_ver_tag = format!("<string>{expected_version}</string>");
    if !text.contains("<key>CFBundleShortVersionString</key>") || !text.contains(&expected_ver_tag)
    {
        return Err(IosIpaError::InvalidInfoPlist(
            "Info.plist version does not match package.manifest app_version",
        ));
    }
    Ok(())
}

/// Computes the standard IEEE 802.3 CRC-32 checksum used by ZIP headers.
fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

/// Builds a deterministic stored (uncompressed) ZIP archive from sorted `(zip_path, bytes, mode)` entries.
fn write_deterministic_stored_zip(
    entries: &[(String, Vec<u8>, u32)],
) -> Result<Vec<u8>, IosIpaError> {
    let mut out = Vec::new();
    let mut central_dir = Vec::new();

    for (name, data, mode) in entries {
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| IosIpaError::InvalidZip("ZIP entry filename exceeds 65535 bytes"))?;
        let data_len = u32::try_from(data.len())
            .map_err(|_| IosIpaError::InvalidZip("ZIP entry exceeds 4 GiB limit"))?;
        let local_offset = u32::try_from(out.len())
            .map_err(|_| IosIpaError::InvalidZip("ZIP archive exceeds 4 GiB offset limit"))?;
        let crc = crc32_ieee(data);

        // Local File Header (30 bytes + filename)
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed (2.0)
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // compression: stored
        out.extend_from_slice(&DETERMINISTIC_DOS_TIME.to_le_bytes());
        out.extend_from_slice(&DETERMINISTIC_DOS_DATE.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&data_len.to_le_bytes());
        out.extend_from_slice(&name_len.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra field length
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);

        // Central Directory Header (46 bytes + filename)
        let ext_attrs = (0o100_000u32 | (*mode & 0o777)) << 16;
        central_dir.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central_dir.extend_from_slice(&0x0314u16.to_le_bytes()); // version made by: Unix 2.0
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // flags
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // compression: stored
        central_dir.extend_from_slice(&DETERMINISTIC_DOS_TIME.to_le_bytes());
        central_dir.extend_from_slice(&DETERMINISTIC_DOS_DATE.to_le_bytes());
        central_dir.extend_from_slice(&crc.to_le_bytes());
        central_dir.extend_from_slice(&data_len.to_le_bytes());
        central_dir.extend_from_slice(&data_len.to_le_bytes());
        central_dir.extend_from_slice(&name_len.to_le_bytes());
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // extra len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // comment len
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // disk number start
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central_dir.extend_from_slice(&ext_attrs.to_le_bytes());
        central_dir.extend_from_slice(&local_offset.to_le_bytes());
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = u32::try_from(out.len())
        .map_err(|_| IosIpaError::InvalidZip("ZIP central directory offset overflow"))?;
    let cd_size = u32::try_from(central_dir.len())
        .map_err(|_| IosIpaError::InvalidZip("ZIP central directory size overflow"))?;
    let count = u16::try_from(entries.len())
        .map_err(|_| IosIpaError::InvalidZip("ZIP entry count overflow"))?;

    out.extend_from_slice(&central_dir);

    // End of Central Directory Record (22 bytes)
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // start disk
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // comment len
    Ok(out)
}

/// Reads a little-endian `u16` from `buf` at `offset`.
fn read_u16(buf: &[u8], offset: usize) -> Result<u16, IosIpaError> {
    let slice = buf
        .get(offset..offset + 2)
        .ok_or(IosIpaError::InvalidZip("truncated ZIP u16 field"))?;
    Ok(u16::from_le_bytes([slice[0], slice[1]]))
}

/// Reads a little-endian `u32` from `buf` at `offset`.
fn read_u32(buf: &[u8], offset: usize) -> Result<u32, IosIpaError> {
    let slice = buf
        .get(offset..offset + 4)
        .ok_or(IosIpaError::InvalidZip("truncated ZIP u32 field"))?;
    Ok(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Parses and validates a deterministic stored ZIP archive into `(zip_path, data)` pairs.
fn read_stored_zip(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, IosIpaError> {
    if bytes.len() > MAX_IOS_IPA_BYTES {
        return Err(IosIpaError::OversizedEntry {
            name: "ios.ipa".to_owned(),
            limit: MAX_IOS_IPA_BYTES,
        });
    }
    if bytes.len() < 22 {
        return Err(IosIpaError::InvalidZip("archive shorter than EOCD record"));
    }
    let eocd_off = bytes.len() - 22;
    if read_u32(bytes, eocd_off)? != 0x0605_4B50 {
        return Err(IosIpaError::InvalidZip(
            "missing EOCD signature at end of archive (comments/trailing data forbidden)",
        ));
    }
    if read_u16(bytes, eocd_off + 4)? != 0 || read_u16(bytes, eocd_off + 6)? != 0 {
        return Err(IosIpaError::InvalidZip(
            "multi-disk ZIP archives are forbidden",
        ));
    }
    let disk_entries = read_u16(bytes, eocd_off + 8)? as usize;
    let total_entries = read_u16(bytes, eocd_off + 10)? as usize;
    if disk_entries != total_entries || total_entries == 0 || total_entries > MAX_IOS_ZIP_ENTRIES {
        return Err(IosIpaError::InvalidZip("invalid ZIP entry count"));
    }
    let cd_size = read_u32(bytes, eocd_off + 12)? as usize;
    let cd_off = read_u32(bytes, eocd_off + 16)? as usize;
    let comment_len = read_u16(bytes, eocd_off + 20)? as usize;
    if comment_len != 0 || cd_off.checked_add(cd_size) != Some(eocd_off) {
        return Err(IosIpaError::InvalidZip(
            "central directory bounds do not match EOCD",
        ));
    }

    let mut out = Vec::with_capacity(total_entries);
    let mut cursor = cd_off;
    for _ in 0..total_entries {
        if cursor + 46 > eocd_off || read_u32(bytes, cursor)? != 0x0201_4B50 {
            return Err(IosIpaError::InvalidZip("corrupt central directory header"));
        }
        let flags = read_u16(bytes, cursor + 8)?;
        let method = read_u16(bytes, cursor + 10)?;
        if flags != 0 || method != 0 {
            return Err(IosIpaError::InvalidZip(
                "only unencrypted stored (method 0) ZIP entries are supported",
            ));
        }
        let crc = read_u32(bytes, cursor + 16)?;
        let comp_size = read_u32(bytes, cursor + 20)? as usize;
        let uncomp_size = read_u32(bytes, cursor + 24)? as usize;
        if comp_size != uncomp_size {
            return Err(IosIpaError::InvalidZip(
                "stored ZIP entry compressed/uncompressed size mismatch",
            ));
        }
        let name_len = read_u16(bytes, cursor + 28)? as usize;
        let extra_len = read_u16(bytes, cursor + 30)? as usize;
        let comment_len = read_u16(bytes, cursor + 32)? as usize;
        let ext_attrs = read_u32(bytes, cursor + 38)?;
        let unix_type = (ext_attrs >> 16) & 0o170_000;
        if unix_type == 0o120_000 {
            return Err(IosIpaError::InvalidZip(
                "symlink entries in .ipa are forbidden",
            ));
        }
        let local_off = read_u32(bytes, cursor + 42)? as usize;

        let name_start = cursor + 46;
        let name_end = name_start + name_len;
        if name_end + extra_len + comment_len > eocd_off {
            return Err(IosIpaError::InvalidZip("truncated central directory entry"));
        }
        let name = std::str::from_utf8(&bytes[name_start..name_end])
            .map_err(|_| IosIpaError::InvalidZip("non-UTF-8 ZIP entry filename"))?
            .to_owned();
        cursor = name_end + extra_len + comment_len;

        // Verify matching Local File Header
        if local_off + 30 > cd_off || read_u32(bytes, local_off)? != 0x0403_4B50 {
            return Err(IosIpaError::InvalidZip("corrupt local file header"));
        }
        let l_flags = read_u16(bytes, local_off + 6)?;
        let l_method = read_u16(bytes, local_off + 8)?;
        let l_crc = read_u32(bytes, local_off + 14)?;
        let l_comp = read_u32(bytes, local_off + 18)? as usize;
        let l_uncomp = read_u32(bytes, local_off + 22)? as usize;
        let l_name_len = read_u16(bytes, local_off + 26)? as usize;
        let l_extra_len = read_u16(bytes, local_off + 28)? as usize;
        if l_flags != 0
            || l_method != 0
            || l_crc != crc
            || l_comp != comp_size
            || l_uncomp != uncomp_size
            || l_name_len != name_len
        {
            return Err(IosIpaError::InvalidZip(
                "local header disagrees with central directory",
            ));
        }
        let l_name_start = local_off + 30;
        let l_name_end = l_name_start + l_name_len;
        if bytes.get(l_name_start..l_name_end) != Some(name.as_bytes()) {
            return Err(IosIpaError::InvalidZip(
                "local header filename disagrees with central directory",
            ));
        }
        let data_start = l_name_end + l_extra_len;
        let data_end = data_start
            .checked_add(uncomp_size)
            .ok_or(IosIpaError::InvalidZip("ZIP data offset overflow"))?;
        if data_end > cd_off {
            return Err(IosIpaError::InvalidZip(
                "ZIP entry data overlaps central directory",
            ));
        }
        let data = &bytes[data_start..data_end];
        if crc32_ieee(data) != crc {
            return Err(IosIpaError::InvalidZip("ZIP entry CRC-32 mismatch"));
        }
        out.push((name, data.to_vec()));
    }

    if cursor != eocd_off {
        return Err(IosIpaError::InvalidZip(
            "central directory contains trailing unparsed bytes",
        ));
    }
    Ok(out)
}

/// Validates a non-empty bounded payload slice.
fn check_ios_payload_bounds(
    label: &'static str,
    member_name: &str,
    bytes: &[u8],
    limit: usize,
) -> Result<(), IosIpaError> {
    if bytes.is_empty() {
        return Err(IosIpaError::EmptyPayload(label));
    }
    if bytes.len() > limit {
        return Err(IosIpaError::OversizedEntry {
            name: member_name.to_owned(),
            limit,
        });
    }
    Ok(())
}

/// Builds deterministic `.ipa` ZIP bytes from [`IosIpaInput`] with fixed DOS timestamps,
/// sorted `Payload/OOT-Universal.app/...` entries, embedded `NOTICE.txt`, `Info.plist`,
/// and `package.manifest` (`oot-universal.ios-ipa.v1`).
pub fn build_ios_ipa_bytes(input: &IosIpaInput) -> Result<Vec<u8>, IosIpaError> {
    validate_version(&input.version)?;
    check_ios_payload_bounds(
        "launcher_bin",
        IOS_BINARY_MEMBER,
        &input.launcher_bin,
        MAX_LAUNCHER_BYTES,
    )?;

    let plist_bytes = render_ios_info_plist(
        &input.bundle_identifier,
        &input.version,
        &input.minimum_os_version,
    )?;
    let notice_bytes = EMBEDDED_NOTICE.as_bytes().to_vec();
    check_ios_payload_bounds("notice", IOS_NOTICE_MEMBER, &notice_bytes, MAX_NOTICE_BYTES)?;

    let mut bundle_files: BTreeMap<String, (Vec<u8>, u32)> = BTreeMap::new();
    bundle_files.insert(IOS_INFO_PLIST_MEMBER.to_owned(), (plist_bytes, 0o644));
    bundle_files.insert(IOS_NOTICE_MEMBER.to_owned(), (notice_bytes, 0o644));
    bundle_files.insert(
        IOS_BINARY_MEMBER.to_owned(),
        (input.launcher_bin.clone(), 0o755),
    );

    if let Some(profile) = &input.mobileprovision {
        check_ios_payload_bounds(
            "mobileprovision",
            IOS_MOBILEPROVISION_MEMBER,
            profile,
            MAX_IOS_MOBILEPROVISION_BYTES,
        )?;
        bundle_files.insert(
            IOS_MOBILEPROVISION_MEMBER.to_owned(),
            (profile.clone(), 0o644),
        );
    }
    if let Some(icon) = &input.icon_iphone {
        check_ios_payload_bounds("icon_iphone", IOS_ICON_IPHONE_MEMBER, icon, MAX_ICON_BYTES)?;
        bundle_files.insert(IOS_ICON_IPHONE_MEMBER.to_owned(), (icon.clone(), 0o644));
    }
    if let Some(icon) = &input.icon_ipad {
        check_ios_payload_bounds("icon_ipad", IOS_ICON_IPAD_MEMBER, icon, MAX_ICON_BYTES)?;
        bundle_files.insert(IOS_ICON_IPAD_MEMBER.to_owned(), (icon.clone(), 0o644));
    }

    let mut manifest_entries = BTreeMap::new();
    for (rel, (data, _)) in &bundle_files {
        manifest_entries.insert(
            rel.clone(),
            IosIpaManifestEntry {
                path: rel.clone(),
                size: data.len() as u64,
                sha256: sha256_hex(data),
            },
        );
    }

    let manifest = IosIpaManifest {
        format_version: PACKAGE_FORMAT_VERSION,
        package_id: IOS_IPA_PACKAGE_FORMAT.to_owned(),
        app_version: input.version.clone(),
        r28_note: IOS_R28_RENDERER_NOTE.to_owned(),
        entries: manifest_entries,
    };
    let manifest_bytes = manifest.encode();
    check_ios_payload_bounds(
        "package.manifest",
        IOS_MANIFEST_MEMBER,
        &manifest_bytes,
        MAX_MANIFEST_BYTES,
    )?;
    bundle_files.insert(IOS_MANIFEST_MEMBER.to_owned(), (manifest_bytes, 0o644));

    let obs: Vec<MacosReleaseEntry> = bundle_files
        .iter()
        .map(|(rel, (data, _))| MacosReleaseEntry::regular_file(rel.clone(), data.len() as u64))
        .collect();
    verify_ios_app_bundle_entries(&obs)?;

    let zip_entries: Vec<(String, Vec<u8>, u32)> = bundle_files
        .into_iter()
        .map(|(rel, (data, mode))| (format!("{IOS_IPA_BUNDLE_PREFIX}{rel}"), data, mode))
        .collect();
    write_deterministic_stored_zip(&zip_entries)
}

/// Strictly verifies `.ipa` ZIP bytes against the flat iOS bundle allowlist, `R28`/`M10`
/// contraband blocklist, `Info.plist`, `NOTICE.txt`, and `package.manifest` SHA-256 digests.
pub fn verify_ios_ipa_bytes(bytes: &[u8]) -> Result<VerifiedIosIpa, IosIpaError> {
    let raw_entries = read_stored_zip(bytes)?;
    let mut bundle_map: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    let mut obs = Vec::with_capacity(raw_entries.len());

    for (zip_path, data) in raw_entries {
        let Some(rel) = zip_path.strip_prefix(IOS_IPA_BUNDLE_PREFIX) else {
            return Err(IosIpaError::InvalidZip(
                "all .ipa entries must reside under Payload/OOT-Universal.app/",
            ));
        };
        if bundle_map.contains_key(rel) {
            return Err(IosIpaError::InvalidZip("duplicate entry in .ipa archive"));
        }
        obs.push(MacosReleaseEntry::regular_file(rel, data.len() as u64));
        bundle_map.insert(rel.to_owned(), data);
    }

    let allowlist_report = verify_ios_app_bundle_entries(&obs)?;
    let manifest_bytes = bundle_map
        .remove(IOS_MANIFEST_MEMBER)
        .ok_or(IosIpaError::InvalidManifest("missing package.manifest"))?;
    let manifest = IosIpaManifest::parse(&manifest_bytes)?;
    let manifest_sha256 = sha256_hex(&manifest_bytes);

    let on_disk_set: BTreeSet<&str> = bundle_map.keys().map(String::as_str).collect();
    let manifest_set: BTreeSet<&str> = manifest.entries.keys().map(String::as_str).collect();
    if on_disk_set != manifest_set {
        let extra: Vec<&str> = on_disk_set.difference(&manifest_set).copied().collect();
        let missing: Vec<&str> = manifest_set.difference(&on_disk_set).copied().collect();
        return Err(IosIpaError::ManifestFileSetMismatch(format!(
            "extra={extra:?}, missing={missing:?}"
        )));
    }

    let mut members = BTreeMap::new();
    for (rel, entry) in &manifest.entries {
        let data = bundle_map
            .remove(rel)
            .ok_or_else(|| IosIpaError::ManifestFileSetMismatch(rel.clone()))?;
        if data.len() as u64 != entry.size {
            return Err(IosIpaError::SizeMismatch {
                name: rel.clone(),
                expected: entry.size,
                actual: data.len(),
            });
        }
        let actual_sha = sha256_hex(&data);
        if actual_sha != entry.sha256 {
            return Err(IosIpaError::DigestMismatch { name: rel.clone() });
        }
        if rel == IOS_NOTICE_MEMBER && data.as_slice() != EMBEDDED_NOTICE.as_bytes() {
            return Err(IosIpaError::NoticeMismatch);
        }
        if rel == IOS_INFO_PLIST_MEMBER {
            validate_ios_info_plist_bytes(&data, &manifest.app_version)?;
        }
        members.insert(
            rel.clone(),
            VerifiedMacosMember {
                path: rel.clone(),
                size: entry.size,
                sha256: actual_sha,
                bytes: data,
            },
        );
    }

    Ok(VerifiedIosIpa {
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

/// Builds, verifies, and atomically writes a deterministic iOS `.ipa` file to `output_path`.
pub fn write_ios_ipa_file(
    input: &IosIpaInput,
    output_path: &Path,
) -> Result<VerifiedIosIpa, IosIpaError> {
    let bytes = build_ios_ipa_bytes(input)?;
    let verified = verify_ios_ipa_bytes(&bytes)?;
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    write_atomic_regular(output_path, &bytes, 0o644)?;
    Ok(verified)
}

/// Reads a bounded regular `.ipa` file without following symlinks and verifies it.
pub fn verify_ios_ipa_file(path: &Path) -> Result<VerifiedIosIpa, IosIpaError> {
    let bytes = read_regular_bounded(path, MAX_IOS_IPA_BYTES)?;
    verify_ios_ipa_bytes(&bytes)
}

/// Outcome of an `M19` save-backup-gated iOS re-sign/install operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IosResignBackupOutcome {
    /// Result of [`run_ios_signing_and_install`].
    pub report: IosResignReport,
    /// Verified save-backup directory created before re-signing, when saves existed (`M19`).
    pub save_backup_root: Option<PathBuf>,
}

/// Errors returned by [`resign_ios_with_verified_backup`].
#[derive(Debug)]
pub enum IosResignBackupError {
    /// Container layout validation failed (`M10` path-free).
    Layout(MacosPathError),
    /// Creating or verifying the pre-resign save backup failed (`M19`), so re-signing did not run.
    BackupFailed(String),
    /// Signing/install runner returned an error (`M10` scrubbed).
    Signing(SigningRunnerError),
}

impl fmt::Display for IosResignBackupError {
    /// Formats a path-free diagnostic for backup-gated iOS re-signing (`M10`, `M19`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Layout(e) => write!(f, "iOS container layout error: {e}"),
            Self::BackupFailed(msg) => write!(f, "pre-resign save backup failed: {msg}"),
            Self::Signing(e) => write!(f, "iOS signing runner failed: {e}"),
        }
    }
}

impl std::error::Error for IosResignBackupError {}

/// Returns `true` when `dir` exists and contains at least one regular file (recursively).
fn dir_has_regular_files(dir: &Path) -> std::io::Result<bool> {
    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Ok(false);
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let cmeta = fs::symlink_metadata(&path)?;
        if cmeta.file_type().is_symlink() {
            continue;
        }
        if cmeta.is_file() {
            return Ok(true);
        }
        if cmeta.is_dir() && dir_has_regular_files(&path)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Gates an iOS 7-day re-sign or app update behind a verified save backup (`M19`) and
/// best-effort `R14` backup retention before invoking [`run_ios_signing_and_install`].
///
/// If the container's `saves` directory contains regular files, [`run_after_verified_backup`]
/// creates and verifies a snapshot in `backups` before the signing runner is invoked at all;
/// if the backup fails, the runner is never called.
pub fn resign_ios_with_verified_backup<R: SigningCommandRunner>(
    container_root: &Path,
    app_group_root: Option<&Path>,
    request: &IosResignRequest,
    runner: &mut R,
) -> Result<IosResignBackupOutcome, IosResignBackupError> {
    let layout = resolve_ios_container_layout(container_root, app_group_root)
        .map_err(IosResignBackupError::Layout)?;

    let has_saves = dir_has_regular_files(&layout.saves)
        .map_err(|e| IosResignBackupError::BackupFailed(e.kind().to_string()))?;

    if !has_saves {
        let report =
            run_ios_signing_and_install(request, runner).map_err(IosResignBackupError::Signing)?;
        return Ok(IosResignBackupOutcome {
            report,
            save_backup_root: None,
        });
    }

    let limits = BackupLimits::default();
    fs::create_dir_all(&layout.backups)
        .map_err(|e| IosResignBackupError::BackupFailed(e.kind().to_string()))?;

    let gated = match run_after_verified_backup(&layout.saves, &layout.backups, &limits, || {
        run_ios_signing_and_install(request, runner)
    }) {
        Ok(success) => success,
        Err(oot_saves::UpdateError::Backup(err)) => {
            return Err(IosResignBackupError::BackupFailed(err.to_string()));
        }
        Err(oot_saves::UpdateError::Update {
            backup_root, error, ..
        }) => {
            if let Ok(lock) = SaveRootLock::acquire(&layout.lock_file, &layout.saves) {
                let policy = RetentionPolicy::default();
                let now = std::time::SystemTime::now();
                let _ = prune_backups(
                    &lock,
                    &layout.backups,
                    Some(&backup_root),
                    &[],
                    &policy,
                    &limits,
                    now,
                );
            }
            return Err(IosResignBackupError::Signing(error));
        }
    };

    let backup_root = gated.backup_root;
    if let Ok(lock) = SaveRootLock::acquire(&layout.lock_file, &layout.saves) {
        let policy = RetentionPolicy::default();
        let now = std::time::SystemTime::now();
        for _ in 0..8 {
            match prune_backups(
                &lock,
                &layout.backups,
                Some(&backup_root),
                &[],
                &policy,
                &limits,
                now,
            ) {
                Ok(report) if report.truncated => continue,
                _ => break,
            }
        }
    }

    Ok(IosResignBackupOutcome {
        report: gated.value,
        save_backup_root: Some(backup_root),
    })
}
