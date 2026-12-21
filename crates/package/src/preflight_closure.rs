// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Unified release preflight closure aggregating all six Wave 28.4 gates
//! (`no_game_data`, `output_guard`, `version_preflight`, `licence_preflight`,
//! `toolchain_preflight`, and `linkage_preflight`) plus optional macOS bundle
//! checks for `oot-package` (`#482`).
//!
//! Composes:
//! - [`oot_platform_support::no_game_data`] (`scan_bytes_for_game_data` + `scan_tree_for_game_data`)
//! - [`oot_platform_support::output_guard`] (`OutputGuard`)
//! - [`crate::version_preflight`]
//! - [`crate::licence_preflight`]
//! - [`crate::linkage_preflight`]
//! - [`crate::toolchain_preflight`]
//! - [`crate::macos_bundle_preflight`]
//!
//! All diagnostics are strictly `M10`-safe (no raw host paths or unredacted
//! author emails) and `R28`-clean.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;

use oot_platform_support::build_version::Inputs as VersionInputs;
use oot_platform_support::no_game_data::{
    scan_bytes_for_game_data, scan_filename_for_game_data, scan_tree_for_game_data, ContrabandKind,
};
use oot_platform_support::output_guard::{GitRun, OutputGuard};
use oot_platform_support::player_assemble::AssembleOs;
use oot_platform_support::toolchain_check::{Missing, Probe, ToolEnv};

use crate::licence_preflight::{
    collect_crate_licences_with, LicenceCollectReport, LicenceCollectRequest, LicencePreflightError,
};
use crate::linkage_preflight::{
    verify_staged_player_linkage, LinkagePreflightError, LinkagePreflightReport,
};
use crate::macos_bundle_preflight::{
    verify_macos_bundle_mach_closure, MacosBundleLinkageReport, MacosBundlePreflightError,
};
use crate::toolchain_preflight::run_toolchain_preflight;
use crate::version_preflight::{
    resolve_package_version_stamp, verify_android_manifest_versions, verify_macos_plist_versions,
    PackageVersionStamp, VersionPreflightError,
};

/// Identifiers of individual release preflight gates evaluated by [`ReleasePreflightClosure`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreflightGate {
    /// Forbidden game-data / key-file contraband scan (`R28`, `no_game_data`).
    NoGameData,
    /// Output destination safety policy check (`output_guard`).
    OutputGuard,
    /// Canonical version stamp + platform manifest/plist validation.
    Version,
    /// Third-party Rust crate licence notice collection.
    Licences,
    /// Host toolchain prerequisites check.
    Toolchain,
    /// Staged ELF/PE player linkage and `R28` contraband check.
    Linkage,
    /// macOS `.app` thin `arm64` Mach-O closure and framework check.
    MacosBundle,
}

impl fmt::Display for PreflightGate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoGameData => f.write_str("no-game-data"),
            Self::OutputGuard => f.write_str("output-guard"),
            Self::Version => f.write_str("version"),
            Self::Licences => f.write_str("licences"),
            Self::Toolchain => f.write_str("toolchain"),
            Self::Linkage => f.write_str("linkage"),
            Self::MacosBundle => f.write_str("macos-bundle"),
        }
    }
}

/// Failure details returned when one or more release preflight gates do not pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreflightClosureError {
    /// Forbidden game data or key material was detected (`M10` path-free, `R28`).
    NoGameData {
        /// Redacted relative label or member name.
        label: String,
        /// Rule name describing the contraband finding.
        rule: String,
    },
    /// Output destination violated [`OutputGuard`] safety rules (`M10`-redacted).
    OutputGuard(String),
    /// Version stamp resolution or platform manifest validation failed.
    Version(String),
    /// Licence collection failed.
    Licences(String),
    /// One or more required build tools are missing.
    ToolchainMissing {
        /// Human-readable names of missing toolchain pieces.
        missing: Vec<String>,
    },
    /// Toolchain probe returned an unexpected error.
    ToolchainProbe(String),
    /// Staged ELF/PE linkage or `R28` contraband check failed.
    Linkage(String),
    /// macOS `.app` Mach-O closure check failed.
    MacosBundle(String),
}

