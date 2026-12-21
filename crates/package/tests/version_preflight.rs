// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for `oot_package::version_preflight` (Wave 24.3, `#450`).

use oot_package::version_preflight::{
    resolve_package_version_stamp, verify_android_manifest_versions, verify_macos_plist_versions,
    VersionPreflightError,
};
use oot_platform_support::build_version::{Inputs, ANDROID_VERSION_CODE_MAX};

#[test]
fn resolves_clean_release_stamp_for_macos_and_android() {
    let tags = ["v0.12.3"];
    let stamp = resolve_package_version_stamp(
        &Inputs {
            cargo_toml: Some("[workspace.package]\nversion = \"0.12.3\"\n"),
            tags_at_head: &tags,
            sha: "abcdef0123456789",
            commit_count: Some(42),
            ..Inputs::default()
        },
        Some("0123456789ABCDEF"),
    )
    .unwrap();

    assert_eq!(stamp.base, "0.12.3");
    assert_eq!(stamp.version_name, "0.12.3");
    assert_eq!(stamp.version_code, 1_203_042);
    assert_eq!(stamp.apple_short_version, "0.12.3");
    assert_eq!(stamp.package_label, "0.12.3-1203042");
    assert_eq!(stamp.commit_id, "0123456789ab");

    verify_macos_plist_versions(&stamp.apple_short_version, &stamp.version_code.to_string())
        .unwrap();
    verify_android_manifest_versions(&stamp.version_name, u64::from(stamp.version_code)).unwrap();
}

#[test]
fn resolves_prerelease_dev_stamp_with_plus_and_strips_for_label() {
    let stamp = resolve_package_version_stamp(
        &Inputs {
            cargo_toml: Some("[workspace.package]\nversion = \"0.12.3\"\n"),
            release_override: Some("v0.13.0-rc1"),
            sha: "abc1234",
            dirty: true,
            commit_count: Some(9),
            ..Inputs::default()
        },
        None,
    )
    .unwrap();

    assert_eq!(stamp.version_name, "0.13.0-rc1+abc1234-dirty");
    assert_eq!(stamp.apple_short_version, "0.13.0");
    assert_eq!(stamp.package_label, "0.13.0-rc1-1300009");
    assert_eq!(stamp.commit_id, "abc1234");
}

#[test]
fn rejects_invalid_macos_and_android_version_fields() {
    assert!(matches!(
        verify_macos_plist_versions("1.2.3.4", "100"),
        Err(VersionPreflightError::InvalidAppleShortVersion { .. })
    ));
    assert!(matches!(
        verify_macos_plist_versions("1.2.3", "1.2"),
        Err(VersionPreflightError::InvalidAppleBundleVersion { .. })
    ));
    assert!(matches!(
        verify_android_manifest_versions("", 100),
        Err(VersionPreflightError::InvalidAndroidVersionName { .. })
    ));
    assert!(matches!(
        verify_android_manifest_versions("1.2 3", 100),
        Err(VersionPreflightError::InvalidAndroidVersionName { .. })
    ));
    assert!(matches!(
        verify_android_manifest_versions("1.2.3", 0),
        Err(VersionPreflightError::InvalidAndroidVersionCode { code: 0 })
    ));
    assert!(matches!(
        verify_android_manifest_versions("1.2.3", u64::from(ANDROID_VERSION_CODE_MAX) + 1),
        Err(VersionPreflightError::InvalidAndroidVersionCode { .. })
    ));
}

#[test]
fn rejects_unencodable_base_version_in_stamp_resolution() {
    let err = resolve_package_version_stamp(
        &Inputs {
            release_override: Some("1.2.3.4"),
            commit_count: Some(1),
            ..Inputs::default()
        },
        None,
    )
    .unwrap_err();
    assert!(matches!(err, VersionPreflightError::VersionCode(_)));
}
