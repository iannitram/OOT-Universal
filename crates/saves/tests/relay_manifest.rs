//! Authored save-relay manifest tests. Everything here is authored; no real save or game copy.

use oot_saves::relay::manifest::{
    provisional, Manifest, ManifestError, MAX_ID_LEN, PROVISIONAL_GAME_ID,
};
use serde_json::{json, Value};
use std::fs;

fn tmp(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("oot-manifest-{}-{}", std::process::id(), name));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn build(id: &str, include: &[&str], exclude: &[&str]) -> Result<Manifest, ManifestError> {
    Manifest::new(
        id,
        "Name",
        include.iter().map(|s| s.to_string()).collect(),
        exclude.iter().map(|s| s.to_string()).collect(),
    )
}

fn with_field(field: &str, value: Value) -> Vec<u8> {
    let mut doc: Value = serde_json::from_slice(&provisional().to_json().unwrap()).unwrap();
    doc[field] = value;
    serde_json::to_vec(&doc).unwrap()
}

#[test]
fn provisional_manifest_has_the_pinned_format_two_shape() {
    let value: Value = serde_json::from_slice(&provisional().to_json().unwrap()).unwrap();
    assert_eq!(value["format"], json!("2"));
    assert_eq!(value["strict_scope"], json!(true));
    assert_eq!(value["saves_from"], json!("launcher"));
    assert_eq!(value["saves"], json!({}));
    assert_eq!(value["id"], json!(PROVISIONAL_GAME_ID));
    assert!(!value["name"].as_str().unwrap().is_empty());
    assert!(!value["include"].as_array().unwrap().is_empty());
    assert!(value["exclude"].is_array());
    assert!(!PROVISIONAL_GAME_ID.contains("slot"));
}

#[test]
fn id_rules() {
    assert!(build("a", &["**"], &[]).is_ok());
    assert!(build(&"a".repeat(MAX_ID_LEN), &["**"], &[]).is_ok());
    assert!(build("0-x", &["**"], &[]).is_ok());
    for bad in [
        "", "-a", "A", "a_b", "a b", "a/b", "\u{e9}", "con", "nul", "com1", "lpt9", "aux",
    ] {
        assert!(
            matches!(build(bad, &["**"], &[]), Err(ManifestError::InvalidId(_))),
            "{bad:?}"
        );
    }
    let long = "a".repeat(MAX_ID_LEN + 1);
    assert!(matches!(
        build(&long, &["**"], &[]),
        Err(ManifestError::InvalidId(_))
    ));
}

#[test]
fn name_and_include_are_required() {
    for name in ["", "  "] {
        assert!(matches!(
            Manifest::new("a", name, vec!["**".into()], vec![]),
            Err(ManifestError::EmptyName)
        ));
    }
    assert!(matches!(
        build("a", &[], &[]),
        Err(ManifestError::EmptyInclude)
    ));
}

#[test]
fn pattern_rules() {
    for bad in [
        "",
        "/abs",
        "a\\b",
        "../x",
        "a/../b",
        "a/..",
        "a//b",
        "a/",
        "a\0b",
        "C:/Users/**",
        "c:secret",
        "a/C:x",
        "a:b",
        "//server/share",
        "**/x:y",
    ] {
        assert!(
            matches!(
                build("a", &[bad], &[]),
                Err(ManifestError::InvalidPattern(_))
            ),
            "include {bad:?}"
        );
        assert!(
            matches!(
                build("a", &["**"], &[bad]),
                Err(ManifestError::InvalidPattern(_))
            ),
            "exclude {bad:?}"
        );
    }
    assert!(build("a", &["saves/**", "*.sav", "..x"], &[]).is_ok());
}

#[test]
fn write_atomic_publishes_and_replaces() {
    let dir = tmp("write");
    let path = dir.join("manifest.json");
    provisional().write_atomic(&path).unwrap();
    assert_eq!(fs::read(&path).unwrap(), provisional().to_json().unwrap());
    let other = build("other", &["**"], &[]).unwrap();
    other.write_atomic(&path).unwrap();
    assert_eq!(fs::read(&path).unwrap(), other.to_json().unwrap());
    let names: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names.len(), 1, "no temporary left behind: {names:?}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn write_atomic_refuses_a_missing_parent_and_a_directory_target() {
    let dir = tmp("refuse");
    assert!(provisional()
        .write_atomic(dir.join("missing").join("m.json"))
        .is_err());
    let target = dir.join("m.json");
    fs::create_dir(&target).unwrap();
    assert!(provisional().write_atomic(&target).is_err());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn parse_round_trips_and_rejects_drift_from_the_pinned_shape() {
    let bytes = provisional().to_json().unwrap();
    assert_eq!(Manifest::parse(&bytes).unwrap(), provisional());
    assert!(Manifest::parse(&with_field("strict_scope", json!(false))).is_err());
    assert!(Manifest::parse(&with_field("saves", json!({"linux": "{data}/x"}))).is_err());
    assert!(Manifest::parse(&with_field("format", json!("1"))).is_err());
    assert!(Manifest::parse(&with_field("saves_from", json!("template"))).is_err());
    assert!(Manifest::parse(&with_field("id", json!("Bad"))).is_err());
    assert!(Manifest::parse(&with_field("include", json!(["../x"]))).is_err());
    assert!(Manifest::parse(b"not json").is_err());
}
