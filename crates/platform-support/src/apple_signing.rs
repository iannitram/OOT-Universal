// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
// Copyright (c) 2026 seedds
// Copyright (c) 2026 jhaizhou
// Copyright (c) 2026 LNPANDY and NX2Apple contributors
// Adapted from LNPANDY/NX2Apple frontend/Sources/NXCore/BuildFailureClassifier.swift
// and ShellInstall.swift at 02a1faf68adad8dc86a0c5ed73464816c28f32b9.
// See licenses/nx2apple-MIT.txt.
//! Pure table-driven classifier and 3-step signing retry planner for Apple
//! `xcodebuild`, `codesign`, and `devicectl` diagnostics.
//!
//! ## Remaining / Implementation Guide (`U11`, `M17`)
//! - **Implemented today:** Pure-Rust diagnostic classifier (`classify_apple_signing_error`),
//!   deterministic 3-step signing retry planner (`build_signing_retry_plan`,
//!   `decide_next_signing_step`), and the 3-step signing & 7-day re-sign runner abstraction
//!   (`SigningCommandRunner`, `SystemSigningCommandRunner`, `run_ios_signing_and_install`)
//!   with staged `.mobileprovision` rollback and `M10` diagnostic scrubbing.
//! - **Remaining (`M17`):** Physical iPhone/iPad verification proving free-Apple-ID cable
//!   install, controller play, expiry warning, and 7-day re-sign on owner hardware.
//! - **Invariants to preserve:** `M10` (never log Apple ID credentials, signing certificates,
//!   or raw host paths in diagnostics) and `#![forbid(unsafe_code)]`.

use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Apple Developer Portal error code for the 10-App-ID rolling 7-day cap on free accounts.
pub const APPLE_ERROR_CODE_APP_ID_LIMIT: i32 = 9120;

/// Apple device installation error code for the 3-active-apps sideload limit on free accounts.
pub const APPLE_ERROR_CODE_FREE_APP_LIMIT: i32 = -36607;

/// Classified failure category from `xcodebuild`, `codesign`, or `devicectl` output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppleSigningFailureKind {
    /// Free Apple ID hit the 10-App-ID rolling 7-day registration limit (`9120`).
    FreeAccountAppIdLimit,
    /// Free Apple ID hit the 3-installed-apps per-device sideloading limit (`-36607`).
    FreeAccountThreeAppLimit,
    /// Provisioning profile has expired and must be renewed.
    ExpiredProvisioningProfile,
    /// Required provisioning profile is missing.
    MissingProvisioningProfile,
    /// Primary bundle identifier is already registered to another Apple Developer team.
    BundleIdTakenByAnotherTeam,
    /// Provisioning profile lacks the optional `Increased Memory Limit` capability.
    MissingIncreasedMemoryCapability,
    /// Signing certificate is untrusted in Keychain or on the iOS device.
    UntrustedDeveloperCertificate,
    /// Target iPhone or iPad is passcode-locked during installation.
    LockedDevice,
    /// iOS/iPadOS Developer Mode is disabled on the target device.
    DeveloperModeDisabled,
    /// No Apple ID is signed into Xcode or the session has expired.
    NoSigningAccount,
    /// Resource fork, Finder info, or exFAT `._` detritus blocked `codesign`.
    ResourceForkOrDetritus,
    /// Xcode's downloadable `MetalToolchain` component is missing.
    MissingMetalToolchain,
    /// Host or target device volume ran out of disk space.
    DiskFull,
    /// Unrecognized signing or device error output.
    Unknown,
}

/// Structured diagnosis produced by [`classify_apple_signing_error`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppleSigningDiagnosis {
    /// Classified root-cause category.
    pub kind: AppleSigningFailureKind,
    /// Matched Apple numeric status code when applicable (`9120` or `-36607`).
    pub error_code: Option<i32>,
    /// Optional extracted detail (such as an ISO reset date `YYYY-MM-DD` for `9120`).
    pub detail: Option<String>,
    /// Most specific trimmed log line matching the diagnosis.
    pub matched_line: Option<String>,
}

/// Stage in the 3-step Apple signing retry progression adapted from `ShellInstall.swift`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SigningRetryStep {
    /// Step 1: sign with the primary bundle identifier and full entitlements.
    Step1PrimaryWithMemoryEntitlement,
    /// Step 2: retry under `<base>.<team_id>` with full entitlements.
    Step2TeamVariantWithMemoryEntitlement,
    /// Step 3: retry without `com.apple.developer.kernel.increased-memory-limit`.
    Step3FallbackWithoutMemoryEntitlement,
}

