// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! Cross-OS integration tests for U11 macOS `.app` bundle packaging, strict
//! allowlist/manifest/contraband verification, M19 save-backup-gated per-user
//! install/update/rollback/uninstall, iOS `.mobileprovision` 7-day renewal &
//! 3-step signing retry orchestration, and `oot-install` macOS CLI subcommands.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

use oot_package::macos::{
    install_macos, plan_ios_sideload_signing, rollback_macos, stage_macos_app_bundle, status_macos,
    uninstall_macos, verify_macos_app_bundle, IosSideloadAction, IosSideloadPreflightInput,
    MacosInstallError, MacosInstallOptions, MacosPackageError, MacosPackageInputs,
    MacosPackageManifest, MacosUninstallOptions, MACOS_ICON_MEMBER, MACOS_INFO_PLIST_MEMBER,
    MACOS_INSTALL_MEMBER, MACOS_LAUNCHER_MEMBER, MACOS_LAUNCHER_UI_MEMBER, MACOS_MANIFEST_MEMBER,
    MACOS_NOTICE_MEMBER, MACOS_PACKAGE_FORMAT, MACOS_R28_RENDERER_NOTE,
};
use oot_package::{EMBEDDED_NOTICE, PACKAGE_FORMAT_VERSION};
use oot_platform_support::apple_provisioning::{
    parse_iso8601_utc_timestamp, ProfileRenewalHealth, SECONDS_PER_DAY,
};
use oot_platform_support::apple_signing::{
    AppleSigningFailureKind, SigningRetryDecision, SigningRetryStep, APPLE_ERROR_CODE_APP_ID_LIMIT,
    APPLE_ERROR_CODE_FREE_APP_LIMIT,
};
use oot_platform_support::macos_paths::{
    resolve_macos_game_executable, resolve_macos_layout, MacosPathError, MacosReleaseVerifyError,
};

/// Monotonic sequence counter for per-test scratch directories.
static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

/// Isolated per-test scratch workspace with a simulated macOS `home` directory.
struct MacScratch {
    /// Top-level temporary directory removed on drop.
    root: PathBuf,
    /// Simulated per-user home directory (`~`).
    home: PathBuf,
}

impl MacScratch {
    /// Creates an isolated scratch directory for macOS package/install tests.
    fn new(tag: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        #[cfg(windows)]
        let temp_base = std::env::temp_dir();
        #[cfg(not(windows))]
        let temp_base =
            fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let root = temp_base.join(format!("oot-mac-pkg-{tag}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let home = root.join("Home");
        fs::create_dir_all(&home).unwrap();
        Self { root, home }
    }
}

impl Drop for MacScratch {
    /// Cleans up the per-test temporary directory tree.
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Builds a representative [`MacosPackageInputs`] for `version`.
fn sample_macos_inputs(version: &str, with_companions: bool) -> MacosPackageInputs {
    let launcher_bytes = format!("MACHO-fake-oot-universal-v{version}").into_bytes();
    let mut inputs = MacosPackageInputs::new(version, launcher_bytes);
    if with_companions {
        inputs = inputs
            .with_launcher_ui_bin(format!("MACHO-fake-launcher-ui-v{version}").into_bytes())
            .with_install_bin(format!("MACHO-fake-install-v{version}").into_bytes())
            .with_app_icon_icns(b"icns\x00\x00\x00\x10fake-icon".to_vec());
    }
    inputs
}

/// Attempts to create a file symbolic link, returning `Ok(false)` only on unprivileged Windows.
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

/// Attempts to create a directory symbolic link, returning `Ok(false)` only on unprivileged Windows.
fn try_create_dir_symlink(target: &Path, link_path: &Path) -> io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link_path)?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_dir(target, link_path) {
            Ok(()) => Ok(true),
            Err(err) if err.raw_os_error() == Some(1314) => Ok(false),
            Err(err) => Err(err),
        }
    }
}

