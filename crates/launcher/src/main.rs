//! Entrypoint for `oot-launcher` (`bin/oot-universal`), supporting cross-platform
//! graphical delegation to sibling `oot-launcher-ui` (`oot-launcher-ui.exe` on Windows)
//! on desktop/SteamOS sessions and headless CLI fallback (E5).
//!
//! ## Physical Device Gates (`M15`, `M16`)
//! Unit and integration tests verify sibling binary resolution, symlink/reparse refusal,
//! argument classification (`should_delegate_to_gui`), and `M10` path-free diagnostics
//! across Linux, Windows, and macOS. Live Windows desktop (`M15`) and macOS Aqua
//! WindowServer (`M16`) GUI delegation acceptance remain gated on physical hardware.

#![forbid(unsafe_code)]

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use oot_contracts::continue_session::State as SessionState;
use oot_contracts::setup_progress::SetupState;
#[cfg(windows)]
use oot_launcher::headless::{
    ensure_windows_toolchain_provisioned, render_windows_provision_summary,
};
use oot_launcher::headless::{
    execute_relay_cli_action, export_bug_report_zip, install_launcher_panic_hook, parse_args,
    parse_bug_report_cli, parse_nav_script, render_bug_report_summary,
    render_legacy_import_summary, render_state, render_steam_summary, run_headless,
    try_resolve_env_defaults, HeadlessConfig, HeadlessError,
};

/// Upper bound on scripted `Nav` input read from `--stdin` (1 MiB).
const MAX_STDIN_BYTES: u64 = 1024 * 1024;

/// Sibling Slint GUI binary filename installed alongside `oot-universal`.
const SIBLING_UI_BIN_NAME: &str = if cfg!(windows) {
    "oot-launcher-ui.exe"
} else {
    "oot-launcher-ui"
};

/// `M10` path-free errors returned by [`resolve_sibling_gui_binary`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum GuiDelegationError {
    /// Current executable path had no non-empty parent directory.
    MissingParentDir,
    /// Parent directory of the current executable is a symlink, reparse point, or not a directory.
    InvalidParentDir,
    /// Sibling `oot-launcher-ui` binary was not found next to the current executable.
    MissingSiblingBinary,
    /// Sibling `oot-launcher-ui` entry is a symlink or Windows reparse point.
    SymlinkOrReparseSibling,
    /// Sibling `oot-launcher-ui` entry exists but is not a regular file.
    NotRegularFile,
    /// Sibling `oot-launcher-ui` binary lacks Unix execute permission bits.
    #[cfg(unix)]
    NotExecutable,
    /// Filesystem metadata lookup failed (path-free `io::ErrorKind`).
    Io(io::ErrorKind),
}

impl fmt::Display for GuiDelegationError {
    /// Formats an `M10`-compliant path-free diagnostic describing why GUI delegation was skipped.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingParentDir => {
                f.write_str("launcher executable has no parent directory for sibling GUI lookup")
            }
            Self::InvalidParentDir => {
                f.write_str("refusing GUI delegation from symlinked or non-directory parent")
            }
            Self::MissingSiblingBinary => write!(
                f,
                "sibling GUI binary `{SIBLING_UI_BIN_NAME}` is not installed beside launcher"
            ),
            Self::SymlinkOrReparseSibling => write!(
                f,
                "refusing symlink or reparse point at sibling GUI binary `{SIBLING_UI_BIN_NAME}`"
            ),
            Self::NotRegularFile => write!(
                f,
                "sibling GUI binary `{SIBLING_UI_BIN_NAME}` is not a regular file"
            ),
            #[cfg(unix)]
            Self::NotExecutable => write!(
                f,
                "sibling GUI binary `{SIBLING_UI_BIN_NAME}` is not executable"
            ),
            Self::Io(kind) => write!(f, "sibling GUI binary check failed ({kind})"),
        }
    }
}

impl std::error::Error for GuiDelegationError {}

