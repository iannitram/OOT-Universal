// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Integration tests for `oot_steam::vdf_compat`.

use oot_steam::vdf_compat::{
    assets_dir_for, close_steam, close_steam_steps, game_mode, game_mode_for,
    launcher_shortcut_for, rungameid, shortcut_app_id, steam_has_shortcut, steam_running_on,
    tasklist_shows_steam, vdf_read, vdf_write, write_shortcut_compat, CompatOs, CompatShortcut,
    CompatValue, VdfCompatError, GAMESCOPE_DESKTOP, ICON_FILE, STEAM_GAMEPAD_UI,
    STEAM_PROCESS_NAMES, TASKLIST, TASKLIST_ARGS, XDG_CURRENT_DESKTOP,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn fresh_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "oot-w27-vdf-compat-{label}-{}-{seq}-{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn vdf_read_empty_write_roundtrip_and_nul_refusal() {
    assert_eq!(vdf_read(&[]).expect("empty vdf"), Vec::new());

    let entries = vec![(
        "shortcuts".to_string(),
        CompatValue::Map(vec![(
            "0".to_string(),
            CompatValue::Map(vec![
                ("AppName".to_string(), CompatValue::Str("Demo".to_string())),
                ("appid".to_string(), CompatValue::Int(0x8000_1234)),
            ]),
        )]),
    )];
    let bytes = vdf_write(&entries).expect("write vdf");
    assert_eq!(vdf_read(&bytes).expect("roundtrip"), entries);

    let bad_key = vec![("bad\0key".to_string(), CompatValue::Str("ok".to_string()))];
    assert_eq!(vdf_write(&bad_key), Err(VdfCompatError::ContainsNul));
    let bad_val = vec![("ok".to_string(), CompatValue::Str("bad\0val".to_string()))];
    assert_eq!(vdf_write(&bad_val), Err(VdfCompatError::ContainsNul));
    let nested_nul = vec![(
        "outer".to_string(),
        CompatValue::Map(vec![("inner\0k".to_string(), CompatValue::Int(1))]),
    )];
    assert_eq!(vdf_write(&nested_nul), Err(VdfCompatError::ContainsNul));

    // MAX_DEPTH exceeded in both vdf_write and vdf_read.
    let mut deep = Vec::new();
    for _ in 0..=oot_steam::vdf_compat::MAX_DEPTH {
        deep = vec![("d".to_string(), CompatValue::Map(deep))];
    }
    assert_eq!(vdf_write(&deep), Err(VdfCompatError::DepthExceeded));
    let mut deep_bytes = Vec::new();
    for _ in 0..=oot_steam::vdf_compat::MAX_DEPTH {
        deep_bytes.extend_from_slice(&[0x00, b'd', 0x00]);
    }
    deep_bytes.extend(std::iter::repeat_n(
        0x08u8,
        oot_steam::vdf_compat::MAX_DEPTH + 2,
    ));
    assert_eq!(vdf_read(&deep_bytes), Err(VdfCompatError::DepthExceeded));

    // Truncated / malformed binary VDF rejection.
    assert!(matches!(
        vdf_read(&[0x01, b'k', 0x00, b'v', 0x00]),
        Err(VdfCompatError::Malformed(_))
    )); // missing 0x08
    assert!(matches!(
        vdf_read(&[0x02, b'i', 0x00, 0x01, 0x02]),
        Err(VdfCompatError::Malformed(_))
    )); // truncated i32
    assert!(matches!(
        vdf_read(&[0x01, b'k', 0x00, b'u']),
        Err(VdfCompatError::Malformed(_))
    )); // unterminated cstr
    assert!(matches!(
        vdf_read(&[0x09, b'k', 0x00, 0x08]),
        Err(VdfCompatError::Malformed(_))
    )); // unknown tag
    assert!(matches!(
        vdf_read(&[0x01, b'k', 0x00, 0xFF, 0x00, 0x08]),
        Err(VdfCompatError::Malformed(_))
    )); // invalid UTF-8

    let app_id = shortcut_app_id("\"game\"", "OOT");
    assert_eq!(app_id & 0x8000_0000, 0x8000_0000);
    assert_eq!(rungameid(app_id), (u64::from(app_id) << 32) | 0x0200_0000);
}

