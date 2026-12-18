// SPDX-License-Identifier: MIT
//! Integration tests for Apple `.mobileprovision` CMS scanning, Xcode/codesign/devicectl
//! failure classification + 3-step signing retry planning, and Metal compiler presets,
//! scratch volume checks, and symlinkless `.app` bundle layout auditing.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use oot_platform_support::apple_metal::{
    audit_macos_app_bundle_dir, audit_macos_app_bundle_entries, canonicalize_metal_cache_key,
    classify_scratch_filesystem, evaluate_scratch_volume, scrub_metal_toolchain_version,
    AppleGpuFamily, AppleMetalTarget, MacBundleEntry, MacBundleViolation, ScratchFilesystemClass,
    ScratchVolumeDecision, DETERMINISTIC_METAL_FLAGS, MIN_SCRATCH_FREE_BYTES,
};
use oot_platform_support::apple_provisioning::{
    classify_expiration_health, parse_iso8601_utc_timestamp, MobileProvisionProfile,
    ProfileRenewalHealth, ProvisioningError, FRESH_PROFILE_THRESHOLD_SECS,
    MAX_MOBILEPROVISION_BYTES, SECONDS_PER_DAY,
};
use oot_platform_support::apple_signing::{
    build_signing_retry_plan, classify_apple_signing_error, decide_next_signing_step,
    AppleSigningFailureKind, SigningRetryDecision, SigningRetryStep,
};

static NEXT_BUNDLE_ID: AtomicUsize = AtomicUsize::new(0);

struct TempAppBundle(PathBuf);

