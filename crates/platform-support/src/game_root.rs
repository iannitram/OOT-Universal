// SPDX-License-Identifier: MIT
//! Cross-platform game-root selection helpers (4-platform 1.0 scope).
//!
//! Adapted from `iannitram/universal-libs` commit
//! `58d6295c645ed35c263ff12659e37634fe58eccb` (MIT; lineage
//! `iannitram/ACNH-Universal` `runtime/src/game_root.h`,
//! `tests/game_root_test.cpp`, and `crates/core/src/{platform,player_env}.rs`
//! @ `b7cc8f74405e32454a227ebd36d80239091b688a`).
//!
//! Scope (`M17`): [`GameRootOs`] covers only the four 1.0 target platforms
//! (`Linux`, `Windows`, `Mac`, `Android`). [`GameRootOs::current`] returns
//! `None` on any other target so cross-compilation checks stay warning-free.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::path::{Path, PathBuf};

/// Supported 1.0 target operating systems for game-root resolution (`M17`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GameRootOs {
    /// Linux desktop and SteamOS.
    Linux,
    /// Windows desktop and handhelds.
    Windows,
    /// macOS (Apple silicon).
    Mac,
    /// Android handhelds and foldables.
    Android,
}

impl GameRootOs {
    /// Returns the active [`GameRootOs`] for the compiled target, or `None` on
    /// targets outside the 4-platform 1.0 scope.
    pub fn current() -> Option<Self> {
        if cfg!(target_os = "linux") {
            Some(Self::Linux)
        } else if cfg!(target_os = "windows") {
            Some(Self::Windows)
        } else if cfg!(target_os = "macos") {
            Some(Self::Mac)
        } else if cfg!(target_os = "android") {
            Some(Self::Android)
        } else {
            None
        }
    }
}

/// Joins `dir` and `rel` with a single `/` separator.
fn join_slash(dir: &str, rel: &str) -> String {
    format!("{}/{rel}", dir.trim_end_matches('/'))
}

/// Resolves the game root strictly inside an Android app-private files directory.
///
/// Precedence:
/// 1. `env_value` when set and non-empty.
/// 2. `<files_dir>/game` when both `files_dir` and `marker` are non-empty and
///    `is_file` confirms `<files_dir>/game/<marker>` exists.
/// 3. `None` — never falls back to the raw app data root or shared storage.
pub fn android_game_root(
    env_value: Option<&str>,
    files_dir: &str,
    marker: &str,
    is_file: impl Fn(&str) -> bool,
) -> Option<String> {
    if let Some(env) = env_value.filter(|value| !value.is_empty()) {
        return Some(env.to_owned());
    }
    if files_dir.is_empty() || marker.is_empty() {
        return None;
    }
    let game = format!("{}/game", files_dir.trim_end_matches('/'));
    is_file(&format!("{game}/{marker}")).then_some(game)
}

/// Validates a single plain macOS bundle folder name.
///
/// Rejects empty strings, `"."`, `".."`, path/volume separators (`/`, `\`, `:`),
/// NUL bytes, and ASCII/Unicode control characters.
pub fn valid_mac_folder_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':', '\0'])
        && !name.chars().any(char::is_control)
}

/// Resolves `<App.app>/Contents/Resources/<mac_folder>` from an executable
/// located at `<App.app>/Contents/MacOS/<exe>`.
///
/// Returns `None` if `mac_folder` fails [`valid_mac_folder_name`] or `exe` does
/// not sit inside a valid `<App.app>/Contents/MacOS/` hierarchy.
pub fn macos_contained_folder(exe: &Path, mac_folder: &str) -> Option<PathBuf> {
    if !valid_mac_folder_name(mac_folder) {
        return None;
    }
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    if macos.file_name()? != "MacOS"
        || contents.file_name()? != "Contents"
        || app.extension()? != "app"
    {
        return None;
    }
    Some(contents.join("Resources").join(mac_folder))
}

/// Returns the expected packed game folder adjacent to `launcher` for `os`.
///
/// - [`GameRootOs::Mac`]: `<App.app>/Contents/Resources/game` (given `<App.app>/Contents/MacOS/<launcher>`).
/// - [`GameRootOs::Linux`] / [`GameRootOs::Windows`]: `<launcher_dir>/game`.
/// - [`GameRootOs::Android`]: `None` (Android uses [`android_game_root`]).
pub fn packed_game_folder(os: GameRootOs, launcher: &Path) -> Option<PathBuf> {
    match os {
        GameRootOs::Mac => Some(launcher.parent()?.parent()?.join("Resources").join("game")),
        GameRootOs::Linux | GameRootOs::Windows => Some(launcher.parent()?.join("game")),
        GameRootOs::Android => None,
    }
}

