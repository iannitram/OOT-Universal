// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for per-user Linux install, update, and rollback (F9).
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use oot_package::install::{
    install_package_file, read_install_status, rollback_version, InstallError,
};
use oot_package::{
    write_package_file, PackageInput, EMBEDDED_NOTICE, LAUNCHER_MEMBER, MANIFEST_MEMBER,
    NOTICE_MEMBER,
};
use oot_platform_support::linux_install::{current_version, LinuxInstallLayout};
use oot_platform_support::linux_paths::resolve_linux_save_root;

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct Scratch {
    root: PathBuf,
    xdg_data_home: PathBuf,
    home: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "oot-pkg-install-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let xdg_data_home = root.join("xdg-data");
        let home = root.join("home");
        fs::create_dir_all(&xdg_data_home).unwrap();
        fs::create_dir_all(&home).unwrap();
        Self {
            root,
            xdg_data_home,
            home,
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

    fn seed_save(&self, name: &str, body: &[u8]) -> PathBuf {
        let saves = self.saves_dir();
        fs::create_dir_all(&saves).unwrap();
        let file = saves.join(name);
        fs::write(&file, body).unwrap();
        file
    }

    fn build_tar(&self, version: &str, payload: &[u8]) -> PathBuf {
        let tar = self.root.join(format!("app-{version}.tar"));
        let mut input = PackageInput::new(version, payload.to_vec());
        input.steam_bin = Some(b"steam-helper".to_vec());
        write_package_file(&input, &tar).unwrap();
        tar
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn fresh_install_populates_version_symlink_desktop_and_preserves_saves() {
    let s = Scratch::new("fresh");
    let layout = s.layout();
    let save = s.seed_save("slot0.sav", b"save-data-v1");
    let tar = s.build_tar("0.1.0", b"launcher-v1");

    let outcome = install_package_file(&layout, &tar).unwrap();
    assert_eq!(outcome.installed_version, "0.1.0");
    assert_eq!(outcome.previous_version, None);
    assert_eq!(outcome.exec_path, layout.exec_path());
    assert_eq!(current_version(&layout).unwrap().as_deref(), Some("0.1.0"));
    assert_eq!(fs::read(layout.exec_path()).unwrap(), b"launcher-v1");

    let launcher_meta = fs::symlink_metadata(layout.version_launcher("0.1.0").unwrap()).unwrap();
    assert!(launcher_meta.is_file());
    assert_ne!(launcher_meta.permissions().mode() & 0o111, 0);

    let notice_path = layout.version_dir("0.1.0").unwrap().join(NOTICE_MEMBER);
    assert_eq!(fs::read_to_string(&notice_path).unwrap(), EMBEDDED_NOTICE);

    let desktop_text = fs::read_to_string(layout.desktop_file()).unwrap();
    assert!(desktop_text.contains(layout.exec_path()), "{desktop_text}");
    for size in [48, 128, 256] {
        assert!(layout.icon_path(size).unwrap().is_file());
    }
    assert_eq!(fs::read(&save).unwrap(), b"save-data-v1");
}

#[test]
fn update_and_atomic_rollback_switch_current_and_keep_exec_path_stable() {
    let s = Scratch::new("update-rollback");
    let layout = s.layout();
    let save = s.seed_save("profile.sav", b"important-save");
    let tar_v1 = s.build_tar("0.1.0", b"launcher-v1");
    let tar_v2 = s.build_tar("0.2.0", b"launcher-v2");

    install_package_file(&layout, &tar_v1).unwrap();
    let exec_before = layout.exec_path().to_owned();

    let updated = install_package_file(&layout, &tar_v2).unwrap();
    assert_eq!(updated.installed_version, "0.2.0");
    assert_eq!(updated.previous_version.as_deref(), Some("0.1.0"));
    assert_eq!(updated.exec_path, exec_before);
    assert_eq!(current_version(&layout).unwrap().as_deref(), Some("0.2.0"));
    assert_eq!(fs::read(layout.exec_path()).unwrap(), b"launcher-v2");

    let status = read_install_status(&layout).unwrap();
    assert_eq!(status.active_version.as_deref(), Some("0.2.0"));
    assert_eq!(status.previous_version.as_deref(), Some("0.1.0"));
    assert!(status.desktop_entry_present);

    let rolled = rollback_version(&layout).unwrap();
    assert_eq!(rolled.active_version, "0.1.0");
    assert_eq!(rolled.rolled_back_from, "0.2.0");
    assert_eq!(rolled.exec_path, exec_before);
    assert_eq!(current_version(&layout).unwrap().as_deref(), Some("0.1.0"));
    assert_eq!(fs::read(layout.exec_path()).unwrap(), b"launcher-v1");
    assert_eq!(
        fs::read_link(layout.current_link()).unwrap(),
        Path::new("versions/0.1.0")
    );
    assert_eq!(fs::read(&save).unwrap(), b"important-save");

    // No further rollback once back at initial version.
    assert!(matches!(
        rollback_version(&layout),
        Err(InstallError::NoPreviousVersion)
    ));
}

#[test]
fn rollback_refuses_corrupt_previous_version_and_preserves_current() {
    let s = Scratch::new("corrupt-prev");
    let layout = s.layout();
    let tar_v1 = s.build_tar("0.1.0", b"launcher-v1");
    let tar_v2 = s.build_tar("0.2.0", b"launcher-v2");

    install_package_file(&layout, &tar_v1).unwrap();
    install_package_file(&layout, &tar_v2).unwrap();

    // Tamper with v1's launcher binary on disk.
    fs::write(
        layout.version_dir("0.1.0").unwrap().join(LAUNCHER_MEMBER),
        b"tampered",
    )
    .unwrap();

    let err = rollback_version(&layout).unwrap_err();
    assert!(
        matches!(err, InstallError::CorruptPreviousVersion { .. }),
        "{err:?}"
    );
    assert_eq!(current_version(&layout).unwrap().as_deref(), Some("0.2.0"));
    assert_eq!(fs::read(layout.exec_path()).unwrap(), b"launcher-v2");
}

#[test]
fn rollback_refuses_tampered_symlinked_or_missing_package_manifest() {
    for case in ["tamper", "symlink", "delete", "bad_mode"] {
        let s = Scratch::new(&format!("manifest-{case}"));
        let layout = s.layout();
        let tar_v1 = s.build_tar("0.1.0", b"launcher-v1");
        let tar_v2 = s.build_tar("0.2.0", b"launcher-v2");

        install_package_file(&layout, &tar_v1).unwrap();
        install_package_file(&layout, &tar_v2).unwrap();

        let manifest_path = layout.version_dir("0.1.0").unwrap().join(MANIFEST_MEMBER);
        match case {
            "tamper" => fs::write(&manifest_path, b"tampered manifest").unwrap(),
            "symlink" => {
                let target = s.root.join("other-manifest");
                fs::write(&target, fs::read(&manifest_path).unwrap()).unwrap();
                fs::remove_file(&manifest_path).unwrap();
                std::os::unix::fs::symlink(&target, &manifest_path).unwrap();
            }
            "delete" => fs::remove_file(&manifest_path).unwrap(),
            "bad_mode" => {
                fs::set_permissions(&manifest_path, fs::Permissions::from_mode(0o755)).unwrap();
            }
            _ => unreachable!(),
        }

        let err = rollback_version(&layout).unwrap_err();
        assert!(
            matches!(err, InstallError::CorruptPreviousVersion { .. }),
            "{case}: got {err:?}"
        );
        assert_eq!(current_version(&layout).unwrap().as_deref(), Some("0.2.0"));
        assert_eq!(fs::read(layout.exec_path()).unwrap(), b"launcher-v2");
    }
}

#[test]
fn failed_desktop_entry_write_leaves_previous_install_and_current_untouched() {
    let s = Scratch::new("desktop-fail");
    let layout = s.layout();
    let tar_v1 = s.build_tar("0.1.0", b"launcher-v1");
    let tar_v2 = s.build_tar("0.2.0", b"launcher-v2");

    install_package_file(&layout, &tar_v1).unwrap();
    // Put a directory in place of .desktop so install_desktop_entry fails.
    fs::remove_file(layout.desktop_file()).unwrap();
    fs::create_dir(layout.desktop_file()).unwrap();

    let err = install_package_file(&layout, &tar_v2).unwrap_err();
    assert!(matches!(err, InstallError::Desktop(_)), "{err:?}");
    assert_eq!(current_version(&layout).unwrap().as_deref(), Some("0.1.0"));
    assert_eq!(fs::read(layout.exec_path()).unwrap(), b"launcher-v1");
    assert!(!layout.version_dir("0.2.0").unwrap().exists());

    let status = read_install_status(&layout).unwrap();
    assert_eq!(status.active_version.as_deref(), Some("0.1.0"));
    assert_eq!(status.previous_version, None);
}

#[test]
fn failed_install_leaves_existing_installation_and_saves_untouched() {
    let s = Scratch::new("bad-update");
    let layout = s.layout();
    let save = s.seed_save("slot1.sav", b"keep-me");
    let tar_v1 = s.build_tar("0.1.0", b"launcher-v1");
    install_package_file(&layout, &tar_v1).unwrap();

    let bad_tar = s.root.join("bad.tar");
    fs::write(&bad_tar, b"not a tar archive").unwrap();
    assert!(matches!(
        install_package_file(&layout, &bad_tar),
        Err(InstallError::Package(_))
    ));
    assert_eq!(current_version(&layout).unwrap().as_deref(), Some("0.1.0"));
    assert_eq!(fs::read(layout.exec_path()).unwrap(), b"launcher-v1");
    assert_eq!(fs::read(&save).unwrap(), b"keep-me");
}

#[test]
fn cli_package_verify_install_status_rollback_round_trip() {
    let s = Scratch::new("cli");
    let bin = env!("CARGO_BIN_EXE_oot-install");
    let launcher_src = s.root.join("fake-launcher");
    fs::write(&launcher_src, b"#!/bin/sh\necho v1\n").unwrap();
    let pkg1 = s.root.join("v1.tar");
    let pkg2 = s.root.join("v2.tar");

    let out = Command::new(bin)
        .args([
            "package",
            "--version",
            "0.1.0",
            "--launcher",
            launcher_src.to_str().unwrap(),
            "--output",
            pkg1.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    let out = Command::new(bin)
        .args(["verify", "--archive", pkg1.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    let out = Command::new(bin)
        .args([
            "install",
            "--archive",
            pkg1.to_str().unwrap(),
            "--xdg-data-home",
            s.xdg_data_home.to_str().unwrap(),
            "--home",
            s.home.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    fs::write(&launcher_src, b"#!/bin/sh\necho v2\n").unwrap();
    let out = Command::new(bin)
        .args([
            "package",
            "--version",
            "0.2.0",
            "--launcher",
            launcher_src.to_str().unwrap(),
            "--output",
            pkg2.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    let out = Command::new(bin)
        .args([
            "install",
            "--archive",
            pkg2.to_str().unwrap(),
            "--xdg-data-home",
            s.xdg_data_home.to_str().unwrap(),
            "--home",
            s.home.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");

    let out = Command::new(bin)
        .args([
            "status",
            "--xdg-data-home",
            s.xdg_data_home.to_str().unwrap(),
            "--home",
            s.home.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    let status_text = String::from_utf8(out.stdout).unwrap();
    assert!(
        status_text.contains("active_version: 0.2.0"),
        "{status_text}"
    );
    assert!(
        status_text.contains("previous_version: 0.1.0"),
        "{status_text}"
    );

    let out = Command::new(bin)
        .args([
            "rollback",
            "--xdg-data-home",
            s.xdg_data_home.to_str().unwrap(),
            "--home",
            s.home.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        current_version(&s.layout()).unwrap().as_deref(),
        Some("0.1.0")
    );
}

fn list_update_backups(layout: &LinuxInstallLayout) -> Vec<PathBuf> {
    let backups_dir = layout
        .data_home()
        .join("oot-universal")
        .join("save-backups");
    if !backups_dir.exists() {
        return Vec::new();
    }
    let mut out: Vec<PathBuf> = fs::read_dir(&backups_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("update-"))
        })
        .collect();
    out.sort();
    out
}

#[test]
fn update_and_rollback_create_verified_save_backups_when_saves_are_non_empty() {
    let s = Scratch::new("backup-gate");
    let layout = s.layout();
    let save = s.seed_save("slot0.sav", b"save-before-update");
    let tar_v1 = s.build_tar("0.1.0", b"launcher-v1");
    let tar_v2 = s.build_tar("0.2.0", b"launcher-v2");

    let fresh = install_package_file(&layout, &tar_v1).unwrap();
    assert!(fresh.save_backup.is_none());
    assert!(list_update_backups(&layout).is_empty());

    // Updating 0.1.0 -> 0.2.0 creates a verified backup before flipping `current`.
    let updated = install_package_file(&layout, &tar_v2).unwrap();
    let update_backup = updated
        .save_backup
        .expect("update with non-empty saves must create a verified backup");
    let backups_after_update = list_update_backups(&layout);
    assert_eq!(backups_after_update, vec![update_backup.clone()]);
    oot_saves::read_receipt(&update_backup, &oot_saves::BackupLimits::default()).unwrap();
    let restored_update = s.root.join("restored-update");
    fs::create_dir(&restored_update).unwrap();
    oot_saves::restore(
        &update_backup,
        &restored_update,
        &oot_saves::BackupLimits::default(),
    )
    .unwrap();
    assert_eq!(
        fs::read(restored_update.join("slot0.sav")).unwrap(),
        b"save-before-update"
    );

    // Simulate gameplay modifying the save before rolling back to 0.1.0.
    fs::write(&save, b"save-before-rollback").unwrap();
    let rolled = rollback_version(&layout).unwrap();
    let rollback_backup = rolled
        .save_backup
        .expect("rollback with non-empty saves must create a verified backup");
    assert_ne!(rollback_backup, update_backup);
    let backups_after_rollback = list_update_backups(&layout);
    assert_eq!(backups_after_rollback.len(), 2);
    let restored_rollback = s.root.join("restored-rollback");
    fs::create_dir(&restored_rollback).unwrap();
    oot_saves::restore(
        &rollback_backup,
        &restored_rollback,
        &oot_saves::BackupLimits::default(),
    )
    .unwrap();
    assert_eq!(
        fs::read(restored_rollback.join("slot0.sav")).unwrap(),
        b"save-before-rollback"
    );
    assert_eq!(fs::read(&save).unwrap(), b"save-before-rollback");
}

#[test]
fn failed_save_backup_aborts_update_and_rollback_without_flipping_current() {
    let s = Scratch::new("backup-fail");
    let layout = s.layout();
    s.seed_save("slot0.sav", b"save-data");
    let tar_v1 = s.build_tar("0.1.0", b"launcher-v1");
    let tar_v2 = s.build_tar("0.2.0", b"launcher-v2");

    install_package_file(&layout, &tar_v1).unwrap();

    // Put a symlink inside `saves/` so `oot_saves::run_after_verified_backup` rejects it.
    let outside = s.root.join("outside.txt");
    fs::write(&outside, b"outside").unwrap();
    let bad_link = s.saves_dir().join("bad-link");
    std::os::unix::fs::symlink(&outside, &bad_link).unwrap();

    let err = install_package_file(&layout, &tar_v2).unwrap_err();
    assert!(matches!(err, InstallError::SaveBackup(_)), "{err:?}");
    assert_eq!(current_version(&layout).unwrap().as_deref(), Some("0.1.0"));
    assert_eq!(fs::read(layout.exec_path()).unwrap(), b"launcher-v1");
    assert!(!layout.version_dir("0.2.0").unwrap().exists());

    // Remove bad symlink, update to 0.2.0 cleanly, then break `save-backups` to fail rollback.
    fs::remove_file(&bad_link).unwrap();
    install_package_file(&layout, &tar_v2).unwrap();
    assert_eq!(current_version(&layout).unwrap().as_deref(), Some("0.2.0"));

    let backups_dir = layout
        .data_home()
        .join("oot-universal")
        .join("save-backups");
    fs::remove_dir_all(&backups_dir).unwrap();
    fs::write(&backups_dir, b"not-a-directory").unwrap();

    let err = rollback_version(&layout).unwrap_err();
    assert!(matches!(err, InstallError::NotADirectory(_)), "{err:?}");
    assert_eq!(current_version(&layout).unwrap().as_deref(), Some("0.2.0"));
    assert_eq!(fs::read(layout.exec_path()).unwrap(), b"launcher-v2");
    assert_eq!(
        read_install_status(&layout)
            .unwrap()
            .active_version
            .as_deref(),
        Some("0.2.0")
    );
}

#[test]
fn rollback_refuses_symlinked_oot_universal_parent_directory() {
    let s = Scratch::new("rollback-parent-symlink");
    let layout = s.layout();
    let tar_v1 = s.build_tar("0.1.0", b"launcher-v1");
    let tar_v2 = s.build_tar("0.2.0", b"launcher-v2");
    install_package_file(&layout, &tar_v1).unwrap();
    install_package_file(&layout, &tar_v2).unwrap();

    // Move `oot-universal` aside and replace it with a symlink to verify `rollback_version`
    // rejects a symlinked `oot-universal` parent before writing anything.
    let oot_dir = layout.data_home().join("oot-universal");
    let moved = s.root.join("moved-oot-universal");
    fs::rename(&oot_dir, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &oot_dir).unwrap();

    let err = rollback_version(&layout).unwrap_err();
    assert!(matches!(err, InstallError::SymlinkedPath(_)), "{err:?}");
}