/// Constructs a realistic CMS-wrapped `.mobileprovision` byte buffer containing an XML plist.
fn authored_cms_mobileprovision(
    uuid: &str,
    team_id: &str,
    app_id: &str,
    creation_iso: &str,
    expiration_iso: &str,
) -> Vec<u8> {
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>UUID</key>
    <string>{uuid}</string>
    <key>Name</key>
    <string>iOS Team Provisioning Profile: {app_id}</string>
    <key>TeamIdentifier</key>
    <array>
        <string>{team_id}</string>
    </array>
    <key>ApplicationIdentifierPrefix</key>
    <array>
        <string>{team_id}</string>
    </array>
    <key>CreationDate</key>
    <date>{creation_iso}</date>
    <key>ExpirationDate</key>
    <date>{expiration_iso}</date>
    <key>Entitlements</key>
    <dict>
        <key>application-identifier</key>
        <string>{app_id}</string>
        <key>get-task-allow</key>
        <true/>
    </dict>
</dict>
</plist>"#
    );
    let mut cms = Vec::new();
    // Synthetic DER/CMS header prefix + embedded XML plist + trailing CMS signature bytes.
    cms.extend_from_slice(&[0x30, 0x82, 0x05, 0x10, 0x06, 0x09, 0x2A, 0x86, 0x48, 0x86]);
    cms.extend_from_slice(plist.as_bytes());
    cms.extend_from_slice(&[0x31, 0x82, 0x01, 0x00, 0xDE, 0xAD, 0xBE, 0xEF]);
    cms
}

#[test]
/// Verifies `resolve_macos_layout` paths and rejection of relative, traversing, NUL/newline,
/// and symlink-ancestor home directories.
fn resolve_macos_layout_validates_paths_and_rejects_symlinks() {
    let scratch = MacScratch::new("layout");
    let layout = resolve_macos_layout(&scratch.home).unwrap();

    assert_eq!(
        layout.app_support_dir,
        scratch
            .home
            .join("Library")
            .join("Application Support")
            .join("OOT-Universal")
    );
    assert_eq!(layout.install_root, layout.app_support_dir.join("app"));
    assert_eq!(
        layout.applications_bundle,
        scratch.home.join("Applications").join("OOT-Universal.app")
    );
    assert_eq!(layout.saves_dir, layout.app_support_dir.join("saves"));
    assert_eq!(
        layout.save_backups_dir,
        layout.app_support_dir.join("save-backups")
    );
    assert_eq!(layout.builds_dir, layout.app_support_dir.join("builds"));
    assert_eq!(
        layout.settings_file,
        layout.app_support_dir.join("settings.json")
    );

    assert!(matches!(
        resolve_macos_layout(Path::new("")),
        Err(MacosPathError::EmptyHome)
    ));
    assert!(matches!(
        resolve_macos_layout(Path::new("relative/home")),
        Err(MacosPathError::RelativeHome(_))
    ));
    assert!(matches!(
        resolve_macos_layout(&scratch.home.join("../escape")),
        Err(MacosPathError::Traversal(_))
    ));
    assert!(matches!(
        resolve_macos_layout(Path::new("/Users/player\nnewline")),
        Err(MacosPathError::ControlOrNul(_))
    ));
    assert!(matches!(
        resolve_macos_layout(Path::new("/Users/player\0nul")),
        Err(MacosPathError::ControlOrNul(_))
    ));

    let linked_home = scratch.root.join("HomeLink");
    if try_create_dir_symlink(&scratch.home, &linked_home).unwrap() {
        assert!(matches!(
            resolve_macos_layout(&linked_home),
            Err(MacosPathError::SymlinkAncestor(_))
        ));
        assert!(matches!(
            resolve_macos_layout(&linked_home.join("nested")),
            Err(MacosPathError::SymlinkAncestor(_))
        ));
    }
}

