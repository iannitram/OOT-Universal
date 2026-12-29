// SPDX-License-Identifier: GPL-3.0-only
//! Wave 33 integration tests for `#169` RADV GPU pass-timing invocation scrubbing and opt-in.

use std::path::Path;

use oot_contracts::relink_invocation::{
    PassTimingLevel, RendererDiagnostics, RuntimeInvocation, ENV_RX_VK_GPU_PROFILE,
    ENV_RX_VK_PASS_TIMING,
};
use oot_contracts::RuntimeLaunchConfig;

fn base_invocation() -> RuntimeInvocation {
    #[cfg(windows)]
    let (exe, user) = (
        Path::new(r"C:\opt\oot\bin\relink.exe"),
        Path::new(r"C:\var\lib\oot\user"),
    );
    #[cfg(not(windows))]
    let (exe, user) = (
        Path::new("/opt/oot/bin/relink"),
        Path::new("/var/lib/oot/user"),
    );
    RuntimeInvocation::new(&RuntimeLaunchConfig::default(), exe, user)
        .expect("valid base invocation")
}

#[test]
fn default_invocation_always_scrubs_pass_timing_and_legacy_alias() {
    let inv = base_invocation();
    assert!(inv.env_remove.contains(&ENV_RX_VK_PASS_TIMING.to_owned()));
    assert!(inv.env_remove.contains(&ENV_RX_VK_GPU_PROFILE.to_owned()));
    assert!(!inv.env.iter().any(|(k, _)| k == ENV_RX_VK_PASS_TIMING));
    assert!(!inv.env.iter().any(|(k, _)| k == ENV_RX_VK_GPU_PROFILE));
    assert!(inv
        .env_file_edits
        .iter()
        .any(|e| e.key == ENV_RX_VK_PASS_TIMING && e.value.is_none()));
    assert!(inv
        .env_file_edits
        .iter()
        .any(|e| e.key == ENV_RX_VK_GPU_PROFILE && e.value.is_none()));
}

#[test]
fn with_pass_timing_emits_summary_and_per_draw_while_scrubbing_gpu_profile() {
    let summary = base_invocation().with_pass_timing(PassTimingLevel::Summary);
    assert!(summary
        .env
        .contains(&(ENV_RX_VK_PASS_TIMING.to_owned(), "1".to_owned())));
    assert!(!summary
        .env_remove
        .contains(&ENV_RX_VK_PASS_TIMING.to_owned()));
    assert!(summary
        .env_remove
        .contains(&ENV_RX_VK_GPU_PROFILE.to_owned()));
    assert!(!summary.env.iter().any(|(k, _)| k == ENV_RX_VK_GPU_PROFILE));

    let per_draw = base_invocation().with_pass_timing(PassTimingLevel::PerDraw);
    assert!(per_draw
        .env
        .contains(&(ENV_RX_VK_PASS_TIMING.to_owned(), "2".to_owned())));
    assert!(per_draw
        .env_remove
        .contains(&ENV_RX_VK_GPU_PROFILE.to_owned()));
}

#[test]
fn renderer_diagnostics_preserves_pass_timing_scrub() {
    let diag = RendererDiagnostics {
        wait_gpu: Some(true),
        fast_sync: Some(false),
        frame_log: None,
    };
    let inv = base_invocation()
        .with_renderer_diagnostics(&diag)
        .expect("diagnostics should apply");
    assert!(inv.env_remove.contains(&ENV_RX_VK_PASS_TIMING.to_owned()));
    assert!(inv.env_remove.contains(&ENV_RX_VK_GPU_PROFILE.to_owned()));
}

#[test]
fn pass_timing_writes_to_relink_env_file_and_drops_stale_alias() {
    #[cfg(windows)]
    let base = std::env::temp_dir();
    #[cfg(not(windows))]
    let base = std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    let dir = base.join(format!("oot-w33-test-{}", std::process::id()));
    let bin = dir.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(dir.join("image.bin"), b"img").unwrap();
    std::fs::write(
        dir.join("relink_env.txt"),
        "RX_VK_GPU_PROFILE=1\nRX_VK_PASS_TIMING=9\nUNMANAGED_KEY=keep\n",
    )
    .unwrap();

    let inv = RuntimeInvocation::new(
        &RuntimeLaunchConfig::default(),
        &bin.join("relink"),
        &dir.join("user"),
    )
    .unwrap()
    .with_pass_timing(PassTimingLevel::Summary);
    inv.write_files().unwrap();

    let text = std::fs::read_to_string(dir.join("relink_env.txt")).unwrap();
    assert!(text.contains("RX_VK_PASS_TIMING=1"));
    assert!(!text.contains("RX_VK_GPU_PROFILE="));
    assert!(text.contains("UNMANAGED_KEY=keep"));

    let _ = std::fs::remove_dir_all(&dir);
}
