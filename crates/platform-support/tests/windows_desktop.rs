// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration tests for Windows `%LOCALAPPDATA%` / `%APPDATA%` layout
//! resolution, release-directory allowlist verification (both slice-based and
//! disk-backed), and Steam Fossilize launch-environment sanitization.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use oot_platform_support::windows_fossilize::{
    classify_steam_shader_env, compute_fossilize_overlay, sanitize_windows_launch_env,
    FossilizeCallerPolicy, NvidiaCacheObservation, ENV_CALLER_ALLOW_FOSSILIZE,
    ENV_DISABLE_FOSSILIZE, ENV_ENABLE_FOSSILIZE, ENV_NV_APP_NAME, ENV_NV_CACHE_PATH,
    ENV_NV_RO_APP_NAME, ENV_NV_RO_APP_NAME_2, ENV_STEAM_DISABLE_PRECACHE, WARM_STEAM_GLCACHE_BYTES,
};
use oot_platform_support::windows_paths::{
    resolve_windows_game_executable, resolve_windows_layout, validate_windows_base_root,
    verify_windows_release_dir, verify_windows_release_entries, WindowsEnvVar, WindowsPathError,
    WindowsReleaseAllowlist, WindowsReleaseEntry, WindowsReleaseVerifyError,
};

static NEXT_TEMP_ID: AtomicUsize = AtomicUsize::new(0);

struct TempStageDir(PathBuf);

impl TempStageDir {
    fn create(tag: &str) -> Self {
        let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock past epoch")
            .as_nanos();
        #[cfg(windows)]
        let base = std::env::temp_dir();
        #[cfg(not(windows))]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let path = base.join(format!(
            "oot-win-xplat-{tag}-{}-{nanos}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp stage dir");
        Self(path)
    }
}

impl Drop for TempStageDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn windows_layout_resolves_drive_and_unc_and_rejects_malformed_or_relative_roots() {
    let layout = resolve_windows_layout(
        Some("c:/ProfileRoot/Example Account/AppData/Local/"),
        Some("C:\\ProfileRoot\\Example Account\\AppData\\Roaming\\"),
    )
    .expect("valid forward/backslash Windows paths");

    assert_eq!(
        layout.local_root,
        r"C:\ProfileRoot\Example Account\AppData\Local\OOT-Universal"
    );
    assert_eq!(
        layout.install,
        r"C:\ProfileRoot\Example Account\AppData\Local\OOT-Universal\install"
    );
    assert_eq!(
        layout.cache,
        r"C:\ProfileRoot\Example Account\AppData\Local\OOT-Universal\cache"
    );
    assert_eq!(
        layout.toolchains,
        r"C:\ProfileRoot\Example Account\AppData\Local\OOT-Universal\toolchains"
    );
    assert_eq!(
        layout.logs,
        r"C:\ProfileRoot\Example Account\AppData\Local\OOT-Universal\logs"
    );
    assert_eq!(
        layout.staging,
        r"C:\ProfileRoot\Example Account\AppData\Local\OOT-Universal\staging"
    );
    assert_eq!(
        layout.saves,
        r"C:\ProfileRoot\Example Account\AppData\Roaming\OOT-Universal\saves"
    );
    assert_eq!(
        layout.save_backups,
        r"C:\ProfileRoot\Example Account\AppData\Roaming\OOT-Universal\save-backups"
    );

    let unc = resolve_windows_layout(
        Some(r"\\fileserver\profiles\Example\AppData\Local"),
        Some(r"\\fileserver\profiles\Example\AppData\Roaming"),
    )
    .unwrap();
    assert_eq!(
        unc.saves,
        r"\\fileserver\profiles\Example\AppData\Roaming\OOT-Universal\saves"
    );

    assert_eq!(
        resolve_windows_layout(None, Some(r"C:\ProfileRoot\Example\AppData\Roaming")),
        Err(WindowsPathError::MissingVar(WindowsEnvVar::LocalAppData))
    );
    assert_eq!(
        resolve_windows_layout(Some(""), Some(r"C:\ProfileRoot\Example\AppData\Roaming")),
        Err(WindowsPathError::EmptyRoot(WindowsEnvVar::LocalAppData))
    );

