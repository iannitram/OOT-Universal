// SPDX-License-Identifier: GPL-3.0-only
//! Wave 43 adversarial regression tests for `oot-platform-support`.

use oot_platform_support::adreno_layer_scratch::{LayerScratchPolicy, VulkanDeviceObservation};
use oot_platform_support::android_compiler_bounds::{
    validate_android_compiler_spec, AndroidCompilerSpec, CompilerBoundsError,
};
use oot_platform_support::android_pad::PadLayoutOverride;
use oot_platform_support::android_runtime::{
    plan_android_vulkan_runtime, AndroidVulkanRuntimeInput, DEFAULT_ANDROID_RENDER_THREAD_NAME,
};
use oot_platform_support::relay_pull::{is_kept_path, redact_message, validate_rel_path, Manifest};
use oot_platform_support::switch_nso::nso_to_flat_image;
use oot_platform_support::switch_sarc::parse_sarc;

#[test]
fn redact_message_handles_multiple_tokens_and_case_variants() {
    let raw = "Bearer first_tok and bearer second_tok token=third refresh_token=fourth password=fifth client_secret=sixth";
    let out = redact_message(raw);
    for secret in [
        "first_tok",
        "second_tok",
        "third",
        "fourth",
        "fifth",
        "sixth",
    ] {
        assert!(!out.contains(secret), "leaked {secret:?} in {out:?}");
    }
    assert!(out.contains("[REDACTED]"));
}

#[test]
fn relay_pull_keep_is_case_insensitive_and_blocks_windows_reserved_names() {
    assert!(is_kept_path("user/save.dat"));
    assert!(is_kept_path("USER/save.dat"));
    assert!(is_kept_path("Config.ini"));
    assert!(is_kept_path("LOGS/run.log"));
    assert!(is_kept_path("User"));

    for bad in ["CON", "con.txt", "NUL", "COM1.dat", "LPT9", "foo.", "bar "] {
        assert!(
            validate_rel_path(bad).is_err(),
            "expected unsafe Windows path {bad:?} to be rejected"
        );
    }
}

#[test]
fn relay_pull_manifest_json_supports_rfc8259_unicode_and_control_escapes() {
    let json = br#"{"game_id":"oot\u002d1","version":"1\b\f","files":[]}"#;
    let manifest = Manifest::from_json(json).expect("valid RFC 8259 JSON escapes");
    assert_eq!(manifest.game_id, "oot-1");
}

#[test]
fn android_compiler_bounds_rejects_equality_double_slash_case_and_ld_dyld_prefixes() {
    let base = || AndroidCompilerSpec {
        binary_path: "/data/app/pkg/lib/arm64/libcc.so".to_owned(),
        read_only_bin_root: "/data/app/pkg/lib/arm64".to_owned(),
        scratch_dir: "/data/user/0/pkg/cache/build".to_owned(),
        private_data_root: "/data/user/0/pkg/cache".to_owned(),
        jobs: 2,
        timeout_secs: 60,
        memory_budget_bytes: 1024 * 1024,
        env: Vec::new(),
    };

    let mut eq = base();
    eq.binary_path = eq.read_only_bin_root.clone();
    assert!(matches!(
        validate_android_compiler_spec(&eq),
        Err(CompilerBoundsError::WxViolation(_))
    ));

    let mut dup = base();
    dup.scratch_dir = "//SDCARD/tmp".to_owned();
    assert!(matches!(
        validate_android_compiler_spec(&dup),
        Err(CompilerBoundsError::IsolationViolation(_))
    ));

    let mut env = base();
    env.env.push(("LD_CONFIG_PATH".to_owned(), "/x".to_owned()));
    assert!(matches!(
        validate_android_compiler_spec(&env),
        Err(CompilerBoundsError::ForbiddenEnv(_))
    ));
}

#[test]
fn mali_push_constant_ssbo_plan_returns_none_on_u32_overflow() {
    let dev = VulkanDeviceObservation {
        vendor_id: 0x13B5,
        device_id: 0,
        device_name: Some("Mali-G720"),
        driver_name: None,
    };
    let plan = plan_android_vulkan_runtime(&AndroidVulkanRuntimeInput {
        device: dev,
        layer_scratch_policy: LayerScratchPolicy::AutoHardwareMatch,
        available_cores: 4,
        cpu_clocks: &[],
        requested_workers: 2,
        pad_candidates: &[],
        chosen_pad_descriptor: None,
        pad_layout_override: PadLayoutOverride::Auto,
        render_thread_name: DEFAULT_ANDROID_RENDER_THREAD_NAME,
    })
    .expect("plan should build");
    assert_eq!(plan.mali_push_constant_ssbo_plan(&dev, u32::MAX, 128), None);
}

#[test]
fn switch_nso_rejects_overlapping_non_empty_segments() {
    let mut nso = vec![0u8; 0x120];
    nso[0..4].copy_from_slice(b"NSO0");
    // text: file_off=0x100, mem_off=0, decomp=0x10
    nso[0x10..0x14].copy_from_slice(&0x100u32.to_le_bytes());
    nso[0x14..0x18].copy_from_slice(&0u32.to_le_bytes());
    nso[0x18..0x1C].copy_from_slice(&0x10u32.to_le_bytes());
    // rodata overlapping text: file_off=0x110, mem_off=0x08, decomp=0x10
    nso[0x20..0x24].copy_from_slice(&0x110u32.to_le_bytes());
    nso[0x24..0x28].copy_from_slice(&0x08u32.to_le_bytes());
    nso[0x28..0x2C].copy_from_slice(&0x10u32.to_le_bytes());

    let res = nso_to_flat_image::<fn(&[u8], usize) -> Result<Vec<u8>, _>>(&nso, None, None);
    assert!(res.is_err());
}

#[test]
fn switch_sarc_rejects_short_sfat_header_length() {
    let mut sarc = vec![0u8; 64];
    sarc[0..4].copy_from_slice(b"SARC");
    sarc[4..6].copy_from_slice(&0x14u16.to_le_bytes());
    sarc[6..8].copy_from_slice(&0xFFFEu16.to_be_bytes()); // little-endian BOM
    sarc[8..12].copy_from_slice(&64u32.to_le_bytes());
    sarc[12..16].copy_from_slice(&48u32.to_le_bytes());
    sarc[0x14..0x18].copy_from_slice(b"SFAT");
    sarc[0x18..0x1A].copy_from_slice(&4u16.to_le_bytes()); // invalid < 12
    assert!(parse_sarc(&sarc).is_err());
}

#[cfg(unix)]
mod unix {
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    use oot_platform_support::switch_dump::{validate_switch_dump_layout, SwitchDumpError};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    fn scratch_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "oot-ps-wave43-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    #[test]
    fn switch_dump_refuses_symlinked_main_npdm() {
        let root = scratch_dir("dump-symlink");
        let exefs = root.join("exefs");
        let romfs = root.join("romfs");
        fs::create_dir_all(&exefs).expect("create exefs");
        fs::create_dir_all(&romfs).expect("create romfs");
        fs::write(exefs.join("main"), b"nso").expect("write main");
        let outside = root.join("outside.npdm");
        fs::write(&outside, vec![0u8; 0x80]).expect("write outside");
        symlink(&outside, exefs.join("main.npdm")).expect("symlink npdm");

        let err = validate_switch_dump_layout(&root, None)
            .expect_err("symlinked main.npdm must be refused");
        assert_eq!(err, SwitchDumpError::MissingFile("exefs/main.npdm"));

        let _ = fs::remove_dir_all(&root);
    }
}
