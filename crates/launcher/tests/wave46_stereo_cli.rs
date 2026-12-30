// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! Wave 46 CLI, SettingsService persistence, and `--print-state` tests for 3D SBS & XREAL settings.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use oot_contracts::{StereoMode, ENV_SBS_VIDEO_SWAP, ENV_STEREO_MODE};
use oot_launcher::headless::{parse_args, render_state, run_headless, HeadlessError};
use oot_launcher::services::{SettingsService, SettingsStore};

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn scratch_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "oot-wave46-cli-{label}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn cli_parses_stereo_mode_and_sbs_video_swap_and_rejects_invalid_values() {
    let cfg = parse_args(
        [
            "--stereo-mode",
            "full-sbs",
            "--sbs-video-swap",
            "off",
            "--print-state",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .expect("valid stereo flags should parse");
    assert_eq!(cfg.stereo_mode, Some(StereoMode::FullSbs));
    assert_eq!(cfg.sbs_video_swap, Some(false));
    assert!(!cfg.should_delegate_to_gui());

    for (token, expected) in [
        ("off", StereoMode::Off),
        ("auto", StereoMode::Auto),
        ("full-sbs", StereoMode::FullSbs),
        ("half-sbs", StereoMode::HalfSbs),
    ] {
        let parsed = parse_args(["--stereo-mode", token].into_iter().map(str::to_owned)).unwrap();
        assert_eq!(parsed.stereo_mode, Some(expected));
    }

    let on_cfg = parse_args(["--sbs-video-swap", "on"].into_iter().map(str::to_owned)).unwrap();
    assert_eq!(on_cfg.sbs_video_swap, Some(true));

    assert!(matches!(
        parse_args(["--stereo-mode", "anaglyph"].into_iter().map(str::to_owned)),
        Err(HeadlessError::Usage(_))
    ));
    assert!(matches!(
        parse_args(["--sbs-video-swap", "maybe"].into_iter().map(str::to_owned)),
        Err(HeadlessError::Usage(_))
    ));
}

#[test]
fn headless_run_persists_stereo_settings_prints_state_and_propagates_runtime_env() {
    let dir = scratch_dir("persist");
    let settings_file = dir.join("settings.json");
    let runtime = dir.join("relink-game");
    let user_dir = dir.join("saves");

    let cfg = parse_args(
        [
            "--headless",
            "--settings-path",
            settings_file.to_str().unwrap(),
            "--runtime",
            runtime.to_str().unwrap(),
            "--user-dir",
            user_dir.to_str().unwrap(),
            "--stereo-mode",
            "auto",
            "--sbs-video-swap",
            "off",
            "--print-state",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .unwrap();

    let outcome = run_headless(&cfg, &[]).expect("headless run should succeed");
    assert_eq!(outcome.snapshot.settings.stereo_mode(), StereoMode::Auto);
    assert!(!outcome.snapshot.settings.sbs_video_swap());

    let state = render_state(&outcome);
    assert!(state.contains("settings.stereo_mode=auto\n"), "{state}");
    assert!(state.contains("settings.sbs_video_swap=false\n"), "{state}");

    // Reload via SettingsService and confirm persistence + RuntimeInvocation env propagation.
    let svc = SettingsService::start(
        SettingsStore::File(settings_file.clone()),
        runtime.clone(),
        user_dir.clone(),
    )
    .expect("SettingsService should reload persisted settings");
    assert_eq!(svc.current().stereo_mode(), StereoMode::Auto);
    assert!(!svc.current().sbs_video_swap());
    assert!(svc
        .invocation()
        .env
        .iter()
        .any(|(k, v)| k == ENV_STEREO_MODE && v == "auto"));
    assert!(svc
        .invocation()
        .env
        .iter()
        .any(|(k, v)| k == ENV_SBS_VIDEO_SWAP && v == "0"));
    assert!(svc
        .invocation()
        .env
        .iter()
        .any(|(k, v)| k == "RELINK_NO_UPDATE_CHECK" && v == "1"));

    let _ = fs::remove_dir_all(&dir);
}