/// Concrete inputs for one step in the 3-step Apple signing retry plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigningAttemptSpec {
    /// Step index in the 3-step retry plan.
    pub step: SigningRetryStep,
    /// `PRODUCT_BUNDLE_IDENTIFIER` passed to `xcodebuild` / `codesign`.
    pub bundle_identifier: String,
    /// Apple `DEVELOPMENT_TEAM` identifier.
    pub team_identifier: String,
    /// Whether `com.apple.developer.kernel.increased-memory-limit` is requested.
    pub request_increased_memory_limit: bool,
    /// Whether `-allowProvisioningUpdates` is enabled.
    pub allow_provisioning_updates: bool,
}

/// Next-action decision after one signing attempt fails.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SigningRetryDecision {
    /// Advance to the next step in the 3-step signing retry plan.
    RetryWithStep(SigningRetryStep),
    /// Stop immediately and roll back staged provisioning profiles.
    AbortAndRollback {
        /// Root failure category that precluded further retries.
        reason: AppleSigningFailureKind,
    },
}

/// Validation errors when constructing a 3-step Apple signing retry plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigningPlanError {
    /// Base bundle identifier was empty or malformed.
    InvalidBundleId,
    /// Apple Team Identifier was empty or non-alphanumeric.
    InvalidTeamId,
}

impl fmt::Display for SigningPlanError {
    /// Formats a plain-language validation error for signing retry plan inputs.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBundleId => f.write_str("invalid reverse-DNS Apple bundle identifier"),
            Self::InvalidTeamId => f.write_str("invalid Apple team identifier"),
        }
    }
}

impl std::error::Error for SigningPlanError {}

/// Builds the deterministic 3-step signing retry plan for `base_bundle_id` and `team_id`.
pub fn build_signing_retry_plan(
    base_bundle_id: &str,
    team_id: &str,
) -> Result<[SigningAttemptSpec; 3], SigningPlanError> {
    if !is_valid_bundle_id(base_bundle_id) {
        return Err(SigningPlanError::InvalidBundleId);
    }
    if team_id.is_empty() || !team_id.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(SigningPlanError::InvalidTeamId);
    }
    let suffix = format!(".{team_id}");
    let base = base_bundle_id
        .strip_suffix(&suffix)
        .unwrap_or(base_bundle_id);
    if !is_valid_bundle_id(base) {
        return Err(SigningPlanError::InvalidBundleId);
    }
    let variant = format!("{base}.{team_id}");
    let mk = |step, id: String, mem| SigningAttemptSpec {
        step,
        bundle_identifier: id,
        team_identifier: team_id.to_owned(),
        request_increased_memory_limit: mem,
        allow_provisioning_updates: true,
    };
    Ok([
        mk(
            SigningRetryStep::Step1PrimaryWithMemoryEntitlement,
            base.to_owned(),
            true,
        ),
        mk(
            SigningRetryStep::Step2TeamVariantWithMemoryEntitlement,
            variant.clone(),
            true,
        ),
        mk(
            SigningRetryStep::Step3FallbackWithoutMemoryEntitlement,
            variant,
            false,
        ),
    ])
}

/// Decides which step of the 3-step signing retry plan to execute next.
pub fn decide_next_signing_step(
    current_step: SigningRetryStep,
    diagnosis: &AppleSigningDiagnosis,
) -> SigningRetryDecision {
    match (current_step, diagnosis.kind) {
        (
            SigningRetryStep::Step1PrimaryWithMemoryEntitlement,
            AppleSigningFailureKind::BundleIdTakenByAnotherTeam
            | AppleSigningFailureKind::MissingProvisioningProfile,
        ) => SigningRetryDecision::RetryWithStep(
            SigningRetryStep::Step2TeamVariantWithMemoryEntitlement,
        ),
        (
            SigningRetryStep::Step1PrimaryWithMemoryEntitlement
            | SigningRetryStep::Step2TeamVariantWithMemoryEntitlement,
            AppleSigningFailureKind::MissingIncreasedMemoryCapability,
        ) => SigningRetryDecision::RetryWithStep(
            SigningRetryStep::Step3FallbackWithoutMemoryEntitlement,
        ),
        (_, reason) => SigningRetryDecision::AbortAndRollback { reason },
    }
}

