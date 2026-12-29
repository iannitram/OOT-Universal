#![forbid(unsafe_code)]
//! Wave 36 & 37 integration tests covering `radv_wait_gpu`, `relay_pull`, and
//! `android_compiler_bounds`.

use oot_platform_support::android_compiler_bounds::{
    validate_android_compiler_spec, AndroidCompilerSpec, CompilerBoundsError,
    MAX_ANDROID_COMPILER_JOBS, MAX_ANDROID_COMPILER_MEMORY_BYTES,
    MAX_ANDROID_COMPILER_TIMEOUT_SECS,
};
use oot_platform_support::fsutil::sha256_hex;
use oot_platform_support::radv_wait_gpu::{
    resolve_wait_gpu_frames, should_keep_gpu_texture_fast_paths, WaitGpuDecisionSource,
    WaitGpuPolicyInput, VK_DRIVER_ID_AMD_OPEN_SOURCE, VK_DRIVER_ID_AMD_PROPRIETARY,
    VK_DRIVER_ID_MESA_RADV, VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU,
    VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
};
use oot_platform_support::relay_pull::{
    pull, redact_message, DirSource, Manifest, ManifestEntry, PullError, PARTIAL_DIR_NAME,
    VERIFIED_FILE_NAME,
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
        "oot-w3637-{label}-{}-{stamp}-{seq}",
        std::process::id()
    ));
    fs::create_dir_all(&path).expect("create temp dir");
    path
}

#[test]
fn radv_wait_gpu_policy_matches_issue_159() {
    let radv_igpu = resolve_wait_gpu_frames(WaitGpuPolicyInput {
        driver_id: VK_DRIVER_ID_MESA_RADV,
        device_type: VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
        default_frames_ahead: 2,
        env_override: None,
    });
    assert_eq!(radv_igpu.wait_gpu_frames, 0);
    assert!(radv_igpu.is_amd_igpu);
    assert_eq!(
        radv_igpu.source,
        WaitGpuDecisionSource::AmdIntegratedDefault
    );

    let prop_igpu = resolve_wait_gpu_frames(WaitGpuPolicyInput {
        driver_id: VK_DRIVER_ID_AMD_PROPRIETARY,
        device_type: VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
        default_frames_ahead: 2,
        env_override: None,
    });
    assert_eq!(prop_igpu.wait_gpu_frames, 0);

    let radv_dgpu = resolve_wait_gpu_frames(WaitGpuPolicyInput {
        driver_id: VK_DRIVER_ID_MESA_RADV,
        device_type: VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU,
        default_frames_ahead: 2,
        env_override: None,
    });
    assert_eq!(radv_dgpu.wait_gpu_frames, 2);
    assert!(!radv_dgpu.is_amd_igpu);

    let other_igpu = resolve_wait_gpu_frames(WaitGpuPolicyInput {
        driver_id: VK_DRIVER_ID_AMD_OPEN_SOURCE,
        device_type: VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
        default_frames_ahead: 2,
        env_override: None,
    });
    assert_eq!(other_igpu.wait_gpu_frames, 2);

    let overridden = resolve_wait_gpu_frames(WaitGpuPolicyInput {
        driver_id: VK_DRIVER_ID_MESA_RADV,
        device_type: VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
        default_frames_ahead: 2,
        env_override: Some("3"),
    });
    assert_eq!(overridden.wait_gpu_frames, 3);
    assert_eq!(overridden.source, WaitGpuDecisionSource::EnvOverride);

    let rejected = resolve_wait_gpu_frames(WaitGpuPolicyInput {
        driver_id: VK_DRIVER_ID_MESA_RADV,
        device_type: VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
        default_frames_ahead: 2,
        env_override: Some("99"),
    });
    assert_eq!(rejected.wait_gpu_frames, 0);
    assert!(rejected.env_override_rejected);

    let fast = should_keep_gpu_texture_fast_paths(
        VK_DRIVER_ID_MESA_RADV,
        VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU,
    );
    assert!(!fast.astc_on_cpu);
    assert!(fast.gpu_unswizzle);
}

#[test]
fn relay_pull_resumes_preserves_keep_and_redacts_secrets() {
    let src = temp_dir("src");
    let dst = temp_dir("dst");
    let data = b"hello-thin-installer";
    let sha = sha256_hex(data);
    fs::write(src.join("game.bin"), data).unwrap();
    fs::write(dst.join("config.ini"), b"user=1\n").unwrap();

    // Seed a verified checkpoint inside game.partial/ to confirm resume reuse.
    let partial = dst.join(PARTIAL_DIR_NAME);
    fs::create_dir_all(&partial).unwrap();
    fs::write(partial.join("game.bin"), data).unwrap();
    fs::write(
        partial.join(VERIFIED_FILE_NAME),
        format!("{sha} {} game.bin\n", data.len()),
    )
    .unwrap();

    let manifest = Manifest {
        game_id: "oot-universal".into(),
        version: "1.0.0".into(),
        files: vec![ManifestEntry {
            path: "game.bin".into(),
            size: data.len() as u64,
            sha256: sha,
        }],
    };
    let summary = pull(
        &DirSource::new(&src),
        &manifest,
        &dst,
        Some(900_000_000),
        |_| {},
    )
    .expect("resumed pull should succeed");
    assert_eq!(summary.reused_files, 1);
    assert_eq!(summary.downloaded_files, 0);
    assert_eq!(fs::read(dst.join("config.ini")).unwrap(), b"user=1\n");

    let err = pull(&DirSource::new(&src), &manifest, &dst, Some(1024), |_| {}).unwrap_err();
    assert!(matches!(err, PullError::InsufficientSpace { .. }));

    let redacted = redact_message("Authorization: Bearer super_secret_token");
    assert!(!redacted.contains("super_secret_token"));
    assert!(redacted.contains("[REDACTED]"));

    let _ = fs::remove_dir_all(&src);
    let _ = fs::remove_dir_all(&dst);
}

#[test]
fn android_compiler_bounds_enforces_wx_and_isolation() {
    let valid = AndroidCompilerSpec {
        binary_path: "/data/app/pkg/lib/arm64/libcc.so".into(),
        read_only_bin_root: "/data/app/pkg/lib/arm64".into(),
        scratch_dir: "/data/user/0/pkg/cache/build".into(),
        private_data_root: "/data/user/0/pkg/cache".into(),
        jobs: MAX_ANDROID_COMPILER_JOBS,
        timeout_secs: MAX_ANDROID_COMPILER_TIMEOUT_SECS,
        memory_budget_bytes: MAX_ANDROID_COMPILER_MEMORY_BYTES,
        env: Vec::new(),
    };
    validate_android_compiler_spec(&valid).expect("valid spec must pass");

    let mut wx_bad = valid.clone();
    wx_bad.binary_path = "/sdcard/Download/cc".into();
    assert!(matches!(
        validate_android_compiler_spec(&wx_bad),
        Err(CompilerBoundsError::WxViolation(_))
    ));

    let mut iso_bad = valid.clone();
    iso_bad.scratch_dir = "/data/user/0/pkg/cache/../other".into();
    assert!(matches!(
        validate_android_compiler_spec(&iso_bad),
        Err(CompilerBoundsError::IsolationViolation(_))
    ));

    let mut env_bad = valid;
    env_bad
        .env
        .push(("LD_PRELOAD".into(), "/data/local/tmp/x.so".into()));
    assert!(matches!(
        validate_android_compiler_spec(&env_bad),
        Err(CompilerBoundsError::ForbiddenEnv(_))
    ));
}
