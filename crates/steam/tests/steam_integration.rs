use oot_steam::{
    artwork_filename, enumerate_userdata, install_artwork, install_artwork_for_kind,
    install_artwork_set, install_authored_artwork_set, locate_steam_root, parse_loginusers,
    read_loginusers, upsert_shortcut, ArtworkError, ArtworkExtension, ArtworkKind, ArtworkSet,
    GameModeLaunchOptions, LocateError, ShortcutError, ShortcutSpec, ShortcutsVdf,
    SteamLocateInput, UpsertAction, VdfField, VdfValue, AUTHORED_HICOLOR_ICONS,
    MAX_LOGINUSERS_BYTES, MAX_VDF_BYTES,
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
            backup: None,
            sync_failed: false,
        }
    }
}

fn make_root(base: &std::path::Path, ids: &[&str]) {
    for id in ids {
        fs::create_dir_all(base.join("userdata").join(id).join("config")).unwrap();
    }
    fs::create_dir_all(base.join("userdata")).unwrap();
}

#[test]
fn locate_prefers_override_then_dot_steam_then_local_share() {
    let tmp = TempSteamDir::new();
    let home = tmp.0.join("home");
    let local = home.join(".local/share/Steam");
    let dot = home.join(".steam/steam");
    let over = tmp.0.join("custom");
    make_root(&local, &["1"]);
    let input = SteamLocateInput::new(Some(home.clone()), None);
    assert_eq!(locate_steam_root(&input).unwrap().root, local);
    make_root(&dot, &["1"]);
    assert_eq!(locate_steam_root(&input).unwrap().root, dot);
    make_root(&over, &["1"]);
    let input = SteamLocateInput::new(Some(home), Some(over.clone()));
    assert_eq!(locate_steam_root(&input).unwrap().root, over);
}

#[test]
fn locate_reports_not_found_and_bad_override() {
    let tmp = TempSteamDir::new();
    let input = SteamLocateInput::new(Some(tmp.0.join("home")), None);
    assert!(matches!(
        locate_steam_root(&input),
        Err(LocateError::NotFound)
    ));
    let input = SteamLocateInput::new(None, Some(tmp.0.join("missing")));
    assert!(matches!(
        locate_steam_root(&input),
        Err(LocateError::InvalidRoot(_))
    ));
}

#[test]
fn locate_refuses_flatpak_steam() {
    let tmp = TempSteamDir::new();
    let home = tmp.0.join("home");
    make_root(
        &home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        &["7"],
    );
    let input = SteamLocateInput::new(Some(home.clone()), None);
    assert!(matches!(
        locate_steam_root(&input),
        Err(LocateError::FlatpakSteam(_))
    ));
    // An explicit override pointing inside the Flatpak tree is refused too.
    let flat = home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam");
    let input = SteamLocateInput::new(None, Some(flat));
    assert!(matches!(
        locate_steam_root(&input),
        Err(LocateError::FlatpakSteam(_))
    ));
}

#[cfg(unix)]
#[test]
fn locate_refuses_dot_steam_symlink_into_flatpak() {
    let tmp = TempSteamDir::new();
    let home = tmp.0.join("home");
    let flat = home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam");
    make_root(&flat, &["7"]);
    fs::create_dir_all(home.join(".steam")).unwrap();
    std::os::unix::fs::symlink(&flat, home.join(".steam/steam")).unwrap();
    let input = SteamLocateInput::new(Some(home), None);
    assert!(matches!(
        locate_steam_root(&input),
        Err(LocateError::FlatpakSteam(_))
    ));
}

#[test]
fn userdata_enumerates_numeric_ids_excluding_zero() {
    let tmp = TempSteamDir::new();
    make_root(&tmp.0, &["0", "42", "7", "abc", "12x", "-5"]);
    fs::write(tmp.0.join("userdata/99"), b"file").unwrap();
    fs::create_dir_all(tmp.0.join("userdata/55")).unwrap(); // no config dir
    let users = enumerate_userdata(&tmp.0).unwrap();
    let ids: Vec<u32> = users.iter().map(|u| u.id).collect();
    assert_eq!(ids, vec![7, 42]);
    assert_eq!(users[0].config_dir, tmp.0.join("userdata/7/config"));
}