#[test]
/// Verifies `resolve_macos_game_executable` pinned priority order (`relink-game` ->
/// `bin/relink-game` -> `relink`) and fail-closed symlink/non-regular rejection.
fn resolve_macos_game_executable_priority_and_symlink_rejection() {
    let scratch = MacScratch::new("game-exe");

    // 1. Empty generation directory -> NotFound.
    let gen_empty = scratch.root.join("gen-empty");
    fs::create_dir_all(&gen_empty).unwrap();
    let err = resolve_macos_game_executable(&gen_empty).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);

    // 2. Only legacy `relink` present -> resolves `relink`.
    let gen_prio = scratch.root.join("gen-prio");
    fs::create_dir_all(gen_prio.join("bin")).unwrap();
    fs::write(gen_prio.join("relink"), b"legacy-macho").unwrap();
    assert_eq!(
        resolve_macos_game_executable(&gen_prio).unwrap(),
        gen_prio.join("relink")
    );

    // 3. Adding `bin/relink-game` outranks legacy `relink`.
    fs::write(gen_prio.join("bin/relink-game"), b"bin-macho").unwrap();
    assert_eq!(
        resolve_macos_game_executable(&gen_prio).unwrap(),
        gen_prio.join("bin/relink-game")
    );

    // 4. Adding top-level `relink-game` outranks `bin/relink-game`.
    fs::write(gen_prio.join("relink-game"), b"direct-macho").unwrap();
    assert_eq!(
        resolve_macos_game_executable(&gen_prio).unwrap(),
        gen_prio.join("relink-game")
    );

    // 5. Symlinked top-level `relink-game` fails closed with InvalidInput without falling through.
    let gen_sym = scratch.root.join("gen-sym");
    fs::create_dir_all(gen_sym.join("bin")).unwrap();
    let real_bin = scratch.root.join("real-target");
    fs::write(&real_bin, b"real-macho").unwrap();
    fs::write(gen_sym.join("bin/relink-game"), b"valid-fallback").unwrap();
    if try_create_file_symlink(&real_bin, &gen_sym.join("relink-game")).unwrap() {
        let err = resolve_macos_game_executable(&gen_sym).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    // 6. Directory named `relink-game` fails closed with InvalidInput.
    let gen_dir_cand = scratch.root.join("gen-dir-cand");
    fs::create_dir_all(gen_dir_cand.join("relink-game")).unwrap();
    fs::write(gen_dir_cand.join("relink"), b"valid-legacy").unwrap();
    let err = resolve_macos_game_executable(&gen_dir_cand).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
}

#[test]
/// Verifies deterministic `stage_macos_app_bundle` and strict `verify_macos_app_bundle`.
fn stage_and_verify_macos_app_bundle_is_deterministic() {
    let scratch = MacScratch::new("deterministic");
    let bundle_a = scratch.root.join("A").join("OOT-Universal.app");
    let bundle_b = scratch.root.join("B").join("OOT-Universal.app");

    let inputs = sample_macos_inputs("0.1.0", true);
    let ver_a = stage_macos_app_bundle(&inputs, &bundle_a).unwrap();
    let ver_b = stage_macos_app_bundle(&inputs, &bundle_b).unwrap();

    assert_eq!(ver_a, ver_b);
    assert_eq!(ver_a.format_version, PACKAGE_FORMAT_VERSION);
    assert_eq!(ver_a.package_id, MACOS_PACKAGE_FORMAT);
    assert_eq!(ver_a.app_version, "0.1.0");
    assert_eq!(ver_a.r28_note, MACOS_R28_RENDERER_NOTE);
    assert_eq!(
        fs::read(bundle_a.join(MACOS_MANIFEST_MEMBER)).unwrap(),
        fs::read(bundle_b.join(MACOS_MANIFEST_MEMBER)).unwrap()
    );
    assert_eq!(
        fs::read(bundle_a.join(MACOS_INFO_PLIST_MEMBER)).unwrap(),
        fs::read(bundle_b.join(MACOS_INFO_PLIST_MEMBER)).unwrap()
    );
    assert_eq!(
        ver_a.member(MACOS_LAUNCHER_MEMBER).unwrap().bytes,
        inputs.launcher_bin
    );
    assert_eq!(
        ver_a.member(MACOS_LAUNCHER_UI_MEMBER).unwrap().bytes,
        inputs.launcher_ui_bin.unwrap()
    );
    assert_eq!(
        ver_a.member(MACOS_INSTALL_MEMBER).unwrap().bytes,
        inputs.install_bin.unwrap()
    );
    assert_eq!(
        ver_a.member(MACOS_ICON_MEMBER).unwrap().bytes,
        inputs.app_icon_icns.unwrap()
    );
    assert_eq!(
        ver_a.member(MACOS_NOTICE_MEMBER).unwrap().bytes,
        EMBEDDED_NOTICE.as_bytes()
    );

    // Re-staging over an existing `.app` bundle atomically replaces it.
    let v2_inputs = sample_macos_inputs("0.2.0", false);
    let ver_v2 = stage_macos_app_bundle(&v2_inputs, &bundle_a).unwrap();
    assert_eq!(ver_v2.app_version, "0.2.0");
    assert!(ver_v2.member(MACOS_LAUNCHER_UI_MEMBER).is_none());
    assert!(!bundle_a.join(MACOS_LAUNCHER_UI_MEMBER).exists());
}

