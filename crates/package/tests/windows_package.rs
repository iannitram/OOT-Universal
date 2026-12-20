// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! Integration tests for deterministic Windows release directory packaging,
//! strict allowlist/manifest verification, M19 save-backup-gated install/rollback,
//! save-preserving uninstall, and `oot-install` Windows CLI subcommands (U10).

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use oot_package::windows::{
    install_windows, is_win32_reparse_attribute, rollback_windows, stage_windows_release_dir,
    status_windows, uninstall_windows, verify_windows_release, windows_png_icon_member_path,
    WindowsInstallError, WindowsInstallPaths, WindowsPackageError, WindowsPackageInput,
    WindowsPackageManifest, WINDOWS_ICO_MEMBER, WINDOWS_INSTALL_MEMBER, WINDOWS_LAUNCHER_MEMBER,
    WINDOWS_LAUNCHER_UI_MEMBER, WINDOWS_PACKAGE_ARTIFACT_ID, WINDOWS_R28_RENDERER_NOTE,
    WINDOWS_STEAM_MEMBER,
};
use oot_package::{EMBEDDED_NOTICE, MANIFEST_MEMBER, NOTICE_MEMBER, PACKAGE_FORMAT_VERSION};
use oot_platform_support::windows_paths::{
    resolve_windows_layout, verify_windows_release_entries, WindowsReleaseAllowlist,
    WindowsReleaseEntry, WindowsReleaseVerifyError,
};

/// Monotonic sequence counter for per-test scratch directories.
static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

/// Isolated per-test scratch workspace with `local_appdata` and `appdata` roots.
struct WinScratch {
    /// Top-level temporary directory removed on drop.
    root: PathBuf,
    /// Simulated `%LOCALAPPDATA%` directory.
    local_appdata: PathBuf,
    /// Simulated `%APPDATA%` directory.
    appdata: PathBuf,
}

