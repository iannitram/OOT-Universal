// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for Wave 24 Helium `oot-platform-support` modules
//! (`build_version`, `stage_stamp`, and `ffi_header`).

use std::fs;
use std::path::PathBuf;

use oot_platform_support::build_version::{
    apple_short_version, commit_id, package_version_label, resolve, version_code, Inputs,
    VersionCodeError, ANDROID_VERSION_CODE_MAX,
};
use oot_platform_support::ffi_header::{declared_functions, foreign_symbols};
use oot_platform_support::stage_stamp::{
    clear_stamp, stage_done, stale_units, up_to_date, valid_unit_name, write_stamp, StageStampError,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        Self(std::env::temp_dir().join(format!("oot-w24-{tag}-{}-{nanos}", std::process::id())))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn build_version_end_to_end_release_and_dev() {
    let cargo = "[workspace.package]\nversion = \"1.4.2\"\n";
    let tags = ["v1.4.2"];
    let release = resolve(&Inputs {
        cargo_toml: Some(cargo),
        tags_at_head: &tags,
        sha: "deadbeef123456",
        commit_count: Some(25),
        ..Inputs::default()
    })
    .unwrap();
    assert_eq!(release.base, "1.4.2");
    assert_eq!(release.name, "1.4.2");
    assert_eq!(release.code, 10_402_025);
    assert_eq!(apple_short_version(&release.base).as_deref(), Some("1.4.2"));
    assert_eq!(
        package_version_label(&release.name, &release.code.to_string()).as_deref(),
        Some("1.4.2-10402025")
    );
    assert_eq!(commit_id(None, Some("DeadBeef123456")), "deadbeef1234");
    assert_eq!(
        version_code("210.0.0", 1),
        Err(VersionCodeError::OverAndroidLimit(
            u64::from(ANDROID_VERSION_CODE_MAX) + 1
        ))
    );
}

#[test]
fn stage_stamp_tracks_per_unit_recipe_flips_and_redacts_paths() {
    let dir = TempDir::new("stage");
    let baseline = [
        ("core", "opt=2\nvariant=base\n", "aaaa1111"),
        ("audio", "opt=2\nsimd=on\n", "bbbb2222"),
    ];
    assert!(!stage_done(&dir.0, &baseline));
    assert_eq!(stale_units(&dir.0, &baseline), ["core", "audio"]);

    for (unit, recipe, hash) in baseline {
        write_stamp(&dir.0, unit, recipe, hash).unwrap();
    }
    assert!(stage_done(&dir.0, &baseline));

    let flipped = [
        ("core", "opt=2\nvariant=fast\n", "aaaa1111"),
        ("audio", "opt=2\nsimd=on\n", "bbbb2222"),
    ];
    assert!(!stage_done(&dir.0, &flipped));
    assert_eq!(stale_units(&dir.0, &flipped), ["core"]);
    clear_stamp(&dir.0, "core").unwrap();
    assert!(!up_to_date(&dir.0, "core", baseline[0].1, baseline[0].2));

    let bad = write_stamp(&dir.0, "CON.stamp", "opt=2\n", "aaaa1111").unwrap_err();
    assert!(matches!(bad, StageStampError::InvalidUnitName(_)));
    assert!(!valid_unit_name("../escape"));
    assert!(!bad.to_string().contains('/'));
}

#[test]
fn ffi_header_audits_oot_declarations_and_catches_leaks() {
    let header = r#"
#pragma once
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif
typedef void (*OotLog)(const char *msg);
int32_t oot_init(void);
void oot_shutdown(void);
int *__errno_location(void) __attribute__((const));
extern int32_t fflush(void *stream);
#ifdef __cplusplus
}
#endif
"#;
    assert_eq!(
        declared_functions(header),
        ["oot_init", "oot_shutdown", "__errno_location", "fflush"]
    );
    assert_eq!(
        foreign_symbols(header, "oot_"),
        ["__errno_location", "fflush"]
    );
}
