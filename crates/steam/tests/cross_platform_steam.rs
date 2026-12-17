// SPDX-License-Identifier: GPL-3.0-only
//! Cross-platform Steam discovery, process-list detection, and shortcut/artwork
//! registration tests for Linux, Windows, and macOS.
//!
//! These tests exercise all three desktop platforms' discovery and running-process
//! logic hermetically on every CI host; physical Windows (`M15`) and macOS (`M16`)
//! Steam client acceptance remains a separate hardware gate.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use oot_steam::{
    guard_vdf_write, is_steam_running_in_process_list, locate_steam_for_platform, register, status,
    steam_process_names_for_platform, unregister, LocateError, ProcessListSteamProbe,
    RegisterError, Registration, RunningError, RunningPolicy, ShortcutState, SteamPlatform,
    UpsertAction,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        #[cfg(unix)]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap();
        #[cfg(not(unix))]
        let base = std::env::temp_dir();

        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!(
            "oot-steam-xplat-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn create_steam_userdata(root: &Path, account_id: u32) {
    fs::create_dir_all(
        root.join("userdata")
            .join(account_id.to_string())
            .join("config"),
    )
    .unwrap();
}

#[test]
fn windows_steam_discovery_precedence_and_validation() {
    let dir = TempDir::new("win-locate");
    let prog_files = dir.path().join("Program Files (x86)");
    let default_steam = prog_files.join("Steam");
    create_steam_userdata(&default_steam, 1001);

    // Default Program Files (x86)\Steam discovery (passing either Program Files (x86) or drive root).
    let found_from_pf =
        locate_steam_for_platform(SteamPlatform::Windows, None, Some(&prog_files), None).unwrap();
    assert_eq!(found_from_pf.root, default_steam);

    let found_from_drive =
        locate_steam_for_platform(SteamPlatform::Windows, None, Some(dir.path()), None).unwrap();
    assert_eq!(found_from_drive.root, default_steam);

    // STEAM_PATH takes precedence over Program Files (x86)\Steam.
    let env_steam = dir.path().join("CustomSteam");
    create_steam_userdata(&env_steam, 1002);
    let found_env = locate_steam_for_platform(
        SteamPlatform::Windows,
        None,
        Some(&prog_files),
        Some(&env_steam),
    )
    .unwrap();
    assert_eq!(found_env.root, env_steam);

    // Explicit override takes precedence over STEAM_PATH and validates userdata/.
    let override_steam = dir.path().join("OverrideSteam");
    create_steam_userdata(&override_steam, 1003);
    let found_override = locate_steam_for_platform(
        SteamPlatform::Windows,
        Some(&override_steam),
        Some(&prog_files),
        Some(&env_steam),
    )
    .unwrap();
    assert_eq!(found_override.root, override_steam);

    let invalid_override = dir.path().join("NotSteam");
    fs::create_dir_all(&invalid_override).unwrap();
    assert!(matches!(
        locate_steam_for_platform(
            SteamPlatform::Windows,
            Some(&invalid_override),
            Some(&prog_files),
            Some(&env_steam),
        ),
        Err(LocateError::InvalidRoot(_))
    ));
}

#[test]
fn macos_steam_discovery_precedence_and_validation() {
    let dir = TempDir::new("mac-locate");
    let home = dir.path().join("home");
    let mac_steam = home
        .join("Library")
        .join("Application Support")
        .join("Steam");
    create_steam_userdata(&mac_steam, 2001);

    let found = locate_steam_for_platform(SteamPlatform::Macos, None, Some(&home), None).unwrap();
    assert_eq!(found.root, mac_steam);

    // Explicit override beats default macOS path.
    let custom = dir.path().join("MacOverride");
    create_steam_userdata(&custom, 2002);
    let found_override =
        locate_steam_for_platform(SteamPlatform::Macos, Some(&custom), Some(&home), None).unwrap();
    assert_eq!(found_override.root, custom);

    // Missing Steam returns NotFound.
    let empty_home = dir.path().join("empty-home");
    fs::create_dir_all(&empty_home).unwrap();
    assert!(matches!(
        locate_steam_for_platform(SteamPlatform::Macos, None, Some(&empty_home), None),
        Err(LocateError::NotFound)
    ));
}

#[test]
fn linux_steam_discovery_preserves_native_behavior_and_refuses_flatpak() {
    let dir = TempDir::new("linux-locate");
    let home = dir.path().join("home");
    let flatpak = home
        .join(".var")
        .join("app")
        .join("com.valvesoftware.Steam")
        .join(".local")
        .join("share")
        .join("Steam");
    create_steam_userdata(&flatpak, 3001);

    assert!(matches!(
        locate_steam_for_platform(SteamPlatform::Linux, None, Some(&home), None),
        Err(LocateError::FlatpakSteam(_))
    ));
    assert!(matches!(
        locate_steam_for_platform(SteamPlatform::Linux, Some(&flatpak), Some(&home), None),
        Err(LocateError::FlatpakSteam(_))
    ));

    let native = home.join(".local").join("share").join("Steam");
    create_steam_userdata(&native, 3002);
    let found = locate_steam_for_platform(SteamPlatform::Linux, None, Some(&home), None).unwrap();
    assert_eq!(found.root, native);
}