#[cfg(unix)]
#[test]
fn userdata_skips_symlinked_entries_and_config() {
    let tmp = TempSteamDir::new();
    make_root(&tmp.0, &["10"]);
    let outside = tmp.0.join("outside");
    fs::create_dir_all(outside.join("config")).unwrap();
    std::os::unix::fs::symlink(&outside, tmp.0.join("userdata/11")).unwrap();
    fs::create_dir_all(tmp.0.join("userdata/12")).unwrap();
    std::os::unix::fs::symlink(outside.join("config"), tmp.0.join("userdata/12/config")).unwrap();
    let ids: Vec<u32> = enumerate_userdata(&tmp.0)
        .unwrap()
        .iter()
        .map(|u| u.id)
        .collect();
    assert_eq!(ids, vec![10]);
}

const LOGINUSERS: &str = r#""users"
{
    "76561197960265729"
    {
        "AccountName"    "alice"
        "PersonaName"    "Alice P"
        "MostRecent"     "0"
    }
    "76561197960265800"
    {
        "AccountName"    "bob"
        "PersonaName"    "Bob"
        "MostRecent"     "1"
    }
}
"#;

#[test]
fn loginusers_parses_accounts_and_most_recent() {
    let users = parse_loginusers(LOGINUSERS.as_bytes()).unwrap();
    assert_eq!(users.len(), 2);
    assert_eq!(users[0].account_id, 1);
    assert_eq!(users[0].account_name, "alice");
    assert!(!users[0].most_recent);
    assert_eq!(users[1].account_id, 72);
    assert_eq!(users[1].persona_name, "Bob");
    assert!(users[1].most_recent);
}

#[test]
fn loginusers_is_bounded_and_rejects_garbage() {
    let big = vec![b' '; MAX_LOGINUSERS_BYTES + 1];
    assert!(parse_loginusers(&big).is_err());
    assert!(parse_loginusers(b"\"users\" { \"1\" ").is_err());
    assert!(parse_loginusers(b"\"users\" { \"notnum\" { } }")
        .unwrap()
        .is_empty());
    assert!(parse_loginusers(&[0xff, 0xfe]).is_err());
}

#[test]
fn read_loginusers_absent_file_is_none() {
    let tmp = TempSteamDir::new();
    fs::create_dir_all(tmp.0.join("config")).unwrap();
    assert_eq!(read_loginusers(&tmp.0).unwrap(), None);
}

#[test]
fn read_loginusers_reads_present_file() {
    let tmp = TempSteamDir::new();
    fs::create_dir_all(tmp.0.join("config")).unwrap();
    fs::write(tmp.0.join("config/loginusers.vdf"), LOGINUSERS).unwrap();
    let users = read_loginusers(&tmp.0).unwrap().unwrap();
    assert_eq!(users.len(), 2);
    assert_eq!(users[1].account_name, "bob");
}

#[test]
fn read_loginusers_enforces_size_cap_on_the_file_read() {
    let tmp = TempSteamDir::new();
    fs::create_dir_all(tmp.0.join("config")).unwrap();
    let path = tmp.0.join("config/loginusers.vdf");
    // Valid document padded with trailing whitespace: exactly at the cap parses,
    // one byte over must be refused rather than truncated and accepted.
    let mut doc = LOGINUSERS.as_bytes().to_vec();
    doc.resize(MAX_LOGINUSERS_BYTES, b' ');
    fs::write(&path, &doc).unwrap();
    assert_eq!(read_loginusers(&tmp.0).unwrap().unwrap().len(), 2);
    doc.resize(MAX_LOGINUSERS_BYTES + 1, b' ');
    fs::write(&path, &doc).unwrap();
    assert!(read_loginusers(&tmp.0).is_err());
    doc.resize(MAX_LOGINUSERS_BYTES * 4, b' ');
    fs::write(&path, &doc).unwrap();
    assert!(read_loginusers(&tmp.0).is_err());
}

#[test]
#[cfg(unix)]
fn read_loginusers_refuses_symlinked_file() {
    let tmp = TempSteamDir::new();
    fs::create_dir_all(tmp.0.join("config")).unwrap();
    let real = tmp.0.join("real.vdf");
    fs::write(&real, LOGINUSERS).unwrap();
    std::os::unix::fs::symlink(&real, tmp.0.join("config/loginusers.vdf")).unwrap();
    assert!(read_loginusers(&tmp.0).is_err());
}

#[test]
fn read_loginusers_refuses_directory_in_place_of_file() {
    let tmp = TempSteamDir::new();
    fs::create_dir_all(tmp.0.join("config/loginusers.vdf")).unwrap();
    assert!(read_loginusers(&tmp.0).is_err());
}

/// Reads width and height from the IHDR chunk of a PNG.
fn png_size(bytes: &[u8]) -> (u32, u32) {
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    assert_eq!(&bytes[12..16], b"IHDR");
    let word = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
    (word(16), word(20))
}