/// Ordered phrase-matching rules evaluated before generic trailing profile messages.
const PHRASE_RULES: &[(AppleSigningFailureKind, &[&str])] = &[
    (
        AppleSigningFailureKind::DeveloperModeDisabled,
        &[
            "developer mode disabled",
            "developer mode is disabled",
            "developer mode not enabled",
            "developer mode is not enabled",
            "developer-mode is disabled",
        ],
    ),
    (
        AppleSigningFailureKind::LockedDevice,
        &[
            "device is locked",
            "devicelocked",
            "unlock your device",
            "device must be unlocked",
            "passcode protected",
            "0xe800001a",
        ],
    ),
    (
        AppleSigningFailureKind::NoSigningAccount,
        &[
            "no accounts: add a new account in accounts settings",
            "no account for team",
            "your session has expired",
            "please log in",
            "is not signed in",
        ],
    ),
];

/// Post-limit phrase rules for certificates, entitlements, profiles, and toolchain errors.
const SECONDARY_RULES: &[(AppleSigningFailureKind, &[&str])] = &[
    (
        AppleSigningFailureKind::UntrustedDeveloperCertificate,
        &[
            "untrusted developer",
            "has not been explicitly trusted by the user",
            "verify the developer app certificate",
            "certificate is not trusted",
            "cssmerr_tp_not_trusted",
            "the identity used to sign the executable is no longer valid",
            "0xe8008018",
        ],
    ),
    (
        AppleSigningFailureKind::MissingIncreasedMemoryCapability,
        &[
            "doesn't include the increased memory limit capability",
            "doesn't include the com.apple.developer.kernel.increased-memory-limit entitlement",
        ],
    ),
    (
        AppleSigningFailureKind::BundleIdTakenByAnotherTeam,
        &["cannot be registered to your development team"],
    ),
    (
        AppleSigningFailureKind::ExpiredProvisioningProfile,
        &[
            "profile has expired",
            "expired provisioning profile",
            "0xe8008011",
        ],
    ),
    (
        AppleSigningFailureKind::MissingProvisioningProfile,
        &[
            "no profiles for '",
            "no matching provisioning profiles found",
            "requires a provisioning profile",
            "doesn't include provisioning profile",
            "a valid provisioning profile for this executable was not found",
        ],
    ),
    (
        AppleSigningFailureKind::ResourceForkOrDetritus,
        &["resource fork, finder information, or similar detritus not allowed"],
    ),
    (
        AppleSigningFailureKind::MissingMetalToolchain,
        &[
            "the metal compiler does not run",
            "cannot execute tool 'metal'",
            "missing metal toolchain",
            "xcodebuild -downloadcomponent metaltoolchain",
            "metal-tt is not available",
        ],
    ),
    (
        AppleSigningFailureKind::DiskFull,
        &["no space left on device"],
    ),
];

/// Classifies combined stdout/stderr from `xcodebuild`, `codesign`, or `devicectl`.
pub fn classify_apple_signing_error(log: &str) -> AppleSigningDiagnosis {
    for &(kind, phrases) in PHRASE_RULES {
        if let Some(line) = last_line_matching(log, |l| any_ci(l, phrases)) {
            return diag(kind, None, None, Some(line));
        }
    }
    if let Some(line) = last_line_matching(log, is_app_id_limit_9120) {
        let reset_date = extract_iso_reset_date(&line).or_else(|| extract_iso_reset_date(log));
        return diag(
            AppleSigningFailureKind::FreeAccountAppIdLimit,
            Some(APPLE_ERROR_CODE_APP_ID_LIMIT),
            reset_date,
            Some(line),
        );
    }
    if let Some(line) = last_line_matching(log, is_free_three_app_limit) {
        return diag(
            AppleSigningFailureKind::FreeAccountThreeAppLimit,
            Some(APPLE_ERROR_CODE_FREE_APP_LIMIT),
            None,
            Some(line),
        );
    }
    for &(kind, phrases) in SECONDARY_RULES {
        if let Some(line) = last_line_matching(log, |l| {
            any_ci(l, phrases)
                || (kind == AppleSigningFailureKind::ExpiredProvisioningProfile
                    && contains_ci(l, "provisioning profile")
                    && contains_ci(l, "expired"))
        }) {
            return diag(kind, None, None, Some(line));
        }
    }
    diag(
        AppleSigningFailureKind::Unknown,
        None,
        None,
        log.lines()
            .map(str::trim)
            .rfind(|l| !l.is_empty())
            .map(str::to_owned),
    )
}