/// Returns [`packed_game_folder`] only if `is_file` reports `<folder>/<marker>` exists.
pub fn packed_game(
    os: GameRootOs,
    launcher: &Path,
    marker: &str,
    is_file: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    packed_game_folder(os, launcher).filter(|game| is_file(&game.join(marker)))
}

/// Selects the active game root for macOS and desktop platforms.
///
/// Precedence:
/// 1. `env_value` when set and non-empty.
/// 2. On `mac` (`true` for macOS in 1.0 scope), `<base>/game` when it contains `marker`.
/// 3. On `mac`, the first non-empty entry of `candidates` that contains `marker`.
/// 4. `data_root`.
pub fn choose_game_root(
    env_value: Option<&str>,
    mac: bool,
    base: &str,
    marker: &str,
    is_file: impl Fn(&str) -> bool,
    data_root: &str,
    candidates: &[&str],
) -> String {
    if let Some(env) = env_value.filter(|value| !value.is_empty()) {
        return env.to_owned();
    }
    if mac {
        let bundled = (!base.is_empty()).then(|| join_slash(base, "game"));
        let found = bundled
            .iter()
            .map(String::as_str)
            .chain(candidates.iter().copied().filter(|c| !c.is_empty()))
            .find(|game| is_file(&join_slash(game, marker)));
        if let Some(game) = found {
            return game.to_owned();
        }
    }
    data_root.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_root_never_falls_back_to_data_root() {
        let files = "app_private/files";
        assert_eq!(
            android_game_root(None, files, "game_marker.bin", |p| p
                == "app_private/files/game/game_marker.bin"),
            Some("app_private/files/game".to_owned())
        );
        assert_eq!(
            android_game_root(None, files, "game_marker.bin", |_| false),
            None
        );
        assert_eq!(
            android_game_root(None, "", "game_marker.bin", |_| true),
            None
        );
    }

    #[test]
    fn valid_mac_folder_rejects_traversal_and_controls() {
        assert!(valid_mac_folder_name("OOT-Universal"));
        for bad in ["", ".", "..", "a/b", "a\\b", "a:b", "a\0b", "a\nb"] {
            assert!(!valid_mac_folder_name(bad), "expected reject for {bad:?}");
        }
    }

    #[test]
    fn macos_contained_folder_checks_bundle_layout() {
        let exe = Path::new("Game.app/Contents/MacOS/oot-launcher");
        assert_eq!(
            macos_contained_folder(exe, "game"),
            Some(PathBuf::from("Game.app/Contents/Resources/game"))
        );
        assert_eq!(macos_contained_folder(exe, "../escape"), None);
        assert_eq!(
            macos_contained_folder(Path::new("bin/oot-launcher"), "game"),
            None
        );
    }

    #[test]
    fn packed_folder_and_choose_game_root_match_scope() {
        let mac_exe = Path::new("Game.app/Contents/MacOS/oot-launcher");
        assert_eq!(
            packed_game_folder(GameRootOs::Mac, mac_exe),
            Some(PathBuf::from("Game.app/Contents/Resources/game"))
        );
        let linux_exe = Path::new("dist/oot-launcher");
        assert_eq!(
            packed_game_folder(GameRootOs::Linux, linux_exe),
            Some(PathBuf::from("dist/game"))
        );
        assert_eq!(
            packed_game_folder(GameRootOs::Windows, linux_exe),
            Some(PathBuf::from("dist/game"))
        );
        assert_eq!(packed_game_folder(GameRootOs::Android, linux_exe), None);
        assert_eq!(
            packed_game(GameRootOs::Linux, linux_exe, "manifest.json", |p| {
                p == Path::new("dist/game/manifest.json")
            }),
            Some(PathBuf::from("dist/game"))
        );

        let chosen = choose_game_root(
            None,
            true,
            "Game.app/Contents/Resources",
            "manifest.json",
            |p| p == "alt/game/manifest.json",
            "user_data",
            &["", "alt/game"],
        );
        assert_eq!(chosen, "alt/game");
    }
}
