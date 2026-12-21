// SPDX-License-Identifier: GPL-3.0-only
//! External-crate integration tests for Wave 25 Neon modules:
//! `cli_scanner` (`#457`) and `game_root` (`#458`).

use std::fmt;
use std::path::{Path, PathBuf};

use oot_platform_support::cli_scanner::{
    escape_json_str, fail, json_error_line, scan, Accepts, Coded, ScanError, EXIT_FAILED, EXIT_OK,
    EXIT_USAGE,
};
use oot_platform_support::game_root::{
    android_game_root, choose_game_root, macos_contained_folder, packed_game, packed_game_folder,
    valid_mac_folder_name, GameRootOs,
};

struct ExternalOptions {
    json: bool,
}

oot_platform_support::oot_cli_common!(ExternalOptions);

struct SyntheticError {
    code: String,
    message: String,
}

impl fmt::Display for SyntheticError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.message)
    }
}

impl Coded for SyntheticError {
    fn code(&self) -> &str {
        &self.code
    }
}

const ALL_KNOWN: &[&str] = &[
    "--out",
    "--profile",
    "--verbose",
    "--other-only",
    "-o",
    "-v",
    "-q",
];

const RUN_ACCEPTS: Accepts<'static> = Accepts {
    values: &["--out", "--profile", "-o"],
    bools: &["--verbose", "-v", "-q"],
    action: true,
    extra: 2,
    known: ALL_KNOWN,
};

fn vec_args(words: &[&str]) -> Vec<String> {
    words.iter().map(|s| (*s).to_owned()).collect()
}

#[test]
fn cli_scanner_exit_codes_and_options_matrix() {
    assert_eq!(EXIT_OK, 0);
    assert_eq!(EXIT_FAILED, 1);
    assert_eq!(EXIT_USAGE, 2);

    let raw = scan(
        "run",
        &vec_args(&[
            "-vq",
            "launch",
            "-oout.bin",
            "--profile=",
            "--out",
            "final=val",
            "--json",
            "--version",
            "-h",
            "-",
            "--",
            "--other-only",
        ]),
        &RUN_ACCEPTS,
    )
    .expect("valid command line");

    assert!(raw.json && raw.version && raw.help);
    assert!(raw.has("-v") && raw.has("-q"));
    assert_eq!(raw.action.as_deref(), Some("launch"));
    assert_eq!(raw.value("-o").as_deref(), Some("out.bin"));
    assert_eq!(raw.value("--profile").as_deref(), Some(""));
    assert_eq!(raw.value("--out").as_deref(), Some("final=val"));
    assert_eq!(raw.positionals, vec!["-", "--other-only"]);

    // Inline value on bool flags yields NotTaken.
    for bad in ["--json=1", "--help=yes", "--version=0", "--verbose=true"] {
        let err = scan("run", &vec_args(&[bad]), &RUN_ACCEPTS).unwrap_err();
        assert!(
            matches!(err, ScanError::NotTaken { ref command, .. } if command == "run"),
            "expected NotTaken for {bad}, got {err:?}"
        );
    }

    // Known flag belonging to another command yields NotTaken.
    assert_eq!(
        scan("run", &vec_args(&["--other-only"]), &RUN_ACCEPTS).unwrap_err(),
        ScanError::NotTaken {
            command: "run".to_owned(),
            flag: "--other-only".to_owned(),
        }
    );

    // Value flag missing its argument yields NeedsValue.
    assert_eq!(
        scan("run", &vec_args(&["--out"]), &RUN_ACCEPTS).unwrap_err(),
        ScanError::NeedsValue("--out".to_owned())
    );
    assert_eq!(
        scan("run", &vec_args(&["-vo"]), &RUN_ACCEPTS).unwrap_err(),
        ScanError::NeedsValue("-o".to_owned())
    );

    // Unknown flag yields Unknown.
    assert_eq!(
        scan("run", &vec_args(&["--bogus"]), &RUN_ACCEPTS).unwrap_err(),
        ScanError::Unknown("--bogus".to_owned())
    );
}

#[test]
fn cli_scanner_macro_and_pure_std_json_escaping() {
    // Verify all control bytes 0x00..=0x1f plus quotes, backslashes, and UTF-8.
    let mut input = String::from("\"\\");
    for b in 0u8..=0x1fu8 {
        input.push(b as char);
    }
    input.push_str("héllo-🎮");

    let escaped = escape_json_str(&input);
    assert!(escaped.starts_with("\\\"\\\\"));
    assert!(escaped.contains("\\b"));
    assert!(escaped.contains("\\f"));
    assert!(escaped.contains("\\n"));
    assert!(escaped.contains("\\r"));
    assert!(escaped.contains("\\t"));
    assert!(escaped.contains("\\u0000"));
    assert!(escaped.contains("\\u001f"));
    assert!(escaped.ends_with("héllo-🎮"));
    // No unescaped ASCII control characters may remain.
    assert!(!escaped.bytes().any(|b| b <= 0x1f));

    let err = SyntheticError {
        code: "bad\"code\n\t\\x".to_owned(),
        message: "human readable failure".to_owned(),
    };

    let json_opts = ExternalOptions { json: true };
    let mut out = Vec::new();
    let mut stderr = Vec::new();
    let exit = fail(&json_opts, &mut out, &mut stderr, &err, EXIT_FAILED);
    assert_eq!(exit, EXIT_FAILED);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        format!("{}\n", json_error_line(&err.code))
    );
    assert!(stderr.is_empty());

    let plain_opts = ExternalOptions { json: false };
    let mut out = Vec::new();
    let mut stderr = Vec::new();
    let exit = fail(&plain_opts, &mut out, &mut stderr, &err, EXIT_FAILED);
    assert_eq!(exit, EXIT_FAILED);
    assert!(out.is_empty());
    assert_eq!(
        String::from_utf8(stderr).unwrap(),
        "human readable failure\n"
    );
}