impl PreflightClosureError {
    /// Returns the [`PreflightGate`] that produced this error.
    pub const fn gate(&self) -> PreflightGate {
        match self {
            Self::NoGameData { .. } => PreflightGate::NoGameData,
            Self::OutputGuard(_) => PreflightGate::OutputGuard,
            Self::Version(_) => PreflightGate::Version,
            Self::Licences(_) => PreflightGate::Licences,
            Self::ToolchainMissing { .. } | Self::ToolchainProbe(_) => PreflightGate::Toolchain,
            Self::Linkage(_) => PreflightGate::Linkage,
            Self::MacosBundle(_) => PreflightGate::MacosBundle,
        }
    }
}

impl fmt::Display for PreflightClosureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoGameData { label, rule } => {
                write!(f, "preflight [no-game-data] rejected `{label}`: {rule}")
            }
            Self::OutputGuard(msg) => write!(f, "preflight [output-guard] failed: {msg}"),
            Self::Version(msg) => write!(f, "preflight [version] failed: {msg}"),
            Self::Licences(msg) => write!(f, "preflight [licences] failed: {msg}"),
            Self::ToolchainMissing { missing } => {
                write!(
                    f,
                    "preflight [toolchain] missing pieces: {}",
                    missing.join(", ")
                )
            }
            Self::ToolchainProbe(msg) => write!(f, "preflight [toolchain] probe error: {msg}"),
            Self::Linkage(msg) => write!(f, "preflight [linkage] failed: {msg}"),
            Self::MacosBundle(msg) => write!(f, "preflight [macos-bundle] failed: {msg}"),
        }
    }
}

impl std::error::Error for PreflightClosureError {}

impl From<VersionPreflightError> for PreflightClosureError {
    fn from(err: VersionPreflightError) -> Self {
        Self::Version(err.to_string())
    }
}

impl From<LicencePreflightError> for PreflightClosureError {
    fn from(err: LicencePreflightError) -> Self {
        Self::Licences(err.to_string())
    }
}

impl From<LinkagePreflightError> for PreflightClosureError {
    fn from(err: LinkagePreflightError) -> Self {
        Self::Linkage(err.to_string())
    }
}

impl From<MacosBundlePreflightError> for PreflightClosureError {
    fn from(err: MacosBundlePreflightError) -> Self {
        Self::MacosBundle(err.to_string())
    }
}

/// Optional `no_game_data` contraband scan input passed to [`verify_release_preflight_closure`].
pub struct NoGameDataGateInput<'a> {
    /// Named in-memory payloads `(relative_label, bytes)` scanned via `scan_bytes_for_game_data`
    /// and `scan_filename_for_game_data`.
    pub payloads: &'a [(&'a str, &'a [u8])],
    /// Optional directory tree scanned recursively via `scan_tree_for_game_data`.
    pub scan_root: Option<&'a Path>,
}

/// Optional `output_guard` destination policy check passed to [`verify_release_preflight_closure`].
pub struct OutputGuardGateInput<'a> {
    /// Candidate output destination path to validate.
    pub out_path: &'a Path,
    /// Guard policy enforcing git work-tree, game folder, synced cloud, and CI rules.
    pub guard: &'a OutputGuard,
    /// Optional explicit working directory for relative paths (defaults to process cwd).
    pub cwd: Option<&'a Path>,
    /// Injectable git probe callback used by `OutputGuard`.
    pub git: GitRun<'a>,
}

/// Optional staged player linkage input passed to [`verify_release_preflight_closure`].
pub struct LinkageGateInput<'a> {
    /// Target OS (`Linux` or `Windows`).
    pub os: AssembleOs,
    /// Root directory of the staged player payload.
    pub stage_root: &'a Path,
    /// Executable path relative to `stage_root`.
    pub executable_rel: &'a str,
}

