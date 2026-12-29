// SPDX-License-Identifier: GPL-3.0-only
//! Wave 39 integration tests for `1.0` cross-platform release readiness verification.

use oot_package::release_readiness::{
    verify_1_0_release_readiness, ReleaseReadinessError, ReleaseReadinessOptions,
    RELEASE_1_0_MATRIX, REQUIRED_NOTICE_MARKERS,
};

#[test]
fn verifies_ready_repo_and_flags_pending_notice_markers() {
    let dir = std::env::temp_dir().join(format!("oot-w39-ready-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("licenses")).unwrap();
    std::fs::write(dir.join("Cargo.lock"), "version = 4\n").unwrap();
    std::fs::write(
        dir.join("licenses").join("NOTICE.txt"),
        "save-relay v1.0.0-rc.4\nuniversal-libs v0.4.0\n",
    )
    .unwrap();

    let soft = verify_1_0_release_readiness(
        &dir,
        ReleaseReadinessOptions {
            require_current_notice_markers: false,
        },
    )
    .unwrap();
    assert_eq!(soft.target_count, RELEASE_1_0_MATRIX.len());
    assert_eq!(soft.android_native_lib_alignment, 16_384);
    assert!(soft.cargo_lock_present);
    assert_eq!(soft.pending_notice_markers, REQUIRED_NOTICE_MARKERS);

    let strict = verify_1_0_release_readiness(
        &dir,
        ReleaseReadinessOptions {
            require_current_notice_markers: true,
        },
    );
    assert!(matches!(
        strict,
        Err(ReleaseReadinessError::MissingNoticeMarkers(_))
    ));

    // Populate current markers and re-verify strictly.
    std::fs::write(
        dir.join("licenses").join("NOTICE.txt"),
        "save-relay v1.0.0-rc.5 @ e570b46b\nuniversal-libs v0.5.0\n",
    )
    .unwrap();
    let passed = verify_1_0_release_readiness(
        &dir,
        ReleaseReadinessOptions {
            require_current_notice_markers: true,
        },
    )
    .unwrap();
    assert!(passed.pending_notice_markers.is_empty());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn fails_closed_when_notice_or_cargo_lock_is_missing() {
    let dir = std::env::temp_dir().join(format!("oot-w39-miss-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    assert!(matches!(
        verify_1_0_release_readiness(&dir, ReleaseReadinessOptions::default()),
        Err(ReleaseReadinessError::MissingFile(_))
    ));
    let _ = std::fs::remove_dir_all(&dir);
}