/// Constructs an [`AppleSigningDiagnosis`].
fn diag(
    kind: AppleSigningFailureKind,
    error_code: Option<i32>,
    detail: Option<String>,
    matched_line: Option<String>,
) -> AppleSigningDiagnosis {
    AppleSigningDiagnosis {
        kind,
        error_code,
        detail,
        matched_line,
    }
}

/// Validates a reverse-DNS bundle identifier with `>= 2` `[A-Za-z0-9-]+` segments.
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

/// Finds the last trimmed non-empty line satisfying `pred`.
fn last_line_matching(log: &str, pred: impl Fn(&str) -> bool) -> Option<String> {
    log.lines()
        .map(str::trim)
        .rfind(|l| !l.is_empty() && pred(l))
        .map(str::to_owned)
}

/// Matches Apple error `9120` and 10-App-IDs-per-7-days messages.
fn is_app_id_limit_9120(text: &str) -> bool {
    any_ci(
        text,
        &[
            "maximum app id limit",
            "maximumappidlimitreached",
            "more than 10 app ids",
            "up to 10 app ids every 7 days",
        ],
    ) || (contains_ci(text, "10 app ids")
        && (contains_ci(text, "7 day") || contains_ci(text, "7-day")))
        || has_bounded_9120_code(text)
}

/// Checks for an explicit bounded `9120` error-code association.
fn has_bounded_9120_code(text: &str) -> bool {
    const PATTERNS: &[&str] = &[
        "code=9120",
        "code = 9120",
        "code: 9120",
        "code 9120",
        "error 9120",
        "errorcode=9120",
        "errorcode = 9120",
        "resultcode=9120",
        "resultcode = 9120",
        "(9120)",
    ];
    let tb = text.as_bytes();
    PATTERNS.iter().any(|&pat| {
        let pb = pat.as_bytes();
        pb.len() <= tb.len()
            && (0..=tb.len() - pb.len()).any(|i| {
                tb[i..i + pb.len()].eq_ignore_ascii_case(pb)
                    && (i == 0 || !tb[i - 1].is_ascii_alphanumeric())
                    && (i + pb.len() == tb.len() || !tb[i + pb.len()].is_ascii_digit())
            })
    })
}

/// Matches free-account 3-active-apps limit (`-36607` / `0xe8008021`).
fn is_free_three_app_limit(text: &str) -> bool {
    has_int_token(text, "-36607")
        || any_ci(
            text,
            &[
                "0xe8008021",
                "maximum number of installed apps",
                "maximum number of apps for free development profiles",
                "maximum number of provisioning profiles",
                "maximum number of provisioned ios devices",
            ],
        )
}

/// Extracts an ISO `YYYY-MM-DD` date preceded by reset/expiry keywords on the same line.
fn extract_iso_reset_date(log: &str) -> Option<String> {
    let b = log.as_bytes();
    if b.len() < 10 {
        return None;
    }
    for i in 0..=b.len() - 10 {
        let w = &b[i..i + 10];
        if !(w[0..4].iter().all(u8::is_ascii_digit)
            && w[4] == b'-'
            && w[5..7].iter().all(u8::is_ascii_digit)
            && w[7] == b'-'
            && w[8..10].iter().all(u8::is_ascii_digit))
        {
            continue;
        }
        let line_start = b[..i]
            .iter()
            .rposition(|&c| c == b'\n' || c == b'\r')
            .map_or(0, |p| p + 1);
        let is_leading_timestamp = b[line_start..i].iter().all(u8::is_ascii_whitespace)
            && b.len() >= i + 19
            && b[i + 10] == b' '
            && b[i + 11..i + 13].iter().all(u8::is_ascii_digit)
            && b[i + 13] == b':'
            && b[i + 14..i + 16].iter().all(u8::is_ascii_digit)
            && b[i + 16] == b':'
            && b[i + 17..i + 19].iter().all(u8::is_ascii_digit);
        if is_leading_timestamp {
            continue;
        }
        let lookback_start = line_start.max(i.saturating_sub(48));
        if [
            b"expir".as_slice(),
            b"free",
            b"avail",
            b"reset",
            b"try again",
            b"until",
        ]
        .iter()
        .any(|n| {
            b[lookback_start..i]
                .windows(n.len())
                .any(|win| win.eq_ignore_ascii_case(n))
        }) {
            return std::str::from_utf8(w).ok().map(str::to_owned);
        }
    }
    None
}

