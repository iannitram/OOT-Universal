// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for Wave 27 Neon modules:
//! `app_dirs` (`#472`) and `settings_store` (`#473`).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use oot_platform_support::app_dirs::{
    is_plain_folder_name, is_valid_slug, mac_contained_folder, AppDirs, AppDirsError, AppIds,
    AppOs, Vars, FOLDERS_FROM_APP_ANDROID,
};
use oot_platform_support::settings_store::{
    parse, read_file, EnvStep, FileRead, Loaded, Mapping, SaveError, SaveOutcome, SettingsKeyError,
    SettingsStore, MOST_BYTES,
};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn scratch_dir(tag: &str) -> PathBuf {
    let base = fs::canonicalize(std::env::temp_dir()).expect("canonical temp dir");
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = base.join(format!("oot-w27-neon-{tag}-{}-{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create scratch dir");
    dir
}

#[test]
fn app_dirs_cross_os_rules_and_m10_errors() {
    assert_eq!(AppOs::ALL.len(), 4);
    assert!(AppOs::Linux.is_computer());
    assert!(AppOs::Windows.is_computer());
    assert!(AppOs::Macos.is_computer());
    assert!(!AppOs::Android.is_computer());
    assert_eq!(AppOs::Macos.key(), "mac");
    assert_eq!(
        AppDirsError::FoldersFromApp.to_string(),
        FOLDERS_FROM_APP_ANDROID
    );

    assert!(is_valid_slug("oot"));
    assert!(is_valid_slug("oot-next-1"));
    for bad in ["", "-oot", "OOT", "oot_1", "oot/1"] {
        assert!(!is_valid_slug(bad), "expected reject for slug {bad:?}");
    }

    assert!(is_plain_folder_name("OOT Universal"));
    for bad in [
        "", ".", "..", "a/b", "a\\b", "a:b", "a\0b", "a\nb", "bad.", "bad ",
    ] {
        assert!(
            !is_plain_folder_name(bad),
            "expected reject for folder {bad:?}"
        );
    }

    let ids = AppIds::new("oot")
        .unwrap()
        .with_mac_folder("OOT-Mac")
        .unwrap()
        .with_data_dir_var("OOT_DATA_DIR");
    assert_eq!(ids.slug(), "oot");
    assert_eq!(ids.dir(), "oot-universal");
    assert_eq!(ids.mac_folder(), "OOT-Mac");
    assert_eq!(ids.data_dir_var(), Some("OOT_DATA_DIR"));

    // Linux XDG defaults.
    let linux_home = PathBuf::from("/home/player");
    let linux_vars = Vars::from_lookup(AppOs::Linux, ids.data_dir_var(), |k| {
        (k == "HOME").then(|| "/home/player".to_owned())
    })
    .unwrap();
    assert_eq!(linux_vars.data, linux_home.join(".local").join("share"));
    assert_eq!(linux_vars.config, linux_home.join(".config"));
    let linux_dirs = AppDirs::for_os(AppOs::Linux, &ids, &linux_vars);
    assert_eq!(
        linux_dirs.settings(),
        linux_home
            .join(".config")
            .join("oot-universal")
            .join("settings.json")
    );
    assert_eq!(
        linux_dirs.settings_ini(),
        linux_home
            .join(".config")
            .join("oot-universal")
            .join("settings.ini")
    );
    assert_eq!(
        linux_dirs.logs(),
        linux_home
            .join(".local")
            .join("share")
            .join("oot-universal")
            .join("logs")
    );
    assert_eq!(
        linux_dirs.backups(),
        linux_home
            .join(".local")
            .join("share")
            .join("oot-universal")
            .join("backups")
    );

    // Windows: data_dir_var bypasses missing LOCALAPPDATA.
    let win_vars = Vars::from_lookup(AppOs::Windows, ids.data_dir_var(), |k| match k {
        "USERPROFILE" => Some("C:\\Users\\player".to_owned()),
        "APPDATA" => Some("C:\\Users\\player\\AppData\\Roaming".to_owned()),
        "OOT_DATA_DIR" => Some("D:\\OOTData".to_owned()),
        _ => None,
    })
    .unwrap();
    assert_eq!(win_vars.data, PathBuf::from("D:\\OOTData"));
    assert!(matches!(
        Vars::from_lookup(AppOs::Windows, None, |k| match k {
            "USERPROFILE" => Some("C:\\Users\\player".to_owned()),
            "APPDATA" => Some("C:\\Users\\player\\AppData\\Roaming".to_owned()),
            _ => None,
        }),
        Err(AppDirsError::MissingEnv("LOCALAPPDATA"))
    ));

    // macOS contained folder uses custom mac_folder.
    let mac_home = PathBuf::from("/Users/player");
    let mac_vars = Vars::from_lookup(AppOs::Macos, None, |k| {
        (k == "HOME").then(|| "/Users/player".to_owned())
    })
    .unwrap();
    let mac_dirs = AppDirs::for_os(AppOs::Macos, &ids, &mac_vars);
    assert_eq!(mac_dirs.data, mac_contained_folder(&mac_home, "OOT-Mac"));
    assert_eq!(mac_dirs.config, mac_contained_folder(&mac_home, "OOT-Mac"));

    // Android always returns FoldersFromApp.
    assert_eq!(
        Vars::from_lookup(AppOs::Android, None, |_| Some("ignored".to_owned())),
        Err(AppDirsError::FoldersFromApp)
    );
}

#[test]
fn settings_store_parsing_round_trip_and_section_safety() {
    assert_eq!(MOST_BYTES, 64 << 20);
    let parsed = parse(
        "bare = 1\r\r\n.dot = leading\n[video]\nfps = 60\n# comment\n; semi\nother.key = keeps_prefix\nfps = 30\n",
    );
    assert!(parsed.contains(&("bare".to_owned(), "1".to_owned())));
    assert!(parsed.contains(&(".dot".to_owned(), "leading".to_owned())));
    assert!(parsed.contains(&("video.fps".to_owned(), "30".to_owned())));
    assert!(parsed.contains(&("other.key".to_owned(), "keeps_prefix".to_owned())));

    let dir = scratch_dir("store");
    let path = dir.join("settings.ini");
    let mut store = SettingsStore::new(path.clone()).with_mappings(vec![Mapping::new(
        "video.fps",
        "OOT_FPS",
        true,
    )]);
    assert_eq!(store.load(), Loaded::Missing);

    // Refuse section-header spoofing and invalid keys/values.
    assert_eq!(
        store.try_set("[spoof]", "1"),
        Err(SettingsKeyError::WouldFormSectionHeader)
    );
    assert_eq!(
        store.try_set("bad=key", "1"),
        Err(SettingsKeyError::InvalidKey)
    );
    assert_eq!(
        store.try_set("bad]key", "1"),
        Err(SettingsKeyError::InvalidKey)
    );
    assert_eq!(
        store.try_set("mid[key", "1"),
        Err(SettingsKeyError::InvalidKey)
    );
    assert_eq!(
        store.try_set("ctrl\x07key", "1"),
        Err(SettingsKeyError::InvalidKey)
    );
    assert_eq!(
        store.try_set("ok", "line1\nline2"),
        Err(SettingsKeyError::InvalidValue)
    );
    assert_eq!(
        store.try_set("ok", "bell\x07val"),
        Err(SettingsKeyError::InvalidValue)
    );

    // Leading-dot and multi-dot keys round-trip without emitting `[]`.
    assert!(store.set(".dot", "alpha"));
    assert!(store.set("a.b.c", "beta"));
    assert!(store.set("video.fps", "60"));
    assert!(store.set("flags.enabled", "true"));
    assert_eq!(store.save(), Ok(SaveOutcome::Written));

    let raw = fs::read_to_string(&path).unwrap();
    assert!(
        !raw.contains("[]"),
        "must never emit empty section header: {raw}"
    );

    let mut reloaded =
        SettingsStore::new(path).with_mappings(vec![Mapping::new("video.fps", "OOT_FPS", true)]);
    assert_eq!(reloaded.load(), Loaded::File);
    assert_eq!(reloaded.get(".dot"), Some("alpha"));
    assert_eq!(reloaded.get("a.b.c"), Some("beta"));
    assert_eq!(reloaded.get_int("video.fps"), Some(60));
    assert_eq!(reloaded.get_int64("video.fps"), Some(60));
    assert_eq!(reloaded.get_float("video.fps"), Some(60.0));
    assert_eq!(reloaded.get_bool("flags.enabled"), Some(true));
    assert!(!reloaded.needs_restart());
    assert!(reloaded.set("video.fps", "30"));
    assert!(reloaded.needs_restart());

    // EnvPlan honors external env precedence and never mutates process env.
    let plan_set = reloaded.env_plan(|_| None);
    assert_eq!(
        plan_set.steps(),
        &[EnvStep::SetDefault {
            name: "OOT_FPS".to_owned(),
            value: "30".to_owned(),
        }]
    );
    let plan_skip = reloaded.env_plan(|k| (k == "OOT_FPS").then(|| "120".to_owned()));
    assert!(plan_skip.steps().is_empty());

    reloaded.mark_env_applied("OOT_FPS");
    assert!(reloaded.is_env_from_config("OOT_FPS"));
    assert!(reloaded.remove("video.fps"));
    let plan_unset = reloaded.env_plan(|_| None);
    assert_eq!(
        plan_unset.steps(),
        &[EnvStep::Unset {
            name: "OOT_FPS".to_owned(),
        }]
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn settings_store_unread_merge_and_tmp_collision_rollback() {
    let dir = scratch_dir("merge");
    let path = dir.join("settings.ini");

    // Directory at settings path -> FileRead::Failed & StillUnreadable.
    fs::create_dir_all(&path).unwrap();
    assert_eq!(read_file(&path), FileRead::Failed);
    let mut store = SettingsStore::new(path.clone());
    assert_eq!(store.load(), Loaded::Unreadable);
    assert!(store.set("new.key", "val"));
    let err = store.save().unwrap_err();
    assert_eq!(err, SaveError::StillUnreadable);
    // M10 check: Display must never embed the scratch directory path.
    assert!(!err.to_string().contains(dir.to_string_lossy().as_ref()));

    // Replace directory with readable file; create directory at `.tmp` to force save error.
    fs::remove_dir_all(&path).unwrap();
    fs::write(&path, "[existing]\nkeep = yes\n").unwrap();
    let tmp_dir = PathBuf::from(format!("{}.tmp", path.display()));
    fs::create_dir_all(&tmp_dir).unwrap();
    let err = store.save().unwrap_err();
    assert!(matches!(err, SaveError::Create(_)));
    assert!(!err.to_string().contains(dir.to_string_lossy().as_ref()));

    // Remove `.tmp` collision; retry must still merge existing keys (unread was rolled back).
    fs::remove_dir_all(&tmp_dir).unwrap();
    assert_eq!(store.save(), Ok(SaveOutcome::MergedFromFile));
    let merged = parse(&fs::read_to_string(&path).unwrap());
    assert!(merged.contains(&("existing.keep".to_owned(), "yes".to_owned())));
    assert!(merged.contains(&("new.key".to_owned(), "val".to_owned())));

    let _ = Path::new("ok");
    let _ = fs::remove_dir_all(&dir);
}