#[test]
fn authored_set_installs_all_five_slots_at_steam_sizes() {
    let root = TempSteamDir::new();
    let grid_dir = root.0.join("userdata/1/config/grid");
    let app_id = 0x8000_0042;

    let written = install_authored_artwork_set(&grid_dir, app_id).unwrap();
    assert_eq!(written.len(), 5);

    let expect = [
        (ArtworkKind::Grid, (920, 430)),
        (ArtworkKind::Portrait, (600, 900)),
        (ArtworkKind::Hero, (1920, 620)),
        (ArtworkKind::Logo, (640, 360)),
        (ArtworkKind::Icon, (256, 256)),
    ];
    for (kind, size) in expect {
        let name = artwork_filename(app_id, kind, ArtworkExtension::Png).unwrap();
        let bytes = fs::read(grid_dir.join(&name)).unwrap();
        assert_eq!(png_size(&bytes), size, "{name}");
    }
}

#[test]
fn authored_hicolor_icons_are_square_pngs_of_the_stated_size() {
    let sizes: Vec<u32> = AUTHORED_HICOLOR_ICONS.iter().map(|(n, _)| *n).collect();
    assert_eq!(sizes, [48, 128, 256]);
    for (size, bytes) in AUTHORED_HICOLOR_ICONS {
        assert_eq!(png_size(bytes), (size, size));
    }
}

#[test]
fn set_install_rejects_a_bad_signature_before_writing_anything() {
    let root = TempSteamDir::new();
    let grid_dir = root.0.join("grid");
    let app_id = 0x8000_0042;
    let good = root.0.join("good.png");
    fs::write(&good, b"\x89PNG\r\n\x1a\nok").unwrap();
    let fake = root.0.join("fake.png");
    fs::write(&fake, b"GIF89a not a png at all").unwrap();

    let set = ArtworkSet {
        grid: good.clone(),
        portrait: good.clone(),
        hero: fake,
        logo: good.clone(),
        icon: good,
    };
    assert!(matches!(
        install_artwork_set(&grid_dir, app_id, &set),
        Err(ArtworkError::InvalidImage(_))
    ));
    assert!(!grid_dir.exists() || fs::read_dir(&grid_dir).unwrap().next().is_none());
}

#[test]
fn single_install_checks_magic_against_the_extension() {
    let root = TempSteamDir::new();
    let grid_dir = root.0.join("grid");
    let app_id = 0x8000_0042;
    let name = artwork_filename(app_id, ArtworkKind::Grid, ArtworkExtension::Png).unwrap();

    for (label, bytes) in [
        ("jpeg bytes in .png", &b"\xFF\xD8\xFFjfif"[..]),
        ("truncated png signature", &b"\x89PNG\r\n"[..]),
        ("text", &b"hello world, not an image"[..]),
    ] {
        let src = root.0.join("src.png");
        fs::write(&src, bytes).unwrap();
        assert!(
            matches!(
                install_artwork(&grid_dir, app_id, &name, &src),
                Err(ArtworkError::InvalidImage(_))
            ),
            "{label}"
        );
        assert!(!grid_dir.join(&name).exists(), "{label}");
    }

    let jpg_name = artwork_filename(app_id, ArtworkKind::Hero, ArtworkExtension::Jpg).unwrap();
    let src = root.0.join("src.jpg");
    fs::write(&src, b"\x89PNG\r\n\x1a\npng in jpg").unwrap();
    assert!(matches!(
        install_artwork(&grid_dir, app_id, &jpg_name, &src),
        Err(ArtworkError::InvalidImage(_))
    ));
    fs::write(&src, b"\xFF\xD8\xFFreal-looking").unwrap();
    install_artwork(&grid_dir, app_id, &jpg_name, &src).unwrap();
}

#[test]
fn set_install_from_files_keeps_each_source_extension() {
    let root = TempSteamDir::new();
    let grid_dir = root.0.join("grid");
    let app_id = 0x8000_0042;
    let png = root.0.join("a.png");
    fs::write(&png, b"\x89PNG\r\n\x1a\nbody").unwrap();
    let jpg = root.0.join("b.jpg");
    fs::write(&jpg, b"\xFF\xD8\xFFbody").unwrap();

    let set = ArtworkSet {
        grid: png.clone(),
        portrait: png.clone(),
        hero: jpg,
        logo: png.clone(),
        icon: png,
    };
    let written = install_artwork_set(&grid_dir, app_id, &set).unwrap();
    let names: Vec<String> = written
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        names,
        [
            "2147483714.png",
            "2147483714p.png",
            "2147483714_hero.jpg",
            "2147483714_logo.png",
            "2147483714_icon.png"
        ]
    );
}