    for bad_unc in [
        r"\\",
        r"\\server",
        r"\\server\",
        r"\\\share\dir",
        r"\\server\\share\dir",
    ] {
        assert_eq!(
            validate_windows_base_root(Some(bad_unc), WindowsEnvVar::LocalAppData),
            Err(WindowsPathError::MalformedUnc(WindowsEnvVar::LocalAppData)),
            "accepted malformed UNC {bad_unc}"
        );
    }

    for rel in [
        r"relative\AppData\Local",
        r"C:ProfileRoot\Example\AppData\Local",
        r"\ProfileRoot\Example\AppData\Local",
    ] {
        assert_eq!(
            validate_windows_base_root(Some(rel), WindowsEnvVar::AppData),
            Err(WindowsPathError::RelativeRoot(WindowsEnvVar::AppData)),
            "accepted relative path {rel}"
        );
    }

    assert_eq!(
        validate_windows_base_root(Some(r"C:\"), WindowsEnvVar::LocalAppData),
        Err(WindowsPathError::FilesystemRoot(
            WindowsEnvVar::LocalAppData
        ))
    );
    assert_eq!(
        validate_windows_base_root(Some(r"\\server\share"), WindowsEnvVar::LocalAppData),
        Err(WindowsPathError::FilesystemRoot(
            WindowsEnvVar::LocalAppData
        ))
    );
    assert_eq!(
        validate_windows_base_root(
            Some(r"\\?\C:\ProfileRoot\Example\AppData\Local"),
            WindowsEnvVar::LocalAppData
        ),
        Err(WindowsPathError::DeviceOrVerbatimPrefix(
            WindowsEnvVar::LocalAppData
        ))
    );
    assert_eq!(
        validate_windows_base_root(
            Some(r"C:\ProfileRoot\Example\..\Other"),
            WindowsEnvVar::LocalAppData
        ),
        Err(WindowsPathError::Traversal(WindowsEnvVar::LocalAppData))
    );

    for bad in [
        r"C:\ProfileRoot\CON\AppData\Local",
        r"C:\ProfileRoot\NUL.txt\AppData\Local",
        r"C:\ProfileRoot\LPT1\AppData\Local",
        r"C:\ProfileRoot\lpt²\AppData\Local",
        r"C:\ProfileRoot\TrailingDot.\AppData\Local",
        r"C:\ProfileRoot\TrailingSpace \AppData\Local",
        r"C:\ProfileRoot\Alt:Stream\AppData\Local",
    ] {
        assert!(
            matches!(
                validate_windows_base_root(Some(bad), WindowsEnvVar::LocalAppData),
                Err(WindowsPathError::InvalidComponent { .. })
            ),
            "unexpectedly accepted invalid Win32 path {bad}"
        );
    }

    assert_eq!(
        validate_windows_base_root(
            Some("C:\\ProfileRoot\\Example\0Truncated"),
            WindowsEnvVar::LocalAppData
        ),
        Err(WindowsPathError::ControlOrNul(WindowsEnvVar::LocalAppData))
    );
}

#[test]
fn windows_release_dir_verifier_validates_entries_and_on_disk_trees() {
    let allowlist = WindowsReleaseAllowlist::desktop_release();
    let clean = vec![
        WindowsReleaseEntry::regular_file("oot-universal.exe", 4096),
        WindowsReleaseEntry::regular_file("SDL3.dll", 8192),
        WindowsReleaseEntry::regular_file("package.manifest", 256),
        WindowsReleaseEntry::directory("licenses"),
        WindowsReleaseEntry::regular_file(r"licenses\NOTICE.txt", 1024),
    ];
    let mem_report = verify_windows_release_entries(&clean, &allowlist).unwrap();
    assert_eq!(mem_report.total_bytes, 13_568);

    for forbidden in [
        "dump.nsp",
        "cart.xci",
        "prod.keys",
        "romfs/data.bin",
        "relink_vk.dll",
        "relink-game.exe",
        "bin/relink-game.exe",
        "relink.exe",
        "image.bin",
    ] {
        let mut dirty = clean.clone();
        dirty.push(WindowsReleaseEntry::regular_file(forbidden, 64));
        assert_eq!(
            verify_windows_release_entries(&dirty, &allowlist),
            Err(WindowsReleaseVerifyError::ForbiddenGameOrKeyMaterial(
                forbidden.to_owned()
            ))
        );
    }

    let mut stray = clean.clone();
    stray.push(WindowsReleaseEntry::regular_file("notes.tmp", 12));
    assert_eq!(
        verify_windows_release_entries(&stray, &allowlist),
        Err(WindowsReleaseVerifyError::UnlistedEntry(
            "notes.tmp".to_owned()
        ))
    );

    let colliding = [
        WindowsReleaseEntry::regular_file("oot-universal.exe", 64),
        WindowsReleaseEntry::regular_file("OOT-UNIVERSAL.EXE", 64),
        WindowsReleaseEntry::regular_file("package.manifest", 32),
        WindowsReleaseEntry::directory("licenses"),
        WindowsReleaseEntry::regular_file("licenses/NOTICE.txt", 32),
    ];
    assert!(matches!(
        verify_windows_release_entries(&colliding, &allowlist),
        Err(WindowsReleaseVerifyError::CaseCollision { .. })
    ));

    let stage = TempStageDir::create("release");
    fs::write(stage.0.join("oot-universal.exe"), b"MZ-synthetic-launcher").unwrap();
    fs::write(stage.0.join("oot-steam.exe"), b"MZ-synthetic-steam-helper").unwrap();
    fs::write(stage.0.join("SDL3.dll"), b"MZ-synthetic-sdl3").unwrap();
    fs::write(stage.0.join("package.manifest"), b"format_version = 1\n").unwrap();
    fs::create_dir(stage.0.join("licenses")).unwrap();
    fs::write(
        stage.0.join("licenses").join("NOTICE.txt"),
        b"GPL-3.0-or-later notice bundle\n",
    )
    .unwrap();
    fs::create_dir(stage.0.join("icons")).unwrap();
    fs::write(
        stage.0.join("icons").join("oot-universal.ico"),
        b"ICO-header",
    )
    .unwrap();

    let report = verify_windows_release_dir(&stage.0, &allowlist).expect("clean release tree");
    assert_eq!(report.verified_files.len(), 6);

    fs::remove_file(stage.0.join("licenses").join("NOTICE.txt")).unwrap();
    assert_eq!(
        verify_windows_release_dir(&stage.0, &allowlist),
        Err(WindowsReleaseVerifyError::MissingRequiredFiles(vec![
            "licenses/NOTICE.txt".to_owned()
        ]))
    );
    fs::write(
        stage.0.join("licenses").join("NOTICE.txt"),
        b"GPL-3.0-or-later notice bundle\n",
    )
    .unwrap();

    #[cfg(unix)]
    {
        let link_path = stage.0.join("SDL2.dll");
        std::os::unix::fs::symlink(stage.0.join("SDL3.dll"), &link_path).unwrap();
        assert_eq!(
            verify_windows_release_dir(&stage.0, &allowlist),
            Err(WindowsReleaseVerifyError::ForbiddenNonRegularEntry(
                "SDL2.dll".to_owned()
            ))
        );
    }
}

#[test]
fn windows_fossilize_sanitizer_matches_donor_classification_and_overlay_rules() {
    let full = classify_steam_shader_env(
        Some("100001"),
        None,
        Some("1"),
        Some(r"X:\ClientLibrary\shadercache\100001\nvidiav1"),
        Some("steamapp_shader_cache0"),
        Some("steamapp_merged_shader_cache"),
        Some("steamapp_merged_2"),
    );
    assert!(full.launched_under_steam);
    assert!(full.drop_fossilize);
    assert!(full.drop_nv_path);
    assert!(full.drop_nv_app_name);
    assert!(full.drop_nv_ro_app_name);
    assert!(full.drop_nv_ro_app_name_2);

    let disabled =
        classify_steam_shader_env(Some("100001"), None, Some("0"), None, None, None, None);
    assert!(disabled.launched_under_steam);
    assert!(!disabled.drop_fossilize);
    assert!(!disabled.has_nvidia_drops());

    let inherited = vec![
        ("PATH", r"C:\Windows\System32"),
        ("STEAMGAMEID", "777777"),
        ("ENABLE_VK_LAYER_VALVE_STEAM_FOSSILIZE_1", "1"),
        (
            "__GL_SHADER_DISK_CACHE_PATH",
            r"D:\ClientCache\ShaderCache\777777\nvidiav1",
        ),
        ("__GL_SHADER_DISK_CACHE_APP_NAME", "steamapp_0"),
        (
            "__GL_SHADER_DISK_CACHE_READ_ONLY_APP_NAME",
            "custom_ro_keep",
        ),
        (
            "__GL_SHADER_DISK_CACHE_READ_ONLY_APP_NAME_2",
            "STEAMAPP_ro2",
        ),
    ];
    let out = sanitize_windows_launch_env(
        &inherited,
        FossilizeCallerPolicy::SuppressUnderSteam,
        NvidiaCacheObservation::SteamCacheBytes(WARM_STEAM_GLCACHE_BYTES - 1),
    );

    assert!(out.contains(&(ENV_ENABLE_FOSSILIZE.to_owned(), "0".to_owned())));
    assert!(out.contains(&(ENV_STEAM_DISABLE_PRECACHE.to_owned(), "1".to_owned())));
    assert!(out.contains(&(ENV_DISABLE_FOSSILIZE.to_owned(), "1".to_owned())));
    assert!(out.contains(&(ENV_NV_RO_APP_NAME.to_owned(), "custom_ro_keep".to_owned())));
    assert!(!out
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case(ENV_NV_CACHE_PATH)));
    assert!(!out
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case(ENV_NV_APP_NAME)));
    assert!(!out
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case(ENV_NV_RO_APP_NAME_2)));

    // Warm 512 MiB Steam GLCache preserves NVIDIA path override while still suppressing Fossilize.
    let warm_overlay = compute_fossilize_overlay(
        &inherited,
        FossilizeCallerPolicy::SuppressUnderSteam,
        NvidiaCacheObservation::SteamCacheBytes(WARM_STEAM_GLCACHE_BYTES),
    );
    assert!(warm_overlay.unset_keys.is_empty());
    assert!(!warm_overlay.set_pairs.is_empty());

    // Explicit caller env or policy opt-in preserves inherited environment untouched.
    let env_opt_in = [
        ("SteamAppId", "424242"),
        ("ENABLE_VK_LAYER_VALVE_steam_fossilize_1", "1"),
        (ENV_CALLER_ALLOW_FOSSILIZE, "1"),
    ];
    let opt_overlay = compute_fossilize_overlay(
        &env_opt_in,
        FossilizeCallerPolicy::SuppressUnderSteam,
        NvidiaCacheObservation::ColdOrAbsent,
    );
    assert!(opt_overlay.caller_opted_in);
    assert!(opt_overlay.set_pairs.is_empty());

    let clean_desktop = [
        ("__GL_SHADER_DISK_CACHE_PATH", r"D:\ShaderCache\Custom"),
        ("__GL_SHADER_DISK_CACHE_APP_NAME", "my_custom_cache"),
    ];
    let clean_overlay = compute_fossilize_overlay(
        &clean_desktop,
        FossilizeCallerPolicy::SuppressUnderSteam,
        NvidiaCacheObservation::ColdOrAbsent,
    );
    assert!(!clean_overlay.classification.launched_under_steam);
    assert!(clean_overlay.set_pairs.is_empty());
}

