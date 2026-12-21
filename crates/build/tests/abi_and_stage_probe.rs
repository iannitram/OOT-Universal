// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for `oot_build_probe::abi_and_stage` (Wave 24.4, `#451`).

use std::fs;
use std::path::PathBuf;

use oot_build_probe::abi_and_stage::{
    declared_functions, verify_oot_ffi_header, BuildStagePlan, StageStampError, StageUnit,
    OOT_FFI_SYMBOL_PREFIX,
};

const REAL_ABI_PROBE_HEADER: &str = include_str!("../../../tools/probes/abi/oot_abi_probe.h");

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        Self(std::env::temp_dir().join(format!(
            "oot-abi-stage-{tag}-{}-{nanos}",
            std::process::id()
        )))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn real_oot_abi_probe_header_has_only_oot_symbols() {
    assert_eq!(OOT_FFI_SYMBOL_PREFIX, "oot_");
    assert_eq!(
        declared_functions(REAL_ABI_PROBE_HEADER),
        [
            "oot_abi_probe_create",
            "oot_abi_probe_call",
            "oot_abi_probe_read",
            "oot_abi_probe_write",
            "oot_abi_probe_shutdown",
        ]
    );
    assert_eq!(verify_oot_ffi_header(REAL_ABI_PROBE_HEADER), Ok(()));
}

#[test]
fn rejects_leaked_crt_and_double_underscore_symbols() {
    let leaky = format!(
        "{REAL_ABI_PROBE_HEADER}\nint *__errno_location(void);\nextern int32_t fflush(void *s);\n"
    );
    assert_eq!(
        verify_oot_ffi_header(&leaky),
        Err(vec!["__errno_location".to_owned(), "fflush".to_owned()])
    );
}

#[test]
fn build_stage_plan_rebuilds_only_units_with_changed_recipe() {
    let dir = TempDir::new("plan");
    let plan = BuildStagePlan::new(vec![
        StageUnit::new("renderer", "profile=release\nvariant=base\n", "hash1"),
        StageUnit::new("game", "profile=release\nsimd=on\n", "hash2"),
    ]);
    assert!(!plan.is_done(&dir.0));
    assert_eq!(plan.stale(&dir.0), ["renderer", "game"]);

    plan.mark_done(&dir.0, "renderer").unwrap();
    plan.mark_done(&dir.0, "game").unwrap();
    assert!(plan.is_done(&dir.0));

    let flipped = BuildStagePlan::new(vec![
        StageUnit::new("renderer", "profile=release\nvariant=speedfix\n", "hash1"),
        StageUnit::new("game", "profile=release\nsimd=on\n", "hash2"),
    ]);
    assert!(!flipped.is_done(&dir.0));
    assert_eq!(flipped.stale(&dir.0), ["renderer"]);

    flipped.clear(&dir.0, "renderer").unwrap();
    flipped.mark_done(&dir.0, "renderer").unwrap();
    assert!(flipped.is_done(&dir.0));
}

#[test]
fn invalid_unit_name_error_redacts_host_paths() {
    let dir = TempDir::new("bad-unit");
    let plan = BuildStagePlan::new(vec![StageUnit::new("nul", "opt=2\n", "abc")]);
    let err = plan.mark_done(&dir.0, "nul").unwrap_err();
    assert!(matches!(err, StageStampError::InvalidUnitName(_)));
    assert!(!err.to_string().contains('/'));
}

#[test]
fn repeated_mark_done_and_trailing_dot_are_safe() {
    let dir = TempDir::new("loop");
    let plan = BuildStagePlan::new(vec![StageUnit::new("renderer", "opt=2\n", "hash")]);
    for _ in 0..32 {
        plan.mark_done(&dir.0, "renderer").unwrap();
    }
    assert!(plan.is_done(&dir.0));
    let mut names: Vec<String> = fs::read_dir(&dir.0)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, ["renderer.stamp"]);

    let bad = BuildStagePlan::new(vec![StageUnit::new("renderer.", "opt=2\n", "hash")]);
    assert!(matches!(
        bad.mark_done(&dir.0, "renderer."),
        Err(StageStampError::InvalidUnitName(_))
    ));
}