impl WinScratch {
    /// Creates an isolated scratch directory pair for Windows package/install tests.
    fn new(tag: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        #[cfg(windows)]
        let temp_base = std::env::temp_dir();
        #[cfg(not(windows))]
        let temp_base =
            fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let root = temp_base.join(format!("oot-win-pkg-{tag}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let local_appdata = root.join("LocalAppData");
        let appdata = root.join("AppDataRoaming");
        fs::create_dir_all(&local_appdata).unwrap();
        fs::create_dir_all(&appdata).unwrap();
        Self {
            root,
            local_appdata,
            appdata,
        }
    }

    /// Resolves [`WindowsInstallPaths`] rooted inside this scratch directory.
    fn install_paths(&self) -> WindowsInstallPaths {
        WindowsInstallPaths::from_roots(&self.local_appdata, &self.appdata).unwrap()
    }
}

impl Drop for WinScratch {
    /// Cleans up the per-test temporary directory tree.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Builds a representative [`WindowsPackageInput`] for `version` with optional companion binaries.
fn sample_windows_input(version: &str, with_companions: bool) -> WindowsPackageInput {
    let launcher_bytes = format!("MZ-fake-oot-universal-exe-v{version}").into_bytes();
    let mut input = WindowsPackageInput::new(version, launcher_bytes);
    if with_companions {
        input = input
            .with_launcher_ui_exe(format!("MZ-fake-launcher-ui-v{version}").into_bytes())
            .with_steam_exe(format!("MZ-fake-steam-v{version}").into_bytes())
            .with_install_exe(format!("MZ-fake-install-v{version}").into_bytes())
            .with_ico_bytes(b"\x00\x00\x01\x00fake-ico-payload".to_vec());
    }
    input
}

/// Attempts to create a file symbolic link at `link_path` pointing to `target`, returning `false`
/// only when running on an unprivileged Windows host without symlink creation privilege (`1314`).
fn try_create_file_symlink(target: &Path, link_path: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link_path)?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(target, link_path) {
            Ok(()) => Ok(true),
            Err(err) if err.raw_os_error() == Some(1314) => Ok(false),
            Err(err) => Err(err),
        }
    }
}

#[test]
/// Verifies deterministic staging, optional companion `.exe` inclusion, and manifest byte equality.
fn stage_and_verify_windows_release_is_byte_deterministic() {
    let scratch = WinScratch::new("deterministic");
    let out_a = scratch.root.join("release-a");
    let out_b = scratch.root.join("release-b");

    let input = sample_windows_input("0.1.0", true);
    let ver_a = stage_windows_release_dir(&input, &out_a).unwrap();
    let ver_b = stage_windows_release_dir(&input, &out_b).unwrap();

    assert_eq!(ver_a, ver_b);
    assert_eq!(ver_a.format_version, PACKAGE_FORMAT_VERSION);
    assert_eq!(ver_a.package_id, WINDOWS_PACKAGE_ARTIFACT_ID);
    assert_eq!(ver_a.app_version, "0.1.0");
    assert_eq!(ver_a.r28_note, WINDOWS_R28_RENDERER_NOTE);
    assert_eq!(
        fs::read(out_a.join(MANIFEST_MEMBER)).unwrap(),
        fs::read(out_b.join(MANIFEST_MEMBER)).unwrap()
    );

    assert_eq!(
        ver_a.member(WINDOWS_LAUNCHER_MEMBER).unwrap().bytes,
        input.launcher_exe
    );
    assert_eq!(
        ver_a.member(WINDOWS_LAUNCHER_UI_MEMBER).unwrap().bytes,
        input.launcher_ui_exe.unwrap()
    );
    assert_eq!(
        ver_a.member(WINDOWS_STEAM_MEMBER).unwrap().bytes,
        input.steam_exe.unwrap()
    );
    assert_eq!(
        ver_a.member(WINDOWS_INSTALL_MEMBER).unwrap().bytes,
        input.install_exe.unwrap()
    );
    assert_eq!(
        ver_a.member(WINDOWS_ICO_MEMBER).unwrap().bytes,
        input.ico_bytes.unwrap()
    );
    assert_eq!(
        ver_a.member(NOTICE_MEMBER).unwrap().bytes,
        EMBEDDED_NOTICE.as_bytes()
    );
    for size in [48, 128, 256] {
        assert!(ver_a.member(&windows_png_icon_member_path(size)).is_some());
    }

    // Re-staging over an existing release directory atomically replaces it with the new version.
    let minimal_v2 = sample_windows_input("0.2.0", false);
    let ver_v2 = stage_windows_release_dir(&minimal_v2, &out_a).unwrap();
    assert_eq!(ver_v2.app_version, "0.2.0");
    assert!(ver_v2.member(WINDOWS_LAUNCHER_UI_MEMBER).is_none());
    assert!(!out_a.join(WINDOWS_LAUNCHER_UI_MEMBER).exists());
}

#[test]
/// Verifies staging rejects empty binaries, unsupported/duplicate icon sizes, and corrupt PNGs.
fn stage_rejects_empty_payloads_and_bad_icons() {
    let scratch = WinScratch::new("bad-inputs");
    let out = scratch.root.join("out");

    let empty_launcher = WindowsPackageInput::new("0.1.0", Vec::new());
    assert!(matches!(
        stage_windows_release_dir(&empty_launcher, &out),
        Err(WindowsPackageError::EmptyPayload(WINDOWS_LAUNCHER_MEMBER))
    ));

    let mut bad_size = sample_windows_input("0.1.0", false);
    bad_size.png_icons.push((64, b"not-a-png".to_vec()));
    assert!(matches!(
        stage_windows_release_dir(&bad_size, &out),
        Err(WindowsPackageError::UnsupportedIconSize(64))
    ));

    let mut dup_size = sample_windows_input("0.1.0", false);
    let first_48 = dup_size.png_icons[0].1.clone();
    dup_size.png_icons.push((48, first_48));
    assert!(matches!(
        stage_windows_release_dir(&dup_size, &out),
        Err(WindowsPackageError::DuplicateIcon(48))
    ));

    let mut corrupt_png = sample_windows_input("0.1.0", false);
    corrupt_png.png_icons = vec![(48, b"corrupt-png-header-bytes-not-ihdr".to_vec())];
    assert!(matches!(
        stage_windows_release_dir(&corrupt_png, &out),
        Err(WindowsPackageError::InvalidIcon(48))
    ));

    assert!(is_win32_reparse_attribute(0x0400));
    assert!(!is_win32_reparse_attribute(0x0020));
}

#[test]
/// Verifies rejection of contraband (`relink_vk.dll`, `oot_game.dll`, `.nsp`, `prod.keys`),
/// stray unlisted files, tampered launcher digests, tampered `NOTICE.txt`, case collisions, and symlinks.
fn verify_rejects_contraband_strays_tampering_collisions_and_symlinks() {
    let scratch = WinScratch::new("rejections");
    let base_input = sample_windows_input("0.1.0", true);

    // 1. Contraband files (including R28/M10 game binaries and lifted image.bin) rejected by
    // the allowlist check before reading manifest payloads.
    for (tag, contraband) in [
        ("vk-dll", "relink_vk.dll"),
        ("game-dll", "oot_game.dll"),
        ("relink-game-exe", "relink-game.exe"),
        ("relink-exe", "relink.exe"),
        ("image-bin", "image.bin"),
        ("nested-relink-game-exe", "icons/relink-game.exe"),
        ("nested-image-bin", "licenses/image.bin"),
        ("nsp", "zelda.nsp"),
        ("keys", "prod.keys"),
    ] {
        let dir = scratch.root.join(format!("contraband-{tag}"));
        stage_windows_release_dir(&base_input, &dir).unwrap();
        let contraband_path = dir.join(contraband);
        if let Some(parent) = contraband_path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(&contraband_path, b"forbidden-payload").unwrap();

        let err = verify_windows_release(&dir).unwrap_err();
        assert!(
            matches!(
                err,
                WindowsPackageError::Allowlist(
                    WindowsReleaseVerifyError::ForbiddenGameOrKeyMaterial(_)
                )
            ),
            "expected ForbiddenGameOrKeyMaterial for {contraband}, got {err:?}"
        );
    }

    // A `bin/relink-game.exe` subdirectory inside a staged Windows release is also rejected at
    // the unlisted `bin` directory boundary.
    let bin_dir = scratch.root.join("contraband-bin-subdir");
    stage_windows_release_dir(&base_input, &bin_dir).unwrap();
    fs::create_dir_all(bin_dir.join("bin")).unwrap();
    fs::write(bin_dir.join("bin/relink-game.exe"), b"forbidden-payload").unwrap();
    assert!(matches!(
        verify_windows_release(&bin_dir),
        Err(WindowsPackageError::Allowlist(
            WindowsReleaseVerifyError::UnlistedEntry(ref e)
        )) if e == "bin"
    ));

    // 2. Unlisted stray file rejected.
    let stray_dir = scratch.root.join("stray");
    stage_windows_release_dir(&base_input, &stray_dir).unwrap();
    fs::write(stray_dir.join("notes.txt"), b"unlisted").unwrap();
    assert!(matches!(
        verify_windows_release(&stray_dir),
        Err(WindowsPackageError::Allowlist(
            WindowsReleaseVerifyError::UnlistedEntry(_)
        ))
    ));

    // 3. Optional allowlisted file present on disk without a matching manifest record rejected.
    let mismatch_dir = scratch.root.join("set-mismatch");
    stage_windows_release_dir(&base_input, &mismatch_dir).unwrap();
    fs::write(mismatch_dir.join("SDL2.dll"), b"MZ-unpinned-sdl2").unwrap();
    assert!(matches!(
        verify_windows_release(&mismatch_dir),
        Err(WindowsPackageError::ManifestFileSetMismatch(_))
    ));

    // 4. Tampered `oot-universal.exe` digest (same length) and size mismatch (appended bytes).
    let digest_dir = scratch.root.join("tampered-exe");
    stage_windows_release_dir(&base_input, &digest_dir).unwrap();
    let exe_path = digest_dir.join(WINDOWS_LAUNCHER_MEMBER);
    let mut exe_bytes = fs::read(&exe_path).unwrap();
    exe_bytes[0] ^= 0xFF;
    fs::write(&exe_path, &exe_bytes).unwrap();
    assert!(matches!(
        verify_windows_release(&digest_dir),
        Err(WindowsPackageError::DigestMismatch { ref name }) if name == WINDOWS_LAUNCHER_MEMBER
    ));

    exe_bytes.extend_from_slice(b"-extra");
    fs::write(&exe_path, &exe_bytes).unwrap();
    assert!(matches!(
        verify_windows_release(&digest_dir),
        Err(WindowsPackageError::SizeMismatch { ref name, .. }) if name == WINDOWS_LAUNCHER_MEMBER
    ));

    // 5. Tampered `licenses/NOTICE.txt` rejected even if `package.manifest` is rewritten to match!
    let notice_dir = scratch.root.join("tampered-notice");
    stage_windows_release_dir(&base_input, &notice_dir).unwrap();
    let bogus_notice = b"modified third-party notice text";
    fs::write(notice_dir.join(NOTICE_MEMBER), bogus_notice).unwrap();

    let raw_manifest = fs::read(notice_dir.join(MANIFEST_MEMBER)).unwrap();
    let mut parsed_manifest = WindowsPackageManifest::parse(&raw_manifest).unwrap();
    {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(bogus_notice);
        let mut hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{b:02x}");
        }
        let entry = parsed_manifest.entries.get_mut(NOTICE_MEMBER).unwrap();
        entry.size = bogus_notice.len() as u64;
        entry.sha256 = hex;
    }
    fs::write(notice_dir.join(MANIFEST_MEMBER), parsed_manifest.encode()).unwrap();
    assert!(matches!(
        verify_windows_release(&notice_dir),
        Err(WindowsPackageError::NoticeMismatch)
    ));