#[test]
fn game_root_covers_all_four_platforms_and_edge_cases() {
    // Explicit env override always wins on every platform helper.
    assert_eq!(
        android_game_root(Some("custom/game"), "files", "game_marker.bin", |_| false),
        Some("custom/game".to_owned())
    );
    assert_eq!(
        android_game_root(Some(""), "app/files", "game_marker.bin", |p| {
            p == "app/files/game/game_marker.bin"
        }),
        Some("app/files/game".to_owned())
    );
    // Missing marker or empty base must return None (never fall back to data root).
    assert_eq!(
        android_game_root(None, "app/files/", "game_marker.bin", |_| false),
        None
    );
    assert_eq!(android_game_root(None, "app/files", "", |_| true), None);
    assert_eq!(
        android_game_root(None, "", "game_marker.bin", |_| true),
        None
    );

    // Mac bundle folder validation and containment checks.
    assert!(valid_mac_folder_name("game"));
    assert!(valid_mac_folder_name("OOT-Universal_1.0"));
    for invalid in [
        "",
        ".",
        "..",
        "a/b",
        "a\\b",
        "vol:name",
        "nul\0byte",
        "tab\there",
    ] {
        assert!(!valid_mac_folder_name(invalid), "should reject {invalid:?}");
    }

    let app_exe = Path::new("OOT-Universal.app/Contents/MacOS/oot-universal");
    assert_eq!(
        macos_contained_folder(app_exe, "game"),
        Some(PathBuf::from("OOT-Universal.app/Contents/Resources/game"))
    );
    assert_eq!(macos_contained_folder(app_exe, ".."), None);
    assert_eq!(
        macos_contained_folder(Path::new("OOT-Universal.app/bin/oot-universal"), "game"),
        None
    );
    assert_eq!(
        macos_contained_folder(
            Path::new("OOT-Universal/Contents/MacOS/oot-universal"),
            "game"
        ),
        None
    );

    // Packed game folder rules across the 4-platform 1.0 scope.
    assert_eq!(
        packed_game_folder(GameRootOs::Mac, app_exe),
        Some(PathBuf::from("OOT-Universal.app/Contents/Resources/game"))
    );
    let desktop_exe = Path::new("pkg/oot-universal");
    assert_eq!(
        packed_game_folder(GameRootOs::Linux, desktop_exe),
        Some(PathBuf::from("pkg/game"))
    );
    assert_eq!(
        packed_game_folder(GameRootOs::Windows, desktop_exe),
        Some(PathBuf::from("pkg/game"))
    );
    assert_eq!(packed_game_folder(GameRootOs::Android, desktop_exe), None);
    assert_eq!(
        packed_game(GameRootOs::Windows, desktop_exe, "game_marker.bin", |p| {
            p == Path::new("pkg/game/game_marker.bin")
        }),
        Some(PathBuf::from("pkg/game"))
    );
    assert_eq!(
        packed_game(GameRootOs::Linux, desktop_exe, "game_marker.bin", |_| false),
        None
    );

    // choose_game_root precedence.
    assert_eq!(
        choose_game_root(
            Some("override/game"),
            true,
            "OOT.app/Contents/Resources",
            "game_marker.bin",
            |_| true,
            "data_root",
            &["cand/game"]
        ),
        "override/game"
    );
    assert_eq!(
        choose_game_root(
            None,
            true,
            "OOT.app/Contents/Resources/",
            "game_marker.bin",
            |p| p == "OOT.app/Contents/Resources/game/game_marker.bin",
            "data_root",
            &["cand/game"]
        ),
        "OOT.app/Contents/Resources/game"
    );
    assert_eq!(
        choose_game_root(
            None,
            true,
            "OOT.app/Contents/Resources",
            "game_marker.bin",
            |p| p == "cand/game/game_marker.bin",
            "data_root",
            &["", "cand/game"]
        ),
        "cand/game"
    );
    assert_eq!(
        choose_game_root(
            None,
            false,
            "OOT.app/Contents/Resources",
            "game_marker.bin",
            |_| true,
            "data_root",
            &["cand/game"]
        ),
        "data_root"
    );
}