/// Checks whether integer `tok` appears with valid token boundaries.
fn has_int_token(text: &str, tok: &str) -> bool {
    let (tb, nb) = (text.as_bytes(), tok.as_bytes());
    let starts_with_minus = nb.first() == Some(&b'-');
    nb.len() <= tb.len()
        && (0..=tb.len() - nb.len()).any(|i| {
            &tb[i..i + nb.len()] == nb
                && (i == 0
                    || if starts_with_minus {
                        !tb[i - 1].is_ascii_alphanumeric()
                            && !matches!(tb[i - 1], b'_' | b'-' | b'/')
                    } else {
                        !tb[i - 1].is_ascii_digit()
                    })
                && (i + nb.len() == tb.len() || !tb[i + nb.len()].is_ascii_digit())
        })
}

/// Checks whether `haystack` contains any phrase in `needles` ASCII case-insensitively.
fn any_ci(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| contains_ci(haystack, n))
}

/// ASCII case-insensitive substring check.
fn contains_ci(haystack: &str, needle: &str) -> bool {
    !needle.is_empty()
        && haystack
            .as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

/// Maximum permitted signing command timeout (15 minutes).
pub const MAX_SIGNING_TIMEOUT_SECS: u64 = 900;

/// Subprocess invocation request passed to a [`SigningCommandRunner`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigningCommandRequest {
    /// Executable program name (e.g. `codesign`, `xcrun`, or `xcodebuild`).
    pub program: String,
    /// Ordered command-line arguments.
    pub args: Vec<String>,
    /// Bounded execution timeout.
    pub timeout: Duration,
}

/// Captured output from one [`SigningCommandRunner::run`] invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigningCommandOutput {
    /// Process exit status code (`0` on success, `-1` if terminated by signal or timeout).
    pub exit_code: i32,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
    /// `true` when the command was terminated after exceeding [`SigningCommandRequest::timeout`].
    pub timed_out: bool,
}

/// Errors returned by [`SigningCommandRunner`] or [`run_ios_signing_and_install`].
///
/// All `Display` output is `M10`-scrubbed of raw host paths and credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SigningRunnerError {
    /// Live Apple signing commands require a macOS host (`xcodebuild`/`codesign`/`xcrun`).
    UnsupportedHost,
    /// One or more [`IosResignRequest`] fields failed validation.
    InvalidRequest(&'static str),
    /// Base bundle identifier or team identifier failed [`build_signing_retry_plan`].
    Plan(SigningPlanError),
    /// Spawning the requested signing tool failed.
    SpawnFailed(String),
    /// Reading output or waiting on the signing tool failed.
    Io(String),
    /// Rolling back a staged `.mobileprovision` file failed.
    RollbackFailed(String),
}

impl fmt::Display for SigningRunnerError {
    /// Formats a path-free, credential-free diagnostic (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedHost => {
                f.write_str("live Apple signing commands are only supported on macOS hosts")
            }
            Self::InvalidRequest(reason) => write!(f, "invalid iOS signing request: {reason}"),
            Self::Plan(err) => write!(f, "invalid iOS signing plan: {err}"),
            Self::SpawnFailed(msg) => {
                write!(
                    f,
                    "failed to spawn signing command: {}",
                    scrub_signing_diagnostics(msg)
                )
            }
            Self::Io(msg) => {
                write!(
                    f,
                    "signing command I/O error: {}",
                    scrub_signing_diagnostics(msg)
                )
            }
            Self::RollbackFailed(msg) => {
                write!(
                    f,
                    "failed to roll back staged provisioning profile: {}",
                    scrub_signing_diagnostics(msg)
                )
            }
        }
    }
}

impl std::error::Error for SigningRunnerError {
    /// Returns the wrapped [`SigningPlanError`] when present.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Plan(err) => Some(err),
            _ => None,
        }
    }
}

impl From<SigningPlanError> for SigningRunnerError {
    /// Wraps a [`SigningPlanError`] into [`SigningRunnerError::Plan`].
    fn from(err: SigningPlanError) -> Self {
        Self::Plan(err)
    }
}