#[test]
/// Verifies `R28`/`M10` contraband rejection, tampered `NOTICE.txt`, tampered manifest/digest,
/// and symlink rejection inside a macOS `.app` bundle.
fn verify_macos_bundle_rejects_contraband_tampering_and_symlinks() {
    let scratch = MacScratch::new("rejections");
    let base_inputs = sample_macos_inputs("0.1.0", true);

    // 1. R28/M10 contraband files rejected.
    for (tag, rel_path) in [
        ("relink-game", "Contents/MacOS/relink-game"),
        ("relink", "Contents/MacOS/relink"),
        ("image-bin", "Contents/Resources/image.bin"),
        ("relink-vk-dylib", "Contents/Frameworks/relink_vk.dylib"),
        (
            "librelink-vk-dylib",
            "Contents/Frameworks/librelink_vk.dylib",
        ),
        (
            "relink-metal-dylib",
            "Contents/Frameworks/relink_metal.dylib",
        ),
        ("nsp", "Contents/Resources/game.nsp"),
        ("xci", "Contents/Resources/game.xci"),
        ("nup", "Contents/Resources/update.nup"),
        ("nro", "Contents/Resources/homebrew.nro"),
    ] {
        let bundle = scratch.root.join(format!("contraband-{tag}.app"));
        stage_macos_app_bundle(&base_inputs, &bundle).unwrap();
        let target = bundle.join(rel_path);
        fs::write(&target, b"forbidden-payload").unwrap();

        let err = verify_macos_app_bundle(&bundle).unwrap_err();
        assert!(
            matches!(
                err,
                MacosPackageError::Allowlist(MacosReleaseVerifyError::ForbiddenContraband(_))
            ),
            "expected ForbiddenContraband for {rel_path}, got {err:?}"
        );
    }

    // 2. Tampered `NOTICE.txt` rejected even if `package.manifest` is rewritten to match.
    let notice_bundle = scratch.root.join("tampered-notice.app");
    stage_macos_app_bundle(&base_inputs, &notice_bundle).unwrap();
    let bogus_notice = b"tampered third-party notice";
    fs::write(notice_bundle.join(MACOS_NOTICE_MEMBER), bogus_notice).unwrap();

    let raw_manifest = fs::read(notice_bundle.join(MACOS_MANIFEST_MEMBER)).unwrap();
    let mut parsed_manifest = MacosPackageManifest::parse(&raw_manifest).unwrap();
    {
        use sha2::{Digest, Sha256};
        let digest = Sha256::digest(bogus_notice);
        let mut hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write;
            let _ = write!(&mut hex, "{b:02x}");
        }
        let entry = parsed_manifest
            .entries
            .get_mut(MACOS_NOTICE_MEMBER)
            .unwrap();
        entry.size = bogus_notice.len() as u64;
        entry.sha256 = hex;
    }
    fs::write(
        notice_bundle.join(MACOS_MANIFEST_MEMBER),
        parsed_manifest.encode(),
    )
    .unwrap();
    assert!(matches!(
        verify_macos_app_bundle(&notice_bundle),
        Err(MacosPackageError::NoticeMismatch)
    ));

    // 3. Tampered launcher digest and tampered manifest syntax rejected.
    let digest_bundle = scratch.root.join("tampered-digest.app");
    stage_macos_app_bundle(&base_inputs, &digest_bundle).unwrap();
    let launcher_path = digest_bundle.join(MACOS_LAUNCHER_MEMBER);
    let mut launcher_bytes = fs::read(&launcher_path).unwrap();
    launcher_bytes[0] ^= 0xFF;
    fs::write(&launcher_path, &launcher_bytes).unwrap();
    assert!(matches!(
        verify_macos_app_bundle(&digest_bundle),
        Err(MacosPackageError::DigestMismatch { ref name }) if name == MACOS_LAUNCHER_MEMBER
    ));

    let bad_manifest_bundle = scratch.root.join("tampered-manifest.app");
    stage_macos_app_bundle(&base_inputs, &bad_manifest_bundle).unwrap();
    fs::write(
        bad_manifest_bundle.join(MACOS_MANIFEST_MEMBER),
        b"format_version=99\n",
    )
    .unwrap();
    assert!(matches!(
        verify_macos_app_bundle(&bad_manifest_bundle),
        Err(MacosPackageError::InvalidManifest(_))
    ));

    // 4. Symlink inside `.app` bundle rejected.
    let sym_bundle = scratch.root.join("symlink-bundle.app");
    stage_macos_app_bundle(&base_inputs, &sym_bundle).unwrap();
    let outside = scratch.root.join("outside-file");
    fs::write(&outside, b"outside").unwrap();
    let link_inside = sym_bundle.join("Contents/Resources/AppIcon.icns");
    fs::remove_file(&link_inside).unwrap();
    if try_create_file_symlink(&outside, &link_inside).unwrap() {
        assert!(matches!(
            verify_macos_app_bundle(&sym_bundle),
            Err(MacosPackageError::Allowlist(
                MacosReleaseVerifyError::ForbiddenNonRegularEntry(_)
            ))
        ));
    }
}

