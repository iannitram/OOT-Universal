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
//! - **Implemented today:** Pure-Rust diagnostic classifier (`classify_apple_signing_error`)
//!   and deterministic 3-step signing retry planner (`build_signing_retry_plan`,
//!   `decide_next_signing_step`) adapted from `NX2Apple`.
//! - **Missing:**
//!   1. **Live macOS signing & install runner (`U11`, `M17`):** Add a macOS-host executor
//!      that drives `xcodebuild` / `codesign` / `xcrun devicectl` through the 3-step plan
//!      with bounded timeouts, feeds combined stdout/stderr into
//!      `classify_apple_signing_error`, rolls back staged `.mobileprovision` profiles on
//!      `SigningRetryDecision::AbortAndRollback`, and exposes one-step 7-day re-signing.
//!   2. **Physical iPhone/iPad verification (`M17`):** Prove free-Apple-ID cable install,
//!      controller play, expiry warning, and 7-day re-sign on owner hardware.
//! - **Invariants to preserve:** `M10` (never log Apple ID credentials, signing certificates,
//!   or raw host paths in diagnostics) and `#![forbid(unsafe_code)]`.

use std::fmt;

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