/// Abstraction over executing Apple signing and device-install commands (`codesign`, `xcrun`,
/// `xcodebuild`) so host-side tests can drive the full 3-step retry and rollback state machine
/// deterministically without physical iPhone/iPad hardware (`M17` remains gated on real hardware).
pub trait SigningCommandRunner {
    /// Executes `req` with its bounded timeout and returns captured output.
    fn run(
        &mut self,
        req: &SigningCommandRequest,
    ) -> Result<SigningCommandOutput, SigningRunnerError>;
}

/// Real host signing command runner backed by `std::process::Command` on macOS.
///
/// On non-macOS hosts, [`SigningCommandRunner::run`] always returns
/// [`SigningRunnerError::UnsupportedHost`].
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemSigningCommandRunner;

impl SigningCommandRunner for SystemSigningCommandRunner {
    /// Spawns `codesign`/`xcrun`/`xcodebuild` on macOS with a bounded timeout, or returns
    /// [`SigningRunnerError::UnsupportedHost`] on non-macOS targets.
    fn run(
        &mut self,
        req: &SigningCommandRequest,
    ) -> Result<SigningCommandOutput, SigningRunnerError> {
        #[cfg(not(target_os = "macos"))]
        {
            let _ = req;
            Err(SigningRunnerError::UnsupportedHost)
        }
        #[cfg(target_os = "macos")]
        {
            use std::io::Read;
            use std::process::{Command, Stdio};
            use std::thread;
            use std::time::Instant;

            if !matches!(req.program.as_str(), "xcodebuild" | "codesign" | "xcrun") {
                return Err(SigningRunnerError::InvalidRequest(
                    "program must be xcodebuild, codesign, or xcrun",
                ));
            }
            let mut child = Command::new(&req.program)
                .args(&req.args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| SigningRunnerError::SpawnFailed(e.kind().to_string()))?;

            let mut stdout_pipe = child.stdout.take();
            let mut stderr_pipe = child.stderr.take();
            let stdout_handle = thread::spawn(move || {
                let mut buf = Vec::new();
                if let Some(mut pipe) = stdout_pipe.take() {
                    let _ = pipe.take(1024 * 1024).read_to_end(&mut buf);
                }
                String::from_utf8_lossy(&buf).into_owned()
            });
            let stderr_handle = thread::spawn(move || {
                let mut buf = Vec::new();
                if let Some(mut pipe) = stderr_pipe.take() {
                    let _ = pipe.take(1024 * 1024).read_to_end(&mut buf);
                }
                String::from_utf8_lossy(&buf).into_owned()
            });

            let deadline = Instant::now() + req.timeout;
            let mut timed_out = false;
            let exit_code = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status.code().unwrap_or(-1),
                    Ok(None) => {
                        if Instant::now() >= deadline {
                            timed_out = true;
                            let _ = child.kill();
                            let _ = child.wait();
                            break -1;
                        }
                        thread::sleep(Duration::from_millis(25));
                    }
                    Err(e) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        return Err(SigningRunnerError::Io(e.kind().to_string()));
                    }
                }
            };

            let stdout = stdout_handle.join().unwrap_or_default();
            let stderr = stderr_handle.join().unwrap_or_default();
            Ok(SigningCommandOutput {
                exit_code,
                stdout,
                stderr,
                timed_out,
            })
        }
    }
}

/// Inputs for driving the 3-step iOS signing & 7-day re-sign install pipeline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IosResignRequest {
    /// Path to the staged flat `OOT-Universal.app` bundle directory.
    pub app_bundle_dir: PathBuf,
    /// Primary reverse-DNS bundle identifier (e.g. `io.github.iannitram.oot-universal`).
    pub base_bundle_id: String,
    /// Apple Developer `DEVELOPMENT_TEAM` identifier.
    pub team_id: String,
    /// Target iPhone/iPad UDID passed to `xcrun devicectl device install app`.
    pub device_udid: String,
    /// Optional staged `embedded.mobileprovision` path to roll back on abort.
    pub staged_mobileprovision: Option<PathBuf>,
    /// Code-signing identity label passed to `codesign --sign`.
    pub signing_identity: String,
    /// Per-command timeout in seconds (`1..=900`).
    pub timeout_secs: u64,
}