#[test]
/// Exercises the full macOS lifecycle: install `0.1.0`, save-backup-gated upgrade to `0.2.0`,
/// rollback to `0.1.0` with M19 backup, and `uninstall_macos` preserving saves/settings/builds
/// by default and purging `builds/` when `purge_builds == true`.
fn macos_install_update_rollback_and_uninstall_lifecycle() {
    let scratch = MacScratch::new("lifecycle");
    let layout = resolve_macos_layout(&scratch.home).unwrap();

    let staged_v1 = scratch.root.join("staged-0.1.0.app");
    let staged_v2 = scratch.root.join("staged-0.2.0.app");
    let inputs_v1 = sample_macos_inputs("0.1.0", false);
    let inputs_v2 = sample_macos_inputs("0.2.0", true);
    stage_macos_app_bundle(&inputs_v1, &staged_v1).unwrap();
    stage_macos_app_bundle(&inputs_v2, &staged_v2).unwrap();

    let install_opts = MacosInstallOptions::new(&scratch.home).with_sync_applications_bundle(true);

    // 1. Fresh install `0.1.0`.
    let out_v1 = install_macos(&install_opts, &staged_v1).unwrap();
    assert_eq!(out_v1.installed_version, "0.1.0");
    assert_eq!(out_v1.previous_version, None);
    assert!(out_v1.save_backup_root.is_none());
    assert_eq!(out_v1.version_bundle, layout.version_bundle("0.1.0"));
    assert_eq!(out_v1.active_bundle, layout.current_bundle());
    assert_eq!(
        fs::read(&out_v1.active_launcher_bin).unwrap(),
        inputs_v1.launcher_bin
    );
    assert!(layout
        .applications_bundle
        .join(MACOS_LAUNCHER_MEMBER)
        .is_file());

    let st_v1 = status_macos(&scratch.home).unwrap();
    assert_eq!(st_v1.active_version.as_deref(), Some("0.1.0"));
    assert_eq!(st_v1.previous_version, None);
    assert!(st_v1.active_verified);

    // 2. Create saves, settings, and builds artifacts.
    fs::create_dir_all(layout.saves_dir.join("slot1")).unwrap();
    let save_file = layout.saves_dir.join("slot1").join("save.bin");
    let save_bytes = b"HYRULE-MACOS-SAVE-DATA";
    fs::write(&save_file, save_bytes).unwrap();

    let settings_bytes = br#"{"metal_vsync":true}"#;
    fs::write(&layout.settings_file, settings_bytes).unwrap();

    fs::create_dir_all(layout.builds_dir.join("gen-001")).unwrap();
    let build_file = layout.builds_dir.join("gen-001").join("relink-game");
    fs::write(&build_file, b"on-device-compiled-binary").unwrap();

    // 3. Upgrade to `0.2.0`: M19 save-backup gate must run and write a verified receipt.
    let out_v2 = install_macos(&install_opts, &staged_v2).unwrap();
    assert_eq!(out_v2.installed_version, "0.2.0");
    assert_eq!(out_v2.previous_version.as_deref(), Some("0.1.0"));
    let update_backup = out_v2
        .save_backup_root
        .expect("M19 save backup must run on macOS update when saves exist");
    assert!(update_backup.starts_with(&layout.save_backups_dir));
    let update_receipt =
        oot_saves::read_receipt(&update_backup, &oot_saves::BackupLimits::default()).unwrap();
    assert!(!update_receipt.entries.is_empty());
    assert_eq!(
        fs::read(&out_v2.active_launcher_bin).unwrap(),
        inputs_v2.launcher_bin
    );

    // 4. Rollback to `0.1.0`: M19 save-backup gate runs again and restores `0.1.0`.
    let rb = rollback_macos(&scratch.home).unwrap();
    assert_eq!(rb.active_version, "0.1.0");
    assert_eq!(rb.rolled_back_from, "0.2.0");
    let rollback_backup = rb
        .save_backup_root
        .expect("M19 save backup must run on macOS rollback when saves exist");
    assert!(rollback_backup.starts_with(&layout.save_backups_dir));
    assert_eq!(
        fs::read(&rb.active_launcher_bin).unwrap(),
        inputs_v1.launcher_bin
    );
    assert_eq!(fs::read(&save_file).unwrap(), save_bytes);

    let st_rb = status_macos(&scratch.home).unwrap();
    assert_eq!(st_rb.active_version.as_deref(), Some("0.1.0"));
    assert_eq!(st_rb.previous_version, None);
    assert!(st_rb.active_verified);

    // Second rollback with no previous version fails cleanly.
    assert!(matches!(
        rollback_macos(&scratch.home),
        Err(MacosInstallError::NoPreviousVersion)
    ));

    // 5. Uninstall with default `purge_builds: false` preserves saves, save-backups, settings, and builds.
    let un_keep = uninstall_macos(&MacosUninstallOptions::new(&scratch.home)).unwrap();
    assert_eq!(un_keep.removed_versions, vec!["0.1.0", "0.2.0"]);
    assert!(un_keep.removed_current_dir);
    assert!(un_keep.removed_state_file);
    assert!(un_keep.removed_applications_bundle);
    assert!(un_keep.removed_builds.is_empty());
    assert_eq!(fs::read(&save_file).unwrap(), save_bytes);
    assert_eq!(fs::read(&layout.settings_file).unwrap(), settings_bytes);
    assert!(build_file.is_file());
    assert!(update_backup.is_dir());

    // 6. Re-install and uninstall with `purge_builds: true` removes `builds/` while preserving saves & settings.
    install_macos(&install_opts, &staged_v1).unwrap();
    let un_purge =
        uninstall_macos(&MacosUninstallOptions::new(&scratch.home).with_purge_builds(true))
            .unwrap();
    assert!(!un_purge.removed_builds.is_empty());
    assert!(!build_file.exists());
    assert!(!layout.builds_dir.exists());
    assert_eq!(fs::read(&save_file).unwrap(), save_bytes);
    assert_eq!(fs::read(&layout.settings_file).unwrap(), settings_bytes);
    assert!(update_backup.is_dir());
}

