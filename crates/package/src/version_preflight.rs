// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Cross-platform packaging version preflight built on `oot_platform_support::build_version`.
//!
//! Resolves a canonical [`PackageVersionStamp`] once per build and validates platform-specific
//! version fields for macOS (`CFBundleShortVersionString`, `CFBundleVersion`) and Android
//! (`versionName`, `versionCode`) before emitting packages.

use std::fmt;

use oot_platform_support::build_version::{
    self, BuildVersion, Inputs, VersionCodeError, ANDROID_VERSION_CODE_MAX,
};

/// Canonical resolved version stamp shared across all 1.0 packaging targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageVersionStamp {
    /// Base `x.y` or `x.y.z` version string.
    pub base: String,
    /// Full display version string (Android `versionName`).
    pub version_name: String,
    /// Rising integer version code (Android `versionCode`, macOS `CFBundleVersion`).
    pub version_code: u32,
    /// Dotted numeric short version (macOS `CFBundleShortVersionString`).
    pub apple_short_version: String,
    /// Filename-safe package label (`<base>-<code>`, with no `+`).
    pub package_label: String,
    /// Short lowercase alphanumeric commit identifier for About screens.
    pub commit_id: String,
}

/// Errors returned while resolving or validating packaging version metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VersionPreflightError {
    /// The build version code could not be derived from the base version and commit count.
    VersionCode(VersionCodeError),
    /// The resolved base version cannot produce a valid macOS `CFBundleShortVersionString`.
    InvalidAppleShortVersion {
        /// Rejected version string.
        value: String,
    },
    /// A macOS `CFBundleVersion` value is not a single non-empty ASCII integer.
    InvalidAppleBundleVersion {
        /// Rejected bundle version string.
        value: String,
    },
    /// The resolved base version and version code cannot form a safe `<base>-<code>` label.
    InvalidPackageLabel {
        /// Base version string supplied to label generation.
        base: String,
        /// Stringified version code supplied to label generation.
        code: String,
    },
    /// An Android `versionName` value is empty or contains whitespace/control characters.
    InvalidAndroidVersionName {
        /// Rejected version name string.
        value: String,
    },
    /// An Android `versionCode` value is zero or exceeds Google Play's maximum.
    InvalidAndroidVersionCode {
        /// Rejected version code integer.
        code: u64,
    },
}

impl fmt::Display for VersionPreflightError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::VersionCode(err) => write!(f, "failed to compute package version code: {err}"),
            Self::InvalidAppleShortVersion { value } => write!(
                f,
                "invalid macOS CFBundleShortVersionString {value:?} (expected 1 to 3 dot-separated numeric parts)"
            ),
            Self::InvalidAppleBundleVersion { value } => write!(
                f,
                "invalid macOS CFBundleVersion {value:?} (expected digits only)"
            ),
            Self::InvalidPackageLabel { base, code } => write!(
                f,
                "invalid package version label from base {base:?} and code {code:?}"
            ),
            Self::InvalidAndroidVersionName { value } => write!(
                f,
                "invalid Android versionName {value:?} (must be non-empty without whitespace or control characters)"
            ),
            Self::InvalidAndroidVersionCode { code } => write!(
                f,
                "invalid Android versionCode {code} (must be in 1..={ANDROID_VERSION_CODE_MAX})"
            ),
        }
    }
}

impl std::error::Error for VersionPreflightError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::VersionCode(err) => Some(err),
            _ => None,
        }
    }
}

impl From<VersionCodeError> for VersionPreflightError {
    fn from(err: VersionCodeError) -> Self {
        Self::VersionCode(err)
    }
}

/// Resolves a [`PackageVersionStamp`] from build inputs and optional source-commit override.
///
/// Every derived field is checked so macOS plist values, Android manifest values, and
/// package archive labels agree before packaging begins.
pub fn resolve_package_version_stamp(
    inputs: &Inputs<'_>,
    source_commit: Option<&str>,
) -> Result<PackageVersionStamp, VersionPreflightError> {
    let resolved: BuildVersion = build_version::resolve(inputs)?;
    let code_str = resolved.code.to_string();
    let apple_short_version =
        build_version::apple_short_version(&resolved.base).ok_or_else(|| {
            VersionPreflightError::InvalidAppleShortVersion {
                value: resolved.base.clone(),
            }
        })?;
    let package_label = build_version::package_version_label(&resolved.base, &code_str)
        .ok_or_else(|| VersionPreflightError::InvalidPackageLabel {
            base: resolved.base.clone(),
            code: code_str,
        })?;
    let head = (!inputs.sha.is_empty()).then_some(inputs.sha);
    let commit_id = build_version::commit_id(source_commit, head);

    Ok(PackageVersionStamp {
        base: resolved.base,
        version_name: resolved.name,
        version_code: resolved.code,
        apple_short_version,
        package_label,
        commit_id,
    })
}

/// Verifies macOS `Info.plist` version strings (`CFBundleShortVersionString` and
/// `CFBundleVersion`).
pub fn verify_macos_plist_versions(
    short_version: &str,
    bundle_version: &str,
) -> Result<(), VersionPreflightError> {
    if !build_version::valid_short_version(short_version) {
        return Err(VersionPreflightError::InvalidAppleShortVersion {
            value: short_version.to_owned(),
        });
    }
    if !build_version::valid_bundle_version(bundle_version) {
        return Err(VersionPreflightError::InvalidAppleBundleVersion {
            value: bundle_version.to_owned(),
        });
    }
    Ok(())
}

/// Verifies Android `AndroidManifest.xml` version attributes (`versionName` and `versionCode`).
pub fn verify_android_manifest_versions(
    version_name: &str,
    version_code: u64,
) -> Result<(), VersionPreflightError> {
    let valid_name = !version_name.is_empty()
        && version_name
            .chars()
            .all(|c| !c.is_whitespace() && !c.is_control());
    if !valid_name {
        return Err(VersionPreflightError::InvalidAndroidVersionName {
            value: version_name.to_owned(),
        });
    }
    if version_code == 0 || version_code > u64::from(ANDROID_VERSION_CODE_MAX) {
        return Err(VersionPreflightError::InvalidAndroidVersionCode { code: version_code });
    }
    Ok(())
}