/// Optional in-memory macOS `.app` bundle closure input.
pub struct MacosBundleGateInput<'a> {
    /// Bundle-relative `Contents/MacOS/*` executable bytes.
    pub executables: &'a BTreeMap<String, Vec<u8>>,
    /// Bundle-relative `Contents/Frameworks/*` dylib bytes.
    pub frameworks: &'a BTreeMap<String, Vec<u8>>,
}

/// Inputs required to execute [`verify_release_preflight_closure`].
pub struct ReleasePreflightRequest<'a> {
    /// Optional `no_game_data` contraband scan gate (`R28`).
    pub no_game_data: Option<NoGameDataGateInput<'a>>,
    /// Optional `output_guard` destination safety gate.
    pub output_guard: Option<OutputGuardGateInput<'a>>,
    /// Build version inputs.
    pub version_inputs: VersionInputs<'a>,
    /// Optional explicit source-commit override for About screens.
    pub source_commit: Option<&'a str>,
    /// Output directory where licence notices are written.
    pub licence_out_dir: &'a Path,
    /// Licence collection request parameters.
    pub licence_request: LicenceCollectRequest<'a>,
    /// Pre-captured `cargo metadata --format-version 1` JSON payload.
    pub metadata_json: &'a str,
    /// Pre-captured `cargo tree` text output.
    pub tree_output: &'a str,
    /// Build-host environment descriptor for toolchain checks.
    pub tool_env: &'a ToolEnv,
    /// Injectable toolchain probe.
    pub tool_probe: &'a dyn Probe,
    /// Optional staged ELF/PE player linkage verification gate.
    pub linkage: Option<LinkageGateInput<'a>>,
    /// Optional macOS `.app` Mach-O closure verification gate.
    pub macos_bundle: Option<MacosBundleGateInput<'a>>,
}

/// Aggregated report produced when every requested gate in the release preflight passes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleasePreflightClosure {
    /// Whether the `no_game_data` contraband scan ran and passed.
    pub no_game_data_ok: bool,
    /// Whether the `output_guard` destination safety check ran and passed.
    pub output_guard_ok: bool,
    /// Resolved canonical version stamp (also checked against macOS plist and Android manifest rules).
    pub version: PackageVersionStamp,
    /// Collected third-party Rust crate licence notice summary.
    pub licences: LicenceCollectReport,
    /// Verified toolchain gates passed (`missing` is guaranteed empty on `Ok`).
    pub toolchain_ok: bool,
    /// Optional staged ELF/PE linkage report when requested.
    pub linkage: Option<LinkagePreflightReport>,
    /// Optional macOS `.app` Mach-O closure report when requested.
    pub macos_bundle: Option<MacosBundleLinkageReport>,
}

impl ReleasePreflightClosure {
    /// Returns the ordered list of gates verified in this closure report.
    pub fn verified_gates(&self) -> Vec<PreflightGate> {
        let mut gates = Vec::new();
        if self.no_game_data_ok {
            gates.push(PreflightGate::NoGameData);
        }
        if self.output_guard_ok {
            gates.push(PreflightGate::OutputGuard);
        }
        gates.push(PreflightGate::Version);
        gates.push(PreflightGate::Licences);
        gates.push(PreflightGate::Toolchain);
        if self.linkage.is_some() {
            gates.push(PreflightGate::Linkage);
        }
        if self.macos_bundle.is_some() {
            gates.push(PreflightGate::MacosBundle);
        }
        gates
    }
}

/// Formats a [`ContrabandKind`] into a path-free rule label.
fn format_contraband_rule(kind: ContrabandKind) -> String {
    match kind {
        ContrabandKind::ForbiddenFilename(name) => format!("forbidden-filename:{name}"),
        ContrabandKind::ForbiddenExtension(ext) => format!("forbidden-extension:{ext}"),
        ContrabandKind::ForbiddenMagic(magic) => format!("forbidden-magic:{magic}"),
    }
}

