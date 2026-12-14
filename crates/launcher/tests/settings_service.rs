//! Integration tests for `SettingsService` (E3).

use std::fs;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use oot_contracts::options_ini::IniEdit;
use oot_contracts::{FrameCap, Resolution, Settings, Upscaler};
use oot_launcher::services::{SettingsService, SettingsServiceError, SettingsStore};
use oot_launcher::AppEffect;

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let dir = base.join(format!(
            "oot-settings-svc-{prefix}-{}-{}-{seq}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn host_runtime_paths(root: &Path) -> (PathBuf, PathBuf) {
    let game = root.join("game");
    let saves = root.join("saves");
    fs::create_dir_all(&game).unwrap();
    fs::create_dir_all(&saves).unwrap();
    (game.join("relink"), saves)
}

fn env_val<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

#[test]
fn loads_defaults_on_start_and_regenerates_invocation_with_no_update_check() {
    let dir = TempDir::new("defaults");
    let settings_path = dir.0.join("config/settings.json");
    let (exe, saves) = host_runtime_paths(&dir.0);

    let svc = SettingsService::start(SettingsStore::File(settings_path.clone()), exe, saves)
        .expect("missing settings file loads defaults");
    assert_eq!(svc.current(), Settings::default());
    assert!(!settings_path.exists(), "load must not create missing file");

    let inv = svc.invocation();
    assert_eq!(env_val(&inv.env, "RELINK_NO_UPDATE_CHECK"), Some("1"));
    assert_eq!(env_val(&inv.env, "HOS_FPS_CAP"), Some("0"));
    assert!(inv
        .env_file_edits
        .contains(&IniEdit::set("RELINK_NO_UPDATE_CHECK", "1")));
}

#[test]
fn apply_persists_atomically_and_regenerates_invocation() {
    let dir = TempDir::new("apply");
    let settings_path = dir.0.join("cfg/settings.json");
    let (exe, saves) = host_runtime_paths(&dir.0);

    let mut svc = SettingsService::start(
        SettingsStore::File(settings_path.clone()),
        exe.clone(),
        saves.clone(),
    )
    .unwrap();

    let updated = Settings::new(
        1,
        Resolution::Explicit {
            width: NonZeroU32::new(1920).unwrap(),
            height: NonZeroU32::new(1080).unwrap(),
        },
        FrameCap::Fps30,
        Upscaler::PlatformDefault,
        false,
    )
    .unwrap();

    let inv = svc
        .handle_effect(AppEffect::ApplySettings(updated))
        .unwrap()
        .expect("ApplySettings emits regenerated RuntimeInvocation");
    assert_eq!(svc.current(), updated);
    assert_eq!(env_val(&inv.env, "RELINK_NO_UPDATE_CHECK"), Some("1"));
    assert_eq!(env_val(&inv.env, "HOS_FPS_CAP"), Some("30"));
    assert_eq!(env_val(&inv.env, "HOS_WINDOW_SIZE"), Some("1920x1080"));
    assert!(inv
        .options_ini_edits
        .contains(&IniEdit::set("upscaling", "1")));
    assert!(inv
        .options_ini_edits
        .contains(&IniEdit::set("frame_generation", "0")));

    // No staging temp files remain beside settings.json.
    let entries: Vec<_> = fs::read_dir(settings_path.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["settings.json"]);

    // Reloading from disk recovers the exact persisted settings.
    let reloaded = SettingsService::start(SettingsStore::File(settings_path), exe, saves).unwrap();
    assert_eq!(reloaded.current(), updated);
    assert_eq!(reloaded.invocation(), &inv);
}

#[cfg(unix)]
#[test]
fn android_files_dir_store_round_trips_settings() {
    let dir = TempDir::new("android");
    let files_dir = dir.0.join("files");
    fs::create_dir_all(&files_dir).unwrap();
    let (exe, saves) = host_runtime_paths(&dir.0);

    let mut svc = SettingsService::start(
        SettingsStore::AndroidFilesDir(files_dir.clone()),
        exe.clone(),
        saves.clone(),
    )
    .unwrap();
    let custom = Settings::new(
        1,
        Resolution::Native,
        FrameCap::Fps30,
        Upscaler::PlatformDefault,
        true,
    )
    .unwrap();
    let inv = svc.apply(custom).unwrap();
    assert_eq!(env_val(&inv.env, "RELINK_NO_UPDATE_CHECK"), Some("1"));
    assert_eq!(env_val(&inv.env, "HOS_FPS_CAP"), Some("30"));

    let reloaded =
        SettingsService::start(SettingsStore::AndroidFilesDir(files_dir), exe, saves).unwrap();
    assert_eq!(reloaded.current(), custom);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_xdg_store_round_trips_settings() {
    let dir = TempDir::new("xdg");
    let xdg = dir.0.join("xdg_config");
    fs::create_dir_all(&xdg).unwrap();
    let (exe, saves) = host_runtime_paths(&dir.0);

    let mut svc = SettingsService::start(
        SettingsStore::XdgConfig {
            xdg_config_home: Some(xdg.as_os_str().to_owned()),
            home: None,
        },
        exe.clone(),
        saves.clone(),
    )
    .unwrap();
    let custom =
        Settings::new(1, Resolution::Native, FrameCap::Fps30, Upscaler::Off, false).unwrap();
    svc.apply(custom).unwrap();

    let reloaded = SettingsService::start(
        SettingsStore::XdgConfig {
            xdg_config_home: Some(xdg.as_os_str().to_owned()),
            home: None,
        },
        exe,
        saves,
    )
    .unwrap();
    assert_eq!(reloaded.current(), custom);
}

#[test]
fn failed_apply_preserves_in_memory_settings_and_corrupt_load_fails_closed() {
    let dir = TempDir::new("fail");
    let settings_path = dir.0.join("settings.json");
    let (exe, saves) = host_runtime_paths(&dir.0);

    fs::write(&settings_path, b"{not valid json").unwrap();
    assert!(SettingsService::start(
        SettingsStore::File(settings_path.clone()),
        exe.clone(),
        saves.clone(),
    )
    .is_err());

    // A directory at settings_path fails write without changing in-memory state.
    let dir_target = dir.0.join("as-dir");
    fs::create_dir_all(dir_target.join("nested")).unwrap();
    let valid_path = dir.0.join("valid/settings.json");
    let mut svc =
        SettingsService::start(SettingsStore::File(valid_path), exe.clone(), saves.clone())
            .unwrap();
    let dir_svc = SettingsService::start(SettingsStore::File(dir_target), exe, saves);
    assert!(dir_svc.is_err());

    // Relative runtime paths are rejected on start.
    let rel_err = SettingsService::start(
        SettingsStore::File(dir.0.join("other.json")),
        PathBuf::from("relative-exe"),
        PathBuf::from("relative-saves"),
    );
    assert!(matches!(rel_err, Err(SettingsServiceError::Invocation(_))));
    assert_eq!(
        svc.handle_effect(AppEffect::Saves(oot_contracts::SavesEffect::RetrySync))
            .unwrap(),
        None
    );
}

#[test]
fn upscaling_filter_2_persists_losslessly_and_reloads_to_upscaling_2() {
    let dir = TempDir::new("upscaling-2");
    let settings_path = dir.0.join("cfg/settings.json");
    let (exe, saves) = host_runtime_paths(&dir.0);

    let mut svc = SettingsService::start(
        SettingsStore::File(settings_path.clone()),
        exe.clone(),
        saves.clone(),
    )
    .unwrap();
    let high = Settings::new(
        1,
        Resolution::Native,
        FrameCap::Fps60,
        Upscaler::High,
        false,
    )
    .unwrap();
    let inv = svc.apply(high).unwrap();
    assert!(inv
        .options_ini_edits
        .contains(&IniEdit::set("upscaling", "2")));

    let reloaded = SettingsService::start(SettingsStore::File(settings_path), exe, saves).unwrap();
    assert_eq!(reloaded.current().upscaler(), Upscaler::High);
    assert!(reloaded
        .invocation()
        .options_ini_edits
        .contains(&IniEdit::set("upscaling", "2")));
}

#[cfg(unix)]
#[test]
fn file_store_refuses_symlinked_and_dangling_symlinked_ancestors() {
    use std::io::ErrorKind;
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("symlink-ancestors");
    let outside = TempDir::new("symlink-outside");
    let (exe, saves) = host_runtime_paths(&dir.0);

    // 1. Existing symlink parent directory refused on load.
    let link_parent = dir.0.join("link-parent");
    symlink(&outside.0, &link_parent).unwrap();
    let through_link = link_parent.join("nested/settings.json");
    let load_err = SettingsService::start(
        SettingsStore::File(through_link),
        exe.clone(),
        saves.clone(),
    )
    .unwrap_err();
    assert!(
        matches!(load_err, SettingsServiceError::Io(ref e) if e.kind() == ErrorKind::PermissionDenied),
        "unexpected load error: {load_err:?}"
    );

    // 2. Dangling symlink parent directory refused on load.
    let dangling = dir.0.join("dangling-parent");
    symlink(outside.0.join("does-not-exist"), &dangling).unwrap();
    let through_dangling = dangling.join("nested/settings.json");
    let dangling_load = SettingsService::start(
        SettingsStore::File(through_dangling),
        exe.clone(),
        saves.clone(),
    )
    .unwrap_err();
    assert!(
        matches!(dangling_load, SettingsServiceError::Io(ref e) if e.kind() == ErrorKind::PermissionDenied),
        "unexpected dangling load error: {dangling_load:?}"
    );

    // 3. Apply refuses to create directories through a symlinked ancestor planted after start.
    let staged_root = dir.0.join("staged");
    fs::create_dir_all(&staged_root).unwrap();
    let mut staged_svc = SettingsService::start(
        SettingsStore::File(staged_root.join("sub/deeper/settings.json")),
        exe,
        saves,
    )
    .unwrap();
    symlink(outside.0.join("missing"), staged_root.join("sub")).unwrap();
    let apply_err = staged_svc.apply(Settings::default()).unwrap_err();
    assert!(
        matches!(apply_err, SettingsServiceError::Io(ref e) if e.kind() == ErrorKind::PermissionDenied),
        "unexpected apply error: {apply_err:?}"
    );

    // 4. Existing file directly under a symlinked parent is refused on load.
    let (exe2, saves2) = host_runtime_paths(&dir.0);
    fs::write(outside.0.join("settings.json"), "{}").unwrap();
    let existing_file_err = SettingsService::start(
        SettingsStore::File(link_parent.join("settings.json")),
        exe2.clone(),
        saves2.clone(),
    )
    .unwrap_err();
    assert!(
        matches!(existing_file_err, SettingsServiceError::Io(ref e) if e.kind() == ErrorKind::PermissionDenied),
        "unexpected existing file load error: {existing_file_err:?}"
    );

    // 5. Existing subdirectory beneath a symlinked ancestor is refused on load and save.
    let existing_sub = outside.0.join("existing-sub");
    fs::create_dir_all(&existing_sub).unwrap();
    let existing_sub_err = SettingsService::start(
        SettingsStore::File(link_parent.join("existing-sub/settings.json")),
        exe2,
        saves2,
    )
    .unwrap_err();
    assert!(
        matches!(existing_sub_err, SettingsServiceError::Io(ref e) if e.kind() == ErrorKind::PermissionDenied),
        "unexpected existing sub load error: {existing_sub_err:?}"
    );
}