/// Audit record for one executed step in [`run_ios_signing_and_install`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IosResignAttemptRecord {
    /// Executed step from the 3-step retry plan.
    pub step: SigningRetryStep,
    /// `PRODUCT_BUNDLE_IDENTIFIER` used for this attempt.
    pub bundle_identifier: String,
    /// Whether `com.apple.developer.kernel.increased-memory-limit` was requested.
    pub request_increased_memory_limit: bool,
    /// `true` if both signing and device installation succeeded on this attempt.
    pub succeeded: bool,
    /// Classified, `M10`-scrubbed diagnosis when the attempt failed.
    pub diagnosis: Option<AppleSigningDiagnosis>,
}

/// Consolidated outcome of [`run_ios_signing_and_install`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IosResignReport {
    /// Ordered record of every signing/install attempt executed (1 to 3 entries).
    pub attempts: Vec<IosResignAttemptRecord>,
    /// Bundle identifier that succeeded, if installation completed.
    pub final_bundle_id: Option<String>,
    /// `true` if a staged `.mobileprovision` file was removed during `AbortAndRollback`.
    pub profile_rolled_back: bool,
    /// `true` if signing and `devicectl` installation both succeeded.
    pub installed: bool,
}

/// Scrubs host filesystem paths, email addresses / Apple IDs, and credential-like tokens from
/// signing diagnostics (`M10`).
pub fn scrub_signing_diagnostics(raw: &str) -> String {
    let mut scrubbed_tokens = Vec::new();
    for token in raw.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        if lower.contains('@') {
            scrubbed_tokens.push("<redacted-account>");
        } else if lower.contains("password=")
            || lower.contains("token=")
            || lower.contains("secret=")
            || lower.contains("bearer")
            || lower.contains("apikey=")
            || lower.contains("api_key=")
        {
            scrubbed_tokens.push("<redacted-credential>");
        } else if token.contains('/')
            || token.contains('\\')
            || token.contains('~')
            || (token.len() >= 2
                && token.as_bytes()[0].is_ascii_alphabetic()
                && token.as_bytes()[1] == b':')
        {
            scrubbed_tokens.push("<redacted-path>");
        } else {
            scrubbed_tokens.push(token);
        }
    }
    scrubbed_tokens.join(" ")
}

/// Validates a path argument in [`IosResignRequest`] for non-emptiness, no control bytes, and no `..`.
fn validate_resign_path(path: &Path, label: &'static str) -> Result<(), SigningRunnerError> {
    let raw = path.as_os_str().as_encoded_bytes();
    if raw.is_empty() || raw.iter().any(|&b| b <= 0x1f) {
        return Err(SigningRunnerError::InvalidRequest(label));
    }
    if path.components().any(|c| {
        matches!(c, Component::ParentDir) || matches!(c, Component::Normal(s) if s == "..")
    }) {
        return Err(SigningRunnerError::InvalidRequest(label));
    }
    Ok(())
}

/// Removes a staged `.mobileprovision` file without following symlinks on `AbortAndRollback`.
fn rollback_staged_mobileprovision(path: Option<&Path>) -> Result<bool, SigningRunnerError> {
    let Some(profile_path) = path else {
        return Ok(false);
    };
    match std::fs::symlink_metadata(profile_path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(SigningRunnerError::RollbackFailed(
                    "staged provisioning profile is not a regular file".to_owned(),
                ));
            }
            std::fs::remove_file(profile_path)
                .map_err(|e| SigningRunnerError::RollbackFailed(e.kind().to_string()))?;
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(SigningRunnerError::RollbackFailed(err.kind().to_string())),
    }
}

/// Scrubs `matched_line` in a classified [`AppleSigningDiagnosis`] so no raw host paths or
/// Apple IDs leak into [`IosResignReport`] (`M10`).
fn scrub_diagnosis(mut diagnosis: AppleSigningDiagnosis) -> AppleSigningDiagnosis {
    diagnosis.matched_line = diagnosis
        .matched_line
        .as_deref()
        .map(scrub_signing_diagnostics);
    diagnosis
}