#[test]
fn compat_os_game_mode_assets_and_close_steps() {
    assert_eq!(CompatOs::ALL.len(), 4);
    assert_eq!(STEAM_PROCESS_NAMES, ["steam", "steam_osx", "Steam"]);
    assert_eq!(TASKLIST, "tasklist.exe");
    assert!(!TASKLIST_ARGS.is_empty());
    assert!(tasklist_shows_steam("steam.exe  1234 Console  1  100 K\n"));
    assert!(!tasklist_shows_steam("INFO: No tasks are running\n"));

    assert!(steam_running_on(CompatOs::Android, None));
    assert!(!close_steam().is_empty());
    assert!(!close_steam_steps(CompatOs::Linux).is_empty());
    assert!(!close_steam_steps(CompatOs::Windows).is_empty());
    assert!(!close_steam_steps(CompatOs::Macos).is_empty());

    assert!(game_mode(|k| if k == STEAM_GAMEPAD_UI {
        Some("1".to_string())
    } else {
        None
    }));
    assert!(game_mode(|k| if k == XDG_CURRENT_DESKTOP {
        Some(GAMESCOPE_DESKTOP.to_string())
    } else {
        None
    }));
    assert!(!game_mode_for(CompatOs::Windows, |k| {
        if k == STEAM_GAMEPAD_UI {
            Some("1".to_string())
        } else {
            None
        }
    }));

    assert_eq!(
        assets_dir_for(CompatOs::Macos, Path::new("App.app")),
        PathBuf::from("App.app")
            .join("Contents")
            .join("Resources")
            .join("assets")
    );
    assert_eq!(
        assets_dir_for(CompatOs::Linux, Path::new("app")),
        PathBuf::from("app").join("assets")
    );
    let icon = PathBuf::from("app").join("assets").join(ICON_FILE);
    let sc = launcher_shortcut_for(
        CompatOs::Linux,
        "OOT-Universal",
        Path::new("app/oot-launcher"),
        Some(&icon),
    );
    assert_eq!(sc.app_name, "OOT-Universal");
    assert!(sc.exe.contains("oot-launcher"));
}

#[test]
fn write_shortcut_compat_skips_empty_bak_and_rolls_back_on_nul() {
    let dir = fresh_temp_dir("shortcuts");
    let u1_cfg = dir.join("111").join("config");
    let u2_cfg = dir.join("222").join("config");
    let u0_cfg = dir.join("0").join("config");
    fs::create_dir_all(&u1_cfg).expect("mkdir u1");
    fs::create_dir_all(&u2_cfg).expect("mkdir u2");
    fs::create_dir_all(&u0_cfg).expect("mkdir u0");

    // Empty prior shortcuts.vdf must NOT produce a .bak file.
    let u1_vdf = u1_cfg.join("shortcuts.vdf");
    fs::write(&u1_vdf, []).expect("write empty vdf");

    let sc = CompatShortcut {
        app_name: "OOT-Universal".to_string(),
        exe: "\"/app/oot\"".to_string(),
        start_dir: "\"/app\"".to_string(),
        icon: String::new(),
        launch_options: String::new(),
        tags: vec!["Nintendo".to_string()],
    };
    let written = write_shortcut_compat(&dir, &sc, false).expect("write_shortcut_compat");
    assert_eq!(written, 2, "user '0' must be skipped");
    assert!(!u1_cfg.join("shortcuts.vdf.bak").exists());
    assert!(steam_has_shortcut(&dir, "OOT-Universal", "\"/app/oot\""));

    // Updating a non-empty prior file DOES write .bak.
    let _ = write_shortcut_compat(&dir, &sc, false).expect("second write");
    assert!(u1_cfg.join("shortcuts.vdf.bak").exists());

    // NUL refusal must fail before mutating ANY user file.
    let before = fs::read(&u1_vdf).expect("read before nul");
    let bad = CompatShortcut {
        app_name: "bad\0name".to_string(),
        ..sc
    };
    assert_eq!(
        write_shortcut_compat(&dir, &bad, false),
        Err(VdfCompatError::ContainsNul)
    );
    assert_eq!(fs::read(&u1_vdf).expect("read after nul"), before);

    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn unix_fake_pgrep_fail_closed_and_etxtbsy_retry() {
    use std::os::unix::fs::PermissionsExt;

    let dir = fresh_temp_dir("pgrep");
    let pgrep = dir.join("pgrep");
    let write_fake = |script: &str| {
        fs::write(&pgrep, script).expect("write fake pgrep");
        let mut perms = fs::metadata(&pgrep).expect("stat").permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&pgrep, perms).expect("chmod");
    };

    // Missing pgrep -> fail closed (true).
    let empty_dir = fresh_temp_dir("empty-path");
    assert!(steam_running_on(
        CompatOs::Linux,
        Some(empty_dir.as_os_str())
    ));
    let _ = fs::remove_dir_all(&empty_dir);

    // Exit 0 -> running (true).
    write_fake("#!/bin/sh\nexit 0\n");
    assert!(steam_running_on(CompatOs::Linux, Some(dir.as_os_str())));

    // Exit 1 -> not running (false).
    write_fake("#!/bin/sh\nexit 1\n");
    assert!(!steam_running_on(CompatOs::Linux, Some(dir.as_os_str())));

    // Exit 2 (error) -> fail closed (true).
    write_fake("#!/bin/sh\nexit 2\n");
    assert!(steam_running_on(CompatOs::Linux, Some(dir.as_os_str())));

    // Parallel invocation stress test covering ETXTBSY retry safety.
    write_fake("#!/bin/sh\nexit 1\n");
    let path_os = dir.as_os_str().to_os_string();
    let handles: Vec<_> = (0..4)
        .map(|_| {
            let p = path_os.clone();
            std::thread::spawn(move || steam_running_on(CompatOs::Linux, Some(&p)))
        })
        .collect();
    for h in handles {
        assert!(!h.join().expect("thread join"));
    }

    let _ = fs::remove_dir_all(&dir);
}