/// Returns `true` when `meta` is a symlink or a Windows `FILE_ATTRIBUTE_REPARSE_POINT` (`0x0400`).
fn is_link_or_reparse(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Returns `true` when `flag` is a GUI-forwarding flag that takes a following value argument.
fn is_gui_value_flag(flag: &str) -> bool {
    matches!(
        flag,
        "--settings-path"
            | "--config-home"
            | "--data-home"
            | "--state-home"
            | "--runtime"
            | "--user-dir"
            | "--browse-root"
    )
}

/// Returns `true` when `flag` is a standalone boolean flag forwarded to the GUI launcher.
fn is_gui_bool_flag(flag: &str) -> bool {
    matches!(
        flag,
        "--game-mode" | "--synthetic-setup" | "--verified" | "--auto-setup"
    )
}

/// Decides from raw CLI arguments (excluding `argv[0]`) whether `oot-launcher` should
/// delegate to sibling `oot-launcher-ui`.
///
/// Returns `true` when `args` is empty or contains only GUI-forwarding flags; returns `false`
/// for `--headless`, `--help`, `-h`, `--version`, `-V`, batch/headless flags, or any
/// positional subcommand.
fn should_delegate_to_gui(args: &[OsString]) -> bool {
    let mut expect_value = false;
    for raw in args {
        if expect_value {
            expect_value = false;
            continue;
        }
        let Some(arg) = raw.to_str() else {
            return false;
        };
        if matches!(arg, "--headless" | "--help" | "-h" | "--version" | "-V") {
            return false;
        }
        if is_gui_bool_flag(arg) {
            continue;
        }
        if is_gui_value_flag(arg) {
            expect_value = true;
            continue;
        }
        if let Some((prefix, _)) = arg.split_once('=') {
            if is_gui_value_flag(prefix) {
                continue;
            }
        }
        // Any headless flag, unknown flag, or positional subcommand stays in CLI/headless mode.
        return false;
    }
    !expect_value
}

/// Resolves a verified regular sibling `oot-launcher-ui` (`oot-launcher-ui.exe` on Windows)
/// in the exact same directory as `current_exe`, refusing symlinks, reparse points, and
/// non-regular files with `M10` path-free errors.
fn resolve_sibling_gui_binary(current_exe: &Path) -> Result<PathBuf, GuiDelegationError> {
    let parent = current_exe
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or(GuiDelegationError::MissingParentDir)?;
    let parent_meta =
        std::fs::symlink_metadata(parent).map_err(|e| GuiDelegationError::Io(e.kind()))?;
    if is_link_or_reparse(&parent_meta) || !parent_meta.is_dir() {
        return Err(GuiDelegationError::InvalidParentDir);
    }

    let sibling = parent.join(SIBLING_UI_BIN_NAME);
    let sibling_meta = match std::fs::symlink_metadata(&sibling) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(GuiDelegationError::MissingSiblingBinary);
        }
        Err(e) => return Err(GuiDelegationError::Io(e.kind())),
    };
    if is_link_or_reparse(&sibling_meta) {
        return Err(GuiDelegationError::SymlinkOrReparseSibling);
    }
    if !sibling_meta.is_file() {
        return Err(GuiDelegationError::NotRegularFile);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if sibling_meta.permissions().mode() & 0o111 == 0 {
            return Err(GuiDelegationError::NotExecutable);
        }
    }
    Ok(sibling)
}

/// Returns `true` when the active host session supports launching a desktop GUI window.
fn has_graphical_session(
    wayland_display: Option<&OsStr>,
    x11_display: Option<&OsStr>,
    no_gui_env: Option<&OsStr>,
) -> bool {
    if no_gui_env.is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true")) {
        return false;
    }
    #[cfg(target_os = "android")]
    {
        let _ = (wayland_display, x11_display);
        false
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        let _ = (wayland_display, x11_display);
        true
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
    {
        wayland_display.is_some_and(|v| !v.is_empty()) || x11_display.is_some_and(|v| !v.is_empty())
    }
}

/// Resolves a verified sibling GUI binary when CLI args, config, and session display all allow it.
fn resolve_gui_delegate_target(
    raw_args: &[OsString],
    config: &HeadlessConfig,
    wayland_display: Option<&OsStr>,
    x11_display: Option<&OsStr>,
    no_gui_env: Option<&OsStr>,
    current_exe: &Path,
) -> Option<Result<PathBuf, GuiDelegationError>> {
    if !should_delegate_to_gui(raw_args) || !config.should_delegate_to_gui() {
        return None;
    }
    if !has_graphical_session(wayland_display, x11_display, no_gui_env) {
        return None;
    }
    Some(resolve_sibling_gui_binary(current_exe))
}

/// Delegates execution to sibling `oot-launcher-ui` when graphical delegation applies.
///
/// Returns `Some(ExitCode)` if the sibling GUI process ran and exited (Windows) or failed
/// to spawn after verification; returns `None` when headless execution should proceed.
fn try_delegate_to_sibling_gui(raw_args: &[OsString], config: &HeadlessConfig) -> Option<ExitCode> {
    let wayland = std::env::var_os("WAYLAND_DISPLAY");
    let display = std::env::var_os("DISPLAY");
    let no_gui = std::env::var_os("OOT_NO_GUI");
    let Ok(exe) = std::env::current_exe() else {
        return None;
    };

    let target = resolve_gui_delegate_target(
        raw_args,
        config,
        wayland.as_deref(),
        display.as_deref(),
        no_gui.as_deref(),
        &exe,
    )?;

    let ui_bin = match target {
        Ok(path) => path,
        Err(err) => {
            eprintln!(
                "oot-launcher: GUI delegation unavailable ({err}); falling back to headless mode"
            );
            return None;
        }
    };

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = Command::new(&ui_bin).args(raw_args).exec();
        eprintln!(
            "oot-launcher: failed to exec sibling GUI binary ({}); falling back to headless mode",
            err.kind()
        );
        None
    }

    #[cfg(not(unix))]
    {
        match Command::new(&ui_bin).args(raw_args).status() {
            Ok(status) => {
                let code = status.code().unwrap_or(1);
                let byte = u8::try_from(code).unwrap_or(1);
                Some(ExitCode::from(byte))
            }
            Err(err) => {
                eprintln!(
                    "oot-launcher: failed to spawn sibling GUI binary ({}); falling back to headless mode",
                    err.kind()
                );
                None
            }
        }
    }
}