impl TempAppBundle {
    fn create() -> Self {
        let seq = NEXT_BUNDLE_ID.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock past epoch")
            .as_nanos();
        #[cfg(unix)]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        #[cfg(not(unix))]
        let base = std::env::temp_dir();
        let path = base.join(format!(
            "oot-apple-bundle-{}-{nanos}-{seq}.app",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp .app root");
        Self(path)
    }
}

impl Drop for TempAppBundle {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn mobileprovision_cms_scanner_handles_entities_comments_boundaries_and_health_tiers() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- Provisioning comment before root -->
<plist version="1.0">
<dict>
    <key>UUID</key>
    <string>aaaa1111-bbbb-2222-cccc-333344445555</string>
    <key>Name</key>
    <string>Dev &amp; QA Profile</string>
    <key>TeamIdentifier</key>
    <array>
        <string>5566778899</string>
    </array>
    <key>ApplicationIdentifierPrefix</key>
    <array>
        <string>5566778899</string>
    </array>
    <key>CreationDate</key>
    <date>2026-12-13T08:30:00Z</date>
    <key>ExpirationDate</key>
    <date>2026-12-20T08:30:00Z</date>
    <key>Entitlements</key>
    <dict>
        <key>application-identifier</key>
        <string>5566778899.org.ootuniversal.client.5566778899</string>
        <key>get-task-allow</key>
        <true/>
    </dict>
</dict>
</plist>"#;

    let header = [0x30u8, 0x82, 0x10, 0x00, 0x06, 0x09, 0x2a, 0x86];
    let mut exact_max = Vec::with_capacity(MAX_MOBILEPROVISION_BYTES);
    exact_max.extend_from_slice(&header);
    exact_max.extend_from_slice(xml.as_bytes());
    exact_max.resize(MAX_MOBILEPROVISION_BYTES, 0x5a);

    let profile =
        MobileProvisionProfile::parse_from_bytes(&exact_max).expect("exact 256 KiB profile");
    assert_eq!(profile.uuid, "aaaa1111-bbbb-2222-cccc-333344445555");
    assert_eq!(profile.name, "Dev & QA Profile");
    assert_eq!(profile.primary_team_identifier(), Some("5566778899"));
    assert_eq!(profile.application_identifier_prefixes, ["5566778899"]);
    assert!(profile.get_task_allow);
    assert!(profile.matches_app("org.ootuniversal.client", "5566778899", None));
    assert!(!profile.matches_app("org.other.client", "5566778899", None));

    assert_eq!(parse_iso8601_utc_timestamp("1970-01-01T00:00:00Z"), Ok(0));
    assert_eq!(
        parse_iso8601_utc_timestamp("2026-12-14T12:00:00Z"),
        Ok(1_797_249_600)
    );
    assert!(parse_iso8601_utc_timestamp("2026-02-29T00:00:00Z").is_err());
    assert!(parse_iso8601_utc_timestamp("2024-02-29T23:59:59Z").is_ok());

    let created = parse_iso8601_utc_timestamp("2026-12-13T08:30:00Z").unwrap();
    assert!(!profile.needs_fresh_profile(created + 3_600, FRESH_PROFILE_THRESHOLD_SECS));
    assert!(profile.needs_fresh_profile(
        created + FRESH_PROFILE_THRESHOLD_SECS,
        FRESH_PROFILE_THRESHOLD_SECS
    ));

    let exp = profile.expiration_timestamp;
    assert_eq!(
        classify_expiration_health(exp, exp - 7 * SECONDS_PER_DAY - 1),
        ProfileRenewalHealth::Healthy
    );
    assert_eq!(
        classify_expiration_health(exp, exp - 7 * SECONDS_PER_DAY),
        ProfileRenewalHealth::RenewSoon
    );
    assert_eq!(
        classify_expiration_health(exp, exp - 2 * SECONDS_PER_DAY - 1),
        ProfileRenewalHealth::RenewSoon
    );
    assert_eq!(
        classify_expiration_health(exp, exp - 2 * SECONDS_PER_DAY),
        ProfileRenewalHealth::Urgent
    );
    assert_eq!(
        classify_expiration_health(exp, exp),
        ProfileRenewalHealth::Expired
    );

    exact_max.push(0x00);
    assert!(matches!(
        MobileProvisionProfile::parse_from_bytes(&exact_max),
        Err(ProvisioningError::OversizedProfile { .. })
    ));
}

#[test]
fn apple_signing_classifier_covers_all_codes_and_drives_three_step_retry_plan() {
    let err_9120 = "Communication with Apple failed: maximum App ID limit reached (resultCode = 9120). Next slot expires on 2026-12-20.";
    let diag_9120 = classify_apple_signing_error(err_9120);
    assert_eq!(
        diag_9120.kind,
        AppleSigningFailureKind::FreeAccountAppIdLimit
    );
    assert_eq!(diag_9120.error_code, Some(9120));
    assert_eq!(diag_9120.detail.as_deref(), Some("2026-12-20"));

    assert_eq!(
        classify_apple_signing_error(
            "error: Provisioning profile \"iOS Team Provisioning Profile\" has expired."
        )
        .kind,
        AppleSigningFailureKind::ExpiredProvisioningProfile
    );
    assert_eq!(
        classify_apple_signing_error(
            "devicectl: The Developer App certificate has not been explicitly trusted by the user."
        )
        .kind,
        AppleSigningFailureKind::UntrustedDeveloperCertificate
    );
    assert_eq!(
        classify_apple_signing_error("ERROR: Cannot install app while device is locked.").kind,
        AppleSigningFailureKind::LockedDevice
    );

    let compound_log = "\
xcodebuild: Preparing build...\n\
error: No Account for Team '5566778899'. Add a new account in Accounts settings.\n\
error: Xcode couldn't find any iOS App Development provisioning profiles matching 'org.ootuniversal.client'.\n";
    let diag = classify_apple_signing_error(compound_log);
    assert_eq!(diag.kind, AppleSigningFailureKind::NoSigningAccount);

    let plan = build_signing_retry_plan("org.ootuniversal.client", "5566778899").unwrap();
    assert_eq!(plan[0].bundle_identifier, "org.ootuniversal.client");
    assert!(plan[0].request_increased_memory_limit);
    assert_eq!(
        plan[1].bundle_identifier,
        "org.ootuniversal.client.5566778899"
    );
    assert!(plan[1].request_increased_memory_limit);
    assert_eq!(
        plan[2].bundle_identifier,
        "org.ootuniversal.client.5566778899"
    );
    assert!(!plan[2].request_increased_memory_limit);

    assert_eq!(
        decide_next_signing_step(plan[0].step, &diag_9120),
        SigningRetryDecision::AbortAndRollback {
            reason: AppleSigningFailureKind::FreeAccountAppIdLimit
        }
    );

    let step1_taken = classify_apple_signing_error(
        "The app identifier 'org.ootuniversal.client' cannot be registered to your development team.",
    );
    assert_eq!(
        decide_next_signing_step(plan[0].step, &step1_taken),
        SigningRetryDecision::RetryWithStep(
            SigningRetryStep::Step2TeamVariantWithMemoryEntitlement
        )
    );

    let step2_mem = classify_apple_signing_error(
        "error: Provisioning profile doesn't include the Increased Memory Limit capability.",
    );
    assert_eq!(
        decide_next_signing_step(plan[1].step, &step2_mem),
        SigningRetryDecision::RetryWithStep(
            SigningRetryStep::Step3FallbackWithoutMemoryEntitlement
        )
    );

    let step3_fail = classify_apple_signing_error(
        "devicectl: Install failed (code -36607): maximum number of apps for free development profiles.",
    );
    assert_eq!(
        step3_fail.kind,
        AppleSigningFailureKind::FreeAccountThreeAppLimit
    );
    assert_eq!(step3_fail.error_code, Some(-36607));
    assert_eq!(
        decide_next_signing_step(plan[2].step, &step3_fail),
        SigningRetryDecision::AbortAndRollback {
            reason: AppleSigningFailureKind::FreeAccountThreeAppLimit
        }
    );
}

#[test]
fn apple_metal_flags_cache_keys_scratch_volumes_and_bundle_auditor() {
    assert_eq!(
        DETERMINISTIC_METAL_FLAGS,
        [
            "-O1",
            "-fmetal-math-mode=relaxed",
            "-fpreserve-invariance",
            "-fwrapv"
        ]
    );

    let version_a = "Apple metal version 32023.512\nInstalledDir: /private/var/db/xcode_select_link/usr/bin\nTarget: air64-apple-darwin26.4.0\n";
    let version_b = "Apple metal version 32023.512\nInstalledDir: /System/Volumes/Preboot/Cryptexes/App/usr/bin\nTarget: air64-apple-darwin27.0.0\n";
    assert_eq!(
        scrub_metal_toolchain_version(version_a),
        "Apple metal version 32023.512"
    );

    let ios_v4 = AppleMetalTarget::IOs {
        min_version: "18.0".to_owned(),
        gpu_family: AppleGpuFamily::Apple8,
        metal4_language: true,
    };
    assert!(ios_v4.compile_flags().contains(&"-std=metal4.0".to_owned()));
    let k1 = canonicalize_metal_cache_key(version_a, "18.2", "22C150", &ios_v4, &["-DFOO=1"]);
    let k2 = canonicalize_metal_cache_key(version_b, "18.2", "22C150", &ios_v4, &["-DFOO=1"]);
    assert_eq!(k1.sha256_hex, k2.sha256_hex);
    assert_eq!(k1.sha256_hex.len(), 64);

    let mac_t = AppleMetalTarget::MacOs {
        min_version: "14.0".to_owned(),
        gpu_family: AppleGpuFamily::Apple9,
    };
    let k_mac = canonicalize_metal_cache_key(version_a, "15.2", "24C101", &mac_t, &[]);
    assert_ne!(k1.sha256_hex, k_mac.sha256_hex);

    // Scratch volume checks across APFS, below-2GiB APFS, and all slow/network filesystems.
    assert_eq!(
        classify_scratch_filesystem("apfs\0\0"),
        ScratchFilesystemClass::FastLocalApfs
    );
    let apfs_ok = evaluate_scratch_volume("apfs", 512 * 1024 * 1024, Some(4 * 1024 * 1024 * 1024));
    assert_eq!(apfs_ok.decision, ScratchVolumeDecision::UseInPlace);

    let apfs_low = evaluate_scratch_volume("apfs", MIN_SCRATCH_FREE_BYTES - 1, None);
    assert_eq!(
        apfs_low.decision,
        ScratchVolumeDecision::InsufficientFreeSpace {
            available_bytes: MIN_SCRATCH_FREE_BYTES - 1,
            required_bytes: MIN_SCRATCH_FREE_BYTES,
        }
    );

    for slow in ["exfat", "msdos", "fat32", "smbfs", "nfs", "webdav"] {
        let res = evaluate_scratch_volume(slow, 20 * MIN_SCRATCH_FREE_BYTES, Some(0));
        assert_eq!(
            res.filesystem_class,
            ScratchFilesystemClass::SlowOrUnreliableScratch
        );
        assert_eq!(
            res.decision,
            ScratchVolumeDecision::RedirectScratchToLocalApfs
        );
    }

    // Slice-based AppleDouble detritus check + real on-disk `.app` bundle layout audit.
    let detritus_entries = [
        MacBundleEntry::directory("Contents"),
        MacBundleEntry::directory("Contents/MacOS"),
        MacBundleEntry::directory("Contents/Frameworks"),
        MacBundleEntry::directory("Contents/Resources"),
        MacBundleEntry::regular_file("Contents/Info.plist", 256),
        MacBundleEntry::regular_file("Contents/MacOS/oot-universal", 1024),
        MacBundleEntry::regular_file("Contents/Resources/._AppIcon.icns", 64),
        MacBundleEntry::regular_file("Contents/Resources/prod.keys", 64),
    ];
    let det_report = audit_macos_app_bundle_entries(&detritus_entries);
    assert!(det_report
        .violations
        .contains(&MacBundleViolation::FinderOrAppleDoubleDetritus(
            "Contents/Resources/._AppIcon.icns".to_owned()
        )));
    assert!(det_report
        .violations
        .contains(&MacBundleViolation::ForbiddenGameOrKeyFile(
            "Contents/Resources/prod.keys".to_owned()
        )));

    let bundle = TempAppBundle::create();
    let contents = bundle.0.join("Contents");
    fs::create_dir_all(contents.join("MacOS")).unwrap();
    fs::create_dir_all(contents.join("Frameworks")).unwrap();
    fs::create_dir_all(contents.join("Resources")).unwrap();
    fs::write(contents.join("Info.plist"), b"<plist version=\"1.0\"/>").unwrap();
    fs::write(
        contents.join("MacOS").join("oot-universal"),
        b"\xcf\xfa\xed\xfe",
    )
    .unwrap();

    let report = audit_macos_app_bundle_dir(&bundle.0).expect("audit temp .app");
    assert!(report.passes(), "violations: {:?}", report.violations);

    #[cfg(unix)]
    {
        let sym = contents.join("Resources").join("DataLink");
        std::os::unix::fs::symlink(contents.join("Info.plist"), &sym).unwrap();
        let sym_report = audit_macos_app_bundle_dir(&bundle.0).unwrap();
        assert!(sym_report
            .violations
            .contains(&MacBundleViolation::SymlinkPresent(
                "Contents/Resources/DataLink".to_owned()
            )));
    }
}

#[test]
fn apple_signing_9120_date_extraction_handles_multibyte_utf8_boundaries() {
    let diag = classify_apple_signing_error(
        "Error 9120’s DVTPortal maximum App ID limit expires until 2026-12-20.",
    );
    assert_eq!(diag.kind, AppleSigningFailureKind::FreeAccountAppIdLimit);
    assert_eq!(diag.error_code, Some(9120));
    assert_eq!(diag.detail.as_deref(), Some("2026-12-20"));
}

#[test]
fn mobileprovision_cdata_preserves_raw_ampersands_and_entity_literals() {
    let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>UUID</key>
    <string>bbbb2222-cccc-3333-dddd-444455556666</string>
    <key>Name</key>
    <string><![CDATA[Dev & QA &amp; <Team>]]> &amp; Co</string>
    <key>TeamIdentifier</key>
    <array><string>5566778899</string></array>
    <key>ApplicationIdentifierPrefix</key>
    <array><string>5566778899</string></array>
    <key>CreationDate</key>
    <date>2026-12-13T08:30:00Z</date>
    <key>ExpirationDate</key>
    <date>2026-12-20T08:30:00Z</date>
    <key>Entitlements</key>
    <dict>
        <key>application-identifier</key>
        <string>5566778899.org.ootuniversal.client</string>
    </dict>
</dict>
</plist>"#;
    let profile = MobileProvisionProfile::parse_from_bytes(xml.as_bytes()).expect("CDATA plist");
    assert_eq!(profile.name, "Dev & QA &amp; <Team> & Co");
}

#[test]
fn apple_signing_unrelated_9120_pid_does_not_shadow_retryable_bundle_or_profile_errors() {
    let multiline_pid_log =
        "2026-12-15 10:00:00.9120 xcodebuild[9120:44112] Preparing provisioning inputs...
error: The app identifier 'org.ootuniversal.client' cannot be registered to your development team.
";
    let diag = classify_apple_signing_error(multiline_pid_log);
    assert_eq!(
        diag.kind,
        AppleSigningFailureKind::BundleIdTakenByAnotherTeam
    );
    assert_eq!(diag.error_code, None);
    assert_eq!(
        decide_next_signing_step(SigningRetryStep::Step1PrimaryWithMemoryEntitlement, &diag),
        SigningRetryDecision::RetryWithStep(
            SigningRetryStep::Step2TeamVariantWithMemoryEntitlement
        )
    );
}

#[test]
fn apple_signing_9120_requires_bounded_error_code_or_limit_phrasing() {
    let ide_prov = "xcodebuild[9120:44112] [MT] IDEProvisioning: error: No profiles for 'org.ootuniversal.client'.";
    let d1 = classify_apple_signing_error(ide_prov);
    assert_eq!(d1.kind, AppleSigningFailureKind::MissingProvisioningProfile);
    assert_eq!(d1.error_code, None);

    let dvt_9401 = "xcodebuild[44112:9120] [MT] DVTPortal: Error Domain=DVTPortalServiceErrorDomain Code=9401 resultCode=9401";
    let d2 = classify_apple_signing_error(dvt_9401);
    assert_eq!(d2.kind, AppleSigningFailureKind::Unknown);
    assert_eq!(d2.error_code, None);

    let ts_and_91205 =
        "2026-12-15 10:00:00.9120 xcodebuild[44112:100] [MT] DVTProvisioning: resultCode=91205";
    let d3 = classify_apple_signing_error(ts_and_91205);
    assert_eq!(d3.kind, AppleSigningFailureKind::Unknown);
    assert_eq!(d3.error_code, None);

    for positive in [
        "xcodebuild: failed with code=9120",
        "xcodebuild: failed with Code = 9120",
        "xcodebuild: failed with Code: 9120",
        "xcodebuild: failed with code 9120",
        "xcodebuild: error 9120 occurred",
        "xcodebuild: errorCode=9120",
        "xcodebuild: errorCode = 9120",
        "xcodebuild: resultCode=9120",
        "xcodebuild: resultCode = 9120",
        "xcodebuild: failed (9120)",
        "Maximum App ID limit reached for your account.",
        "You can register up to 10 App IDs every 7 days.",
    ] {
        let diag = classify_apple_signing_error(positive);
        assert_eq!(
            diag.kind,
            AppleSigningFailureKind::FreeAccountAppIdLimit,
            "expected 9120 match for: {positive}"
        );
        assert_eq!(diag.error_code, Some(9120));
    }
}

#[test]
fn apple_signing_reset_date_stays_on_current_line_and_skips_log_timestamps() {
    let cross_line_ts = "free account limit code=9120\n2026-12-15 10:00:00 xcodebuild: failed";
    let d1 = classify_apple_signing_error(cross_line_ts);
    assert_eq!(d1.kind, AppleSigningFailureKind::FreeAccountAppIdLimit);
    assert_eq!(d1.detail, None);

    let cross_line_no_ts = "reset\n  2026-12-15 failed";
    let combined = format!("code=9120 {cross_line_no_ts}");
    let d2 = classify_apple_signing_error(&combined);
    assert_eq!(d2.kind, AppleSigningFailureKind::FreeAccountAppIdLimit);
    assert_eq!(d2.detail, None);

    let same_line = "DVTPortal (code=9120): next slot available on 2026-12-22.";
    let d3 = classify_apple_signing_error(same_line);
    assert_eq!(d3.kind, AppleSigningFailureKind::FreeAccountAppIdLimit);
    assert_eq!(d3.detail.as_deref(), Some("2026-12-22"));
}

#[test]
fn apple_signing_negative_36607_ignores_paths_and_alnum_prefixes() {
    let path_log = "/tmp/oot-apple-bundle-36607/OOT.app: No space left on device";
    let d1 = classify_apple_signing_error(path_log);
    assert_eq!(d1.kind, AppleSigningFailureKind::DiskFull);
    assert_eq!(d1.error_code, None);

    for non_match in ["foo_-36607", "foo--36607", "foo/-36607", "123-36607"] {
        let diag = classify_apple_signing_error(non_match);
        assert_eq!(
            diag.kind,
            AppleSigningFailureKind::Unknown,
            "unexpected -36607 match for: {non_match}"
        );
    }

    for valid in [
        "-36607",
        "error=-36607",
        "code:-36607",
        "[-36607]",
        "(-36607)",
        "err,-36607",
    ] {
        let diag = classify_apple_signing_error(valid);
        assert_eq!(
            diag.kind,
            AppleSigningFailureKind::FreeAccountThreeAppLimit,
            "expected -36607 match for: {valid}"
        );
        assert_eq!(diag.error_code, Some(-36607));
    }
}

#[test]
fn mobileprovision_rejects_bogus_array_and_dict_closing_tags() {
    let bogus_array = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>UUID</key><string>aaaa</string>
    <key>Name</key><string>Test</string>
    <key>TeamIdentifier</key><array><string>12345</string></array_bogus>
    <key>ApplicationIdentifierPrefix</key><array><string>12345</string></array>
    <key>ExpirationDate</key><date>2026-12-20T08:30:00Z</date>
</dict>
</plist>"#;
    assert!(matches!(
        MobileProvisionProfile::parse_from_bytes(bogus_array.as_bytes()),
        Err(ProvisioningError::MalformedPlistXml(_))
    ));

    let bogus_dict = r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
    <key>UUID</key><string>aaaa</string>
    <key>Name</key><string>Test</string>
    <key>TeamIdentifier</key><array><string>12345</string></array>
    <key>ApplicationIdentifierPrefix</key><array><string>12345</string></array>
    <key>ExpirationDate</key><date>2026-12-20T08:30:00Z</date>
</dict_bogus>
</plist>"#;
    assert!(matches!(
        MobileProvisionProfile::parse_from_bytes(bogus_dict.as_bytes()),
        Err(ProvisioningError::MalformedPlistXml(_))
    ));
}