    // 6. Case-insensitive collisions rejected.
    let collision_entries = [
        WindowsReleaseEntry::regular_file("oot-universal.exe", 32),
        WindowsReleaseEntry::regular_file("OOT-UNIVERSAL.EXE", 32),
        WindowsReleaseEntry::regular_file("package.manifest", 64),
        WindowsReleaseEntry::directory("licenses"),
        WindowsReleaseEntry::regular_file("licenses/NOTICE.txt", 128),
    ];
    assert!(matches!(
        verify_windows_release_entries(
            &collision_entries,
            &WindowsReleaseAllowlist::desktop_release()
        ),
        Err(WindowsReleaseVerifyError::CaseCollision { .. })
    ));

    #[cfg(unix)]
    {
        let case_dir = scratch.root.join("case-collision-disk");
        stage_windows_release_dir(&base_input, &case_dir).unwrap();
        match fs::create_dir(case_dir.join("Icons")) {
            Ok(()) => assert!(matches!(
                verify_windows_release(&case_dir),
                Err(WindowsPackageError::Allowlist(
                    WindowsReleaseVerifyError::CaseCollision { .. }
                ))
            )),
            // Case-insensitive Unix filesystems (for example default macOS APFS) reject creating
            // `Icons` alongside existing `icons` with `AlreadyExists` at the OS layer.
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => panic!("unexpected create_dir error: {err}"),
        }
    }

    // 7. Symlinks inside release directory rejected.
    let sym_dir = scratch.root.join("symlink-release");
    stage_windows_release_dir(&base_input, &sym_dir).unwrap();
    let outside_target = scratch.root.join("outside.bin");
    fs::write(&outside_target, b"outside").unwrap();
    let link_inside = sym_dir.join("SDL3.dll");
    if try_create_file_symlink(&outside_target, &link_inside).unwrap() {
        assert!(matches!(
            verify_windows_release(&sym_dir),
            Err(WindowsPackageError::Allowlist(
                WindowsReleaseVerifyError::ForbiddenNonRegularEntry(_)
            ))
        ));
    }
}