/// Runs the launcher CLI (or delegates to sibling `oot-launcher-ui`) and maps usage vs runtime
/// failures to exit codes `2` and `1`.
fn main() -> ExitCode {
    install_launcher_panic_hook();
    let raw_args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match run(&raw_args) {
        Ok(RunOutcome::Delegated(code)) => code,
        Ok(RunOutcome::Headless(clean)) => {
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

/// Result of [`run`], distinguishing delegated GUI exit codes from headless runs.
enum RunOutcome {
    Delegated(ExitCode),
    Headless(bool),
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

/// Parses CLI arguments, delegates to sibling `oot-launcher-ui` when graphical, or runs headless execution.
fn run(raw_args: &[OsString]) -> Result<RunOutcome, HeadlessError> {
    let env_bug_report = std::env::var("OOT_BUG_REPORT").ok();
    if let Some(req) = parse_bug_report_cli(raw_args, env_bug_report.as_deref())? {
        let mut diag_config = HeadlessConfig::default();
        let _ = try_resolve_env_defaults(&mut diag_config);
        let logs_dir = oot_launcher::headless::resolve_logs_dir_for_config(&diag_config)
            .unwrap_or_else(|| PathBuf::from("."));
        let dest_dir = req.dest_dir.unwrap_or_else(|| logs_dir.clone());
        let outcome = export_bug_report_zip(&logs_dir, &dest_dir, "oot-launcher", None)?;
        print!("{}", render_bug_report_summary(&outcome));
        return Ok(RunOutcome::Headless(true));
    }

    let mut config = parse_args(std::env::args().skip(1))?;
    try_resolve_env_defaults(&mut config)?;

    if let Some(action) = &config.relay_action {
        let output = execute_relay_cli_action(&config, action)?;
        print!("{output}");
        return Ok(RunOutcome::Headless(true));
    }

    if config.provision_windows_toolchain
        && !config.production_setup
        && config.setup_nup.is_none()
        && !config.trigger_continue
        && !config.print_state
        && !config.read_stdin
        && config.cli_navs.is_empty()
    {
        #[cfg(windows)]
        {
            let report = ensure_windows_toolchain_provisioned(&config)?;
            print!("{}", render_windows_provision_summary(&report));
            return Ok(RunOutcome::Headless(true));
        }
        #[cfg(not(windows))]
        {
            return Err(HeadlessError::Setup(
                oot_launcher::services::SetupServiceError::UnsupportedOnHost,
            ));
        }
    }

    if let Some(code) = try_delegate_to_sibling_gui(raw_args, &config) {
        return Ok(RunOutcome::Delegated(code));
    }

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
    if setup_failed {
        let detail = outcome.snapshot.setup_view.status_message.trim();
        if detail.is_empty() {
            eprintln!("oot-launcher setup failed: {:?}", outcome.snapshot.setup);
        } else {
            eprintln!(
                "oot-launcher setup failed: {:?} ({})",
                outcome.snapshot.setup,
                oot_launcher::headless::redact_host_paths(detail)
            );
        }
    }
    Ok(RunOutcome::Headless(!session_failed && !setup_failed))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn os_args(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn oversized_stdin_fails_closed() {
        let exact = vec![b'\n'; MAX_STDIN_BYTES as usize];
        assert!(read_bounded_script(Cursor::new(exact), MAX_STDIN_BYTES).is_ok());

        let oversized = vec![b'\n'; MAX_STDIN_BYTES as usize + 1];
        let err = read_bounded_script(Cursor::new(oversized), MAX_STDIN_BYTES).unwrap_err();
        assert!(matches!(err, HeadlessError::Usage(_)));
    }

    #[test]
    fn should_delegate_to_gui_filters_headless_help_version_and_subcommands() {
        assert!(should_delegate_to_gui(&[]));
        assert!(should_delegate_to_gui(&os_args(&["--game-mode"])));
        assert!(should_delegate_to_gui(&os_args(&[
            "--synthetic-setup",
            "--settings-path",
            "settings.json"
        ])));
        assert!(should_delegate_to_gui(&os_args(&[
            "--runtime=/tmp/runtime"
        ])));

        // Explicit non-GUI flags and subcommands never delegate.
        for blocked in [
            &["--headless"][..],
            &["--help"][..],
            &["-h"][..],
            &["--version"][..],
            &["-V"][..],
            &["--print-state"][..],
            &["--continue"][..],
            &["--stdin"][..],
            &["--steam-status"][..],
            &["--synthetic-setup", "--headless"][..],
            &["status"][..],
            &["--settings-path"][..], // dangling value flag
        ] {
            assert!(
                !should_delegate_to_gui(&os_args(blocked)),
                "expected no GUI delegation for {blocked:?}"
            );
        }
    }

    #[test]
    fn resolve_sibling_gui_binary_reports_path_free_m10_errors() {
        #[cfg(unix)]
        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        #[cfg(not(unix))]
        let base = std::env::temp_dir();

        let scratch = base.join(format!("oot-gui-resolve-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scratch);
        std::fs::create_dir_all(&scratch).unwrap();

        let launcher_exe = scratch.join("oot-universal");
        std::fs::write(&launcher_exe, b"launcher").unwrap();

        // Missing sibling binary -> MissingSiblingBinary with zero host path leakage.
        let err = resolve_sibling_gui_binary(&launcher_exe).unwrap_err();
        assert_eq!(err, GuiDelegationError::MissingSiblingBinary);
        let msg = err.to_string();
        assert!(!msg.contains(&scratch.to_string_lossy().to_string()));

        // Directory at sibling path -> NotRegularFile.
        let sibling = scratch.join(SIBLING_UI_BIN_NAME);
        std::fs::create_dir(&sibling).unwrap();
        assert_eq!(
            resolve_sibling_gui_binary(&launcher_exe).unwrap_err(),
            GuiDelegationError::NotRegularFile
        );
        std::fs::remove_dir(&sibling).unwrap();

        // Regular executable sibling succeeds.
        std::fs::write(&sibling, b"ui").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&sibling, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                resolve_sibling_gui_binary(&launcher_exe).unwrap_err(),
                GuiDelegationError::NotExecutable
            );
            std::fs::set_permissions(&sibling, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert_eq!(resolve_sibling_gui_binary(&launcher_exe).unwrap(), sibling);

        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[cfg(all(unix, not(target_os = "android")))]
    #[test]
    fn gui_delegate_target_checks_display_flags_symlinks_and_permissions() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::{SystemTime, UNIX_EPOCH};

        let base = std::fs::canonicalize(std::env::temp_dir()).unwrap();
        let scratch = base.join(format!(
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

        // Missing display vars -> no delegation on Linux/X11/Wayland.
        #[cfg(not(target_os = "macos"))]
        {
            assert!(resolve_gui_delegate_target(
                &[],
                &default_cfg,
                None,
                None,
                None,
                &launcher_exe
            )
            .is_none());
            assert!(resolve_gui_delegate_target(
                &[],
                &default_cfg,
                Some(OsStr::new("")),
                Some(OsStr::new("")),
                None,
                &launcher_exe
            )
            .is_none());
        }

        // Graphical Wayland or X11 display -> delegates to sibling `oot-launcher-ui`.
        assert_eq!(
            resolve_gui_delegate_target(
                &[],
                &default_cfg,
                Some(OsStr::new("wayland-0")),
                None,
                None,
                &launcher_exe
            ),
            Some(Ok(ui_exe.clone()))
        );
        assert_eq!(
            resolve_gui_delegate_target(
                &[],
                &default_cfg,
                None,
                Some(OsStr::new(":0")),
                None,
                &launcher_exe
            ),
            Some(Ok(ui_exe.clone()))
        );

        // Symlinked parent directory is rejected.
        let sym_bin_dir = scratch.join("sym-bin");
        std::os::unix::fs::symlink(&real_bin_dir, &sym_bin_dir).unwrap();
        assert_eq!(
            resolve_gui_delegate_target(
                &[],
                &default_cfg,
                Some(OsStr::new("wayland-0")),
                None,
                None,
                &sym_bin_dir.join("oot-universal")
            ),
            Some(Err(GuiDelegationError::InvalidParentDir))
        );

        // Symlinked `oot-launcher-ui` target is rejected.
        std::fs::remove_file(&ui_exe).unwrap();
        let other_target = scratch.join("other-ui");
        std::fs::write(&other_target, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&other_target, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&other_target, &ui_exe).unwrap();
        assert_eq!(
            resolve_gui_delegate_target(
                &[],
                &default_cfg,
                Some(OsStr::new("wayland-0")),
                None,
                None,
                &launcher_exe
            ),
            Some(Err(GuiDelegationError::SymlinkOrReparseSibling))
        );

        let _ = std::fs::remove_dir_all(&scratch);
    }
}
