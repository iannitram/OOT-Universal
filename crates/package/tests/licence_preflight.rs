// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for `oot_package::licence_preflight` (Wave 25.4, `#460`).

use std::fs;
use std::path::PathBuf;

use oot_package::licence_preflight::{
    collect_crate_licences_with, LicenceCollectRequest, LicencePreflightError,
};

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("oot-w25-lic-{tag}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn collects_upstream_notice_and_template_fallback_normalized_to_lf() {
    let root = temp_dir("collect");
    let crate_a_dir = root.join("src-a");
    let crate_b_dir = root.join("src-b");
    let out_dir = root.join("out");
    fs::create_dir_all(&crate_a_dir).unwrap();
    fs::create_dir_all(&crate_b_dir).unwrap();
    fs::write(crate_a_dir.join("LICENSE"), "Custom A\r\nLine 2\r\n").unwrap();

    let metadata = serde_json::json!({
        "packages": [
            {
                "name": "crate-a",
                "version": "1.0.0",
                "license": "MIT",
                "authors": [concat!("Alice <alice", "@", "example.org>")],
                "manifest_path": crate_a_dir.join("Cargo.toml").to_string_lossy()
            },
            {
                "name": "crate-b",
                "version": "2.1.0",
                "license": "MIT OR Apache-2.0",
                "authors": [concat!("Bob <bob", "@", "example.org>")],
                "manifest_path": crate_b_dir.join("Cargo.toml").to_string_lossy()
            }
        ]
    })
    .to_string();
    let tree = "oot-package v0.1.0\ncrate-a v1.0.0\ncrate-b v2.1.0\n";

    let req = LicenceCollectRequest {
        target: "x86_64-unknown-linux-gnu",
        own_prefixes: &["oot-"],
        accepted_refs: &[],
    };
    let report = collect_crate_licences_with(&out_dir, &req, &metadata, tree).unwrap();
    assert_eq!(report.notice_files_written, 2);
    assert_eq!(
        report.crates,
        vec![
            ("crate-a".to_owned(), "1.0.0".to_owned()),
            ("crate-b".to_owned(), "2.1.0".to_owned()),
        ]
    );

    let summary = fs::read_to_string(out_dir.join("rust-crates.txt")).unwrap();
    assert!(!summary.contains('\r'));
    assert!(summary.contains("crate-a 1.0.0 (MIT)"));
    assert!(summary.contains("crate-b 2.1.0 (MIT OR Apache-2.0)"));

    let copied = fs::read_to_string(out_dir.join("rust/crate-a-1.0.0/LICENSE")).unwrap();
    assert_eq!(copied, "Custom A\nLine 2\n");

    let generated = fs::read_to_string(out_dir.join("rust/crate-b-2.1.0/LICENSE-MIT.txt")).unwrap();
    assert!(generated.contains("Copyright (c) Bob"));
    assert!(!generated.contains(concat!("bob", "@", "example.org")));
    assert!(!generated.contains('\r'));

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn rejects_unsafe_coords_bad_target_and_unknown_licence() {
    let out_dir = temp_dir("errors");
    let bad_req = LicenceCollectRequest {
        target: "../bad",
        own_prefixes: &[],
        accepted_refs: &[],
    };
    assert!(matches!(
        collect_crate_licences_with(&out_dir, &bad_req, "{\"packages\":[]}", ""),
        Err(LicencePreflightError::InvalidTargetTriple(_))
    ));

    let req = LicenceCollectRequest {
        target: "x86_64-unknown-linux-gnu",
        own_prefixes: &[],
        accepted_refs: &[],
    };
    assert!(matches!(
        collect_crate_licences_with(&out_dir, &req, "{\"packages\":[]}", "../evil v1.0.0\n"),
        Err(LicencePreflightError::UnsafeCrateCoord { .. })
    ));

    let unknown_meta = serde_json::json!({
        "packages": [
            {
                "name": "mystery",
                "version": "0.1.0",
                "license": "Proprietary-Unknown",
                "authors": [],
                "manifest_path": out_dir.join("missing/Cargo.toml").to_string_lossy()
            }
        ]
    })
    .to_string();
    let err =
        collect_crate_licences_with(&out_dir, &req, &unknown_meta, "mystery v0.1.0\n").unwrap_err();
    assert!(matches!(
        err,
        LicencePreflightError::MissingLicenceNotice { .. }
    ));
    assert!(!err
        .to_string()
        .contains(&out_dir.to_string_lossy().into_owned()));

    let _ = fs::remove_dir_all(&out_dir);
}