/// Drives the deterministic 3-step Apple signing and `devicectl` install/7-day re-sign workflow.
///
/// Uses [`build_signing_retry_plan`], [`classify_apple_signing_error`], and
/// [`decide_next_signing_step`] to advance from Step 1 -> Step 2 (team bundle-ID variant) ->
/// Step 3 (without `Increased Memory Limit`), rolling back `staged_mobileprovision` on
/// [`SigningRetryDecision::AbortAndRollback`] and scrubbing credentials/host paths (`M10`).
pub fn run_ios_signing_and_install<R: SigningCommandRunner>(
    request: &IosResignRequest,
    runner: &mut R,
) -> Result<IosResignReport, SigningRunnerError> {
    validate_resign_path(&request.app_bundle_dir, "app_bundle_dir is invalid")?;
    if let Some(staged) = request.staged_mobileprovision.as_deref() {
        validate_resign_path(staged, "staged_mobileprovision is invalid")?;
    }
    if request.device_udid.is_empty()
        || !request
            .device_udid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(SigningRunnerError::InvalidRequest(
            "device_udid must be non-empty ASCII alphanumeric/hyphen",
        ));
    }
    if request.signing_identity.is_empty() || request.signing_identity.bytes().any(|b| b <= 0x1f) {
        return Err(SigningRunnerError::InvalidRequest(
            "signing_identity must be non-empty without control bytes",
        ));
    }
    if request.timeout_secs == 0 || request.timeout_secs > MAX_SIGNING_TIMEOUT_SECS {
        return Err(SigningRunnerError::InvalidRequest(
            "timeout_secs must be between 1 and 900 seconds",
        ));
    }

    let plan = build_signing_retry_plan(&request.base_bundle_id, &request.team_id)?;
    let timeout = Duration::from_secs(request.timeout_secs);
    let bundle_str = request.app_bundle_dir.to_string_lossy().into_owned();
    let mut attempts = Vec::new();
    let mut current_step = SigningRetryStep::Step1PrimaryWithMemoryEntitlement;

    loop {
        let spec = plan
            .iter()
            .find(|s| s.step == current_step)
            .expect("3-step plan covers every SigningRetryStep variant");

        let mut codesign_args = vec![
            "--force".to_owned(),
            "--sign".to_owned(),
            request.signing_identity.clone(),
            "--identifier".to_owned(),
            spec.bundle_identifier.clone(),
            "--timestamp=none".to_owned(),
        ];
        if spec.request_increased_memory_limit {
            codesign_args.push("--entitlements".to_owned());
            codesign_args.push("increased-memory-limit".to_owned());
        }
        codesign_args.push(bundle_str.clone());

        let sign_out = runner.run(&SigningCommandRequest {
            program: "codesign".to_owned(),
            args: codesign_args,
            timeout,
        })?;

        let failure_log = if sign_out.timed_out {
            Some("codesign timed out".to_owned())
        } else if sign_out.exit_code != 0 {
            Some(format!("{}\n{}", sign_out.stdout, sign_out.stderr))
        } else {
            let install_out = runner.run(&SigningCommandRequest {
                program: "xcrun".to_owned(),
                args: vec![
                    "devicectl".to_owned(),
                    "device".to_owned(),
                    "install".to_owned(),
                    "app".to_owned(),
                    "--device".to_owned(),
                    request.device_udid.clone(),
                    bundle_str.clone(),
                ],
                timeout,
            })?;
            if install_out.timed_out {
                Some("xcrun devicectl timed out".to_owned())
            } else if install_out.exit_code != 0 {
                Some(format!("{}\n{}", install_out.stdout, install_out.stderr))
            } else {
                attempts.push(IosResignAttemptRecord {
                    step: spec.step,
                    bundle_identifier: spec.bundle_identifier.clone(),
                    request_increased_memory_limit: spec.request_increased_memory_limit,
                    succeeded: true,
                    diagnosis: None,
                });
                return Ok(IosResignReport {
                    attempts,
                    final_bundle_id: Some(spec.bundle_identifier.clone()),
                    profile_rolled_back: false,
                    installed: true,
                });
            }
        };

        let raw_log = failure_log.unwrap_or_default();
        let diagnosis = classify_apple_signing_error(&raw_log);
        let decision = decide_next_signing_step(spec.step, &diagnosis);
        attempts.push(IosResignAttemptRecord {
            step: spec.step,
            bundle_identifier: spec.bundle_identifier.clone(),
            request_increased_memory_limit: spec.request_increased_memory_limit,
            succeeded: false,
            diagnosis: Some(scrub_diagnosis(diagnosis)),
        });

        match decision {
            SigningRetryDecision::RetryWithStep(next_step) if next_step > current_step => {
                current_step = next_step;
            }
            _ => {
                let rolled_back =
                    rollback_staged_mobileprovision(request.staged_mobileprovision.as_deref())?;
                return Ok(IosResignReport {
                    attempts,
                    final_bundle_id: None,
                    profile_rolled_back: rolled_back,
                    installed: false,
                });
            }
        }
    }
}
