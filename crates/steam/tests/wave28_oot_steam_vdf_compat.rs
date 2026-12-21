// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Integration tests for Wave 28.4 `oot-steam` `vdf_compat` integration (`#482`).

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use oot_steam::register::{
    compat_shortcut_for, register, status, verify_user_shortcuts_vdf_compat, Registration,
};
use oot_steam::running::{close_steam_remediation, close_steam_steps_for_platform, SteamProbe};
use oot_steam::shortcut::{backup_shortcuts_vdf, upsert_shortcut, ShortcutSpec};
use oot_steam::vdf_compat::{game_mode_for, rungameid, vdf_write, CompatOs, CompatValue};
use oot_steam::SteamPlatform;

static SEQ: AtomicU64 = AtomicU64::new(0);

fn scratch_dir(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("oot-w28-steam-{tag}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

struct StoppedProbe;

impl SteamProbe for StoppedProbe {
    fn read_pid_file(&self) -> std::io::Result<Option<String>> {
        Ok(None)
    }
    fn read_comm(&self, _pid: u32) -> std::io::Result<Option<String>> {
        Ok(None)
    }
}

#[test]
fn zero_byte_shortcuts_vdf_suppresses_empty_backup() {
    let dir = scratch_dir("zero-bak");
    let vdf = dir.join("shortcuts.vdf");
    fs::write(&vdf, b"").unwrap();
    let backup = backup_shortcuts_vdf(&vdf).unwrap();
    assert_eq!(backup, None);

    fs::remove_file(&vdf).unwrap();
    let spec = ShortcutSpec::for_executable("OOT Universal", dir.join("oot-universal"));
    let outcome = upsert_shortcut(&vdf, &spec).unwrap();
    assert_eq!(outcome.backup, None);

    // Non-empty file must still produce a backup.
    let second = backup_shortcuts_vdf(&vdf).unwrap();
    assert!(second.is_some());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn register_and_status_expose_launch_uri_and_vdf_compat_roundtrip() {
    let root = scratch_dir("reg");
    let user_cfg = root.join("userdata").join("12345").join("config");
    fs::create_dir_all(&user_cfg).unwrap();
    let exe = root.join("oot-universal");
    fs::write(&exe, b"bin").unwrap();

    let reg = Registration::new(&root, &exe);
    let report = register(&reg, &StoppedProbe, false).unwrap();
    let expected_uri = format!("steam://rungameid/{}", rungameid(report.app_id));
    assert_eq!(report.launch_uri(), expected_uri);

    let st = status(&reg, &StoppedProbe).unwrap();
    assert_eq!(st.launch_uri(), expected_uri);

    let written_vdf = fs::read(user_cfg.join("shortcuts.vdf")).unwrap();
    assert!(verify_user_shortcuts_vdf_compat(&written_vdf).unwrap());
    assert!(verify_user_shortcuts_vdf_compat(b"").unwrap());

    let compat = compat_shortcut_for(CompatOs::Linux, &exe, None);
    let encoded = vdf_write(&[(
        "shortcuts".to_string(),
        CompatValue::Map(vec![(
            "0".to_string(),
            CompatValue::Map(compat.to_vdf_map()),
        )]),
    )])
    .unwrap();
    assert!(verify_user_shortcuts_vdf_compat(&encoded).unwrap());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn remediation_and_game_mode_helpers_work() {
    assert!(!close_steam_remediation().is_empty());
    assert!(!close_steam_steps_for_platform(SteamPlatform::Linux).is_empty());
    assert!(!close_steam_steps_for_platform(SteamPlatform::Windows).is_empty());
    assert!(!close_steam_steps_for_platform(SteamPlatform::Macos).is_empty());

    assert!(game_mode_for(CompatOs::Linux, |k| {
        (k == "SteamGamepadUI").then(|| "1".to_string())
    }));
    assert!(game_mode_for(CompatOs::Linux, |k| {
        (k == "XDG_CURRENT_DESKTOP").then(|| "KDE:gamescope".to_string())
    }));
    assert!(!game_mode_for(CompatOs::Windows, |_| Some("1".to_string())));
}