#[test]
fn win32_reparse_attribute_detector_catches_non_surrogate_reparse_bits() {
    use oot_platform_support::windows_paths::{
        has_win32_reparse_attribute, WIN32_FILE_ATTRIBUTE_REPARSE_POINT,
    };

    assert!(!has_win32_reparse_attribute(0x0080));
    assert!(has_win32_reparse_attribute(
        0x0020 | WIN32_FILE_ATTRIBUTE_REPARSE_POINT
    ));
}

fn try_file_symlink(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => Ok(true),
            Err(err) if err.raw_os_error() == Some(1314) => Ok(false),
            Err(err) => Err(err),
        }
    }
}

fn try_dir_symlink(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<bool> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)?;
        Ok(true)
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_dir(target, link) {
            Ok(()) => Ok(true),
            Err(err) if err.raw_os_error() == Some(1314) => Ok(false),
            Err(err) => Err(err),
        }
    }
}

#[test]
fn windows_allowlist_rejects_r28_game_binaries_and_image_bin_even_when_custom_listed() {
    let custom = WindowsReleaseAllowlist::custom(
        [
            "oot-universal.exe",
            "package.manifest",
            "licenses/NOTICE.txt",
        ],
        [
            "relink-game.exe",
            "bin/relink-game.exe",
            "relink.exe",
            "image.bin",
        ],
    );
    let base = vec![
        WindowsReleaseEntry::regular_file("oot-universal.exe", 128),
        WindowsReleaseEntry::regular_file("package.manifest", 64),
        WindowsReleaseEntry::directory("licenses"),
        WindowsReleaseEntry::regular_file("licenses/NOTICE.txt", 256),
    ];

    for contraband in [
        "relink-game.exe",
        "RELINK-GAME.EXE",
        "relink.exe",
        "ReLink.exe",
        "image.bin",
        "IMAGE.BIN",
    ] {
        let mut entries = base.clone();
        entries.push(WindowsReleaseEntry::regular_file(contraband, 512));
        assert_eq!(
            verify_windows_release_entries(&entries, &custom),
            Err(WindowsReleaseVerifyError::ForbiddenGameOrKeyMaterial(
                contraband.to_owned()
            ))
        );
    }

    let mut nested = base;
    nested.push(WindowsReleaseEntry::directory("bin"));
    nested.push(WindowsReleaseEntry::regular_file(
        r"bin\ReLink-Game.exe",
        512,
    ));
    assert_eq!(
        verify_windows_release_entries(&nested, &custom),
        Err(WindowsReleaseVerifyError::ForbiddenGameOrKeyMaterial(
            "bin/ReLink-Game.exe".to_owned()
        ))
    );
}

