#![forbid(unsafe_code)]
//! Wave 36 integration tests: `save-relay` `GameFilesManifest` thin-install bridge.

use oot_platform_support::fsutil::sha256_hex;
use oot_platform_support::relay_pull::{DirSource, Manifest, ManifestEntry, PARTIAL_DIR_NAME};
use oot_platform_support::relay_pull::{PullError, SPARE};
use oot_platform_support::thin_install::{
    check_thin_install_headroom, parse_oot_game_files_manifest, pull_oot_game_files, OOT_GAME_ID,
};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    let seq = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    #[cfg(windows)]
    let base = std::env::temp_dir();
    #[cfg(not(windows))]
    let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    let path = base.join(format!(
        "oot-w36-thin-{label}-{}-{stamp}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&path).expect("create temp dir");
    path
}

#[test]
fn thin_install_rejects_wrong_game_id_and_pulls_valid_manifest() {
    let payload = b"synthetic-game-file";
    let sha = sha256_hex(payload);

    let wrong = Manifest {
        game_id: "other-game".into(),
        version: "1.0.0".into(),
        files: vec![ManifestEntry {
            path: "bin/app.bin".into(),
            size: payload.len() as u64,
            sha256: sha.clone(),
        }],
    };
    assert!(parse_oot_game_files_manifest(wrong.to_json().as_bytes()).is_err());

    let src = temp_dir("src");
    let dst = temp_dir("dst");
    fs::create_dir_all(src.join("bin")).unwrap();
    fs::write(src.join("bin/app.bin"), payload).unwrap();

    // Seed user-owned KEEP file that must survive thin-install swap.
    fs::write(dst.join("config.ini"), b"keep=1\n").unwrap();

    let good = Manifest {
        game_id: OOT_GAME_ID.into(),
        version: "1.0.0".into(),
        files: vec![ManifestEntry {
            path: "bin/app.bin".into(),
            size: payload.len() as u64,
            sha256: sha,
        }],
    };
    let parsed = parse_oot_game_files_manifest(good.to_json().as_bytes()).expect("parse manifest");
    let mut events = 0usize;
    let summary = pull_oot_game_files(
        &DirSource::new(&src),
        &parsed,
        &dst,
        Some(1_000_000_000),
        |_| {
            events += 1;
        },
    )
    .expect("pull should succeed");

    assert_eq!(summary.downloaded_files, 1);
    assert_eq!(events, 1);
    assert!(summary.kept_entries.contains(&"config.ini".to_owned()));
    assert_eq!(fs::read(dst.join("config.ini")).unwrap(), b"keep=1\n");
    assert_eq!(fs::read(dst.join("bin/app.bin")).unwrap(), payload);
    assert!(!dst.join(PARTIAL_DIR_NAME).exists());

    let _ = fs::remove_dir_all(&src);
    let _ = fs::remove_dir_all(&dst);
}

#[test]
fn thin_install_headroom_and_keep_path_refusal() {
    let payload = b"synthetic-game-file";
    let sha = sha256_hex(payload);

    let ok_manifest = Manifest {
        game_id: OOT_GAME_ID.into(),
        version: "1.0.0".into(),
        files: vec![ManifestEntry {
            path: "bin/app.bin".into(),
            size: payload.len() as u64,
            sha256: sha.clone(),
        }],
    };
    let needed = check_thin_install_headroom(&ok_manifest, SPARE + payload.len() as u64)
        .expect("exact headroom should pass");
    assert_eq!(needed, SPARE + payload.len() as u64);

    let err = check_thin_install_headroom(&ok_manifest, SPARE).expect_err("short headroom fails");
    assert!(matches!(err, PullError::InsufficientSpace { .. }));

    for forbidden in ["user/save.bin", "config.ini", "logs/oot.log"] {
        let m = Manifest {
            game_id: OOT_GAME_ID.into(),
            version: "1.0.0".into(),
            files: vec![ManifestEntry {
                path: forbidden.into(),
                size: payload.len() as u64,
                sha256: sha.clone(),
            }],
        };
        let err = parse_oot_game_files_manifest(m.to_json().as_bytes())
            .expect_err("KEEP path must be refused");
        assert!(
            matches!(err, PullError::UnsafePath(_)),
            "path={forbidden} err={err}"
        );
    }
}
