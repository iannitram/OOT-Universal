//! Entrypoint for `oot-launcher` (`bin/oot-universal`), supporting graphical delegation
//! to sibling `oot-launcher-ui` on desktop/SteamOS sessions and headless CLI fallback (E5).

#[cfg(unix)]
use std::ffi::OsStr;
use std::io::{self, Read};
#[cfg(unix)]
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use oot_contracts::continue_session::State as SessionState;
use oot_contracts::setup_progress::SetupState;
#[cfg(unix)]
use oot_launcher::headless::HeadlessConfig;
use oot_launcher::headless::{
    parse_args, parse_nav_script, render_legacy_import_summary, render_state, render_steam_summary,
    resolve_env_defaults, run_headless, HeadlessError,
};

/// Upper bound on scripted `Nav` input read from `--stdin` (1 MiB).
const MAX_STDIN_BYTES: u64 = 1024 * 1024;

/// Sibling Slint GUI binary filename installed alongside `oot-universal`.
// TODO(remaining: M15 / M16): GUI delegation below is currently `#[cfg(unix)]` and checks
// `WAYLAND_DISPLAY` / `DISPLAY` (X11/Wayland). Extend delegation for:
// 1. Windows (`M15`): spawn sibling `oot-launcher-ui.exe` in non-headless mode with
//    symlink/reparse-point checks on both parent dir and sibling binary.
// 2. macOS (`M16`): detect Aqua graphical sessions when `DISPLAY` is unset (e.g. `.app`
//    bundle / WindowServer session) before falling back to headless mode.
#[cfg(unix)]
const SIBLING_UI_BIN_NAME: &str = "oot-launcher-ui";

/// Runs the launcher CLI (or `exec`-delegates to sibling `oot-launcher-ui`) and maps usage vs runtime failures to exit codes `2` and `1`.
fn main() -> ExitCode {
    match run() {
        Ok(clean) => {
            if clean {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Err(HeadlessError::Usage(msg)) => {
            eprintln!("{msg}");
            ExitCode::from(2)
        }
        Err(err) => {
            eprintln!("oot-launcher error: {err}");
            ExitCode::from(1)
        }
    }
}

/// Reads a UTF-8 [`Nav`](oot_launcher::Nav) script from `reader`, failing closed above `max_bytes`.
fn read_bounded_script<R: Read>(
    reader: R,
    max_bytes: u64,
) -> Result<Vec<oot_launcher::Nav>, HeadlessError> {
    let mut bytes = Vec::new();
    // Read one byte past `max_bytes` to detect oversized input without buffering unboundedly.
    reader
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|e| HeadlessError::Usage(format!("failed to read stdin: {e}")))?;
    if bytes.len() as u64 > max_bytes {
        return Err(HeadlessError::Usage(format!(
            "stdin script exceeds {max_bytes} bytes"
        )));
    }
    let text = String::from_utf8(bytes)
        .map_err(|e| HeadlessError::Usage(format!("stdin script is not valid UTF-8: {e}")))?;
    parse_nav_script(&text)
}

/// Resolves a verified sibling `oot-launcher-ui` binary next to `current_exe` when graphical delegation applies.
#[cfg(unix)]
fn resolve_gui_delegate_target(
    config: &HeadlessConfig,
    wayland_display: Option<&OsStr>,
    x11_display: Option<&OsStr>,
    current_exe: &Path,
) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;

    if !config.should_delegate_to_gui() {
        return None;
    }
    let has_display = wayland_display.is_some_and(|v| !v.is_empty())
        || x11_display.is_some_and(|v| !v.is_empty());
    if !has_display {
        return None;
    }
    let parent = current_exe.parent().filter(|p| !p.as_os_str().is_empty())?;
    let parent_meta = std::fs::symlink_metadata(parent).ok()?;
    if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
        return None;
    }
    let sibling = parent.join(SIBLING_UI_BIN_NAME);
    let sibling_meta = std::fs::symlink_metadata(&sibling).ok()?;
    if sibling_meta.file_type().is_symlink() || !sibling_meta.is_file() {
        return None;
    }
    if sibling_meta.permissions().mode() & 0o111 == 0 {
        return None;
    }
    Some(sibling)
}

/// Attempts `CommandExt::exec` into sibling `oot-launcher-ui` when graphical delegation conditions hold.
#[cfg(unix)]
fn try_exec_sibling_gui(config: &HeadlessConfig) {
    use std::os::unix::process::CommandExt;

    let wayland = std::env::var_os("WAYLAND_DISPLAY");
    let display = std::env::var_os("DISPLAY");
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(ui_bin) =
        resolve_gui_delegate_target(config, wayland.as_deref(), display.as_deref(), &exe)
    else {
        return;
    };
    let _err = std::process::Command::new(&ui_bin)
        .args(std::env::args_os().skip(1))
        .exec();
}