#[test]
fn resolve_windows_game_executable_enforces_priority_order_and_fails_closed_on_symlinks_or_traversal(
) {
    use std::io::ErrorKind;
    use std::path::Path;

    let stage = TempStageDir::create("resolve-exe");
    let gen_dir = stage.0.join("gen-001");
    fs::create_dir_all(gen_dir.join("bin")).unwrap();

    // Empty generation_dir -> NotFound (even when empty `bin/` exists).
    assert_eq!(
        resolve_windows_game_executable(&gen_dir)
            .unwrap_err()
            .kind(),
        ErrorKind::NotFound
    );

    let direct = gen_dir.join("relink-game.exe");
    let in_bin = gen_dir.join("bin").join("relink-game.exe");
    let legacy = gen_dir.join("relink.exe");

    fs::write(&direct, b"MZ-direct-relink-game").unwrap();
    fs::write(&in_bin, b"MZ-bin-relink-game").unwrap();
    fs::write(&legacy, b"MZ-legacy-relink").unwrap();

    // 1. Direct `relink-game.exe` wins over `bin/relink-game.exe` and `relink.exe`.
    assert_eq!(resolve_windows_game_executable(&gen_dir).unwrap(), direct);

    // 2. Removing direct `relink-game.exe` selects `bin/relink-game.exe` over `relink.exe`.
    fs::remove_file(&direct).unwrap();
    assert_eq!(resolve_windows_game_executable(&gen_dir).unwrap(), in_bin);

    // 3. Removing `bin/relink-game.exe` selects `relink.exe` (both with empty `bin/` and without `bin/`).
    fs::remove_file(&in_bin).unwrap();
    assert_eq!(resolve_windows_game_executable(&gen_dir).unwrap(), legacy);
    fs::remove_dir(gen_dir.join("bin")).unwrap();
    assert_eq!(resolve_windows_game_executable(&gen_dir).unwrap(), legacy);

    // 4. Removing `relink.exe` leaves no candidates -> NotFound.
    fs::remove_file(&legacy).unwrap();
    assert_eq!(
        resolve_windows_game_executable(&gen_dir)
            .unwrap_err()
            .kind(),
        ErrorKind::NotFound
    );

    // 5. Reject empty, NUL, `..` traversal, non-existent, and file-as-directory `generation_dir`.
    assert_eq!(
        resolve_windows_game_executable(Path::new(""))
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        resolve_windows_game_executable(Path::new("gen\0bad"))
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        resolve_windows_game_executable(&gen_dir.join("../gen-001"))
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        resolve_windows_game_executable(Path::new(r"C:\oot\gen\..\escape"))
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    assert_eq!(
        resolve_windows_game_executable(&stage.0.join("does-not-exist"))
            .unwrap_err()
            .kind(),
        ErrorKind::NotFound
    );
    let regular_not_dir = stage.0.join("plain-file.bin");
    fs::write(&regular_not_dir, b"not-a-dir").unwrap();
    assert_eq!(
        resolve_windows_game_executable(&regular_not_dir)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );

    // 6. Non-regular candidate or file `bin` fails closed with InvalidInput without falling through.
    fs::write(&legacy, b"MZ-legacy-relink").unwrap();
    fs::write(gen_dir.join("bin"), b"bin-is-a-file").unwrap();
    assert_eq!(
        resolve_windows_game_executable(&gen_dir)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    fs::remove_file(gen_dir.join("bin")).unwrap();

    fs::create_dir(&direct).unwrap();
    assert_eq!(
        resolve_windows_game_executable(&gen_dir)
            .unwrap_err()
            .kind(),
        ErrorKind::InvalidInput
    );
    fs::remove_dir(&direct).unwrap();

    // 7. Symlinked generation_dir, `bin`, or candidate executables fail closed without falling through.
    let outside_exe = stage.0.join("outside.exe");
    let outside_dir = stage.0.join("outside-bin");
    fs::write(&outside_exe, b"MZ-outside").unwrap();
    fs::create_dir_all(&outside_dir).unwrap();
    fs::write(outside_dir.join("relink-game.exe"), b"MZ-outside-in-bin").unwrap();

    let symlink_gen = stage.0.join("gen-link");
    if try_dir_symlink(&gen_dir, &symlink_gen).unwrap() {
        assert_eq!(
            resolve_windows_game_executable(&symlink_gen)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidInput
        );
        let _ = fs::remove_dir(&symlink_gen).or_else(|_| fs::remove_file(&symlink_gen));
    }

    // Symlink `bin` while `relink.exe` exists -> must fail closed with InvalidInput, never return `relink.exe`.
    if try_dir_symlink(&outside_dir, &gen_dir.join("bin")).unwrap() {
        assert_eq!(
            resolve_windows_game_executable(&gen_dir)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidInput
        );
        let _ =
            fs::remove_dir(gen_dir.join("bin")).or_else(|_| fs::remove_file(gen_dir.join("bin")));
    }

    // Symlink `relink-game.exe` while `bin/relink-game.exe` is a real regular file -> fail closed.
    fs::create_dir_all(gen_dir.join("bin")).unwrap();
    fs::write(&in_bin, b"MZ-valid-bin-exe").unwrap();
    if try_file_symlink(&outside_exe, &direct).unwrap() {
        assert_eq!(
            resolve_windows_game_executable(&gen_dir)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidInput
        );
        fs::remove_file(&direct).unwrap();
    }

    // Symlink `bin/relink-game.exe` while `relink.exe` is a real regular file -> fail closed.
    fs::remove_file(&in_bin).unwrap();
    if try_file_symlink(&outside_exe, &in_bin).unwrap() {
        assert_eq!(
            resolve_windows_game_executable(&gen_dir)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidInput
        );
        fs::remove_file(&in_bin).unwrap();
    }

    // Symlink `relink.exe` -> fail closed with InvalidInput.
    fs::remove_file(&legacy).unwrap();
    if try_file_symlink(&outside_exe, &legacy).unwrap() {
        assert_eq!(
            resolve_windows_game_executable(&gen_dir)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidInput
        );
        fs::remove_file(&legacy).unwrap();
    }
}