#[test]
/// Exercises `plan_ios_sideload_signing` across Healthy, RenewSoon (<=7d), Urgent (<=2d),
/// Expired `.mobileprovision` CMS profiles, and 3-step signing retry / Apple 9120 & -36607 errors.
fn ios_sideload_signing_lifecycle_and_error_classification() {
    let base_bundle_id = "io.github.iannitram.oot-universal";
    let team_id = "TEAM123456";
    let app_id = format!("{team_id}.{base_bundle_id}");
    let now = parse_iso8601_utc_timestamp("2026-12-16T12:00:00Z").unwrap();

    // 1. Healthy (> 7 days remaining, created 1 hour ago).
    let healthy_cms = authored_cms_mobileprovision(
        "11111111-2222-3333-4444-555555555555",
        team_id,
        &app_id,
        "2026-12-16T11:00:00Z",
        "2026-12-30T12:00:00Z",
    );
    let healthy_plan = plan_ios_sideload_signing(
        &IosSideloadPreflightInput::new(base_bundle_id, team_id, now)
            .with_mobileprovision_bytes(healthy_cms),
    )
    .unwrap();
    assert_eq!(
        healthy_plan.profile_health,
        Some(ProfileRenewalHealth::Healthy)
    );
    assert!(healthy_plan.profile_matches_app);
    assert!(!healthy_plan.needs_profile_renewal);
    assert_eq!(
        healthy_plan.recommended_action,
        IosSideloadAction::ReadyToInstall
    );
    assert_eq!(healthy_plan.retry_plan[0].bundle_identifier, base_bundle_id);
    assert_eq!(
        healthy_plan.retry_plan[1].bundle_identifier,
        format!("{base_bundle_id}.{team_id}")
    );
    assert!(healthy_plan.retry_plan[0].request_increased_memory_limit);
    assert!(healthy_plan.retry_plan[1].request_increased_memory_limit);
    assert!(!healthy_plan.retry_plan[2].request_increased_memory_limit);

    // 2. RenewSoon (5 days remaining: > 2d, <= 7d).
    let renew_soon_cms = authored_cms_mobileprovision(
        "22222222-2222-3333-4444-555555555555",
        team_id,
        &app_id,
        "2026-12-16T11:00:00Z",
        "2026-12-21T12:00:00Z",
    );
    let renew_plan = plan_ios_sideload_signing(
        &IosSideloadPreflightInput::new(base_bundle_id, team_id, now)
            .with_mobileprovision_bytes(renew_soon_cms),
    )
    .unwrap();
    assert_eq!(
        renew_plan.profile_health,
        Some(ProfileRenewalHealth::RenewSoon)
    );
    assert_eq!(renew_plan.seconds_remaining, Some(5 * SECONDS_PER_DAY));
    assert!(renew_plan.needs_profile_renewal);
    assert_eq!(
        renew_plan.recommended_action,
        IosSideloadAction::RenewProfileAndInstall
    );

    // 3. Urgent (1 day remaining: <= 2d).
    let urgent_cms = authored_cms_mobileprovision(
        "33333333-2222-3333-4444-555555555555",
        team_id,
        &app_id,
        "2026-12-16T11:00:00Z",
        "2026-12-17T12:00:00Z",
    );
    let urgent_plan = plan_ios_sideload_signing(
        &IosSideloadPreflightInput::new(base_bundle_id, team_id, now)
            .with_mobileprovision_bytes(urgent_cms),
    )
    .unwrap();
    assert_eq!(
        urgent_plan.profile_health,
        Some(ProfileRenewalHealth::Urgent)
    );
    assert!(urgent_plan.needs_profile_renewal);
    assert_eq!(
        urgent_plan.recommended_action,
        IosSideloadAction::RenewProfileAndInstall
    );

    // 4. Expired (1 day in the past).
    let expired_cms = authored_cms_mobileprovision(
        "44444444-2222-3333-4444-555555555555",
        team_id,
        &app_id,
        "2026-12-08T12:00:00Z",
        "2026-12-15T12:00:00Z",
    );
    let expired_plan = plan_ios_sideload_signing(
        &IosSideloadPreflightInput::new(base_bundle_id, team_id, now)
            .with_mobileprovision_bytes(expired_cms),
    )
    .unwrap();
    assert_eq!(
        expired_plan.profile_health,
        Some(ProfileRenewalHealth::Expired)
    );
    assert!(expired_plan.needs_profile_renewal);
    assert_eq!(
        expired_plan.recommended_action,
        IosSideloadAction::RenewProfileAndInstall
    );

    // 5. Step 1 BundleIdTakenByAnotherTeam -> RetryWithStep(Step2TeamVariantWithMemoryEntitlement).
    let step1_fail = plan_ios_sideload_signing(
        &IosSideloadPreflightInput::new(base_bundle_id, team_id, now).with_prior_failure(
            SigningRetryStep::Step1PrimaryWithMemoryEntitlement,
            "error: The app identifier \"io.github.iannitram.oot-universal\" cannot be registered to your development team.",
        ),
    )
    .unwrap();
    assert_eq!(
        step1_fail.retry_decision,
        Some(SigningRetryDecision::RetryWithStep(
            SigningRetryStep::Step2TeamVariantWithMemoryEntitlement
        ))
    );
    assert!(matches!(
        step1_fail.recommended_action,
        IosSideloadAction::RetrySigning {
            next_step: SigningRetryStep::Step2TeamVariantWithMemoryEntitlement,
            ..
        }
    ));

    // 6. Step 2 MissingIncreasedMemoryCapability -> RetryWithStep(Step3FallbackWithoutMemoryEntitlement).
    let step2_fail = plan_ios_sideload_signing(
        &IosSideloadPreflightInput::new(base_bundle_id, team_id, now).with_prior_failure(
            SigningRetryStep::Step2TeamVariantWithMemoryEntitlement,
            "Provisioning profile doesn't include the Increased Memory Limit capability.",
        ),
    )
    .unwrap();
    assert_eq!(
        step2_fail.retry_decision,
        Some(SigningRetryDecision::RetryWithStep(
            SigningRetryStep::Step3FallbackWithoutMemoryEntitlement
        ))
    );

    // 7. Apple error 9120 (10 App IDs / 7 days cap) -> AbortAndRollback with code 9120 + reset date.
    let err_9120 = plan_ios_sideload_signing(
        &IosSideloadPreflightInput::new(base_bundle_id, team_id, now).with_prior_failure(
            SigningRetryStep::Step1PrimaryWithMemoryEntitlement,
            "xcodebuild: error code=9120 Maximum App ID limit reached; try again 2026-12-23",
        ),
    )
    .unwrap();
    let diag_9120 = err_9120.prior_diagnosis.unwrap();
    assert_eq!(
        diag_9120.kind,
        AppleSigningFailureKind::FreeAccountAppIdLimit
    );
    assert_eq!(diag_9120.error_code, Some(APPLE_ERROR_CODE_APP_ID_LIMIT));
    assert_eq!(diag_9120.detail.as_deref(), Some("2026-12-23"));
    assert!(matches!(
        err_9120.recommended_action,
        IosSideloadAction::AbortAndRollback {
            reason: AppleSigningFailureKind::FreeAccountAppIdLimit,
            ..
        }
    ));

    // 8. Apple error -36607 (3-active-apps free sideload cap) -> AbortAndRollback with code -36607.
    let err_36607 = plan_ios_sideload_signing(
        &IosSideloadPreflightInput::new(base_bundle_id, team_id, now).with_prior_failure(
            SigningRetryStep::Step1PrimaryWithMemoryEntitlement,
            "devicectl: installation failed (-36607) maximum number of apps for free development profiles",
        ),
    )
    .unwrap();
    let diag_36607 = err_36607.prior_diagnosis.unwrap();
    assert_eq!(
        diag_36607.kind,
        AppleSigningFailureKind::FreeAccountThreeAppLimit
    );
    assert_eq!(diag_36607.error_code, Some(APPLE_ERROR_CODE_FREE_APP_LIMIT));
    assert!(matches!(
        err_36607.recommended_action,
        IosSideloadAction::AbortAndRollback {
            reason: AppleSigningFailureKind::FreeAccountThreeAppLimit,
            ..
        }
    ));
}