/// Parses CLI arguments, delegates to sibling `oot-launcher-ui` when graphical, or runs headless execution.
///
/// Returns `Ok(true)` when no play-session error occurred, or `Ok(false)` when the session failed.
fn run() -> Result<bool, HeadlessError> {
    let mut config = parse_args(std::env::args().skip(1))?;
    resolve_env_defaults(&mut config);

    #[cfg(unix)]
    try_exec_sibling_gui(&config);

    let script_navs = if config.read_stdin {
        read_bounded_script(io::stdin(), MAX_STDIN_BYTES)?
    } else {
        Vec::new()
    };

    let outcome = run_headless(&config, &script_navs)?;
    if config.print_state {
        print!("{}", render_state(&outcome));
    } else {
        if let Some(import) = &outcome.legacy_import_summary {
            print!("{}", render_legacy_import_summary(import));
        }
        if let Some(steam) = &outcome.steam_summary {
            print!("{}", render_steam_summary(steam));
        }
        if let Some(saves_summary) = &outcome.saves_action_summary {
            println!("saves_action={saves_summary}");
        }
    }
    let session_failed = matches!(outcome.snapshot.session, SessionState::Failed { .. })
        || outcome
            .session_summary
            .as_ref()
            .is_some_and(|s| s.error.is_some());
    let setup_failed = matches!(outcome.snapshot.setup, SetupState::Failed { .. });
    Ok(!session_failed && !setup_failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn oversized_stdin_fails_closed() {
        let exact = vec![b'\n'; MAX_STDIN_BYTES as usize];
        assert!(read_bounded_script(Cursor::new(exact), MAX_STDIN_BYTES).is_ok());

        let oversized = vec![b'\n'; MAX_STDIN_BYTES as usize + 1];
        let err = read_bounded_script(Cursor::new(oversized), MAX_STDIN_BYTES).unwrap_err();
        assert!(matches!(err, HeadlessError::Usage(_)));
    }

    #[cfg(unix)]
    #[test]
    fn gui_delegate_target_checks_display_flags_symlinks_and_permissions() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::{SystemTime, UNIX_EPOCH};

        let scratch = std::env::temp_dir().join(format!(
            "oot-gui-delegate-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let real_bin_dir = scratch.join("bin");
        std::fs::create_dir_all(&real_bin_dir).unwrap();
        let launcher_exe = real_bin_dir.join("oot-universal");
        let ui_exe = real_bin_dir.join("oot-launcher-ui");
        std::fs::write(&launcher_exe, b"#!/bin/sh\n").unwrap();
        std::fs::write(&ui_exe, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&ui_exe, std::fs::Permissions::from_mode(0o755)).unwrap();

        let default_cfg = HeadlessConfig::default();

        // Missing display vars -> no delegation.
        assert!(resolve_gui_delegate_target(&default_cfg, None, None, &launcher_exe).is_none());
        assert!(resolve_gui_delegate_target(
            &default_cfg,
            Some(OsStr::new("")),
            Some(OsStr::new("")),
            &launcher_exe
        )
        .is_none());

        // Graphical Wayland or X11 display -> delegates to sibling `oot-launcher-ui`.
        assert_eq!(
            resolve_gui_delegate_target(
                &default_cfg,
                Some(OsStr::new("wayland-0")),
                None,
                &launcher_exe
            ),
            Some(ui_exe.clone())
        );
        assert_eq!(
            resolve_gui_delegate_target(&default_cfg, None, Some(OsStr::new(":0")), &launcher_exe),
            Some(ui_exe.clone())
        );

        // `--synthetic-setup` alone delegates to sibling `oot-launcher-ui`; `--headless` or `--nup` suppresses delegation.
        let syn_gui_cfg = parse_args(["--synthetic-setup".to_owned()]).unwrap();
        assert_eq!(
            resolve_gui_delegate_target(
                &syn_gui_cfg,
                Some(OsStr::new("wayland-0")),
                None,
                &launcher_exe
            ),
            Some(ui_exe.clone())
        );
        let syn_headless_cfg = parse_args(
            ["--synthetic-setup", "--headless"]
                .into_iter()
                .map(str::to_owned),
        )
        .unwrap();
        assert!(resolve_gui_delegate_target(
            &syn_headless_cfg,
            Some(OsStr::new("wayland-0")),
            None,
            &launcher_exe
        )
        .is_none());

        // `--headless` or batch CLI flags suppress GUI delegation.
        let headless_cfg = HeadlessConfig {
            headless: true,
            ..Default::default()
        };
        assert!(resolve_gui_delegate_target(
            &headless_cfg,
            Some(OsStr::new("wayland-0")),
            None,
            &launcher_exe
        )
        .is_none());
        let print_cfg = HeadlessConfig {
            print_state: true,
            ..Default::default()
        };
        assert!(resolve_gui_delegate_target(
            &print_cfg,
            Some(OsStr::new("wayland-0")),
            None,
            &launcher_exe
        )
        .is_none());

        // Non-executable `oot-launcher-ui` is ignored.
        std::fs::set_permissions(&ui_exe, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(resolve_gui_delegate_target(
            &default_cfg,
            Some(OsStr::new("wayland-0")),
            None,
            &launcher_exe
        )
        .is_none());
        std::fs::set_permissions(&ui_exe, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Symlinked parent directory is rejected.
        let sym_bin_dir = scratch.join("sym-bin");
        std::os::unix::fs::symlink(&real_bin_dir, &sym_bin_dir).unwrap();
        assert!(resolve_gui_delegate_target(
            &default_cfg,
            Some(OsStr::new("wayland-0")),
            None,
            &sym_bin_dir.join("oot-universal")
        )
        .is_none());

        // Symlinked `oot-launcher-ui` target is rejected.
        std::fs::remove_file(&ui_exe).unwrap();
        let other_target = scratch.join("other-ui");
        std::fs::write(&other_target, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&other_target, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&other_target, &ui_exe).unwrap();
        assert!(resolve_gui_delegate_target(
            &default_cfg,
            Some(OsStr::new("wayland-0")),
            None,
            &launcher_exe
        )
        .is_none());

        let _ = std::fs::remove_dir_all(&scratch);
    }
}
