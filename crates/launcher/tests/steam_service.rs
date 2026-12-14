//! Integration tests for `SteamService` (F12, provisional R18, SPEC M14).
//!
//! Uses authored fake Steam root and procfs trees only; never touches real
//! Steam userdata or host `/proc`.

#![cfg(target_os = "linux")]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use oot_contracts::{
    AboutSummary, Architecture, CopyIdentity, LicenseInfo, SaveSyncStatus, SavesViewModel,
    Settings, SteamAction, SteamShortcutState, TargetPlatform, TargetProfile,
};
use oot_launcher::services::{SteamConfig, SteamService, SteamServiceError, SteamUpsertAction};
use oot_launcher::{App, AppEffect};
use oot_steam::{ShortcutSpec, ShortcutsVdf};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct FakeSteamTree(PathBuf);

impl FakeSteamTree {
    fn new(prefix: &str) -> Self {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let dir = base.join(format!(
            "oot-launcher-steam-{prefix}-{}-{}-{seq}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn home(&self) -> PathBuf {
        self.0.join("home")
    }

    fn steam_root(&self) -> PathBuf {
        self.0.join("steam")
    }

    fn proc_root(&self) -> PathBuf {
        self.0.join("proc")
    }

    fn launcher_exe(&self) -> PathBuf {
        self.0.join("install/current/bin/oot-universal")
    }

    fn add_user(&self, id: u32) -> PathBuf {
        Self::add_user_under(&self.steam_root(), id)
    }

    fn add_user_under(root: &Path, id: u32) -> PathBuf {
        let config = root.join("userdata").join(id.to_string()).join("config");
        fs::create_dir_all(&config).unwrap();
        config
    }

    fn set_running_steam(&self, pid: u32, comm: &str) {
        let dot_steam = self.home().join(".steam");
        fs::create_dir_all(&dot_steam).unwrap();
        fs::write(dot_steam.join("steam.pid"), format!("{pid}\n")).unwrap();
        let proc_dir = self.proc_root().join(pid.to_string());
        fs::create_dir_all(&proc_dir).unwrap();
        fs::write(proc_dir.join("comm"), format!("{comm}\n")).unwrap();
    }

    fn base_config(&self) -> SteamConfig {
        fs::create_dir_all(self.home()).unwrap();
        fs::create_dir_all(self.proc_root()).unwrap();
        let mut cfg = SteamConfig::new(self.launcher_exe());
        cfg.steam_root = Some(self.steam_root());
        cfg.steam_home = Some(self.home());
        cfg.proc_root = Some(self.proc_root());
        cfg
    }
}

impl Drop for FakeSteamTree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn sample_app() -> App {
    let copy = CopyIdentity::new("0400486024DEC000", "v131072", "E0F3CCFA").unwrap();
    let target = TargetProfile::new(Architecture::X86_64, TargetPlatform::Linux).unwrap();
    let about = AboutSummary::new("0.1.0", copy, target, LicenseInfo::gpl_v3_default()).unwrap();
    let saves = SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::Synced);
    App::new(Settings::default(), saves, about, true)
}

#[test]
fn add_status_remove_round_trip_writes_game_mode_arg_and_preserves_unrelated_entries() {
    let tree = FakeSteamTree::new("roundtrip");
    let config_dir = tree.add_user(1001);

    let mut existing = ShortcutsVdf::empty();
    let other_exe = tree.0.join("other/tool");
    let other = ShortcutSpec::for_executable("Other Tool", &other_exe);
    existing.upsert(&other).unwrap();
    fs::write(
        config_dir.join("shortcuts.vdf"),
        existing.to_bytes().unwrap(),
    )
    .unwrap();

    let svc = SteamService::new(tree.base_config());
    let before = svc.status().unwrap();
    assert!(!before.steam_running);
    assert_eq!(before.aggregate_state(), SteamShortcutState::Absent);
    assert!(!before.artwork_complete());

    let added = svc.add_to_steam().unwrap();
    assert!(!added.restart_required);
    assert_eq!(added.users.len(), 1);
    assert_eq!(added.users[0].user_id, 1001);
    assert_eq!(added.users[0].action, SteamUpsertAction::Inserted);
    assert_eq!(added.users[0].artwork_count, 5);
    assert!(added.users[0].had_backup);

    let vdf = ShortcutsVdf::read_file(config_dir.join("shortcuts.vdf")).unwrap();
    assert_eq!(vdf.entries.len(), 2);
    let oot_entry = vdf
        .entries
        .iter()
        .find(|e| {
            e.fields.iter().any(|f| {
                f.key == "AppName"
                    && matches!(&f.value, oot_steam::VdfValue::String(s) if s == oot_steam::APP_NAME)
            })
        })
        .expect("OOT Universal shortcut must exist");
    let launch_opts = oot_entry
        .fields
        .iter()
        .find_map(|f| match (&*f.key, &f.value) {
            ("LaunchOptions", oot_steam::VdfValue::String(s)) => Some(s.as_str()),
            _ => None,
        })
        .expect("LaunchOptions field must exist");
    assert_eq!(launch_opts, "--game-mode");

    let status_after = svc.status().unwrap();
    assert_eq!(
        status_after.aggregate_state(),
        SteamShortcutState::Registered
    );
    assert!(status_after.artwork_complete());

    // Idempotent second add writes no backup and reports Unchanged.
    let again = svc.add_to_steam().unwrap();
    assert_eq!(again.users[0].action, SteamUpsertAction::Unchanged);
    assert!(!again.users[0].had_backup);

    let removed = svc.remove_from_steam().unwrap();
    assert_eq!(removed.users[0].removed, 1);
    assert_eq!(removed.users[0].artwork_removed_count, 5);

    let vdf_after_remove = ShortcutsVdf::read_file(config_dir.join("shortcuts.vdf")).unwrap();
    assert_eq!(vdf_after_remove.entries.len(), 1);
    let final_status = svc.status().unwrap();
    assert_eq!(final_status.aggregate_state(), SteamShortcutState::Absent);
    assert!(!final_status.artwork_complete());
}

#[test]
fn running_steam_refuses_writes_until_overridden_and_stale_pid_is_not_running() {
    let tree = FakeSteamTree::new("running");
    let config_dir = tree.add_user(1001);
    tree.set_running_steam(4242, "steam");

    let svc = SteamService::new(tree.base_config());
    let add_err = svc.add_to_steam().unwrap_err();
    assert!(add_err.is_steam_running(), "unexpected error: {add_err}");
    assert!(!config_dir.join("shortcuts.vdf").exists());
    assert!(!config_dir.join("grid").exists());

    // Status still works read-only and reports steam_running = true.
    let st = svc.status().unwrap();
    assert!(st.steam_running);
    assert_eq!(st.aggregate_state(), SteamShortcutState::Absent);

    // Override allows registration and flags restart_required.
    let mut override_cfg = tree.base_config();
    override_cfg.allow_running_steam = true;
    let override_svc = SteamService::new(override_cfg);
    let added = override_svc.add_to_steam().unwrap();
    assert!(added.restart_required);
    assert_eq!(
        added.to_snapshot().state,
        SteamShortcutState::RestartRequired
    );

    // Remove without override is also refused while Steam runs.
    let rm_err = svc.remove_from_steam().unwrap_err();
    assert!(rm_err.is_steam_running());
    assert!(config_dir.join("shortcuts.vdf").is_file());

    // A non-steam process at the pid means Steam is not running.
    tree.set_running_steam(4242, "bash");
    let removed = svc.remove_from_steam().unwrap();
    assert!(!removed.restart_required);
    assert_eq!(removed.users[0].removed, 1);
}

#[test]
fn steam_home_discovery_finds_native_root_and_refuses_flatpak() {
    let tree = FakeSteamTree::new("home-discover");
    let native_root = tree.home().join(".local/share/Steam");
    FakeSteamTree::add_user_under(&native_root, 2002);
    fs::create_dir_all(tree.proc_root()).unwrap();

    let mut cfg = SteamConfig::new(tree.launcher_exe());
    cfg.steam_home = Some(tree.home());
    cfg.proc_root = Some(tree.proc_root());
    let svc = SteamService::new(cfg);

    let added = svc.add_to_steam().unwrap();
    assert_eq!(added.users.len(), 1);
    assert_eq!(added.users[0].user_id, 2002);
    assert!(native_root
        .join("userdata/2002/config/shortcuts.vdf")
        .is_file());

    // Flatpak Steam tree is explicitly refused.
    let flatpak_tree = FakeSteamTree::new("flatpak");
    let flatpak_root = flatpak_tree
        .home()
        .join(".var/app/com.valvesoftware.Steam/.local/share/Steam");
    FakeSteamTree::add_user_under(&flatpak_root, 3003);
    fs::create_dir_all(flatpak_tree.proc_root()).unwrap();

    let mut fp_cfg = SteamConfig::new(flatpak_tree.launcher_exe());
    fp_cfg.steam_home = Some(flatpak_tree.home());
    fp_cfg.proc_root = Some(flatpak_tree.proc_root());
    let fp_svc = SteamService::new(fp_cfg);
    assert!(matches!(
        fp_svc.add_to_steam(),
        Err(SteamServiceError::Locate(
            oot_steam::LocateError::FlatpakSteam(_)
        ))
    ));
}

#[test]
fn single_user_selection_and_app_effect_wiring() {
    let tree = FakeSteamTree::new("single-user");
    let u1 = tree.add_user(1001);
    let u2 = tree.add_user(2002);

    let mut cfg = tree.base_config();
    cfg.steam_user = Some(2002);
    let svc = SteamService::new(cfg);

    let mut app = sample_app();
    let eff = app.trigger_steam(SteamAction::AddToSteam);
    assert_eq!(eff, AppEffect::Steam(SteamAction::AddToSteam));
    let ev = svc.handle_effect(eff).unwrap().expect("steam event");
    app.apply(ev);

    let snap = app.snapshot();
    assert_eq!(snap.steam.state, SteamShortcutState::Registered);
    assert!(snap.steam.artwork_complete);
    assert!(!snap.steam.restart_required);
    assert!(!u1.join("shortcuts.vdf").exists());
    assert!(u2.join("shortcuts.vdf").is_file());

    let rm_ev = svc
        .handle_effect(app.trigger_steam(SteamAction::RemoveFromSteam))
        .unwrap()
        .expect("remove event");
    app.apply(rm_ev);
    assert_eq!(app.snapshot().steam.state, SteamShortcutState::Absent);
    assert!(!app.snapshot().steam.artwork_complete);

    // Non-Steam effects return Ok(None).
    assert_eq!(
        svc.handle_effect(AppEffect::ApplySettings(Settings::default()))
            .unwrap(),
        None
    );
}

#[test]
fn missing_steam_home_is_explicitly_rejected() {
    let tree = FakeSteamTree::new("missing-home");
    tree.add_user(1001);
    let mut cfg = SteamConfig::new(tree.launcher_exe());
    cfg.steam_root = Some(tree.steam_root());
    // steam_home deliberately omitted
    let svc = SteamService::new(cfg);
    assert!(matches!(
        svc.add_to_steam(),
        Err(SteamServiceError::MissingSteamHome)
    ));
}

#[test]
fn symlinked_steam_home_and_dot_steam_and_invalid_paths_are_refused() {
    use std::os::unix::fs::symlink;

    let tree = FakeSteamTree::new("symlinks");
    let real_home = tree.0.join("real-home");
    let outside = tree.0.join("outside");
    fs::create_dir_all(&real_home).unwrap();
    fs::create_dir_all(&outside).unwrap();
    tree.add_user(1001);

    // Symlinked steam_home is refused before probing.
    let link_home = tree.0.join("link-home");
    symlink(&real_home, &link_home).unwrap();
    let mut cfg = tree.base_config();
    cfg.steam_home = Some(link_home);
    assert!(matches!(
        SteamService::new(cfg).add_to_steam(),
        Err(SteamServiceError::InvalidPath(_))
    ));

    // Symlinked .steam inside steam_home is refused before probing.
    let dot_steam_link = real_home.join(".steam");
    symlink(&outside, &dot_steam_link).unwrap();
    let mut cfg2 = tree.base_config();
    cfg2.steam_home = Some(real_home.clone());
    assert!(matches!(
        SteamService::new(cfg2).add_to_steam(),
        Err(SteamServiceError::InvalidPath(_))
    ));

    // Symlinked steam_root is refused.
    let link_root = tree.0.join("link-steam");
    symlink(tree.steam_root(), &link_root).unwrap();
    let mut cfg3 = tree.base_config();
    cfg3.steam_root = Some(link_root);
    assert!(matches!(
        SteamService::new(cfg3).status(),
        Err(SteamServiceError::InvalidPath(_))
    ));

    // Symlinked launcher_exe is refused.
    let link_exe = tree.0.join("link-exe");
    symlink(tree.0.join("missing-target"), &link_exe).unwrap();
    let mut cfg4 = tree.base_config();
    cfg4.launcher_exe = link_exe;
    assert!(matches!(
        SteamService::new(cfg4).status(),
        Err(SteamServiceError::InvalidPath(_))
    ));

    // Relative / parent-dir steam_home is refused.
    let mut cfg5 = tree.base_config();
    cfg5.steam_home = Some(PathBuf::from("relative/home"));
    assert!(matches!(
        SteamService::new(cfg5).status(),
        Err(SteamServiceError::InvalidPath(_))
    ));
    let mut cfg6 = tree.base_config();
    cfg6.steam_home = Some(tree.home().join("../escape"));
    assert!(matches!(
        SteamService::new(cfg6).status(),
        Err(SteamServiceError::InvalidPath(_))
    ));
}
