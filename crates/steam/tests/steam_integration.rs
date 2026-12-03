use oot_steam::{
    artwork_filename, install_artwork, install_artwork_for_kind, upsert_shortcut, ArtworkError,
    ArtworkExtension, ArtworkKind, GameModeLaunchOptions, ShortcutError, ShortcutSpec,
    ShortcutsVdf, UpsertAction, VdfField, VdfValue, MAX_VDF_BYTES,
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};

static INTEGRATION_SEQ: AtomicUsize = AtomicUsize::new(0);

struct TempSteamDir(PathBuf);

impl TempSteamDir {
    fn new() -> Self {
        let seq = INTEGRATION_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "oot-steam-integration-{}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempSteamDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn end_to_end_empty_vdf_upsert_and_grid_artwork_installation() {
    let root = TempSteamDir::new();
    let config_dir = root.0.join("userdata/123456/config");
    let vdf_path = config_dir.join("shortcuts.vdf");
    let grid_dir = config_dir.join("grid");

    let mut spec = ShortcutSpec::for_executable(
        "Ocarina of Time Universal",
        "/opt/oot-universal/bin/oot-launcher",
    );
    spec.launch_options = GameModeLaunchOptions::new()
        .with_env("OOT_GAMEMODE", "1")
        .with_arg("--continue")
        .with_arg("--fullscreen");
    spec.tags = vec![String::from("Handheld"), String::from("Deck")];

    let inserted = upsert_shortcut(&vdf_path, &spec).unwrap();
    assert_eq!(inserted.action, UpsertAction::Inserted);
    assert_eq!(inserted.index, "0");

    let re_registered = upsert_shortcut(&vdf_path, &spec).unwrap();
    assert_eq!(re_registered, UpsertOutcomeEqHelper::unchanged(&inserted));

    let portrait_src = root.0.join("portrait.png");
    let hero_src = root.0.join("hero.jpg");
    fs::write(&portrait_src, b"\x89PNG\r\n\x1a\nportrait-data").unwrap();
    fs::write(&hero_src, b"\xFF\xD8\xFFhero-data").unwrap();

    let portrait_name = artwork_filename(
        inserted.app_id,
        ArtworkKind::Portrait,
        ArtworkExtension::Png,
    )
    .unwrap();
    let installed_portrait =
        install_artwork(&grid_dir, inserted.app_id, &portrait_name, &portrait_src).unwrap();
    let installed_hero = install_artwork_for_kind(
        &grid_dir,
        inserted.app_id,
        ArtworkKind::Hero,
        ArtworkExtension::Jpg,
        &hero_src,
    )
    .unwrap();

    assert_eq!(
        fs::read(installed_portrait).unwrap(),
        b"\x89PNG\r\n\x1a\nportrait-data"
    );
    assert_eq!(fs::read(installed_hero).unwrap(), b"\xFF\xD8\xFFhero-data");
}

#[test]
fn existing_vdf_preserves_unrelated_entries_byte_for_byte_and_rejects_corrupt_inputs() {
    let root = TempSteamDir::new();
    let config_dir = root.0.join("userdata/999/config");
    let vdf_path = config_dir.join("shortcuts.vdf");
    fs::create_dir_all(&config_dir).unwrap();

    // Build an existing shortcuts.vdf with an unrelated entry containing
    // mixed-type fields and Steam-specific metadata.
    let existing = ShortcutsVdf {
        entries: vec![oot_steam::ShortcutEntry {
            index: String::from("0"),
            fields: vec![
                VdfField {
                    key: String::from("appid"),
                    value: VdfValue::Int32(0x8000_ABCD),
                },
                VdfField {
                    key: String::from("AppName"),
                    value: VdfValue::String(String::from("Existing Indie Game")),
                },
                VdfField {
                    key: String::from("Exe"),
                    value: VdfValue::String(String::from("\"/opt/games/indie\"")),
                },
                VdfField {
                    key: String::from("CustomFlag64"),
                    value: VdfValue::Int64([0x11, 0x22, 0x33, 0x44, 0, 0, 0, 0]),
                },
                VdfField {
                    key: String::from("tags"),
                    value: VdfValue::Map(vec![VdfField {
                        key: String::from("0"),
                        value: VdfValue::String(String::from("Favorites")),
                    }]),
                },
            ],
        }],
    };
    let existing_bytes = existing.to_bytes().unwrap();
    fs::write(&vdf_path, &existing_bytes).unwrap();

    let spec = ShortcutSpec::for_executable("OOT Universal", "/opt/oot/oot-launcher");
    let outcome = upsert_shortcut(&vdf_path, &spec).unwrap();
    assert_eq!(outcome.action, UpsertAction::Inserted);
    assert_eq!(outcome.index, "1");

    let reloaded = ShortcutsVdf::read_file(&vdf_path).unwrap();
    assert_eq!(reloaded.entries.len(), 2);
    assert_eq!(reloaded.entries[0], existing.entries[0]);

    // Corrupting the file prevents upsert from clobbering it.
    let corrupt_path = config_dir.join("corrupt.vdf");
    fs::write(
        &corrupt_path,
        b"\x00shortcuts\x00\x000\x00\x01AppName\x00broken",
    )
    .unwrap();
    assert!(matches!(
        upsert_shortcut(&corrupt_path, &spec),
        Err(ShortcutError::UnexpectedEof(_))
    ));

    // Oversized shortcuts.vdf on disk is rejected cleanly without reading unbounded bytes.
    let oversized_path = config_dir.join("oversized.vdf");
    let f = fs::File::create(&oversized_path).unwrap();
    f.set_len((MAX_VDF_BYTES + 1) as u64).unwrap();
    assert!(matches!(
        ShortcutsVdf::read_file(&oversized_path),
        Err(ShortcutError::TooLarge { .. })
    ));
}

#[test]
fn artwork_traversal_and_unrelated_grid_preservation() {
    let root = TempSteamDir::new();
    let grid_dir = root.0.join("grid");
    fs::create_dir_all(&grid_dir).unwrap();

    let keep = grid_dir.join("2147483649p.png");
    fs::write(&keep, b"keep-other-game").unwrap();

    let src = root.0.join("art.png");
    fs::write(&src, b"\x89PNG\r\n\x1a\nvalid").unwrap();

    let app_id = 0x8000_4242;
    let valid_name = artwork_filename(app_id, ArtworkKind::Grid, ArtworkExtension::Png).unwrap();
    assert!(matches!(
        install_artwork(&grid_dir, app_id, "../escape.png", &src),
        Err(ArtworkError::PathTraversal(_))
    ));
    assert!(matches!(
        install_artwork(&grid_dir, app_id, &format!("sub/{valid_name}"), &src),
        Err(ArtworkError::PathTraversal(_))
    ));
    assert!(matches!(
        install_artwork(&grid_dir, app_id, &format!("{app_id}.svg"), &src),
        Err(ArtworkError::DisallowedExtension(_))
    ));
    assert!(matches!(
        install_artwork(&grid_dir, app_id, &valid_name, root.0.join("../art.png")),
        Err(ArtworkError::PathTraversal(_))
    ));
    assert_eq!(fs::read(&keep).unwrap(), b"keep-other-game");
}

struct UpsertOutcomeEqHelper;

impl UpsertOutcomeEqHelper {
    fn unchanged(previous: &oot_steam::UpsertOutcome) -> oot_steam::UpsertOutcome {
        oot_steam::UpsertOutcome {
            app_id: previous.app_id,
            game_id: previous.game_id,
            index: previous.index.clone(),
            action: UpsertAction::Unchanged,
        }
    }
}
