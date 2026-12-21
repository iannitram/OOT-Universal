// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for Wave 26 Neon modules:
//! `fsutil` (`#465`), `atomic_io` (`#468`), and `dir_link` (`#468`).

use std::ffi::OsStr;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use oot_platform_support::atomic_io::{
    atomic_write, atomic_write_with, create_private_file, drift_for, from_line,
    is_macos_fullfsync_refused, is_windows_sharing_violation, read_records, to_line, upsert,
    upsert_file, warning, write_records, ActiveOs, DeviceRecord, Drift, MACOS_FULLFSYNC_REFUSED,
    TEMP_TRIES, WINDOWS_RENAME_RETRIES, WINDOWS_RENAME_SHARING_ERRORS,
};
use oot_platform_support::dir_link::{is_dir_link, link_dir, unlink_dir, windows_junction_args};
use oot_platform_support::fsutil::{
    copy_and_sha256, copy_tree_following_links, copy_tree_skipping, git_in_work_tree,
    git_work_tree, make_read_only_recursive, make_writable_recursive, nearest_existing_dir,
    remove_dir_retrying_with, remove_tree_writable, sha256_hex, size_and_sha256, GitTree, BLOCK,
    MAX_COPY_DEPTH,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch_dir(tag: &str) -> PathBuf {
    let base = fs::canonicalize(std::env::temp_dir()).expect("canonical temp dir");
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = base.join(format!("oot-w26-neon-{tag}-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

#[test]
fn sha256_fips_vectors_and_streaming_boundaries() {
    assert_eq!(BLOCK, 64 * 1024);
    assert_eq!(MAX_COPY_DEPTH, 64);

    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    // 55, 56, 64-byte padding boundary checks.
    for len in [55usize, 56, 64, 128 * 1024 + 17] {
        let data: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
        let expected = sha256_hex(&data);
        let dir = scratch_dir("sha");
        let file = dir.join("payload.bin");
        fs::write(&file, &data).unwrap();
        let (size, actual) = size_and_sha256(&file).unwrap();
        assert_eq!(size, len as u64);
        assert_eq!(actual, expected);

        // Self-copy must be rejected before truncating.
        assert!(copy_and_sha256(&file, &file).is_err());
        assert_eq!(fs::read(&file).unwrap().len(), len);

        #[cfg(unix)]
        {
            let hardlink = dir.join("payload.hardlink");
            fs::hard_link(&file, &hardlink).unwrap();
            assert!(copy_and_sha256(&file, &hardlink).is_err());
            assert_eq!(fs::read(&file).unwrap().len(), len);
        }

        let copied = dir.join("nested").join("payload.bin");
        let copy_hash = copy_and_sha256(&file, &copied).unwrap();
        assert_eq!(copy_hash, expected);
        assert_eq!(fs::read(&copied).unwrap(), data);
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn tree_permissions_symlink_safety_and_retry_removal() {
    let dir = scratch_dir("perms");
    let tree = dir.join("tree");
    let outside = dir.join("outside.txt");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::write(tree.join("sub/file.txt"), b"hello").unwrap();
    fs::write(&outside, b"untouched").unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside, tree.join("escape")).unwrap();
    }

    make_read_only_recursive(&tree).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&outside).unwrap().permissions().mode() & 0o200,
            0o200
        );
    }

    make_writable_recursive(&tree).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(tree.join("sub/file.txt"))
            .unwrap()
            .permissions()
            .mode();
        assert_ne!(mode & 0o200, 0);
        assert_eq!(mode & 0o022, 0);
    }

    remove_tree_writable(&tree).unwrap();
    assert!(!tree.exists());
    // Missing path is a clean no-op.
    assert!(make_writable_recursive(&tree).is_ok());
    assert!(remove_tree_writable(&tree).is_ok());
    assert_eq!(fs::read(&outside).unwrap(), b"untouched");

    // Retry removal simulation.
    let target = dir.join("retry_me");
    fs::create_dir_all(&target).unwrap();
    let mut attempts = 0usize;
    let mut waits = 0usize;
    remove_dir_retrying_with(
        &target,
        3,
        || waits += 1,
        |p| {
            attempts += 1;
            if attempts < 2 {
                Err(io::Error::new(io::ErrorKind::PermissionDenied, "busy"))
            } else {
                fs::remove_dir_all(p)
            }
        },
    )
    .unwrap();
    assert_eq!(attempts, 2);
    assert_eq!(waits, 1);
    assert!(!target.exists());

    // Bounded tree copies & symlink cycle rejection.
    let src = dir.join("src");
    let dst = dir.join("dst");
    fs::create_dir_all(src.join("a")).unwrap();
    fs::write(src.join("a/keep.txt"), b"ok").unwrap();
    fs::write(src.join(".DS_Store"), b"junk").unwrap();
    fs::write(src.join("skip.me"), b"no").unwrap();

    copy_tree_skipping(&src, &dst, &|name| name == OsStr::new("skip.me")).unwrap();
    assert!(dst.join("a/keep.txt").exists());
    assert!(!dst.join(".DS_Store").exists());
    assert!(!dst.join("skip.me").exists());

    let dst_follow = dir.join("dst_follow");
    copy_tree_following_links(&src, &dst_follow).unwrap();
    assert!(dst_follow.join("a/keep.txt").exists());
    assert!(!dst_follow.join(".DS_Store").exists());

    #[cfg(unix)]
    {
        let cyc = dir.join("cyc");
        fs::create_dir_all(&cyc).unwrap();
        std::os::unix::fs::symlink(&cyc, cyc.join("loop")).unwrap();
        let cyc_dst = dir.join("cyc_dst");
        assert!(copy_tree_following_links(&cyc, &cyc_dst).is_err());
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn git_work_tree_and_fail_closed_runner() {
    let dir = scratch_dir("git");
    let repo = dir.join("repo");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::create_dir_all(repo.join("sub")).unwrap();

    assert_eq!(
        nearest_existing_dir(&repo.join("sub/missing.txt")),
        repo.join("sub")
    );
    assert_eq!(git_work_tree(&repo.join("sub")), Some(repo.clone()));
    assert_eq!(git_work_tree(&dir), None);

    assert_eq!(
        git_in_work_tree(&repo, &|_| Some((true, "true\n".into(), String::new()))),
        GitTree::Inside
    );
    assert_eq!(
        git_in_work_tree(&repo, &|_| Some((
            false,
            String::new(),
            "fatal: not a git repository".into()
        ))),
        GitTree::Outside
    );
    assert!(matches!(
        git_in_work_tree(&repo, &|_| Some((false, String::new(), "boom".into()))),
        GitTree::Unknown(_)
    ));
    assert!(matches!(
        git_in_work_tree(&repo, &|_| None),
        GitTree::Unknown(_)
    ));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn atomic_io_private_files_cleanup_and_fleet_ledger() {
    assert_eq!(WINDOWS_RENAME_RETRIES, 7);
    assert_eq!(WINDOWS_RENAME_SHARING_ERRORS, [32, 33]);
    assert_eq!(MACOS_FULLFSYNC_REFUSED, [25, 45]);
    assert_eq!(TEMP_TRIES, 8);
    assert!(is_windows_sharing_violation(&io::Error::from_raw_os_error(
        32
    )));
    assert!(is_windows_sharing_violation(&io::Error::from_raw_os_error(
        33
    )));
    assert!(is_macos_fullfsync_refused(&io::Error::from_raw_os_error(
        25
    )));
    assert!(is_macos_fullfsync_refused(&io::Error::from_raw_os_error(
        45
    )));

    let dir = scratch_dir("atomic");
    let secret = dir.join("nested/secret.txt");
    let mut f = create_private_file(&secret).unwrap();
    f.write_all(b"private").unwrap();
    drop(f);
    assert!(create_private_file(&secret).is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&secret).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    let target = dir.join("state.txt");
    atomic_write(&target, b"v1").unwrap();
    atomic_write(&target, b"v2-longer").unwrap();
    assert_eq!(fs::read(&target).unwrap(), b"v2-longer");

    // Failed write must leave zero leftover `.atomic-*.tmp` files.
    let err = atomic_write_with(&target, |file| {
        file.write_all(b"partial")?;
        Err(io::Error::other("simulated failure"))
    });
    assert!(err.is_err());
    assert_eq!(fs::read(&target).unwrap(), b"v2-longer");
    for entry in fs::read_dir(&dir).unwrap() {
        let name = entry.unwrap().file_name().to_string_lossy().into_owned();
        assert!(!name.starts_with(".atomic-"), "leftover temp file: {name}");
    }

    // 4-platform ActiveOs omits retired iOS.
    assert_eq!(ActiveOs::parse("linux"), Some(ActiveOs::Linux));
    assert_eq!(ActiveOs::parse("windows"), Some(ActiveOs::Windows));
    assert_eq!(ActiveOs::parse("mac"), Some(ActiveOs::Mac));
    assert_eq!(ActiveOs::parse("macos"), Some(ActiveOs::Mac));
    assert_eq!(ActiveOs::parse("android"), Some(ActiveOs::Android));
    assert_eq!(ActiveOs::parse("ios"), None);

    let r1 = DeviceRecord {
        device: "deck".to_owned(),
        os: ActiveOs::Linux,
        build_id: "b1".to_owned(),
        patch_level: 0,
        last_sync_unix: 100,
        free_bytes: 2048,
    };
    let r2 = DeviceRecord {
        device: "desktop".to_owned(),
        os: ActiveOs::Windows,
        build_id: "b2".to_owned(),
        patch_level: 3,
        last_sync_unix: 200,
        free_bytes: 4096,
    };
    assert_eq!(drift_for(&r1, &r1), Drift::Same);
    assert_eq!(warning(&r1, &r1), None);
    assert_eq!(drift_for(&r1, &r2), Drift::Both);
    assert!(warning(&r1, &r2).is_some());

    let line = to_line(&r1).unwrap();
    assert_eq!(from_line(&format!("{line}\r")).unwrap(), r1);
    // Reject leading zeros and `+` sign on numeric fields.
    assert!(from_line("deck\tlinux\tb1\t01\t100\t2048").is_err());
    assert!(from_line("deck\tlinux\tb1\t+1\t100\t2048").is_err());

    let ledger = dir.join("fleet.tsv");
    assert!(read_records(&ledger).unwrap().is_empty());
    let mut list = vec![r1.clone()];
    upsert(&mut list, r2.clone());
    write_records(&ledger, &list).unwrap();
    let updated = upsert_file(
        &ledger,
        DeviceRecord {
            patch_level: 4,
            ..r2
        },
    )
    .unwrap();
    assert_eq!(updated.len(), 2);
    assert_eq!(updated[1].patch_level, 4);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dir_link_validation_and_round_trip() {
    // Pure cross-platform Windows junction builder tests.
    let ok = windows_junction_args(Path::new("C:/Games/Data"), Path::new("C:/App/game")).unwrap();
    assert_eq!(ok[0], OsStr::new("/D"));
    assert_eq!(ok[1], OsStr::new("/V:OFF"));
    assert_eq!(ok[4], OsStr::new("/J"));
    assert_eq!(ok[5], OsStr::new("\"C:\\App\\game\""));
    assert_eq!(ok[6], OsStr::new("\"C:\\Games\\Data\""));

    for bad in ["C:\\Bad%PATH%", "C:\\Bad\"Quote", "C:\\Bad\nLine"] {
        assert!(windows_junction_args(Path::new(bad), Path::new("C:\\ok")).is_err());
        assert!(windows_junction_args(Path::new("C:\\ok"), Path::new(bad)).is_err());
    }

    let dir = scratch_dir("link");
    let target = dir.join("target");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("marker.txt"), b"hi").unwrap();

    // Refuse containment cycle.
    assert!(link_dir(&target, &target).is_err());
    let nested_target = target.join("inner");
    fs::create_dir_all(&nested_target).unwrap();
    assert!(link_dir(&nested_target, &target).is_err());

    // Refuse regular file at link path.
    let regular = dir.join("regular.txt");
    fs::write(&regular, b"stay").unwrap();
    assert!(link_dir(&target, &regular).is_err());
    assert!(unlink_dir(&regular).is_err());
    assert!(!is_dir_link(&regular));

    #[cfg(unix)]
    {
        let link = dir.join("sub/link");
        link_dir(&target, &link).unwrap();
        assert!(is_dir_link(&link));
        // Idempotent second call.
        link_dir(&target, &link).unwrap();
        assert_eq!(fs::read(link.join("marker.txt")).unwrap(), b"hi");

        // Replace dangling link.
        let dangling = dir.join("dangling");
        std::os::unix::fs::symlink(dir.join("missing"), &dangling).unwrap();
        assert!(is_dir_link(&dangling));
        link_dir(&target, &dangling).unwrap();
        assert_eq!(fs::read(dangling.join("marker.txt")).unwrap(), b"hi");

        unlink_dir(&link).unwrap();
        assert!(!is_dir_link(&link));
        assert!(target.join("marker.txt").exists());
    }

    let _ = fs::remove_dir_all(&dir);
}
