// SPDX-License-Identifier: GPL-3.0-only
//! Wave 42 adversarial regression tests for `oot-package`.

use std::collections::BTreeSet;

use oot_package::linkage_preflight::{verify_player_binary_linkage, LinkagePreflightError};
use oot_platform_support::player_assemble::AssembleOs;

#[test]
fn linkage_preflight_allows_double_dot_filename_but_rejects_traversal_and_backslash() {
    let staged = BTreeSet::new();
    // Filename containing `..` (not a ParentDir segment) must not be rejected as invalid path.
    let err =
        verify_player_binary_linkage(AssembleOs::Linux, "bin/libfoo..bar", b"not-elf", &staged)
            .expect_err("non-ELF should fail as InvalidBinary, not path traversal");
    assert!(
        matches!(err, LinkagePreflightError::InvalidBinary { .. }),
        "unexpected error for bin/libfoo..bar: {err:?}"
    );

    // Real traversal and backslashes must still be rejected.
    for bad in ["../bin/app", "bin/../app", r"bin\app", ""] {
        let e = verify_player_binary_linkage(AssembleOs::Linux, bad, b"not-elf", &staged)
            .expect_err("bad path must fail");
        assert!(
            matches!(e, LinkagePreflightError::Io { .. }),
            "expected Io invalid path for {bad:?}, got {e:?}"
        );
    }
}

#[cfg(unix)]
mod unix {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use oot_package::macos_bundle_preflight::verify_staged_macos_app_bundle;
    use oot_package::release_readiness::{verify_1_0_release_readiness, ReleaseReadinessOptions};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "oot-pkg-wave42-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    #[test]
    fn release_readiness_refuses_symlinked_notice_and_cargo_lock() {
        let root = scratch_dir("readiness-symlink");
        let licenses = root.join("licenses");
        fs::create_dir_all(&licenses).expect("create licenses");
        let target = root.join("real.txt");
        fs::write(&target, "v1.0.0-rc.5 e570b46b v0.5.0").expect("write target");
        fs::write(root.join("Cargo.lock"), "[[package]]\n").expect("write lock");
        symlink(&target, licenses.join("NOTICE.txt")).expect("symlink notice");

        let err = verify_1_0_release_readiness(
            &root,
            ReleaseReadinessOptions {
                require_current_notice_markers: false,
            },
        )
        .expect_err("symlinked NOTICE.txt must be rejected");
        assert!(err.to_string().contains("NOTICE.txt"));

        // Replace NOTICE.txt with a regular file, then symlink NOTICE-linux.md.
        fs::remove_file(licenses.join("NOTICE.txt")).expect("remove symlink");
        fs::write(licenses.join("NOTICE.txt"), "base").expect("write notice");
        symlink(&target, licenses.join("NOTICE-linux.md")).expect("symlink extra");
        let err2 = verify_1_0_release_readiness(&root, ReleaseReadinessOptions::default())
            .expect_err("symlinked NOTICE-linux.md must be rejected");
        assert!(err2.to_string().contains("NOTICE-linux.md"));

        // Replace extra with regular file, then symlink Cargo.lock.
        fs::remove_file(licenses.join("NOTICE-linux.md")).expect("remove extra symlink");
        fs::remove_file(root.join("Cargo.lock")).expect("remove lock");
        symlink(&target, root.join("Cargo.lock")).expect("symlink lock");
        let err3 = verify_1_0_release_readiness(&root, ReleaseReadinessOptions::default())
            .expect_err("symlinked Cargo.lock must be rejected");
        assert!(err3.to_string().contains("Cargo.lock"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn macos_bundle_preflight_refuses_symlinked_binary() {
        let root = scratch_dir("macos-symlink");
        let app = root.join("OOT.app");
        let macos = app.join("Contents/MacOS");
        let fw = app.join("Contents/Frameworks");
        fs::create_dir_all(&macos).expect("create macos");
        fs::create_dir_all(&fw).expect("create fw");
        let target = root.join("outside");
        fs::write(&target, b"dummy").expect("write target");
        symlink(&target, macos.join("oot-universal")).expect("symlink binary");

        let err = verify_staged_macos_app_bundle(&app)
            .expect_err("symlinked executable in .app bundle must be rejected");
        assert!(err.to_string().contains("symlink"));

        let _ = fs::remove_dir_all(&root);
    }
}