#[test]
/// Verifies `WindowsInstallPaths::from_layout` and `from_roots` path validation and overlap guards.
fn windows_install_paths_validation_and_layout_derivation() {
    let layout = resolve_windows_layout(
        Some(r"C:\Users\Player\AppData\Local"),
        Some(r"C:\Users\Player\AppData\Roaming"),
    )
    .unwrap();
    let from_layout = WindowsInstallPaths::from_layout(&layout);
    assert!(from_layout
        .active_launcher_exe()
        .to_string_lossy()
        .contains("oot-universal.exe"));

    let scratch = WinScratch::new("paths");
    assert!(matches!(
        WindowsInstallPaths::from_roots(Path::new("relative/local"), &scratch.appdata),
        Err(WindowsInstallError::InvalidRootPath(_))
    ));
    let traversing = scratch.root.join("LocalAppData/../escape");
    assert!(matches!(
        WindowsInstallPaths::from_roots(&traversing, &scratch.appdata),
        Err(WindowsInstallError::InvalidRootPath(_))
    ));

    // Overlapping `app_data` placed inside `local_root/install` must be rejected.
    let overlapping_appdata = scratch.local_appdata.join("OOT-Universal").join("install");
    assert!(matches!(
        WindowsInstallPaths::from_roots(&scratch.local_appdata, &overlapping_appdata),
        Err(WindowsInstallError::OverlappingRoots)
    ));
}