#[cfg(unix)]
#[test]
fn windows_and_macos_discovery_reject_symlinked_steam_roots() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("symlink-root");
    let real_steam = dir.path().join("real-steam");
    create_steam_userdata(&real_steam, 4001);

    // Symlinked Windows override root is rejected.
    let win_link = dir.path().join("win-steam-link");
    symlink(&real_steam, &win_link).unwrap();
    assert!(matches!(
        locate_steam_for_platform(SteamPlatform::Windows, Some(&win_link), None, None),
        Err(LocateError::InvalidRoot(_))
    ));

    // Symlinked macOS default Steam root is skipped/refused.
    let mac_home = dir.path().join("mac-home");
    let app_support = mac_home.join("Library").join("Application Support");
    fs::create_dir_all(&app_support).unwrap();
    symlink(&real_steam, app_support.join("Steam")).unwrap();
    assert!(matches!(
        locate_steam_for_platform(SteamPlatform::Macos, None, Some(&mac_home), None),
        Err(LocateError::NotFound)
    ));
}

#[test]
fn cross_platform_process_list_matching_and_guard() {
    assert_eq!(
        steam_process_names_for_platform(SteamPlatform::Linux),
        &["steam", "steamwebhelper"]
    );
    assert_eq!(
        steam_process_names_for_platform(SteamPlatform::Windows),
        &["steam.exe", "steamwebhelper.exe"]
    );
    assert_eq!(
        steam_process_names_for_platform(SteamPlatform::Macos),
        &["steam_osx", "Steam Helper"]
    );

    // Linux matching.
    assert!(is_steam_running_in_process_list(
        SteamPlatform::Linux,
        &["systemd", "steam", "bash"]
    ));
    assert!(is_steam_running_in_process_list(
        SteamPlatform::Linux,
        &["steamwebhelper"]
    ));
    assert!(!is_steam_running_in_process_list(
        SteamPlatform::Linux,
        &["steam.exe", "steam_osx"]
    ));

    // Windows case-insensitive matching.
    assert!(is_steam_running_in_process_list(
        SteamPlatform::Windows,
        &["explorer.exe", "STEAM.EXE"]
    ));
    assert!(is_steam_running_in_process_list(
        SteamPlatform::Windows,
        &["SteamWebHelper.exe"]
    ));
    assert!(!is_steam_running_in_process_list(
        SteamPlatform::Windows,
        &["steam", "notepad.exe"]
    ));

    // macOS matching.
    assert!(is_steam_running_in_process_list(
        SteamPlatform::Macos,
        &["Finder", "steam_osx"]
    ));
    assert!(is_steam_running_in_process_list(
        SteamPlatform::Macos,
        &["Steam Helper"]
    ));
    assert!(!is_steam_running_in_process_list(
        SteamPlatform::Macos,
        &["steam.exe", "Finder"]
    ));

    // ProcessListSteamProbe gates VDF writes cleanly.
    let running_probe = ProcessListSteamProbe::new(SteamPlatform::Windows, ["Steam.exe"]);
    assert!(matches!(
        guard_vdf_write(&running_probe, RunningPolicy::Refuse),
        Err(RunningError::SteamRunning)
    ));
    let override_clearance = guard_vdf_write(&running_probe, RunningPolicy::Override).unwrap();
    assert!(override_clearance.restart_required);

    let idle_probe = ProcessListSteamProbe::new(SteamPlatform::Macos, ["Finder", "Dock"]);
    let idle_clearance = guard_vdf_write(&idle_probe, RunningPolicy::Refuse).unwrap();
    assert!(!idle_clearance.restart_required);
}

#[test]
fn register_status_and_unregister_work_on_windows_and_macos_discovered_roots() {
    let dir = TempDir::new("xplat-register");

    // Windows discovered root + registration flow.
    let win_pf = dir.path().join("Program Files (x86)");
    create_steam_userdata(&win_pf.join("Steam"), 55501);
    let win_install =
        locate_steam_for_platform(SteamPlatform::Windows, None, Some(&win_pf), None).unwrap();
    let win_reg = Registration::from_install(&win_install, dir.path().join("oot-universal.exe"));

    // Refused while Windows Steam is running.
    let win_running = ProcessListSteamProbe::new(SteamPlatform::Windows, ["steam.exe"]);
    assert!(matches!(
        register(&win_reg, &win_running, false),
        Err(RegisterError::Running(RunningError::SteamRunning))
    ));

    // Succeeds when Windows Steam is stopped.
    let win_stopped = ProcessListSteamProbe::new(SteamPlatform::Windows, ["explorer.exe"]);
    let reg_report = register(&win_reg, &win_stopped, false).unwrap();
    assert_eq!(reg_report.users.len(), 1);
    assert_eq!(reg_report.users[0].action, UpsertAction::Inserted);
    assert_eq!(reg_report.users[0].artwork.len(), 5);

    let st = status(&win_reg, &win_stopped).unwrap();
    assert!(!st.steam_running);
    assert_eq!(st.users[0].state, ShortcutState::Registered);
    assert!(st.users[0].artwork_complete);

    // macOS discovered root + registration + unregister flow.
    let mac_home = dir.path().join("mac-home");
    create_steam_userdata(
        &mac_home
            .join("Library")
            .join("Application Support")
            .join("Steam"),
        66602,
    );
    let mac_install =
        locate_steam_for_platform(SteamPlatform::Macos, None, Some(&mac_home), None).unwrap();
    let mac_reg = Registration::from_install(
        &mac_install,
        dir.path()
            .join("OOT-Universal.app")
            .join("Contents")
            .join("MacOS")
            .join("oot-universal"),
    );
    let mac_stopped = ProcessListSteamProbe::new(SteamPlatform::Macos, ["WindowServer"]);
    let mac_rep = register(&mac_reg, &mac_stopped, false).unwrap();
    assert_eq!(mac_rep.users[0].action, UpsertAction::Inserted);

    let mac_unreg = unregister(&mac_reg, &mac_stopped, false).unwrap();
    assert_eq!(mac_unreg.users[0].removed, 1);
    let mac_st = status(&mac_reg, &mac_stopped).unwrap();
    assert_eq!(mac_st.users[0].state, ShortcutState::Absent);
}
