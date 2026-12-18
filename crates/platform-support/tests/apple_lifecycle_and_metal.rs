// SPDX-License-Identifier: MIT
//! Integration tests for macOS Metal compiler presets, scratch volume checks,
//! and symlinkless `.app` bundle layout auditing.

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

    let mac_a = AppleMetalTarget::MacOs {
        min_version: "14.0".to_owned(),
        gpu_family: AppleGpuFamily::Apple8,
    };
    let k1 = canonicalize_metal_cache_key(version_a, "14.5", "23F73", &mac_a, &["-DFOO=1"]);
    let k2 = canonicalize_metal_cache_key(version_b, "14.5", "23F73", &mac_a, &["-DFOO=1"]);
    assert_eq!(k1.sha256_hex, k2.sha256_hex);
    assert_eq!(k1.sha256_hex.len(), 64);

    let mac_b = AppleMetalTarget::MacOs {
        min_version: "15.0".to_owned(),
        gpu_family: AppleGpuFamily::Apple9,
    };
    let k_mac = canonicalize_metal_cache_key(version_a, "15.2", "24C101", &mac_b, &[]);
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
