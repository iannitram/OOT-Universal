// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for Linux per-user uninstall (F10):
//! removes versions, `current`, `.desktop`, and optional Steam shortcut,
//! refuses running Steam, and ALWAYS preserves `$XDG_DATA_HOME/oot-universal/saves`.
#![cfg(unix)]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use oot_package::install::install_package_file;
use oot_package::uninstall::{
    uninstall, uninstall_with_options, SteamUninstallOptions, UninstallError, UninstallOptions,
};
use oot_package::{write_package_file, PackageInput};
use oot_platform_support::linux_install::LinuxInstallLayout;
use oot_platform_support::linux_paths::resolve_linux_save_root;
use oot_steam::{
    register, status, RegisterError, Registration, RunningError, ShortcutSpec, ShortcutState,
    ShortcutsVdf, SteamProbe,
};

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct Scratch {
    root: PathBuf,
    xdg_data_home: PathBuf,
    home: PathBuf,
    steam_root: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "oot-pkg-uninstall-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let xdg_data_home = root.join("xdg-data");
        let home = root.join("home");
        let steam_root = root.join("steam");
        fs::create_dir_all(&xdg_data_home).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&steam_root).unwrap();
        Self {
            root,
            xdg_data_home,
            home,
            steam_root,
        }
    }

    fn layout(&self) -> LinuxInstallLayout {
        LinuxInstallLayout::resolve(
            Some(self.xdg_data_home.as_os_str()),
            Some(self.home.as_os_str()),
        )
        .unwrap()
    }

    fn saves_dir(&self) -> PathBuf {
        resolve_linux_save_root(
            Some(self.xdg_data_home.as_os_str()),
            Some(self.home.as_os_str()),
        )
        .unwrap()
    }

    fn steam_user(&self, id: u32) -> PathBuf {
        let config = self
            .steam_root
            .join("userdata")
            .join(id.to_string())
            .join("config");
        fs::create_dir_all(&config).unwrap();
        config
    }

    fn install_version(&self, version: &str) {
        let tar = self.root.join(format!("pkg-{version}.tar"));
        write_package_file(&PackageInput::new(version, b"launcher".to_vec()), &tar).unwrap();
        install_package_file(&self.layout(), &tar).unwrap();
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct FakeProbe {
    running: bool,
}

impl SteamProbe for FakeProbe {
    fn read_pid_file(&self) -> io::Result<Option<String>> {
        Ok(self.running.then(|| "4242".to_owned()))
    }

    fn read_comm(&self, _pid: u32) -> io::Result<Option<String>> {
        Ok(self.running.then(|| "steam\n".to_owned()))
    }
}

const IDLE: FakeProbe = FakeProbe { running: false };
const RUNNING: FakeProbe = FakeProbe { running: true };

fn seed_saves(dir: &Path) -> PathBuf {
    fs::create_dir_all(dir.join("nested")).unwrap();
    let file = dir.join("nested").join("slot0.sav");
    fs::write(&file, b"precious-player-save").unwrap();
    file
}

#[test]
fn uninstall_without_steam_removes_app_and_desktop_and_preserves_saves() {
    let s = Scratch::new("no-steam");
    let layout = s.layout();
    let save_file = seed_saves(&s.saves_dir());
    let backups_dir = layout
        .data_home()
        .join("oot-universal")
        .join("save-backups");
    fs::create_dir_all(&backups_dir).unwrap();
    fs::write(backups_dir.join("backup.txt"), b"keep-backup").unwrap();

    s.install_version("0.1.0");
    s.install_version("0.2.0");

    let outcome = uninstall(&layout, None).unwrap();
    assert_eq!(
        outcome.removed_versions,
        vec!["0.1.0".to_owned(), "0.2.0".to_owned()]
    );
    assert!(outcome.removed_current_link);
    assert!(outcome.removed_state_file);
    assert!(!outcome.removed_desktop_files.is_empty());
    assert!(outcome.steam_report.is_none());

    assert!(!layout.app_root().exists());
    assert!(!layout.current_link().exists());
    assert!(!layout.desktop_file().exists());
    for size in [48, 128, 256] {
        assert!(!layout.icon_path(size).unwrap().exists());
    }
    assert_eq!(fs::read(&save_file).unwrap(), b"precious-player-save");
    assert_eq!(
        fs::read(backups_dir.join("backup.txt")).unwrap(),
        b"keep-backup"
    );

    // Repeating uninstall is an idempotent no-op and still preserves saves.
    let again = uninstall(&layout, None).unwrap();
    assert!(again.removed_versions.is_empty());
    assert!(!again.removed_current_link);
    assert_eq!(fs::read(&save_file).unwrap(), b"precious-player-save");
}

#[test]
fn uninstall_with_steam_removes_shortcut_and_preserves_unrelated_and_saves() {
    let s = Scratch::new("with-steam");
    let layout = s.layout();
    let save_file = seed_saves(&s.saves_dir());
    s.install_version("0.1.0");

    let config = s.steam_user(1001);
    let mut vdf = ShortcutsVdf::empty();
    vdf.upsert(&ShortcutSpec::for_executable(
        "Other App",
        std::env::temp_dir().join("other-app"),
    ))
    .unwrap();
    fs::write(config.join("shortcuts.vdf"), vdf.to_bytes().unwrap()).unwrap();

    let reg = Registration::new(&s.steam_root, layout.exec_path());
    register(&reg, &IDLE, false).unwrap();
    assert_eq!(
        status(&reg, &IDLE).unwrap().users[0].state,
        ShortcutState::Registered
    );

    let opts = SteamUninstallOptions {
        steam_root: s.steam_root.clone(),
        user: None,
        allow_running: false,
    };
    let outcome = uninstall(&layout, Some((&opts, &IDLE))).unwrap();
    let report = outcome.steam_report.expect("steam unregister report");
    assert_eq!(report.users[0].removed, 1);
    assert_eq!(report.users[0].artwork_removed.len(), 5);
    assert_eq!(
        status(&reg, &IDLE).unwrap().users[0].state,
        ShortcutState::Absent
    );
    let remaining = ShortcutsVdf::read_file(config.join("shortcuts.vdf")).unwrap();
    assert_eq!(remaining.entries.len(), 1);
    assert!(!layout.app_root().exists());
    assert!(!layout.desktop_file().exists());
    assert_eq!(fs::read(&save_file).unwrap(), b"precious-player-save");
}

#[test]
fn uninstall_refuses_running_steam_before_removing_anything() {
    let s = Scratch::new("running-steam");
    let layout = s.layout();
    let save_file = seed_saves(&s.saves_dir());
    s.install_version("0.1.0");
    s.steam_user(1001);

    let reg = Registration::new(&s.steam_root, layout.exec_path());
    register(&reg, &IDLE, false).unwrap();

    let opts = SteamUninstallOptions {
        steam_root: s.steam_root.clone(),
        user: None,
        allow_running: false,
    };
    let err = uninstall(&layout, Some((&opts, &RUNNING))).unwrap_err();
    assert!(matches!(
        err,
        UninstallError::Steam(RegisterError::Running(RunningError::SteamRunning))
    ));
    // Nothing was removed!
    assert!(layout.current_link().exists());
    assert!(layout.desktop_file().exists());
    assert_eq!(
        status(&reg, &IDLE).unwrap().users[0].state,
        ShortcutState::Registered
    );
    assert_eq!(fs::read(&save_file).unwrap(), b"precious-player-save");

    // Override works when requested.
    let opts_override = SteamUninstallOptions {
        steam_root: s.steam_root.clone(),
        user: None,
        allow_running: true,
    };
    let outcome = uninstall(&layout, Some((&opts_override, &RUNNING))).unwrap();
    assert!(outcome.steam_report.unwrap().restart_required);
    assert!(!layout.app_root().exists());
    assert_eq!(fs::read(&save_file).unwrap(), b"precious-player-save");
}

#[test]
fn uninstall_refuses_symlinked_or_dir_desktop_and_icons_before_mutating_steam() {
    for case in ["desktop_symlink", "desktop_dir", "icon_symlink"] {
        let s = Scratch::new(&format!("bad-desktop-{case}"));
        let layout = s.layout();
        let save_file = seed_saves(&s.saves_dir());
        s.install_version("0.1.0");
        s.steam_user(1001);

        let reg = Registration::new(&s.steam_root, layout.exec_path());
        register(&reg, &IDLE, false).unwrap();

        match case {
            "desktop_symlink" => {
                let target = s.root.join("outside.desktop");
                fs::write(&target, b"keep-outside").unwrap();
                fs::remove_file(layout.desktop_file()).unwrap();
                std::os::unix::fs::symlink(&target, layout.desktop_file()).unwrap();
            }
            "desktop_dir" => {
                fs::remove_file(layout.desktop_file()).unwrap();
                fs::create_dir(layout.desktop_file()).unwrap();
            }
            "icon_symlink" => {
                let icon = layout.icon_path(128).unwrap();
                let target = s.root.join("outside.png");
                fs::write(&target, b"keep-outside").unwrap();
                fs::remove_file(&icon).unwrap();
                std::os::unix::fs::symlink(&target, &icon).unwrap();
            }
            _ => unreachable!(),
        }

        let opts = SteamUninstallOptions {
            steam_root: s.steam_root.clone(),
            user: None,
            allow_running: false,
        };
        let err = uninstall(&layout, Some((&opts, &IDLE))).unwrap_err();
        assert!(
            matches!(err, UninstallError::Desktop(_)),
            "{case}: got {err:?}"
        );
        // Steam shortcut and artwork must remain completely untouched.
        let st = status(&reg, &IDLE).unwrap();
        assert_eq!(st.users[0].state, ShortcutState::Registered, "{case}");
        assert!(st.users[0].artwork_complete, "{case}");
        // Installed app and saves must also remain untouched.
        assert!(layout.current_link().exists(), "{case}");
        assert_eq!(fs::read(&save_file).unwrap(), b"precious-player-save");
    }
}

#[test]
fn uninstall_cleans_up_leftover_current_tmp_symlink_in_app_root() {
    let s = Scratch::new("leftover-tmp");
    let layout = s.layout();
    let save_file = seed_saves(&s.saves_dir());
    s.install_version("0.1.0");

    let stale_tmp = layout.app_root().join(".current.99999.tmp");
    std::os::unix::fs::symlink("versions/0.1.0", &stale_tmp).unwrap();

    let outcome = uninstall(&layout, None).unwrap();
    assert!(!stale_tmp.exists());
    assert!(!layout.app_root().exists());
    assert!(outcome.removed_current_link);
    assert_eq!(fs::read(&save_file).unwrap(), b"precious-player-save");
}

#[test]
fn cli_uninstall_removes_install_and_steam_shortcut_while_keeping_saves() {
    let s = Scratch::new("cli-uninstall");
    let layout = s.layout();
    let save_file = seed_saves(&s.saves_dir());
    s.install_version("0.1.0");
    s.steam_user(1001);

    let reg = Registration::new(&s.steam_root, layout.exec_path());
    register(&reg, &IDLE, false).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_oot-install"))
        .args([
            "uninstall",
            "--xdg-data-home",
            s.xdg_data_home.to_str().unwrap(),
            "--home",
            s.home.to_str().unwrap(),
            "--steam-root",
            s.steam_root.to_str().unwrap(),
            "--steam-home",
            s.home.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(!layout.app_root().exists());
    assert!(!layout.desktop_file().exists());
    assert_eq!(
        status(&reg, &IDLE).unwrap().users[0].state,
        ShortcutState::Absent
    );
    assert_eq!(fs::read(&save_file).unwrap(), b"precious-player-save");
}

#[test]
fn uninstall_default_preserves_builds_while_purge_builds_removes_them_and_keeps_saves_settings_backups(
) {
    let s = Scratch::new("purge-builds");
    let layout = s.layout();
    let oot_data = layout.data_home().join("oot-universal");
    let save_file = seed_saves(&s.saves_dir());
    let backups_dir = oot_data.join("save-backups");
    fs::create_dir_all(&backups_dir).unwrap();
    fs::write(backups_dir.join("backup.txt"), b"keep-backup").unwrap();

    let xdg_config = s.root.join("xdg-config");
    let settings_file = xdg_config.join("oot-universal").join("settings.json");
    fs::create_dir_all(settings_file.parent().unwrap()).unwrap();
    fs::write(&settings_file, b"{\"fps\":60}").unwrap();

    let gen1 = oot_data.join("builds").join("generation-abc");
    let staging = oot_data.join("builds").join("staging-tmp");
    let gen2 = oot_data.join("generations").join("generation-def");
    fs::create_dir_all(&gen1).unwrap();
    fs::create_dir_all(&staging).unwrap();
    fs::create_dir_all(&gen2).unwrap();
    fs::write(gen1.join("artifact.manifest"), b"gen1").unwrap();
    fs::write(staging.join("tmp.o"), b"staging").unwrap();
    fs::write(gen2.join("relink_vk.so"), b"gen2").unwrap();

    // Default options (`purge_builds: false`) leave builds untouched.
    assert!(!UninstallOptions::default().purge_builds);
    s.install_version("0.1.0");
    let default_outcome = uninstall(&layout, None).unwrap();
    assert!(default_outcome.removed_builds.is_empty());
    assert!(gen1.exists());
    assert!(staging.exists());
    assert!(gen2.exists());
    assert_eq!(fs::read(&save_file).unwrap(), b"precious-player-save");
    assert_eq!(
        fs::read(backups_dir.join("backup.txt")).unwrap(),
        b"keep-backup"
    );
    assert_eq!(fs::read(&settings_file).unwrap(), b"{\"fps\":60}");

    // Opt-in `purge_builds: true` removes build generation dirs while preserving saves/settings/backups.
    s.install_version("0.2.0");
    let purge_outcome = uninstall_with_options(
        &layout,
        None,
        &UninstallOptions {
            purge_builds: true,
            ..UninstallOptions::default()
        },
    )
    .unwrap();
    assert_eq!(purge_outcome.removed_builds.len(), 3);
    assert!(!gen1.exists());
    assert!(!staging.exists());
    assert!(!gen2.exists());
    assert!(!oot_data.join("builds").exists());
    assert!(!oot_data.join("generations").exists());
    assert!(!layout.app_root().exists());
    assert_eq!(fs::read(&save_file).unwrap(), b"precious-player-save");
    assert_eq!(
        fs::read(backups_dir.join("backup.txt")).unwrap(),
        b"keep-backup"
    );
    assert_eq!(fs::read(&settings_file).unwrap(), b"{\"fps\":60}");
}

#[test]
fn uninstall_purge_builds_refuses_symlinked_builds_root_before_mutating() {
    let s = Scratch::new("purge-symlink");
    let layout = s.layout();
    let oot_data = layout.data_home().join("oot-universal");
    s.install_version("0.1.0");

    let outside = s.root.join("outside-builds");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("keep.txt"), b"outside").unwrap();
    std::os::unix::fs::symlink(&outside, oot_data.join("builds")).unwrap();

    let err = uninstall_with_options(
        &layout,
        None,
        &UninstallOptions {
            purge_builds: true,
            ..UninstallOptions::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, UninstallError::SymlinkedPath(_)), "{err:?}");
    assert!(layout.current_link().exists());
    assert_eq!(fs::read(outside.join("keep.txt")).unwrap(), b"outside");
}

#[test]
fn cli_uninstall_purge_builds_and_prints_preserved_paths() {
    let s = Scratch::new("cli-purge-builds");
    let layout = s.layout();
    let oot_data = layout.data_home().join("oot-universal");
    let save_file = seed_saves(&s.saves_dir());
    let backups_dir = oot_data.join("save-backups");
    fs::create_dir_all(&backups_dir).unwrap();
    fs::write(backups_dir.join("b.txt"), b"backup").unwrap();

    let xdg_config = s.root.join("xdg-config");
    let settings_file = xdg_config.join("oot-universal").join("settings.json");
    fs::create_dir_all(settings_file.parent().unwrap()).unwrap();
    fs::write(&settings_file, b"{}").unwrap();

    let gen1 = oot_data.join("builds").join("generation-001");
    let gen2 = oot_data.join("generations").join("generation-002");
    fs::create_dir_all(&gen1).unwrap();
    fs::create_dir_all(&gen2).unwrap();
    fs::write(gen1.join("a"), b"1").unwrap();
    fs::write(gen2.join("b"), b"2").unwrap();

    // First without --purge-builds: builds stay intact, preserved paths printed.
    s.install_version("0.1.0");
    let out = Command::new(env!("CARGO_BIN_EXE_oot-install"))
        .env("XDG_CONFIG_HOME", &xdg_config)
        .args([
            "uninstall",
            "--xdg-data-home",
            s.xdg_data_home.to_str().unwrap(),
            "--home",
            s.home.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("removed_builds: 0\n"), "{stdout}");
    assert!(
        stdout.contains(&format!("saves_preserved: {}\n", s.saves_dir().display())),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("backups_preserved: {}\n", backups_dir.display())),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "settings_preserved: {}\n",
            settings_file.display()
        )),
        "{stdout}"
    );
    assert!(gen1.exists());
    assert!(gen2.exists());

    // Now with --purge-builds: build dirs removed, saves/backups/settings preserved & printed.
    s.install_version("0.2.0");
    let out = Command::new(env!("CARGO_BIN_EXE_oot-install"))
        .env("XDG_CONFIG_HOME", &xdg_config)
        .args([
            "uninstall",
            "--xdg-data-home",
            s.xdg_data_home.to_str().unwrap(),
            "--home",
            s.home.to_str().unwrap(),
            "--purge-builds",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(stdout.contains("removed_builds: 2\n"), "{stdout}");
    assert!(
        stdout.contains(&format!("saves_preserved: {}\n", s.saves_dir().display())),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!("backups_preserved: {}\n", backups_dir.display())),
        "{stdout}"
    );
    assert!(
        stdout.contains(&format!(
            "settings_preserved: {}\n",
            settings_file.display()
        )),
        "{stdout}"
    );
    assert!(!gen1.exists());
    assert!(!gen2.exists());
    assert_eq!(fs::read(&save_file).unwrap(), b"precious-player-save");
    assert_eq!(fs::read(backups_dir.join("b.txt")).unwrap(), b"backup");
    assert_eq!(fs::read(&settings_file).unwrap(), b"{}");
}

#[test]
fn uninstall_purge_builds_rejects_parent_traversal_symlinked_protected_paths_and_canonical_overlap()
{
    // 1. Reject `..` traversal in XDG_CONFIG_HOME or HOME overrides.
    let s = Scratch::new("purge-traversal");
    let layout = s.layout();
    s.install_version("0.1.0");
    let err = uninstall_with_options(
        &layout,
        None,
        &UninstallOptions {
            purge_builds: true,
            xdg_config_home: Some(s.root.join("cfg").join("..").join("escape")),
            home: None,
        },
    )
    .unwrap_err();
    assert!(matches!(err, UninstallError::InvalidPath(_)), "{err:?}");
    assert!(layout.current_link().exists());

    // 2. Reject symlinked `saves`, `save-backups`, or `settings.json` before mutating.
    let s2 = Scratch::new("purge-symlink-saves");
    let layout2 = s2.layout();
    s2.install_version("0.1.0");
    let real_saves = s2.root.join("real-saves");
    fs::create_dir_all(&real_saves).unwrap();
    fs::create_dir_all(layout2.data_home().join("oot-universal")).unwrap();
    std::os::unix::fs::symlink(&real_saves, s2.saves_dir()).unwrap();
    let err = uninstall_with_options(
        &layout2,
        None,
        &UninstallOptions {
            purge_builds: true,
            ..UninstallOptions::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, UninstallError::SymlinkedPath(_)), "{err:?}");
    assert!(layout2.current_link().exists());

    // 3. Reject canonicalized overlap when XDG_CONFIG_HOME points via symlink inside `builds/`.
    let s3 = Scratch::new("purge-canon-overlap");
    let layout3 = s3.layout();
    s3.install_version("0.1.0");
    let builds_sub = layout3
        .data_home()
        .join("oot-universal")
        .join("builds")
        .join("gen-cfg");
    fs::create_dir_all(builds_sub.join("oot-universal")).unwrap();
    fs::write(
        builds_sub.join("oot-universal").join("settings.json"),
        b"{\"keep\":true}",
    )
    .unwrap();
    let cfg_link = s3.root.join("symlinked-config-home");
    std::os::unix::fs::symlink(&builds_sub, &cfg_link).unwrap();

    let err = uninstall_with_options(
        &layout3,
        None,
        &UninstallOptions {
            purge_builds: true,
            xdg_config_home: Some(cfg_link),
            home: None,
        },
    )
    .unwrap_err();
    assert!(
        matches!(
            err,
            UninstallError::SymlinkedPath(_) | UninstallError::SaveLayoutOverlap
        ),
        "{err:?}"
    );
    assert!(layout3.current_link().exists());
    assert!(builds_sub
        .join("oot-universal")
        .join("settings.json")
        .exists());
}

#[test]
fn cli_uninstall_propagates_home_flag_when_xdg_config_home_is_unset() {
    let s = Scratch::new("cli-home-prop");
    s.install_version("0.1.0");
    let ambient_home = s.root.join("ambient-home");
    fs::create_dir_all(&ambient_home).unwrap();
    let cli_settings = s
        .home
        .join(".config")
        .join("oot-universal")
        .join("settings.json");
    fs::create_dir_all(cli_settings.parent().unwrap()).unwrap();
    fs::write(&cli_settings, b"{}").unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_oot-install"))
        .env_remove("XDG_CONFIG_HOME")
        .env("HOME", &ambient_home)
        .args([
            "uninstall",
            "--xdg-data-home",
            s.xdg_data_home.to_str().unwrap(),
            "--home",
            s.home.to_str().unwrap(),
            "--purge-builds",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(
        stdout.contains(&format!(
            "settings_preserved: {}
",
            cli_settings.display()
        )),
        "expected CLI --home settings path, got:
{stdout}"
    );
    assert!(
        !stdout.contains(&ambient_home.display().to_string()),
        "must not fall back to ambient $HOME when --home is given:
{stdout}"
    );
}