#[test]
/// Exercises the full Windows lifecycle: install `0.1.0`, save-backup-gated upgrade to `0.2.0`,
/// failed backup refusal leaving `0.2.0` intact, corrupt-previous refusal, rollback to `0.1.0`,
/// and `uninstall_windows(..., true)` purging `cache/` while preserving saves/backups/settings.
fn full_windows_install_update_backup_gate_rollback_and_uninstall_lifecycle() {
    let scratch = WinScratch::new("lifecycle");
    let paths = scratch.install_paths();

    let rel_v1_dir = scratch.root.join("staged-0.1.0");
    let rel_v2_dir = scratch.root.join("staged-0.2.0");
    let rel_v3_dir = scratch.root.join("staged-0.3.0");
    let input_v1 = sample_windows_input("0.1.0", false);
    let input_v2 = sample_windows_input("0.2.0", true);
    let input_v3 = sample_windows_input("0.3.0", true);
    stage_windows_release_dir(&input_v1, &rel_v1_dir).unwrap();
    stage_windows_release_dir(&input_v2, &rel_v2_dir).unwrap();
    stage_windows_release_dir(&input_v3, &rel_v3_dir).unwrap();

    // 1. Fresh install `0.1.0`: no prior version, no save backup triggered.
    let install_v1 = install_windows(&paths, &rel_v1_dir).unwrap();
    assert_eq!(install_v1.installed_version, "0.1.0");
    assert_eq!(install_v1.previous_version, None);
    assert!(install_v1.save_backup_root.is_none());
    assert_eq!(install_v1.active_launcher_exe, paths.active_launcher_exe());

    let launcher_meta = fs::symlink_metadata(paths.active_launcher_exe()).unwrap();
    assert!(launcher_meta.is_file());
    assert!(!launcher_meta.file_type().is_symlink());
    assert_eq!(
        fs::read(paths.active_launcher_exe()).unwrap(),
        input_v1.launcher_exe
    );

    let status_v1 = status_windows(&paths).unwrap();
    assert_eq!(status_v1.active_version.as_deref(), Some("0.1.0"));
    assert_eq!(status_v1.previous_version, None);
    assert!(status_v1.active_verified);

    // 2. Populate user saves in `saves/` and user configuration in `settings.json`.
    fs::create_dir_all(paths.saves_dir.join("slot1")).unwrap();
    let save_main_path = paths.saves_dir.join("oot_save_0.bin");
    let save_nested_path = paths.saves_dir.join("slot1").join("quest.bin");
    let save_main_bytes = b"SAVE-SLOT-0-HYRULE-PROGRESS-BYTES";
    let save_nested_bytes = b"SAVE-SLOT-1-FOREST-TEMPLE-BYTES";
    fs::write(&save_main_path, save_main_bytes).unwrap();
    fs::write(&save_nested_path, save_nested_bytes).unwrap();

    let settings_bytes = br#"{"fullscreen":true,"audio_volume":85}"#;
    fs::write(&paths.settings_path, settings_bytes).unwrap();

    // 3. Upgrade to `0.2.0`: M19 save-backup gate must run and publish a verified receipt.
    let install_v2 = install_windows(&paths, &rel_v2_dir).unwrap();
    assert_eq!(install_v2.installed_version, "0.2.0");
    assert_eq!(install_v2.previous_version.as_deref(), Some("0.1.0"));
    let update_backup_root = install_v2
        .save_backup_root
        .clone()
        .expect("M19 save backup must be recorded on upgrade with saves present");
    assert!(update_backup_root.starts_with(&paths.backups_dir));
    let update_receipt =
        oot_saves::read_receipt(&update_backup_root, &oot_saves::BackupLimits::default()).unwrap();
    assert!(!update_receipt.entries.is_empty());

    assert_eq!(
        fs::read(paths.active_launcher_exe()).unwrap(),
        input_v2.launcher_exe
    );
    assert!(paths
        .active_launcher_dir
        .join(WINDOWS_LAUNCHER_UI_MEMBER)
        .is_file());

    let status_v2 = status_windows(&paths).unwrap();
    assert_eq!(status_v2.active_version.as_deref(), Some("0.2.0"));
    assert_eq!(status_v2.previous_version.as_deref(), Some("0.1.0"));
    assert!(status_v2.active_verified);

    // 4. Corrupt `saves/` so M19 save-backup verification fails; `0.2.0` must stay completely untouched!
    let state_before_failed_upgrade = fs::read(&paths.state_file).unwrap();
    let symlink_save = paths.saves_dir.join("bad_link.bin");
    let created_symlink = try_create_file_symlink(&paths.settings_path, &symlink_save).unwrap();
    if created_symlink {
        let err = install_windows(&paths, &rel_v3_dir).unwrap_err();
        assert!(
            matches!(err, WindowsInstallError::SaveBackup(_)),
            "expected SaveBackup error on symlinked save, got {err:?}"
        );
        fs::remove_file(&symlink_save).unwrap();
    } else {
        // Fallback on unprivileged Windows hosts where creating symlinks requires privilege 1314:
        // temporarily replace `saves_dir` with a regular file to trigger pre-switch refusal.
        let saves_moved = scratch.root.join("saves-temp-hold");
        fs::rename(&paths.saves_dir, &saves_moved).unwrap();
        fs::write(&paths.saves_dir, b"not-a-directory").unwrap();
        let err = install_windows(&paths, &rel_v3_dir).unwrap_err();
        assert!(matches!(err, WindowsInstallError::NotADirectory(_)));
        fs::remove_file(&paths.saves_dir).unwrap();
        fs::rename(&saves_moved, &paths.saves_dir).unwrap();
    }
    assert_eq!(
        fs::read(&paths.state_file).unwrap(),
        state_before_failed_upgrade
    );
    assert_eq!(
        fs::read(paths.active_launcher_exe()).unwrap(),
        input_v2.launcher_exe
    );
    assert!(!paths.versions_dir.join("0.3.0").exists());
    assert!(status_windows(&paths).unwrap().active_verified);

    // 5. Tamper with retained `0.1.0` in `versions/0.1.0` -> `rollback_windows` must refuse!
    let v1_stored_exe = paths
        .version_dir("0.1.0")
        .unwrap()
        .join(WINDOWS_LAUNCHER_MEMBER);
    fs::write(&v1_stored_exe, b"MZ-tampered-previous-binary").unwrap();
    let corrupt_err = rollback_windows(&paths).unwrap_err();
    assert!(
        matches!(corrupt_err, WindowsInstallError::CorruptPreviousVersion { ref version, .. } if version == "0.1.0"),
        "expected CorruptPreviousVersion, got {corrupt_err:?}"
    );
    assert_eq!(
        fs::read(paths.active_launcher_exe()).unwrap(),
        input_v2.launcher_exe
    );

    // Restore valid `0.1.0` binary and verify rollback succeeds with a fresh M19 save backup.
    fs::write(&v1_stored_exe, &input_v1.launcher_exe).unwrap();
    let rollback_out = rollback_windows(&paths).unwrap();
    assert_eq!(rollback_out.active_version, "0.1.0");
    assert_eq!(rollback_out.rolled_back_from, "0.2.0");
    let rollback_backup_root = rollback_out
        .save_backup_root
        .clone()
        .expect("M19 save backup must be recorded on rollback with saves present");
    assert_ne!(rollback_backup_root, update_backup_root);
    oot_saves::read_receipt(&rollback_backup_root, &oot_saves::BackupLimits::default()).unwrap();

    assert_eq!(
        fs::read(paths.active_launcher_exe()).unwrap(),
        input_v1.launcher_exe
    );
    assert!(!paths
        .active_launcher_dir
        .join(WINDOWS_LAUNCHER_UI_MEMBER)
        .exists());
    let status_after_rb = status_windows(&paths).unwrap();
    assert_eq!(status_after_rb.active_version.as_deref(), Some("0.1.0"));
    assert!(status_after_rb.active_verified);

    // 6. Populate build caches under `cache/` and run `uninstall_windows(&paths, true)`.
    let cached_gen = paths.cache_dir.join("generation-001");
    fs::create_dir_all(&cached_gen).unwrap();
    fs::write(cached_gen.join("artifact.manifest"), b"cached-manifest").unwrap();

    let uninstall_out = uninstall_windows(&paths, true).unwrap();
    assert_eq!(uninstall_out.removed_versions, vec!["0.1.0", "0.2.0"]);
    assert!(uninstall_out.removed_current_dir);
    assert!(uninstall_out.removed_state_file);
    assert!(!uninstall_out.removed_builds.is_empty());

    assert!(!paths.active_launcher_dir.exists());
    assert!(!paths.versions_dir.exists());
    assert!(!paths.state_file.exists());
    assert!(!paths.cache_dir.exists());

    // Saves, save-backups, and settings.json MUST remain byte-for-byte intact!
    assert_eq!(fs::read(&save_main_path).unwrap(), save_main_bytes);
    assert_eq!(fs::read(&save_nested_path).unwrap(), save_nested_bytes);
    assert_eq!(fs::read(&paths.settings_path).unwrap(), settings_bytes);
    oot_saves::read_receipt(&update_backup_root, &oot_saves::BackupLimits::default()).unwrap();
    oot_saves::read_receipt(&rollback_backup_root, &oot_saves::BackupLimits::default()).unwrap();
}