#[test]
/// Exercises `oot-install` macOS CLI subcommands end-to-end.
fn oot_install_cli_macos_subcommands_roundtrip() {
    let scratch = MacScratch::new("cli");
    let exe = env!("CARGO_BIN_EXE_oot-install");

    let launcher_v1 = scratch.root.join("launcher-v1");
    let launcher_v2 = scratch.root.join("launcher-v2");
    fs::write(&launcher_v1, b"MACHO-cli-v1").unwrap();
    fs::write(&launcher_v2, b"MACHO-cli-v2").unwrap();

    let bundle_v1 = scratch.root.join("cli-v1.app");
    let bundle_v2 = scratch.root.join("cli-v2.app");

    for (ver, bin, out) in [
        ("0.1.0", &launcher_v1, &bundle_v1),
        ("0.2.0", &launcher_v2, &bundle_v2),
    ] {
        let pkg = Command::new(exe)
            .args(["package-macos", "--version", ver, "--launcher"])
            .arg(bin)
            .arg("--output")
            .arg(out)
            .output()
            .unwrap();
        assert!(
            pkg.status.success(),
            "package-macos failed: {}",
            String::from_utf8_lossy(&pkg.stderr)
        );
        let ver_cmd = Command::new(exe)
            .args(["verify-macos", "--bundle-dir"])
            .arg(out)
            .output()
            .unwrap();
        assert!(
            ver_cmd.status.success(),
            "verify-macos failed: {}",
            String::from_utf8_lossy(&ver_cmd.stderr)
        );
        assert!(String::from_utf8_lossy(&ver_cmd.stdout).contains("verified: ok"));
    }

    let inst1 = Command::new(exe)
        .args(["install-macos", "--bundle-dir"])
        .arg(&bundle_v1)
        .arg("--home")
        .arg(&scratch.home)
        .output()
        .unwrap();
    assert!(inst1.status.success());

    let inst2 = Command::new(exe)
        .args(["install-macos", "--bundle-dir"])
        .arg(&bundle_v2)
        .arg("--home")
        .arg(&scratch.home)
        .output()
        .unwrap();
    assert!(inst2.status.success());

    let st = Command::new(exe)
        .args(["status-macos", "--home"])
        .arg(&scratch.home)
        .output()
        .unwrap();
    assert!(st.status.success());
    let st_out = String::from_utf8_lossy(&st.stdout);
    assert!(st_out.contains("active_version: 0.2.0"));
    assert!(st_out.contains("previous_version: 0.1.0"));
    assert!(st_out.contains("active_verified: true"));

    let rb = Command::new(exe)
        .args(["rollback-macos", "--home"])
        .arg(&scratch.home)
        .output()
        .unwrap();
    assert!(rb.status.success());
    assert!(String::from_utf8_lossy(&rb.stdout).contains("active_version: 0.1.0"));

    let un = Command::new(exe)
        .args(["uninstall-macos", "--home"])
        .arg(&scratch.home)
        .output()
        .unwrap();
    assert!(un.status.success());
    assert!(String::from_utf8_lossy(&un.stdout).contains("removed_versions: 2"));
}