/// Extracts only the basename of `label` so `NoGameData` errors stay strictly `M10` path-free.
fn sanitize_payload_label(label: &str) -> String {
    let normalized = label.replace('\\', "/");
    normalized
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("<payload>")
        .to_owned()
}

/// Runs the complete release preflight closure fail-closed across all configured gates.
pub fn verify_release_preflight_closure(
    req: &mut ReleasePreflightRequest<'_>,
) -> Result<ReleasePreflightClosure, PreflightClosureError> {
    // 1. Optional no_game_data contraband check (R28).
    let no_game_data_ok = if let Some(input) = &req.no_game_data {
        for &(label, bytes) in input.payloads {
            let safe_label = sanitize_payload_label(label);
            if let Some(kind) = scan_filename_for_game_data(&safe_label) {
                return Err(PreflightClosureError::NoGameData {
                    label: safe_label,
                    rule: format_contraband_rule(kind),
                });
            }
            if let Some(kind) = scan_bytes_for_game_data(bytes) {
                return Err(PreflightClosureError::NoGameData {
                    label: safe_label,
                    rule: format_contraband_rule(kind),
                });
            }
        }
        if let Some(root) = input.scan_root {
            if let Some(finding) = scan_tree_for_game_data(root).into_iter().next() {
                return Err(PreflightClosureError::NoGameData {
                    label: finding.relative_path,
                    rule: format_contraband_rule(finding.kind),
                });
            }
        }
        true
    } else {
        false
    };

    // 2. Optional output_guard destination policy check (M10-redacted).
    let output_guard_ok = if let Some(input) = &mut req.output_guard {
        let res = match input.cwd {
            Some(cwd) => input.guard.check_in(input.out_path, cwd, input.git),
            None => input.guard.check_out_location(input.out_path, input.git),
        };
        res.map_err(|e| PreflightClosureError::OutputGuard(e.to_string()))?;
        true
    } else {
        false
    };

    // 3. Version stamp + cross-platform manifest/plist agreement.
    let version = resolve_package_version_stamp(&req.version_inputs, req.source_commit)?;
    let code_str = version.version_code.to_string();
    verify_macos_plist_versions(&version.apple_short_version, &code_str)?;
    verify_android_manifest_versions(&version.version_name, u64::from(version.version_code))?;

    // 4. Third-party Rust crate licence collection (email-redacted, LF-normalized).
    let licences = collect_crate_licences_with(
        req.licence_out_dir,
        &req.licence_request,
        req.metadata_json,
        req.tree_output,
    )?;

    // 5. Host toolchain prerequisite check.
    let missing: Vec<Missing> = run_toolchain_preflight(req.tool_env, req.tool_probe)
        .map_err(|e| PreflightClosureError::ToolchainProbe(e.to_string()))?;
    if !missing.is_empty() {
        return Err(PreflightClosureError::ToolchainMissing {
            missing: missing.into_iter().map(|m| m.name).collect(),
        });
    }

    // 6. Optional staged ELF/PE linkage + R28 contraband check.
    let linkage = match &req.linkage {
        Some(input) => Some(verify_staged_player_linkage(
            input.os,
            input.stage_root,
            input.executable_rel,
        )?),
        None => None,
    };

    // 7. Optional macOS .app thin arm64 Mach-O closure check.
    let macos_bundle = match &req.macos_bundle {
        Some(input) => Some(verify_macos_bundle_mach_closure(
            input.executables,
            input.frameworks,
        )?),
        None => None,
    };

    Ok(ReleasePreflightClosure {
        no_game_data_ok,
        output_guard_ok,
        version,
        licences,
        toolchain_ok: true,
        linkage,
        macos_bundle,
    })
}