#[test]
/// Exercises the compiled `oot-install` CLI across `package-windows`, `verify-windows`,
/// `install-windows`, `status-windows`, `rollback-windows`, and `uninstall-windows --purge-builds`.
fn oot_install_cli_windows_end_to_end() {
    let bin = env!("CARGO_BIN_EXE_oot-install");
    let scratch = WinScratch::new("cli");
    let paths = scratch.install_paths();

    let launcher_v1 = scratch.root.join("launcher-v1.exe");
    let launcher_v2 = scratch.root.join("launcher-v2.exe");
    let ui_v2 = scratch.root.join("launcher-ui-v2.exe");
    fs::write(&launcher_v1, b"MZ-cli-launcher-0.1.0").unwrap();
    fs::write(&launcher_v2, b"MZ-cli-launcher-0.2.0").unwrap();
    fs::write(&ui_v2, b"MZ-cli-launcher-ui-0.2.0").unwrap();

    let rel_v1 = scratch.root.join("cli-rel-0.1.0");
    let rel_v2 = scratch.root.join("cli-rel-0.2.0");

    // 1. package-windows 0.1.0 and 0.2.0
    let pkg1 = Command::new(bin)
        .args([
            "package-windows",
            "--version",
            "0.1.0",
            "--launcher",
            launcher_v1.to_str().unwrap(),
            "--output",
            rel_v1.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        pkg1.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&pkg1.stderr)
    );
    let pkg1_stdout = String::from_utf8_lossy(&pkg1.stdout);
    assert!(pkg1_stdout.contains("package_id: oot-universal.windows-app.v1"));
    assert!(pkg1_stdout.contains("app_version: 0.1.0"));

    let pkg2 = Command::new(bin)
        .args([
            "package-windows",
            "--version",
            "0.2.0",
            "--launcher",
            launcher_v2.to_str().unwrap(),
            "--launcher-ui-bin",
            ui_v2.to_str().unwrap(),
            "--output",
            rel_v2.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        pkg2.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&pkg2.stderr)
    );

    // 2. verify-windows
    let ver = Command::new(bin)
        .args(["verify-windows", "--release-dir", rel_v2.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        ver.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ver.stderr)
    );
    assert!(String::from_utf8_lossy(&ver.stdout).contains("verified: ok"));

    // 3. install-windows 0.1.0 -> create save & settings -> install-windows 0.2.0
    let inst1 = Command::new(bin)
        .args([
            "install-windows",
            "--release-dir",
            rel_v1.to_str().unwrap(),
            "--local-appdata",
            scratch.local_appdata.to_str().unwrap(),
            "--appdata",
            scratch.appdata.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        inst1.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&inst1.stderr)
    );
    assert!(String::from_utf8_lossy(&inst1.stdout).contains("installed_version: 0.1.0"));

    fs::create_dir_all(&paths.saves_dir).unwrap();
    let save_file = paths.saves_dir.join("cli_save.bin");
    fs::write(&save_file, b"CLI-SAVE-DATA").unwrap();
    fs::write(&paths.settings_path, b"{\"theme\":\"dark\"}").unwrap();
    fs::create_dir_all(paths.cache_dir.join("gen-cli")).unwrap();
    fs::write(
        paths.cache_dir.join("gen-cli").join("build.bin"),
        b"cached-build",
    )
    .unwrap();

    let inst2 = Command::new(bin)
        .args([
            "install-windows",
            "--release-dir",
            rel_v2.to_str().unwrap(),
            "--local-appdata",
            scratch.local_appdata.to_str().unwrap(),
            "--appdata",
            scratch.appdata.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        inst2.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&inst2.stderr)
    );
    let inst2_stdout = String::from_utf8_lossy(&inst2.stdout);
    assert!(inst2_stdout.contains("installed_version: 0.2.0"));
    assert!(inst2_stdout.contains("previous_version: 0.1.0"));
    assert!(inst2_stdout.contains("save_backup_root: "));

    // 4. status-windows
    let st = Command::new(bin)
        .args([
            "status-windows",
            "--local-appdata",
            scratch.local_appdata.to_str().unwrap(),
            "--appdata",
            scratch.appdata.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(st.status.success());
    let st_stdout = String::from_utf8_lossy(&st.stdout);
    assert!(st_stdout.contains("active_version: 0.2.0"));
    assert!(st_stdout.contains("previous_version: 0.1.0"));
    assert!(st_stdout.contains("active_verified: true"));

    // 5. rollback-windows
    let rb = Command::new(bin)
        .args([
            "rollback-windows",
            "--local-appdata",
            scratch.local_appdata.to_str().unwrap(),
            "--appdata",
            scratch.appdata.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        rb.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&rb.stderr)
    );
    let rb_stdout = String::from_utf8_lossy(&rb.stdout);
    assert!(rb_stdout.contains("active_version: 0.1.0"));
    assert!(rb_stdout.contains("rolled_back_from: 0.2.0"));
    assert!(rb_stdout.contains("save_backup_root: "));
    assert_eq!(
        fs::read(paths.active_launcher_exe()).unwrap(),
        b"MZ-cli-launcher-0.1.0"
    );

    // 6. uninstall-windows --purge-builds
    let uninst = Command::new(bin)
        .args([
            "uninstall-windows",
            "--local-appdata",
            scratch.local_appdata.to_str().unwrap(),
            "--appdata",
            scratch.appdata.to_str().unwrap(),
            "--purge-builds",
        ])
        .output()
        .unwrap();
    assert!(
        uninst.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&uninst.stderr)
    );
    let uninst_stdout = String::from_utf8_lossy(&uninst.stdout);
    assert!(uninst_stdout.contains("removed_versions: 2"));
    assert!(uninst_stdout.contains("removed_current_dir: true"));
    assert!(uninst_stdout.contains("removed_builds: 1"));

    assert!(!paths.active_launcher_dir.exists());
    assert!(!paths.cache_dir.exists());
    assert_eq!(fs::read(&save_file).unwrap(), b"CLI-SAVE-DATA");
    assert_eq!(
        fs::read(&paths.settings_path).unwrap(),
        b"{\"theme\":\"dark\"}"
    );
    assert!(paths.backups_dir.is_dir());
}

#[test]
/// Verifies `rollback_windows` cross-checks `install-state.json` digests even when a previous
/// version directory is re-staged with a valid new manifest, and aborts before switching on
/// M19 save-backup failure.
fn rollback_checks_recorded_state_digests_and_aborts_on_failed_save_backup() {
    let scratch = WinScratch::new("rb-guards");
    let paths = scratch.install_paths();

    let rel_v1 = scratch.root.join("v1");
    let rel_v2 = scratch.root.join("v2");
    stage_windows_release_dir(&sample_windows_input("0.1.0", false), &rel_v1).unwrap();
    stage_windows_release_dir(&sample_windows_input("0.2.0", false), &rel_v2).unwrap();

    install_windows(&paths, &rel_v1).unwrap();
    install_windows(&paths, &rel_v2).unwrap();

    // 1. Replace `versions/0.1.0` with a freshly staged `0.1.0` whose launcher bytes differ from
    // what `install-state.json` recorded at install time.
    let original_v1_dir = paths.version_dir("0.1.0").unwrap();
    let original_v1_backup = scratch.root.join("orig-v1-hold");
    fs::rename(&original_v1_dir, &original_v1_backup).unwrap();

    let forged_v1 = WindowsPackageInput::new("0.1.0", b"MZ-forged-0.1.0-payload".to_vec());
    stage_windows_release_dir(&forged_v1, &original_v1_dir).unwrap();
    assert!(verify_windows_release(&original_v1_dir).is_ok());

    let err = rollback_windows(&paths).unwrap_err();
    assert!(matches!(
        err,
        WindowsInstallError::CorruptPreviousVersion { ref version, .. } if version == "0.1.0"
    ));
    assert_eq!(
        status_windows(&paths).unwrap().active_version.as_deref(),
        Some("0.2.0")
    );

    fs::remove_dir_all(&original_v1_dir).unwrap();
    fs::rename(&original_v1_backup, &original_v1_dir).unwrap();

    // 2. Inject a symlink inside `saves/` so the M19 pre-rollback save backup fails before switching.
    fs::create_dir_all(&paths.saves_dir).unwrap();
    let real_save = paths.saves_dir.join("save0.bin");
    fs::write(&real_save, b"VALID-SAVE").unwrap();
    let link_save = paths.saves_dir.join("symlink_save.bin");
    if try_create_file_symlink(&real_save, &link_save).unwrap() {
        let rb_err = rollback_windows(&paths).unwrap_err();
        assert!(matches!(rb_err, WindowsInstallError::SaveBackup(_)));
        assert_eq!(
            status_windows(&paths).unwrap().active_version.as_deref(),
            Some("0.2.0")
        );
        fs::remove_file(&link_save).unwrap();
    }

    let ok_rb = rollback_windows(&paths).unwrap();
    assert_eq!(ok_rb.active_version, "0.1.0");
    assert!(ok_rb.save_backup_root.is_some());
}

#[test]
/// Verifies `uninstall_windows(..., false)` keeps `cache/` intact while `purge_builds = true`
/// refuses to delete anything if `cache/` contains a symlink.
fn uninstall_default_preserves_cache_and_purge_builds_refuses_symlinks() {
    let scratch = WinScratch::new("uninstall-guards");
    let paths = scratch.install_paths();

    let rel_v1 = scratch.root.join("v1");
    stage_windows_release_dir(&sample_windows_input("0.1.0", false), &rel_v1).unwrap();
    install_windows(&paths, &rel_v1).unwrap();

    let cached_file = paths.cache_dir.join("gen-1").join("oot_game.dll");
    fs::create_dir_all(cached_file.parent().unwrap()).unwrap();
    fs::write(&cached_file, b"compiled-on-device-cache").unwrap();

    // Default `purge_builds = false` keeps `cache/` untouched.
    let out_keep = uninstall_windows(&paths, false).unwrap();
    assert!(out_keep.removed_builds.is_empty());
    assert!(cached_file.is_file());
    assert!(!paths.active_launcher_dir.exists());

    // Re-install and plant a symlink inside `cache/` -> `purge_builds = true` must abort before deleting!
    install_windows(&paths, &rel_v1).unwrap();
    let link_in_cache = paths.cache_dir.join("gen-1").join("escape_link");
    if try_create_file_symlink(&cached_file, &link_in_cache).unwrap() {
        let err = uninstall_windows(&paths, true).unwrap_err();
        assert!(matches!(err, WindowsInstallError::SymlinkedPath(_)));
        // Active install was NOT removed because pre-validation failed before mutation.
        assert!(paths.active_launcher_exe().is_file());
        fs::remove_file(&link_in_cache).unwrap();
    }

    let out_purge = uninstall_windows(&paths, true).unwrap();
    assert!(!out_purge.removed_builds.is_empty());
    assert!(!paths.cache_dir.exists());
}

#[test]
/// Verifies `WindowsPackageManifest::parse` rejects CRLF line endings, wrong package IDs,
/// unsorted file entries, leading-zero sizes, and self-referential `package.manifest` records.
fn windows_manifest_parser_rejects_malformed_headers_and_unsorted_entries() {
    let sha = "a".repeat(64);
    let valid = format!(
        "format_version=1\npackage_id={WINDOWS_PACKAGE_ARTIFACT_ID}\napp_version=0.1.0\nr28_note={WINDOWS_R28_RENDERER_NOTE}\nfile 12 {sha} licenses/NOTICE.txt\nfile 24 {sha} oot-universal.exe\n"
    );
    assert!(WindowsPackageManifest::parse(valid.as_bytes()).is_ok());

    let crlf = valid.replace('\n', "\r\n");
    assert!(matches!(
        WindowsPackageManifest::parse(crlf.as_bytes()),
        Err(WindowsPackageError::InvalidManifest(_))
    ));

    let unsorted = format!(
        "format_version=1\npackage_id={WINDOWS_PACKAGE_ARTIFACT_ID}\napp_version=0.1.0\nr28_note={WINDOWS_R28_RENDERER_NOTE}\nfile 24 {sha} oot-universal.exe\nfile 12 {sha} licenses/NOTICE.txt\n"
    );
    assert!(matches!(
        WindowsPackageManifest::parse(unsorted.as_bytes()),
        Err(WindowsPackageError::InvalidManifest(_))
    ));

    let leading_zero = valid.replace("file 12 ", "file 012 ");
    assert!(matches!(
        WindowsPackageManifest::parse(leading_zero.as_bytes()),
        Err(WindowsPackageError::InvalidManifest(_))
    ));

    let self_ref = format!("{valid}file 10 {sha} package.manifest\n");
    assert!(matches!(
        WindowsPackageManifest::parse(self_ref.as_bytes()),
        Err(WindowsPackageError::InvalidManifest(_))
    ));
}

#[test]
fn windows_release_bundles_save_relay_and_rejects_tampered_sidecar() {
    use sha2::{Digest, Sha256};
    let scratch = WinScratch::new("save-relay-win");
    let out = scratch.root.join("release");
    let relay_bytes = b"MZ-fake-save-relay-windows".to_vec();
    let input = WindowsPackageInput::new("1.2.3", b"MZ-launcher".to_vec())
        .with_save_relay_exe(relay_bytes.clone());
    let verified = stage_windows_release_dir(&input, &out).expect("stage windows release");
    let bin_member = verified
        .member(oot_package::windows::WINDOWS_SAVE_RELAY_MEMBER)
        .expect("save-relay.exe member");
    assert_eq!(bin_member.bytes, relay_bytes);
    let sidecar = verified
        .member(oot_package::windows::WINDOWS_SAVE_RELAY_SHA256_MEMBER)
        .expect("save-relay.exe.sha256 member");
    let expected = format!("{}\n", bin_member.sha256);
    assert_eq!(sidecar.bytes, expected.as_bytes());

    // Tamper sidecar contents and re-sign manifest entry to isolate the sidecar contract check.
    let bad_sidecar = format!("{}\n", "0".repeat(64));
    let sidecar_path = out.join(oot_package::windows::WINDOWS_SAVE_RELAY_SHA256_MEMBER);
    std::fs::write(&sidecar_path, bad_sidecar.as_bytes()).unwrap();
    let manifest_path = out.join(oot_package::MANIFEST_MEMBER);
    let manifest_text = std::fs::read_to_string(&manifest_path).unwrap();
    let bad_sha = format!("{:x}", Sha256::digest(bad_sidecar.as_bytes()));
    let updated_manifest = manifest_text.replace(&sidecar.sha256, &bad_sha);
    std::fs::write(&manifest_path, updated_manifest).unwrap();
    assert!(matches!(
        verify_windows_release(&out),
        Err(WindowsPackageError::DigestMismatch { .. })
    ));
}
