// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! iOS sideload `.mobileprovision` renewal & 3-step signing retry planner.
//!
//! ## Remaining / Implementation Guide (`U11`, `M17`, `M19`)
//! - **Implemented today:** Pure-Rust iOS sideload preflight (`plan_ios_sideload_signing`)
//!   combining `.mobileprovision` 7-day expiration classification with the 3-step Apple
//!   signing retry planner (no external Xcode tools or Apple credentials required).
//! - **Missing:**
//!   1. **Deterministic `.ipa` packager & verifier (`U11`, `M17`):** Assemble and verify
//!      `Payload/OOT-Universal.app/` inside a deterministic `.ipa` ZIP archive with strict
//!      allowlist, `R28`/`M10` contraband rejection (no prebuilt game/renderer dylibs, ROMs,
//!      or keys), and embedded `NOTICE.txt` (`licenses/NOTICE.txt` + iOS binary census).
//!   2. **Live `codesign` & `devicectl` cable install / 7-day re-sign (`M17`):** Execute the
//!      `IosSideloadAction` plan on macOS hosts via `codesign` and `xcrun devicectl device
//!      install app`, embed renewed `embedded.mobileprovision`, and wire `oot-install`
//!      `*-ios` CLI subcommands.
//!   3. **Save-backup-gated re-sign/update (`M19`):** Gate in-place iOS app updates and
//!      7-day re-signs behind `oot_saves::run_after_verified_backup` (plus `R14` pruning)
//!      so user saves in the app container survive every re-sign.
//! - **Invariants to preserve:** `R28`/`M10` (no game files, keys, credentials, or raw host
//!   paths), `M19` verified save backup before mutation, and `R14` bounded backup retention.

use std::fmt;

use oot_platform_support::apple_provisioning::{
    classify_expiration_health, MobileProvisionProfile, ProfileRenewalHealth, ProvisioningError,
    FRESH_PROFILE_THRESHOLD_SECS,
};
use oot_platform_support::apple_signing::{
    build_signing_retry_plan, classify_apple_signing_error, decide_next_signing_step,
    AppleSigningDiagnosis, AppleSigningFailureKind, SigningAttemptSpec, SigningPlanError,
    SigningRetryDecision, SigningRetryStep,
};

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
