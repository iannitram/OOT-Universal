//! End-to-end and headless driver tests for `oot-launcher` (E5).

use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use oot_contracts::continue_session::State as SessionState;
use oot_contracts::LauncherPage;
use oot_launcher::headless::{parse_nav_script, render_state, HeadlessConfig, HeadlessError};
use oot_launcher::Nav;

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        #[cfg(windows)]
        let base = std::env::temp_dir();
        #[cfg(not(windows))]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let dir = base.join(format!(
            "oot-headless-{prefix}-{}-{}-{seq}",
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

#[test]
fn nav_script_parser_handles_comments_blanks_and_rejects_unknown_tokens() {
    let parsed = parse_nav_script(
        "# controller script\n\nUp\nDOWN\nleft\nright\nConfirm\nBack\nMenu\nPageNext\nPagePrev\n",
    )
    .unwrap();
    assert_eq!(
        parsed,
        vec![
            Nav::Up,
            Nav::Down,
            Nav::Left,
            Nav::Right,
            Nav::Confirm,
            Nav::Back,
            Nav::Menu,
            Nav::PageNext,
            Nav::PagePrev,
        ]
    );
    assert!(parse_nav_script("Jump\n").is_err());
}

#[test]
fn headless_unverified_refuses_continue_and_auto_setup_unlocks_it() {
    let dir = TempDir::new("unverified");
    let settings_path = dir.0.join("settings.json");
    let exe = dir.0.join("game/relink");
    let user_dir = dir.0.join("saves");
    fs::create_dir_all(exe.parent().unwrap()).unwrap();
    fs::create_dir_all(&user_dir).unwrap();

    let unverified_err = oot_launcher::headless::run_headless(
        &HeadlessConfig {
            trigger_continue: true,
            print_state: true,
            verified: false,
            auto_setup: false,
            settings_path: Some(settings_path.clone()),
            runtime: Some(exe.clone()),
            user_dir: Some(user_dir.clone()),
            ..HeadlessConfig::default()
        },
        &[],
    )
    .unwrap_err();
    assert!(matches!(unverified_err, HeadlessError::ContinueNotLaunched));

    // Scripted navigation from Setup -> Continue -> Confirm also refuses Continue and returns to Setup.
    let unverified = oot_launcher::headless::run_headless(
        &HeadlessConfig {
            trigger_continue: false,
            print_state: true,
            verified: false,
            auto_setup: false,
            settings_path: Some(settings_path.clone()),
            runtime: Some(exe.clone()),
            user_dir: Some(user_dir.clone()),
            cli_navs: vec![Nav::PagePrev, Nav::Confirm],
            ..HeadlessConfig::default()
        },
        &[],
    )
    .unwrap();
    assert_eq!(unverified.snapshot.page, LauncherPage::Setup);
    assert_eq!(unverified.snapshot.session, SessionState::Idle);
    assert!(!unverified.snapshot.generation_verified);
    let printed = render_state(&unverified);
    assert!(printed.contains("page=Setup"));
    assert!(printed.contains("generation_verified=false"));

    // With auto_setup, Setup runs to Ready and unlocks Continue without launching if no launch is needed or in dry setup.
    let setup_only = oot_launcher::headless::run_headless(
        &HeadlessConfig {
            trigger_continue: false,
            print_state: true,
            verified: false,
            auto_setup: true,
            settings_path: Some(settings_path),
            runtime: Some(exe),
            user_dir: Some(user_dir),
            ..HeadlessConfig::default()
        },
        &[],
    )
    .unwrap();
    assert!(setup_only.snapshot.generation_verified);
    assert_eq!(setup_only.snapshot.page, LauncherPage::Continue);
}

#[test]
fn binary_prints_state_and_runs_scripted_stdin_settings_edit() {
    let dir = TempDir::new("bin-stdin");
    let settings_path = dir.0.join("cfg/settings.json");
    let game_dir = dir.0.join("game");
    let saves_dir = dir.0.join("saves");
    fs::create_dir_all(&game_dir).unwrap();
    fs::create_dir_all(&saves_dir).unwrap();
    let fake_exe = game_dir.join("relink");

    // Open Settings -> Down -> Down (ResolutionScale) -> Right (scale 2)
    // -> Down (UpscalingFilter) -> Right (filter 1)
    // -> Down (FrameCap) -> Confirm (30 FPS / HOS_FPS_CAP=30)
    // -> Down (Extras) -> Down (Apply) -> Confirm (persist!)
    let script = "\
Menu
Down
Down
Right
Down
Right
Down
Confirm
Down
Down
Confirm
";

    let mut child = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
        .arg("--verified")
        .arg("--stdin")
        .arg("--print-state")
        .arg("--settings-path")
        .arg(&settings_path)
        .arg("--runtime")
        .arg(&fake_exe)
        .arg("--user-dir")
        .arg(&saves_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(script.as_bytes())
        .unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("page=Continue"), "{stdout}");
    assert!(stdout.contains("settings.hos_fps_cap=30"), "{stdout}");
    assert!(stdout.contains("settings.upscaling_filter=1"), "{stdout}");
    assert!(stdout.contains("settings.resolution_scale=2"), "{stdout}");
    assert!(settings_path.is_file(), "settings.json must be persisted");
}

#[cfg(target_os = "linux")]
mod linux_e2e {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn write_fake_runtime(path: &std::path::Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn linux_continue_launches_fake_runtime_via_oot_session_and_local_backend() {
        let dir = TempDir::new("linux-continue");
        let data = dir.0.join("data");
        let state = dir.0.join("state");
        let config = dir.0.join("config");
        let game = dir.0.join("game");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&config).unwrap();
        let runtime = game.join("fake-runtime");
        write_fake_runtime(
            &runtime,
            "printf '%s\\n' \"$@\" > args.txt\nprintf '%s' \"${RELINK_NO_UPDATE_CHECK-unset}\" > no_update.txt\nexit 0",
        );

        let output = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .arg("--verified")
            .arg("--continue")
            .arg("--print-state")
            .arg("--config-home")
            .arg(&config)
            .arg("--data-home")
            .arg(&data)
            .arg("--state-home")
            .arg(&state)
            .arg("--runtime")
            .arg(&runtime)
            .output()
            .unwrap();

        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("page=Continue"), "{stdout}");
        assert!(stdout.contains("session=Idle"), "{stdout}");
        assert!(
            stdout.contains("continue_card.sync_status=OfflineDeferred"),
            "{stdout}"
        );
        assert!(stdout.contains("session_report.exit=Clean"), "{stdout}");

        // Verify the authored fake runtime ran with pinned args and env.
        let args = fs::read_to_string(game.join("args.txt")).unwrap();
        let lines: Vec<_> = args.lines().collect();
        assert_eq!(lines[0], "image.bin");
        assert_eq!(lines[1], "--romfs");
        assert_eq!(lines[3], "--user");
        assert!(lines[4].ends_with("oot-universal/saves"));
        assert_eq!(fs::read_to_string(game.join("no_update.txt")).unwrap(), "1");
        assert!(game.join("relink_options.ini").is_file());
        let env_txt = fs::read_to_string(game.join("relink_env.txt")).unwrap();
        assert!(env_txt.contains("RELINK_NO_UPDATE_CHECK=1"));
    }

    #[test]
    fn linux_scripted_settings_plus_continue_delivers_updated_settings_to_runtime() {
        let dir = TempDir::new("linux-scripted");
        let data = dir.0.join("data");
        let state = dir.0.join("state");
        let config = dir.0.join("config");
        let game = dir.0.join("game");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&config).unwrap();
        let runtime = game.join("fake-runtime");
        write_fake_runtime(
            &runtime,
            "printf '%s:%s' \"${HOS_FPS_CAP-unset}\" \"${RELINK_NO_UPDATE_CHECK-unset}\" > env_seen.txt\nexit 0",
        );

        // Edit FrameCap -> 30 FPS, Upscaling -> 1, Apply, then Confirm Continue!
        let script = "\
Menu
Down
Down
Down
Right
Down
Confirm
Down
Down
Confirm
Left
Confirm
";

        let mut child = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .arg("--verified")
            .arg("--stdin")
            .arg("--print-state")
            .arg("--config-home")
            .arg(&config)
            .arg("--data-home")
            .arg(&data)
            .arg("--state-home")
            .arg(&state)
            .arg("--runtime")
            .arg(&runtime)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("settings.hos_fps_cap=30"), "{stdout}");
        assert!(stdout.contains("session_report.exit=Clean"), "{stdout}");
        assert_eq!(
            fs::read_to_string(game.join("env_seen.txt")).unwrap(),
            "30:1"
        );
        let ini = fs::read_to_string(game.join("relink_options.ini")).unwrap();
        assert!(ini.contains("upscaling=1"), "{ini}");
        assert!(config.join("oot-universal/settings.json").is_file());
    }

    #[test]
    fn linux_crashing_runtime_records_crash_and_preserves_backup() {
        let dir = TempDir::new("linux-crash");
        let data = dir.0.join("data");
        let state = dir.0.join("state");
        let config = dir.0.join("config");
        let game = dir.0.join("game");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&config).unwrap();
        let saves = data.join("oot-universal/saves");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("slot1.sav"), b"hero-data").unwrap();

        let runtime = game.join("fake-runtime");
        write_fake_runtime(&runtime, "exit 3");

        let output = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .arg("--verified")
            .arg("--continue")
            .arg("--print-state")
            .arg("--config-home")
            .arg(&config)
            .arg("--data-home")
            .arg(&data)
            .arg("--state-home")
            .arg(&state)
            .arg("--runtime")
            .arg(&runtime)
            .output()
            .unwrap();

        // Runtime crashed, so process exits non-zero or reports crash state cleanly.
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("session=Failed { error: Crashed }"),
            "{stdout}"
        );
        assert!(
            stdout.contains("continue_card.sync_status=PendingPush"),
            "{stdout}"
        );
        assert!(stdout.contains("session_report.exit=Code(3)"), "{stdout}");
        // Save backup directory must have been created.
        let backups_dir = data.join("oot-universal/save-backups");
        assert!(fs::read_dir(&backups_dir).unwrap().count() > 0);
    }

    #[test]
    fn linux_two_continue_attempts_in_one_run_keep_operation_ids_in_sync() {
        let dir = TempDir::new("linux-two-continues");
        let data = dir.0.join("data");
        let state = dir.0.join("state");
        let config = dir.0.join("config");
        let game = dir.0.join("game");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&config).unwrap();

        let count_file = game.join("count.txt");
        let runtime = game.join("fake-runtime");
        // First run crashes (exit 3), second run exits cleanly (exit 0).
        write_fake_runtime(
            &runtime,
            "printf x >> count.txt\nif [ \"$(wc -c < count.txt)\" -eq 1 ]; then exit 3; fi\nexit 0",
        );

        // First Continue via cli_navs (crashes), second Continue via trigger_continue (retries and succeeds).
        let outcome = oot_launcher::headless::run_headless(
            &HeadlessConfig {
                trigger_continue: true,
                print_state: true,
                verified: true,
                config_home: Some(config),
                data_home: Some(data),
                state_home: Some(state),
                runtime: Some(runtime),
                cli_navs: vec![Nav::Confirm],
                ..HeadlessConfig::default()
            },
            &[],
        )
        .unwrap();

        assert_eq!(fs::read_to_string(count_file).unwrap(), "xx");
        assert_eq!(outcome.snapshot.session, SessionState::Idle);
        let summary = outcome.session_summary.unwrap();
        assert_eq!(summary.exit, "Clean");
        assert!(summary.error.is_none());
    }

    #[test]
    fn linux_stdin_settings_apply_followed_by_continue_flag_launches_session() {
        let dir = TempDir::new("linux-stdin-then-continue");
        let data = dir.0.join("data");
        let state = dir.0.join("state");
        let config = dir.0.join("config");
        let game = dir.0.join("game");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&config).unwrap();

        let runtime = game.join("fake-runtime");
        write_fake_runtime(
            &runtime,
            "printf '%s' \"${HOS_FPS_CAP-unset}\" > fps.txt\nexit 0",
        );

        // Edit FrameCap -> 30 FPS and Apply; leaves continue_focus on Focus::Settings!
        // `--continue` must navigate to Focus::Continue and launch anyway.
        let script = "\
Menu
Down
Down
Down
Down
Confirm
Down
Down
Confirm
";

        let mut child = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .arg("--verified")
            .arg("--stdin")
            .arg("--continue")
            .arg("--print-state")
            .arg("--config-home")
            .arg(&config)
            .arg("--data-home")
            .arg(&data)
            .arg("--state-home")
            .arg(&state)
            .arg("--runtime")
            .arg(&runtime)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("session_report.exit=Clean"), "{stdout}");
        assert_eq!(fs::read_to_string(game.join("fps.txt")).unwrap(), "30");
    }

    #[test]
    fn linux_user_dir_is_unified_between_invocation_and_session_layout() {
        let dir = TempDir::new("linux-user-dir");
        let data = dir.0.join("data");
        let state = dir.0.join("state");
        let config = dir.0.join("config");
        let custom_user = dir.0.join("custom-saves");
        let game = dir.0.join("game");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&config).unwrap();
        fs::create_dir_all(&custom_user).unwrap();
        fs::write(custom_user.join("slot1.sav"), b"custom-save-bytes").unwrap();

        let runtime = game.join("fake-runtime");
        write_fake_runtime(&runtime, "printf '%s\\n' \"$@\" > args.txt\nexit 3");

        let output = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .arg("--verified")
            .arg("--continue")
            .arg("--print-state")
            .arg("--config-home")
            .arg(&config)
            .arg("--data-home")
            .arg(&data)
            .arg("--state-home")
            .arg(&state)
            .arg("--user-dir")
            .arg(&custom_user)
            .arg("--runtime")
            .arg(&runtime)
            .output()
            .unwrap();

        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("session=Failed { error: Crashed }"),
            "{stdout}"
        );

        // Runtime saw `--user <custom_user>`.
        let args = fs::read_to_string(game.join("args.txt")).unwrap();
        let lines: Vec<_> = args.lines().collect();
        assert_eq!(lines[3], "--user");
        assert_eq!(std::path::Path::new(lines[4]), custom_user);

        // Session backed up slot1.sav from <custom_user> into <data>/oot-universal/save-backups!
        let backups_dir = data.join("oot-universal/save-backups");
        let backup_count = fs::read_dir(&backups_dir).unwrap().count();
        assert!(backup_count > 0, "expected crash backup of custom-saves");
        let default_saves = data.join("oot-universal/saves");
        assert!(!default_saves.exists() || fs::read_dir(&default_saves).unwrap().count() == 0);
    }

    #[test]
    fn linux_cli_add_status_remove_steam_round_trip_and_game_mode_continue() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new("linux-steam-cli");
        let steam_root = dir.0.join("steam");
        let steam_home = dir.0.join("home");
        let config_dir = steam_root.join("userdata/1001/config");
        fs::create_dir_all(&config_dir).unwrap();
        fs::create_dir_all(&steam_home).unwrap();

        let data = dir.0.join("data");
        let app_current_bin = data.join("oot-universal/app/versions/1.0.0/bin");
        fs::create_dir_all(&app_current_bin).unwrap();
        let installed_bin = app_current_bin.join("oot-universal");
        write_fake_runtime(&installed_bin, "exit 0");
        symlink(
            PathBuf::from("versions/1.0.0"),
            data.join("oot-universal/app/current"),
        )
        .unwrap();

        // Seed an unrelated shortcut to confirm preservation.
        let mut vdf = oot_steam::ShortcutsVdf::empty();
        let unrelated =
            oot_steam::ShortcutSpec::for_executable("Unrelated Game", dir.0.join("other/game-bin"));
        vdf.upsert(&unrelated).unwrap();
        fs::write(config_dir.join("shortcuts.vdf"), vdf.to_bytes().unwrap()).unwrap();

        // --add-to-steam resolves `current/bin/oot-universal` via `--data-home`.
        let add_out = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .arg("--add-to-steam")
            .arg("--steam-root")
            .arg(&steam_root)
            .arg("--steam-home")
            .arg(&steam_home)
            .arg("--data-home")
            .arg(&data)
            .output()
            .unwrap();
        assert!(
            add_out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&add_out.stderr)
        );
        let add_stdout = String::from_utf8_lossy(&add_out.stdout);
        assert!(add_stdout.contains("steam.action=add"), "{add_stdout}");
        assert!(
            add_stdout.contains("steam.state=Registered"),
            "{add_stdout}"
        );
        assert!(
            add_stdout.contains("steam.artwork_complete=true"),
            "{add_stdout}"
        );
        assert!(
            add_stdout.contains("steam.restart_required=false"),
            "{add_stdout}"
        );

        let expected_exe = data.join("oot-universal/app/current/bin/oot-universal");
        let expected_app_id = oot_steam::compute_shortcut_appid(
            &format!("\"{}\"", expected_exe.display()),
            oot_steam::APP_NAME,
        );
        let parsed_vdf =
            oot_steam::ShortcutsVdf::read_file(config_dir.join("shortcuts.vdf")).unwrap();
        assert_eq!(parsed_vdf.entries.len(), 2);
        assert!(config_dir
            .join("grid")
            .join(format!("{expected_app_id}_icon.png"))
            .is_file());

        // --steam-status --print-state reports Registered and artwork complete.
        let status_out = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .arg("--steam-status")
            .arg("--print-state")
            .arg("--steam-root")
            .arg(&steam_root)
            .arg("--steam-home")
            .arg(&steam_home)
            .arg("--data-home")
            .arg(&data)
            .output()
            .unwrap();
        assert!(
            status_out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&status_out.stderr)
        );
        let status_stdout = String::from_utf8_lossy(&status_out.stdout);
        assert!(
            status_stdout.contains("steam.action=status"),
            "{status_stdout}"
        );
        assert!(
            status_stdout.contains("steam.state=Registered"),
            "{status_stdout}"
        );

        // --remove-from-steam removes shortcut and artwork, preserving unrelated entry.
        let rm_out = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .arg("--remove-from-steam")
            .arg("--steam-root")
            .arg(&steam_root)
            .arg("--steam-home")
            .arg(&steam_home)
            .arg("--steam-exe")
            .arg(&expected_exe)
            .output()
            .unwrap();
        assert!(
            rm_out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&rm_out.stderr)
        );
        let rm_stdout = String::from_utf8_lossy(&rm_out.stdout);
        assert!(rm_stdout.contains("steam.action=remove"), "{rm_stdout}");
        assert!(rm_stdout.contains("steam.state=Absent"), "{rm_stdout}");
        let vdf_after =
            oot_steam::ShortcutsVdf::read_file(config_dir.join("shortcuts.vdf")).unwrap();
        assert_eq!(vdf_after.entries.len(), 1);
        assert_eq!(fs::read_dir(config_dir.join("grid")).unwrap().count(), 0);
    }

    #[test]
    fn linux_headless_refuses_running_steam_unless_overridden() {
        use oot_contracts::{SteamAction, SteamShortcutState};

        let dir = TempDir::new("linux-steam-running");
        let steam_root = dir.0.join("steam");
        let steam_home = dir.0.join("home");
        let proc_root = dir.0.join("proc");
        let config_dir = steam_root.join("userdata/1001/config");
        fs::create_dir_all(&config_dir).unwrap();
        fs::create_dir_all(steam_home.join(".steam")).unwrap();
        fs::create_dir_all(proc_root.join("8888")).unwrap();
        fs::write(steam_home.join(".steam/steam.pid"), "8888\n").unwrap();
        fs::write(proc_root.join("8888/comm"), "steam\n").unwrap();

        let exe = dir.0.join("install/current/bin/oot-universal");
        let base_cfg = HeadlessConfig {
            steam_action: Some(SteamAction::AddToSteam),
            steam_root: Some(steam_root),
            steam_home: Some(steam_home),
            steam_proc_root: Some(proc_root),
            steam_exe: Some(exe),
            ..HeadlessConfig::default()
        };

        let refused = oot_launcher::headless::run_headless(&base_cfg, &[]).unwrap_err();
        assert!(matches!(
            refused,
            HeadlessError::Steam(ref err) if err.is_steam_running()
        ));
        assert!(!config_dir.join("shortcuts.vdf").exists());

        let allowed_cfg = HeadlessConfig {
            allow_running_steam: true,
            ..base_cfg
        };
        let outcome = oot_launcher::headless::run_headless(&allowed_cfg, &[]).unwrap();
        let summary = outcome.steam_summary.unwrap();
        assert_eq!(summary.restart_required, Some(true));
        assert_eq!(summary.state, SteamShortcutState::RestartRequired);
        assert_eq!(
            outcome.snapshot.steam.state,
            SteamShortcutState::RestartRequired
        );
        assert!(config_dir.join("shortcuts.vdf").is_file());
    }

    #[test]
    fn linux_steam_deck_env_opens_game_mode_and_continues_cleanly() {
        let dir = TempDir::new("linux-steamdeck-continue");
        let data = dir.0.join("data");
        let state = dir.0.join("state");
        let config = dir.0.join("config");
        let game = dir.0.join("game");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&config).unwrap();
        let runtime = game.join("fake-runtime");
        write_fake_runtime(&runtime, "exit 0");

        let output = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .env("SteamDeck", "1")
            .arg("--verified")
            .arg("--continue")
            .arg("--print-state")
            .arg("--config-home")
            .arg(&config)
            .arg("--data-home")
            .arg(&data)
            .arg("--state-home")
            .arg(&state)
            .arg("--runtime")
            .arg(&runtime)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("launch_mode=GameMode"), "{stdout}");
        assert!(stdout.contains("page=Continue"), "{stdout}");
        assert!(stdout.contains("continue_focus=Continue"), "{stdout}");
        assert!(stdout.contains("session_report.exit=Clean"), "{stdout}");
    }

    #[test]
    fn linux_empty_home_returns_missing_steam_home_and_invalid_state_home_fails_closed() {
        let dir = TempDir::new("linux-safety");
        let steam_root = dir.0.join("steam");
        fs::create_dir_all(steam_root.join("userdata/1001/config")).unwrap();

        // HOME="" without --steam-home fails with MissingSteamHome (never uses empty/relative path).
        let empty_home = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .env("HOME", "")
            .arg("--steam-status")
            .arg("--steam-root")
            .arg(&steam_root)
            .output()
            .unwrap();
        assert!(!empty_home.status.success());
        let stderr = String::from_utf8_lossy(&empty_home.stderr);
        assert!(stderr.contains("--steam-home is required"), "{stderr}");

        // Invalid --state-home is rejected even without --continue (and even with --add-to-steam).
        let bad_state = oot_launcher::headless::run_headless(
            &HeadlessConfig {
                steam_action: Some(oot_contracts::SteamAction::RefreshStatus),
                steam_root: Some(steam_root.clone()),
                steam_home: Some(dir.0.join("home")),
                state_home: Some(PathBuf::from("relative/state")),
                ..HeadlessConfig::default()
            },
            &[],
        )
        .unwrap_err();
        assert!(matches!(bad_state, HeadlessError::Layout(_)));

        // Partial --data-home without --state-home fails closed when --continue is requested.
        let partial_continue = oot_launcher::headless::run_headless(
            &HeadlessConfig {
                trigger_continue: true,
                verified: true,
                data_home: Some(dir.0.join("data")),
                runtime: Some(dir.0.join("runtime")),
                ..HeadlessConfig::default()
            },
            &[],
        )
        .unwrap_err();
        assert!(matches!(partial_continue, HeadlessError::Layout(_)));
    }

    #[test]
    fn linux_current_symlink_escape_is_refused_and_xdg_data_home_fallback_resolves_current() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new("linux-current-containment");
        let steam_root = dir.0.join("steam");
        let steam_home = dir.0.join("home");
        let config_dir = steam_root.join("userdata/1001/config");
        fs::create_dir_all(&config_dir).unwrap();
        fs::create_dir_all(&steam_home).unwrap();

        // 1. Escaping `current` symlink (`../../outside`) must fail closed.
        let bad_data = dir.0.join("bad-data");
        let bad_app = bad_data.join("oot-universal/app");
        let outside = dir.0.join("outside");
        fs::create_dir_all(bad_app.join("versions")).unwrap();
        fs::create_dir_all(outside.join("bin")).unwrap();
        symlink(PathBuf::from("../../outside"), bad_app.join("current")).unwrap();

        let escape_err = oot_launcher::headless::run_headless(
            &HeadlessConfig {
                steam_action: Some(oot_contracts::SteamAction::AddToSteam),
                steam_root: Some(steam_root.clone()),
                steam_home: Some(steam_home.clone()),
                data_home: Some(bad_data),
                ..HeadlessConfig::default()
            },
            &[],
        )
        .unwrap_err();
        assert!(matches!(escape_err, HeadlessError::Layout(_)));
        assert!(!config_dir.join("shortcuts.vdf").exists());

        // 2. Absolute escaping `current` symlink must also fail closed.
        let bad_data_abs = dir.0.join("bad-data-abs");
        let bad_app_abs = bad_data_abs.join("oot-universal/app");
        fs::create_dir_all(bad_app_abs.join("versions")).unwrap();
        symlink(&outside, bad_app_abs.join("current")).unwrap();

        let abs_escape_err = oot_launcher::headless::run_headless(
            &HeadlessConfig {
                steam_action: Some(oot_contracts::SteamAction::AddToSteam),
                steam_root: Some(steam_root.clone()),
                steam_home: Some(steam_home.clone()),
                data_home: Some(bad_data_abs),
                ..HeadlessConfig::default()
            },
            &[],
        )
        .unwrap_err();
        assert!(matches!(abs_escape_err, HeadlessError::Layout(_)));

        // 3. When --data-home and --steam-exe are omitted, XDG_DATA_HOME resolves app/current/bin/oot-universal.
        let env_data = dir.0.join("env-data");
        let version_bin = env_data.join("oot-universal/app/versions/2.0.0/bin");
        fs::create_dir_all(&version_bin).unwrap();
        write_fake_runtime(&version_bin.join("oot-universal"), "exit 0");
        symlink(
            PathBuf::from("versions/2.0.0"),
            env_data.join("oot-universal/app/current"),
        )
        .unwrap();

        let out = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .env("XDG_DATA_HOME", &env_data)
            .arg("--add-to-steam")
            .arg("--steam-root")
            .arg(&steam_root)
            .arg("--steam-home")
            .arg(&steam_home)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let expected_exe = env_data.join("oot-universal/app/current/bin/oot-universal");
        let expected_app_id = oot_steam::compute_shortcut_appid(
            &format!("\"{}\"", expected_exe.display()),
            oot_steam::APP_NAME,
        );
        let vdf = oot_steam::ShortcutsVdf::read_file(config_dir.join("shortcuts.vdf")).unwrap();
        assert!(vdf.entries.iter().any(|e| {
            e.fields.iter().any(|f| {
                f.key == "appid"
                    && matches!(f.value, oot_steam::VdfValue::Int32(id) if id == expected_app_id)
            })
        }));
    }

    #[test]
    fn linux_import_legacy_saves_imports_once_prints_summary_and_refuses_repeat() {
        let dir = TempDir::new("linux-legacy-import");
        let data = dir.0.join("data");
        let state = dir.0.join("state");
        let legacy = data.join("relink");
        fs::create_dir_all(legacy.join("cache")).unwrap();
        fs::write(legacy.join("slot1.sav"), b"legacy-hero-save").unwrap();
        fs::write(legacy.join("cache/shader.bin"), b"skip-me").unwrap();

        // Running without --import-legacy-saves must NEVER touch legacy saves or create backups.
        let dry_out = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .arg("--print-state")
            .arg("--data-home")
            .arg(&data)
            .arg("--state-home")
            .arg(&state)
            .output()
            .unwrap();
        assert!(dry_out.status.success());
        assert!(!data.join("oot-universal/saves/slot1.sav").exists());
        assert!(!state
            .join("oot-universal/legacy-relink-import.json")
            .exists());

        // Explicit --import-legacy-saves imports once and prints structured summary without host paths.
        let import_out = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .arg("--import-legacy-saves")
            .arg("--data-home")
            .arg(&data)
            .arg("--state-home")
            .arg(&state)
            .output()
            .unwrap();
        assert!(
            import_out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&import_out.stderr)
        );
        let stdout = String::from_utf8_lossy(&import_out.stdout);
        assert!(stdout.contains("legacy_import.files=1"), "{stdout}");
        assert!(stdout.contains("legacy_import.bytes=16"), "{stdout}");
        assert!(stdout.contains("legacy_import.skipped=1"), "{stdout}");
        assert!(
            !stdout.contains(&dir.0.to_string_lossy().to_string()),
            "summary must not leak host path: {stdout}"
        );
        assert_eq!(
            fs::read(data.join("oot-universal/saves/slot1.sav")).unwrap(),
            b"legacy-hero-save"
        );
        assert_eq!(
            fs::read(data.join("oot-universal/save-backups/legacy-relink-import/slot1.sav"))
                .unwrap(),
            b"legacy-hero-save"
        );
        assert!(data.join("relink/slot1.sav").is_file());

        // Second invocation fails closed (AlreadyImported).
        let repeat_out = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .arg("--import-legacy-saves")
            .arg("--data-home")
            .arg(&data)
            .arg("--state-home")
            .arg(&state)
            .output()
            .unwrap();
        assert!(!repeat_out.status.success());
    }

    #[test]
    fn linux_saves_effects_execute_backup_restore_and_retry_sync() {
        let dir = TempDir::new("linux-saves-fx");
        let data = dir.0.join("data");
        let state = dir.0.join("state");
        let saves = data.join("oot-universal/saves");
        let backups = data.join("oot-universal/save-backups");
        fs::create_dir_all(&saves).unwrap();
        fs::write(saves.join("slot1.sav"), b"save-v1").unwrap();

        // 1. Navigate to Saves page -> Slot(0) -> Confirm -> Backup -> Confirm -> executes BackupSlot!
        let backup_out = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .arg("--verified")
            .arg("--print-state")
            .arg("--data-home")
            .arg(&data)
            .arg("--state-home")
            .arg(&state)
            .args([
                "--nav", "PagePrev", "--nav", "PagePrev", "--nav", "Confirm", "--nav", "Confirm",
            ])
            .output()
            .unwrap();
        assert!(
            backup_out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&backup_out.stderr)
        );
        let backup_stdout = String::from_utf8_lossy(&backup_out.stdout);
        assert!(backups.join("receipt").is_file());
        assert!(
            backup_stdout.contains("saves_action=backup:1"),
            "{backup_stdout}"
        );

        // 2. Modify live save, then navigate to Saves -> Restore (two-step Confirm) -> restores save-v1!
        fs::write(saves.join("slot1.sav"), b"save-v2-corrupted").unwrap();
        let restore_out = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .arg("--verified")
            .arg("--print-state")
            .arg("--data-home")
            .arg(&data)
            .arg("--state-home")
            .arg(&state)
            .args([
                "--nav", "PagePrev", "--nav", "PagePrev", "--nav", "Down", "--nav", "Down",
                "--nav", "Confirm", "--nav", "Confirm",
            ])
            .output()
            .unwrap();
        assert!(
            restore_out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&restore_out.stderr)
        );
        let restore_stdout = String::from_utf8_lossy(&restore_out.stdout);
        assert_eq!(fs::read(saves.join("slot1.sav")).unwrap(), b"save-v1");
        assert!(
            restore_stdout.contains("saves_action=restore:1"),
            "{restore_stdout}"
        );

        // 3. Seed pending_push in session state -> RetrySync runs against LocalOnlyBackend -> OfflineDeferred!
        let sess_path = state.join("oot-universal/save-session.json");
        fs::create_dir_all(sess_path.parent().unwrap()).unwrap();
        let sess_state = oot_saves::RelaySessionState {
            pending_push: true,
            ..Default::default()
        };
        oot_saves::write_session_state_atomic(&sess_path, &sess_state).unwrap();

        let retry_out = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .arg("--verified")
            .arg("--print-state")
            .arg("--data-home")
            .arg(&data)
            .arg("--state-home")
            .arg(&state)
            .args([
                "--nav", "PagePrev", "--nav", "PagePrev", "--nav", "Down", "--nav", "Down",
                "--nav", "Down", "--nav", "Confirm",
            ])
            .output()
            .unwrap();
        assert!(
            retry_out.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&retry_out.stderr)
        );
        let retry_stdout = String::from_utf8_lossy(&retry_out.stdout);
        assert!(
            retry_stdout.contains("continue_card.sync_status=OfflineDeferred"),
            "{retry_stdout}"
        );
        assert!(
            retry_stdout.contains("saves_action=retry:OfflineDeferred"),
            "{retry_stdout}"
        );
    }

    #[test]
    fn linux_production_setup_rejects_missing_config_and_auto_setup_stays_synthetic() {
        let dir = TempDir::new("linux-prod-cli");
        let nup = dir.0.join("copy.nup");
        fs::write(&nup, b"not-a-real-nup").unwrap();

        // Missing production setup paths fail closed with InvalidConfig (never silent synthetic fallback).
        let err = oot_launcher::headless::run_headless(
            &HeadlessConfig {
                production_setup: true,
                setup_nup: Some(nup),
                ..HeadlessConfig::default()
            },
            &[],
        )
        .unwrap_err();
        assert!(matches!(
            err,
            HeadlessError::Setup(oot_launcher::services::SetupServiceError::InvalidConfig(_))
        ));

        // --auto-setup without --production-setup preserves synthetic setup behavior.
        let syn = oot_launcher::headless::run_headless(
            &HeadlessConfig {
                auto_setup: true,
                ..HeadlessConfig::default()
            },
            &[],
        )
        .unwrap();
        assert!(syn.snapshot.generation_verified);
        assert_eq!(syn.snapshot.page, LauncherPage::Continue);
    }
}

#[test]
fn headless_browse_copy_drives_file_picker_and_selects_file() {
    let dir = TempDir::new("browse-copy");
    let sub = dir.0.join("games");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("oot.nup"), b"nup-bytes").unwrap();

    // Setup starts on PrimaryAction -> Up moves to SelectCopy -> Confirm emits BrowseCopy ->
    // FilePicker opens at dir.0 with `[games/]` -> Confirm enters `games/` with `[oot.nup]` ->
    // Confirm selects `oot.nup`!
    let selected = oot_launcher::headless::run_headless(
        &HeadlessConfig {
            browse_root: Some(dir.0.clone()),
            cli_navs: vec![
                Nav::Up,      // PrimaryAction -> SelectCopy
                Nav::Confirm, // BrowseCopy -> opens FilePicker at dir.0
                Nav::Confirm, // Enter `games`
                Nav::Confirm, // Select `oot.nup`
            ],
            ..HeadlessConfig::default()
        },
        &[],
    )
    .unwrap();
    assert_eq!(selected.selected_copy_file.as_deref(), Some("oot.nup"));
    let state_txt = render_state(&selected);
    assert!(
        state_txt.contains("selected_copy_file=oot.nup"),
        "{state_txt}"
    );
    assert!(
        !state_txt.contains(&dir.0.to_string_lossy().to_string()),
        "rendered state must never leak host path: {state_txt}"
    );

    // Pressing Back at root cancels FilePicker cleanly without selecting a file.
    let cancelled = oot_launcher::headless::run_headless(
        &HeadlessConfig {
            browse_root: Some(dir.0.clone()),
            cli_navs: vec![
                Nav::Up,      // PrimaryAction -> SelectCopy
                Nav::Confirm, // BrowseCopy -> opens FilePicker
                Nav::Back,    // Cancel at root
            ],
            ..HeadlessConfig::default()
        },
        &[],
    )
    .unwrap();
    assert_eq!(cancelled.selected_copy_file, None);
}

#[test]
fn cli_game_mode_flag_and_steam_deck_env_open_directly_on_continue_screen() {
    use oot_contracts::SteamAction;
    use oot_launcher::headless::{is_steam_deck_env, parse_args};
    use std::ffi::OsStr;

    assert!(is_steam_deck_env(Some(OsStr::new("1"))));
    assert!(!is_steam_deck_env(Some(OsStr::new("0"))));
    assert!(!is_steam_deck_env(Some(OsStr::new(""))));
    assert!(!is_steam_deck_env(None));

    let dir = TempDir::new("cli-parse");
    let fake_steam = dir.0.join("fake-steam");
    let fake_home = dir.0.join("fake-home");
    let fake_exe = dir.0.join("fake-exe");

    let parsed = parse_args(
        [
            "--game-mode",
            "--add-to-steam",
            "--steam-root",
            fake_steam.to_str().unwrap(),
            "--steam-home",
            fake_home.to_str().unwrap(),
            "--steam-user",
            "1001",
            "--steam-exe",
            fake_exe.to_str().unwrap(),
            "--allow-running-steam",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .unwrap();
    assert!(parsed.game_mode);
    assert_eq!(parsed.steam_action, Some(SteamAction::AddToSteam));
    assert_eq!(parsed.steam_user, Some(1001));
    assert!(parsed.allow_running_steam);

    // `-`-prefixed flag swallowing, relative paths, `..`, and quote/control rejection.
    let parent_traversal = format!("{}{}..", dir.0.display(), std::path::MAIN_SEPARATOR);
    let quoted_exe = dir.0.join("\"quoted\"").to_string_lossy().into_owned();
    for bad_args in [
        vec!["--steam-root", "--add-to-steam"],
        vec!["--steam-home", "--game-mode"],
        vec!["--steam-exe", "--print-state"],
        vec!["--data-home", "--continue"],
        vec!["--steam-root", "relative/steam"],
        vec!["--steam-home", "relative/home"],
        vec!["--steam-exe", "relative/exe"],
        vec!["--steam-root", parent_traversal.as_str()],
        vec!["--steam-exe", quoted_exe.as_str()],
        vec!["--add-to-steam", "--remove-from-steam"],
        vec!["--steam-user", "not-a-number"],
    ] {
        assert!(
            matches!(
                parse_args(bad_args.iter().copied().map(str::to_owned)),
                Err(HeadlessError::Usage(_))
            ),
            "expected Usage error for {bad_args:?}"
        );
    }

    // `--game-mode` opens on Continue / Focus::Continue even before setup is verified.
    let via_flag = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
        .env_remove("SteamDeck")
        .arg("--game-mode")
        .arg("--print-state")
        .output()
        .unwrap();
    assert!(via_flag.status.success());
    let flag_out = String::from_utf8_lossy(&via_flag.stdout);
    assert!(flag_out.contains("launch_mode=GameMode"), "{flag_out}");
    assert!(flag_out.contains("page=Continue"), "{flag_out}");
    assert!(flag_out.contains("continue_focus=Continue"), "{flag_out}");

    // `SteamDeck=1` env var opens on Continue / Focus::Continue without `--game-mode`.
    let via_env = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
        .env("SteamDeck", "1")
        .arg("--print-state")
        .output()
        .unwrap();
    assert!(via_env.status.success());
    let env_out = String::from_utf8_lossy(&via_env.stdout);
    assert!(env_out.contains("launch_mode=GameMode"), "{env_out}");
    assert!(env_out.contains("page=Continue"), "{env_out}");
    assert!(env_out.contains("continue_focus=Continue"), "{env_out}");

    // `SteamDeck=0` stays in Standard mode (Setup when unverified).
    let non_deck = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
        .env("SteamDeck", "0")
        .arg("--print-state")
        .output()
        .unwrap();
    assert!(non_deck.status.success());
    let non_deck_out = String::from_utf8_lossy(&non_deck.stdout);
    assert!(
        non_deck_out.contains("launch_mode=Standard"),
        "{non_deck_out}"
    );
    assert!(non_deck_out.contains("page=Setup"), "{non_deck_out}");
}

#[test]
fn headless_error_redacts_host_paths_including_spaces_and_colons_and_validates_user_dir() {
    use oot_launcher::headless::{parse_args, redact_host_paths};

    for leaked in [
        "cannot open /home/Private Person/My Saves/slot1.sav: Permission denied",
        "/tmp/dir with spaces/evil: secret_token",
        "invalid layout: C:\\Users\\PrivateUser\\AppData\\Local\\saves",
        "failed at ~/secret_folder/saves",
    ] {
        let layout_msg = HeadlessError::Layout(leaked.to_owned()).to_string();
        let saves_msg = HeadlessError::Saves(leaked.to_owned()).to_string();
        for rendered in [&layout_msg, &saves_msg, &redact_host_paths(leaked)] {
            assert!(!rendered.contains("Private"), "leaked token in: {rendered}");
            assert!(!rendered.contains("secret"), "leaked token in: {rendered}");
            assert!(!rendered.contains('/'), "leaked slash in: {rendered}");
            assert!(!rendered.contains('\\'), "leaked backslash in: {rendered}");
        }
    }

    // Path-free messages and CLI flag names stay intact.
    assert_eq!(
        HeadlessError::Layout("--user-dir must be a non-root absolute path".to_owned()).to_string(),
        "save layout error: --user-dir must be a non-root absolute path"
    );

    let dir = TempDir::new("user-dir-cli");
    let traversal = format!("{}{}..", dir.0.display(), std::path::MAIN_SEPARATOR);
    for bad in [
        vec!["--user-dir", "relative/saves"],
        vec!["--user-dir", traversal.as_str()],
        vec!["--user-dir", "--print-state"],
        vec!["--user-dir", ""],
    ] {
        assert!(
            matches!(
                parse_args(bad.iter().copied().map(str::to_owned)),
                Err(HeadlessError::Usage(_))
            ),
            "expected Usage error for {bad:?}"
        );
    }
}

#[cfg(target_os = "linux")]
mod linux_pr295_regressions {
    use super::*;
    use oot_contracts::continue_session::{
        Effect as SessionEffect, Event as SessionEvent, Exit as SessionExit, PullResult,
        SessionError, State as SessionState,
    };
    use oot_contracts::{LauncherPage, SaveSyncStatus};
    use oot_launcher::headless::{
        build_production_setup_service, execute_saves_effect, resolve_linux_layout_for_config,
        run_linux_session_push_blocking, HeadlessConfig, HeadlessError,
    };
    use oot_launcher::services::SetupServiceError;
    use oot_launcher::{AppEffect, AppEvent, Nav};
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn linux_patch_manifest_refuses_symlink_and_special_file() {
        let dir = TempDir::new("manifest-symlink");
        let extracted = dir.0.join("extracted");
        let git_dir = dir.0.join("git");
        let patch_dir = dir.0.join("patches");
        let staging = dir.0.join("staging");
        let out = dir.0.join("out");
        let cpm = dir.0.join("cpm");
        let work = dir.0.join("work");
        let bin = dir.0.join("bin");
        for d in [
            &extracted, &git_dir, &patch_dir, &staging, &out, &cpm, &work, &bin,
        ] {
            fs::create_dir_all(d).unwrap();
        }
        let real_manifest = dir.0.join("real.manifest");
        fs::write(
            &real_manifest,
            format!("pin={}\n", "16cba0845075868d211c63674156fa37401d852e"),
        )
        .unwrap();
        let link_manifest = dir.0.join("link.manifest");
        symlink(&real_manifest, &link_manifest).unwrap();

        let base_cfg = HeadlessConfig {
            production_setup: true,
            extracted_dir: Some(extracted),
            git_dir: Some(git_dir),
            patch_dir: Some(patch_dir),
            patch_manifest: Some(link_manifest),
            source_staging_root: Some(staging),
            output_root: Some(out),
            rx_cpm: Some(cpm),
            toolchain_work_dir: Some(work),
            tool_search_dirs: vec![bin],
            ..HeadlessConfig::default()
        };
        let err = build_production_setup_service(&base_cfg, None).unwrap_err();
        assert!(matches!(
            err,
            HeadlessError::Setup(SetupServiceError::InvalidConfig(_))
        ));

        // Directory or special file (e.g. /dev/null) is also refused before reading.
        let mut dev_cfg = base_cfg;
        dev_cfg.patch_manifest = Some(PathBuf::from("/dev/null"));
        let dev_err = build_production_setup_service(&dev_cfg, None).unwrap_err();
        assert!(matches!(
            dev_err,
            HeadlessError::Setup(SetupServiceError::InvalidConfig(_))
        ));
    }

    #[test]
    fn linux_restore_backup_stages_beside_user_dir_and_preserves_0700_mode() {
        let dir = TempDir::new("restore-0700");
        let data = dir.0.join("xdg-data");
        let state = dir.0.join("xdg-state");
        let custom_parent = dir.0.join("separate-mount/container");
        let custom_saves = custom_parent.join("saves");
        fs::create_dir_all(&custom_saves).unwrap();
        fs::write(custom_saves.join("slot1.sav"), b"golden-save").unwrap();

        let cfg = HeadlessConfig {
            data_home: Some(data.clone()),
            state_home: Some(state),
            user_dir: Some(custom_saves.clone()),
            ..HeadlessConfig::default()
        };
        let layout = resolve_linux_layout_for_config(&cfg).unwrap().unwrap();
        assert_eq!(layout.saves, custom_saves);

        execute_saves_effect(
            oot_contracts::SavesEffect::BackupSlot { slot_index: 0 },
            SaveSyncStatus::Synced,
            Some(&layout),
        )
        .unwrap();

        fs::write(custom_saves.join("slot1.sav"), b"corrupted").unwrap();
        execute_saves_effect(
            oot_contracts::SavesEffect::RestoreBackup { backup_index: 0 },
            SaveSyncStatus::Synced,
            Some(&layout),
        )
        .unwrap();

        assert_eq!(
            fs::read(custom_saves.join("slot1.sav")).unwrap(),
            b"golden-save"
        );
        let mode = fs::symlink_metadata(&custom_saves)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode, 0o700,
            "restored saves dir must preserve 0700 mode, got {mode:o}"
        );

        // Symlinked --user-dir is rejected cleanly with redacted Display.
        let link_saves = dir.0.join("symlink-saves");
        symlink(&custom_saves, &link_saves).unwrap();
        let bad_cfg = HeadlessConfig {
            data_home: Some(data),
            state_home: Some(dir.0.join("xdg-state-2")),
            user_dir: Some(link_saves),
            ..HeadlessConfig::default()
        };
        let err = resolve_linux_layout_for_config(&bad_cfg).unwrap_err();
        assert!(matches!(err, HeadlessError::Layout(_)));
        assert!(!err.to_string().contains('/'));
    }

    #[test]
    fn linux_session_push_retry_handles_push_effect_and_recovers_failed_push_state() {
        let dir = TempDir::new("session-push-retry");
        let data = dir.0.join("data");
        let state = dir.0.join("state");
        let cfg = HeadlessConfig {
            data_home: Some(data),
            state_home: Some(state.clone()),
            ..HeadlessConfig::default()
        };
        let layout = resolve_linux_layout_for_config(&cfg).unwrap().unwrap();
        layout.ensure_layout().unwrap();
        fs::write(layout.saves.join("slot1.sav"), b"post-exit-save").unwrap();

        let sess_state = oot_saves::RelaySessionState {
            pending_push: true,
            ..Default::default()
        };
        oot_saves::write_session_state_atomic(&layout.session_state, &sess_state).unwrap();

        // Walk an `App` into `SessionError::PushFailed`, press Confirm -> emits `SessionEffect::Push`.
        let about = oot_contracts::AboutSummary::new(
            "0.1.0",
            oot_contracts::CopyIdentity::new("0400486024DEC000", "v131072", "E0F3CCFA").unwrap(),
            oot_contracts::TargetProfile::new(
                oot_contracts::Architecture::X86_64,
                oot_contracts::TargetPlatform::Linux,
            )
            .unwrap(),
            oot_contracts::LicenseInfo::gpl_v3_default(),
        )
        .unwrap();
        let saves_vm =
            oot_contracts::SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::PendingPush);
        let mut app =
            oot_launcher::App::new(oot_contracts::Settings::default(), saves_vm, about, true);

        let Some(AppEffect::Session(SessionEffect::Pull { operation: pull_op })) =
            app.press(Nav::Confirm)
        else {
            panic!("expected Pull");
        };
        let Some(AppEffect::Session(SessionEvent::PullCompleted { .. })) =
            None::<AppEffect>
        else {
            ()
        };
        let Some(AppEffect::Session(SessionEffect::Launch {
            operation: launch_op,
        })) = app.apply(AppEvent::Session(SessionEvent::PullCompleted {
            operation: pull_op,
            result: PullResult::Usable,
        }))
        else {
            panic!("expected Launch");
        };
        app.apply(AppEvent::Session(SessionEvent::LaunchCompleted {
            operation: launch_op,
        }));
        let Some(AppEffect::Session(SessionEffect::Push { operation: push_op })) =
            app.apply(AppEvent::Session(SessionEvent::Exited {
                operation: launch_op,
                outcome: SessionExit::Clean,
            }))
        else {
            panic!("expected Push");
        };
        app.apply(AppEvent::Session(SessionEvent::PushFailed {
            operation: push_op,
        }));
        assert_eq!(
            app.snapshot().session,
            SessionState::Failed {
                error: SessionError::PushFailed
            }
        );

        // Retrying Continue from PushFailed emits SessionEffect::Push (NOT Pull).
        let Some(AppEffect::Session(SessionEffect::Push {
            operation: retry_push_op,
        })) = app.press(Nav::Confirm)
        else {
            panic!("expected retry Push effect");
        };
        let outcome = run_linux_session_push_blocking(&layout, retry_push_op);
        assert_eq!(
            outcome.event,
            SessionEvent::PushCompleted {
                operation: retry_push_op
            }
        );
        assert_eq!(outcome.sync_status, SaveSyncStatus::OfflineDeferred);
        app.apply(AppEvent::Session(outcome.event));
        app.apply(AppEvent::SyncStatus(outcome.sync_status));
        assert_eq!(app.snapshot().session, SessionState::Idle);
        assert_eq!(
            app.snapshot().continue_card.sync_status,
            SaveSyncStatus::OfflineDeferred
        );
        assert_eq!(app.snapshot().page, LauncherPage::Continue);
    }

    #[test]
    fn saves_effects_detect_nested_saves_refresh_slots_and_enforce_atomic_restore_staging() {
        use oot_launcher::headless::{
            build_saves_view_model, execute_saves_effect, resolve_linux_layout_for_config,
            run_headless, HeadlessConfig,
        };
        use oot_launcher::read_latest_save_mtime_unix_secs;

        let dir = TempDir::new("nested-saves-slots");
        let data = dir.0.join("data");
        let state = dir.0.join("state");
        let backup_cfg = HeadlessConfig {
            auto_setup: true,
            data_home: Some(data),
            state_home: Some(state),
            ..HeadlessConfig::default()
        };
        let layout = resolve_linux_layout_for_config(&backup_cfg)
            .unwrap()
            .unwrap();
        layout.ensure_layout().unwrap();

        // 1. Nested save file with no top-level files in `layout.saves` is detected by mtime & slots.
        let nested_file = layout.saves.join("nand/user/save/0000/slot0.sav");
        std::fs::create_dir_all(nested_file.parent().unwrap()).unwrap();
        std::fs::write(&nested_file, b"nested-oot-save-bytes").unwrap();

        assert!(
            read_latest_save_mtime_unix_secs(&layout.saves)
                .unwrap()
                .is_some(),
            "nested save file must report mtime"
        );
        let initial_vm = build_saves_view_model(Some(&layout.saves), Some(&layout));
        assert_eq!(initial_vm.slots().len(), 1);
        assert!(!initial_vm.slots()[0].has_backup);
        assert!(initial_vm.backups().is_empty());

        // 2. BackupSlot refreshes `slots[0].has_backup` to `true` and populates `backups`.
        let backup_res = execute_saves_effect(
            oot_contracts::SavesEffect::BackupSlot { slot_index: 0 },
            SaveSyncStatus::Synced,
            Some(&layout),
        )
        .unwrap();
        assert_eq!(backup_res.slots.len(), 1);
        assert!(backup_res.slots[0].has_backup);
        assert_eq!(backup_res.backups.len(), 1);

        // 3. Remove `layout.saves` completely so startup `slots` is empty, then RestoreBackup via headless Nav!
        std::fs::remove_dir_all(&layout.saves).unwrap();
        let pre_restore_vm = build_saves_view_model(Some(&layout.saves), Some(&layout));
        assert!(pre_restore_vm.slots().is_empty());
        assert_eq!(pre_restore_vm.backups().len(), 1);

        // On ContinuePage: focus starts at Continue -> Down (Settings) -> Down (Saves) -> Confirm opens SavesPage.
        // With 0 slots and 1 backup, initial SavesFocus is Backup(0); Down moves to RestoreBackup, then two Confirms restore!
        let restored_outcome = run_headless(
            &backup_cfg,
            &[Nav::PagePrev, Nav::PagePrev, Nav::Confirm, Nav::Confirm],
        )
        .unwrap();
        assert_eq!(restored_outcome.snapshot.page, LauncherPage::Saves);
        assert_eq!(restored_outcome.snapshot.saves.slot_count, 1);
        assert_eq!(restored_outcome.snapshot.saves.selected_slot, Some(0));
        assert_eq!(restored_outcome.snapshot.saves.backup_count, 1);
        assert_eq!(restored_outcome.snapshot.saves.selected_backup, Some(0));
        assert_eq!(
            std::fs::read(&nested_file).unwrap(),
            b"nested-oot-save-bytes"
        );
        let saves_mode = std::fs::symlink_metadata(&layout.saves)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(saves_mode, 0o700);
    }
}

#[cfg(unix)]
#[test]
fn launcher_delegates_to_sibling_ui_when_graphical_and_honors_headless_flag() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    let scratch = std::env::temp_dir().join(format!(
        "oot-e2e-gui-exec-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let bin_dir = scratch.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();

    let copied_launcher = bin_dir.join("oot-universal");
    std::fs::copy(env!("CARGO_BIN_EXE_oot-launcher"), &copied_launcher).unwrap();
    std::fs::set_permissions(&copied_launcher, std::fs::Permissions::from_mode(0o755)).unwrap();

    let marker = scratch.join("delegated.txt");
    let sibling_ui = bin_dir.join("oot-launcher-ui");
    let script = format!(
        "#!/bin/sh\nprintf 'ui-args:%s\\n' \"$*\" > '{}'\nexit 0\n",
        marker.display()
    );
    std::fs::write(&sibling_ui, &script).unwrap();
    std::fs::set_permissions(&sibling_ui, std::fs::Permissions::from_mode(0o755)).unwrap();

    // 1. Wayland graphical session with no arguments -> opens GUI (`ui-args:`) per 2026-12-15 owner ruling.
    let no_arg_out = Command::new(&copied_launcher)
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env_remove("DISPLAY")
        .output()
        .unwrap();
    assert!(no_arg_out.status.success(), "{no_arg_out:?}");
    assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), "ui-args:");

    // 2. X11 `DISPLAY` graphical session with `--game-mode` -> execs sibling `oot-launcher-ui` forwarding args.
    let _ = std::fs::remove_file(&marker);
    let x11_out = Command::new(&copied_launcher)
        .arg("--game-mode")
        .env_remove("WAYLAND_DISPLAY")
        .env("DISPLAY", ":0")
        .output()
        .unwrap();
    assert!(x11_out.status.success(), "{x11_out:?}");
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap().trim(),
        "ui-args:--game-mode"
    );

    // 3. Passing `--headless` suppresses delegation even when `WAYLAND_DISPLAY` is set.
    let _ = std::fs::remove_file(&marker);
    let headless_out = Command::new(&copied_launcher)
        .args(["--headless", "--game-mode"])
        .env("WAYLAND_DISPLAY", "wayland-0")
        .output()
        .unwrap();
    assert!(headless_out.status.success(), "{headless_out:?}");
    assert!(!marker.exists(), "--headless must not exec oot-launcher-ui");

    // 4. Unsetting both `WAYLAND_DISPLAY` and `DISPLAY` stays in-process.
    let no_disp = Command::new(&copied_launcher)
        .arg("--game-mode")
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .output()
        .unwrap();
    assert!(no_disp.status.success(), "{no_disp:?}");
    assert!(!marker.exists(), "no display must not exec oot-launcher-ui");

    // 5. Non-executable sibling stays in-process.
    std::fs::set_permissions(&sibling_ui, std::fs::Permissions::from_mode(0o644)).unwrap();
    let non_exec = Command::new(&copied_launcher)
        .arg("--game-mode")
        .env("WAYLAND_DISPLAY", "wayland-0")
        .output()
        .unwrap();
    assert!(non_exec.status.success(), "{non_exec:?}");
    assert!(!marker.exists(), "non-executable sibling must not exec");

    // 6. Symlink sibling stays in-process.
    std::fs::remove_file(&sibling_ui).unwrap();
    let real_target = scratch.join("real-ui");
    std::fs::write(&real_target, &script).unwrap();
    std::fs::set_permissions(&real_target, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(&real_target, &sibling_ui).unwrap();
    let sym_out = Command::new(&copied_launcher)
        .arg("--game-mode")
        .env("WAYLAND_DISPLAY", "wayland-0")
        .output()
        .unwrap();
    assert!(sym_out.status.success(), "{sym_out:?}");
    assert!(!marker.exists(), "symlink sibling must not exec");

    // 7. Missing sibling stays in-process.
    std::fs::remove_file(&sibling_ui).unwrap();
    let missing_out = Command::new(&copied_launcher)
        .arg("--game-mode")
        .env("WAYLAND_DISPLAY", "wayland-0")
        .output()
        .unwrap();
    assert!(missing_out.status.success(), "{missing_out:?}");
    assert!(!marker.exists());

    let _ = std::fs::remove_dir_all(&scratch);
}

#[cfg(target_os = "linux")]
#[test]
fn udmabuf_helpers_attach_hint_only_on_non_ready_failures() {
    use oot_launcher::headless::{
        enrich_session_error_with_udmabuf, udmabuf_remediation_for_session_failure,
    };
    use oot_platform_support::linux_udmabuf::UdmabufStatus;
    use oot_session::ExitClass;

    assert!(udmabuf_remediation_for_session_failure(
        false,
        Some(ExitClass::Clean),
        UdmabufStatus::DeviceMissing
    )
    .is_none());

    assert!(udmabuf_remediation_for_session_failure(
        true,
        Some(ExitClass::Code(1)),
        UdmabufStatus::Ready { size_limit_mb: 64 }
    )
    .is_none());

    let hint = udmabuf_remediation_for_session_failure(
        false,
        Some(ExitClass::Code(1)),
        UdmabufStatus::DeviceMissing,
    )
    .expect("non-zero exit on non-Ready host yields udmabuf hint");
    assert!(hint.contains("modprobe udmabuf"));

    let enriched = enrich_session_error_with_udmabuf(
        Some("runtime launch failed".to_owned()),
        UdmabufStatus::PermissionDenied,
    )
    .unwrap();
    assert!(enriched.contains("usermod -aG kvm"));
}

#[test]
fn cli_production_and_synthetic_setup_flags_parse_and_validate() {
    use oot_launcher::headless::{parse_args, run_headless};

    let dir = TempDir::new("cli-prod-flags");
    let nup = dir.0.join("copy.nup");
    let source = dir.0.join("source-staging");
    let build_root = dir.0.join("build-root");

    let parsed = parse_args(
        [
            "--production-setup",
            "--nup",
            nup.to_str().unwrap(),
            "--source",
            source.to_str().unwrap(),
            "--build-root",
            build_root.to_str().unwrap(),
            "--prepare-shaders",
            "--grant-toolchain-consent",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .unwrap();
    assert!(parsed.production_setup);
    assert!(!parsed.synthetic_setup);
    assert_eq!(parsed.setup_nup.as_deref(), Some(nup.as_path()));
    assert_eq!(
        parsed.source_staging_root.as_deref(),
        Some(source.as_path())
    );
    assert_eq!(parsed.output_root.as_deref(), Some(build_root.as_path()));
    assert!(parsed.prepare_shaders);
    assert!(parsed.grant_toolchain_consent);
    assert!(!parsed.should_delegate_to_gui());

    let conflict = parse_args(
        ["--production-setup", "--synthetic-setup"]
            .into_iter()
            .map(str::to_owned),
    )
    .unwrap_err();
    assert!(matches!(conflict, HeadlessError::Usage(_)));

    let syn_cfg = parse_args(
        [
            "--synthetic-setup",
            "--auto-setup",
            "--nup",
            nup.to_str().unwrap(),
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .unwrap();
    assert!(syn_cfg.synthetic_setup);
    assert!(!syn_cfg.should_delegate_to_gui());
    let syn_outcome = run_headless(&syn_cfg, &[]).unwrap();
    assert!(syn_outcome.snapshot.generation_verified);
    assert_eq!(syn_outcome.snapshot.page, LauncherPage::Continue);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_saves_effect_reports_status_and_import_legacy_saves_handles_missing_and_nonempty() {
    let dir = TempDir::new("linux-saves-wave2b");
    let data = dir.0.join("data");
    let state = dir.0.join("state");
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&state).unwrap();

    // 1. --import-legacy-saves fails cleanly when no legacy `relink` folder exists.
    let missing_err = oot_launcher::headless::run_headless(
        &HeadlessConfig {
            import_legacy_saves: true,
            data_home: Some(data.clone()),
            state_home: Some(state.clone()),
            ..HeadlessConfig::default()
        },
        &[],
    )
    .unwrap_err();
    assert!(matches!(missing_err, HeadlessError::Layout(_)));

    // 2. --import-legacy-saves refuses to overwrite non-empty launcher saves.
    let legacy = data.join("relink");
    let saves = data.join("oot-universal/saves");
    fs::create_dir_all(&legacy).unwrap();
    fs::create_dir_all(&saves).unwrap();
    fs::write(legacy.join("slot1.sav"), b"legacy-save").unwrap();
    fs::write(saves.join("slot1.sav"), b"existing-save").unwrap();

    let nonempty_err = oot_launcher::headless::run_headless(
        &HeadlessConfig {
            import_legacy_saves: true,
            data_home: Some(data.clone()),
            state_home: Some(state.clone()),
            ..HeadlessConfig::default()
        },
        &[],
    )
    .unwrap_err();
    assert!(matches!(nonempty_err, HeadlessError::Layout(_)));
    assert_eq!(fs::read(saves.join("slot1.sav")).unwrap(), b"existing-save");

    // 3. AppEffect::Saves reports save-root / backup / sync status in render_state and CLI stdout.
    let out_state = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
        .arg("--verified")
        .arg("--print-state")
        .arg("--data-home")
        .arg(&data)
        .arg("--state-home")
        .arg(&state)
        .args([
            "--nav", "PagePrev", "--nav", "PagePrev", "--nav", "Confirm", "--nav", "Confirm",
        ])
        .output()
        .unwrap();
    assert!(
        out_state.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_state.stderr)
    );
    let state_stdout = String::from_utf8_lossy(&out_state.stdout);
    assert!(
        state_stdout.contains("saves.slot_count=1"),
        "{state_stdout}"
    );
    assert!(
        state_stdout.contains("saves.backup_count=1"),
        "{state_stdout}"
    );
    assert!(
        state_stdout.contains("saves.sync_status=Synced"),
        "{state_stdout}"
    );
    assert!(
        state_stdout.contains("saves_action=backup:1"),
        "{state_stdout}"
    );

    // Without --print-state, CLI still reports `saves_action=...`.
    let out_no_state = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
        .arg("--verified")
        .arg("--data-home")
        .arg(&data)
        .arg("--state-home")
        .arg(&state)
        .args([
            "--nav", "PagePrev", "--nav", "PagePrev", "--nav", "Confirm", "--nav", "Confirm",
        ])
        .output()
        .unwrap();
    assert!(out_no_state.status.success());
    let no_state_stdout = String::from_utf8_lossy(&out_no_state.stdout);
    assert!(
        no_state_stdout.contains("saves_action=backup:1"),
        "{no_state_stdout}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_production_setup_with_prepare_shaders_runs_hook_and_fails_closed() {
    use oot_build_probe::relink_source::{FileHash, PatchEntry, PatchManifest};
    use oot_build_probe::toolchain::ToolchainSpec;
    use oot_contracts::setup_progress::SetupState;
    use oot_copy::nup::crc32_ieee;
    use oot_launcher::headless::run_headless_with_production_setup;
    use oot_launcher::services::ProductionSetupConfig;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;

    const PROGRAM: u64 = 0x0400_4860_24de_c000;
    const VERSION: u32 = 131_072;
    const BUILD: [u8; 4] = [0xe0, 0xf3, 0xcc, 0xfa];
    const HEADER: usize = 0x80;
    const TOC_HEADER: usize = 0x30;
    const TITLE: usize = 0x40;
    const DIR: usize = 24;
    const FILE: usize = 80;
    const TABLE: &[u8] = b"ResourceSizeTable.Product.111.Nin_Ounce_NVN2.rsizetable.zs";
    const REQUIRED_ASSET: &str = "Pack/sub/data.bin";

    fn put32(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn put64(bytes: &mut [u8], at: usize, value: u64) {
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }
    fn sha_hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
    fn raw_zstd_frame(payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(9 + payload.len());
        out.extend_from_slice(&0xFD2F_B528_u32.to_le_bytes());
        out.push(0x20);
        out.push(payload.len() as u8);
        let block_hdr = ((payload.len() as u32) << 3) | 1;
        out.extend_from_slice(&block_hdr.to_le_bytes()[..3]);
        out.extend_from_slice(payload);
        out
    }
    fn npdm() -> Vec<u8> {
        let mut bytes = vec![0; 0x200];
        bytes[..4].copy_from_slice(b"META");
        put32(&mut bytes, 0x70, 0x80);
        put32(&mut bytes, 0x74, 0x40);
        put32(&mut bytes, 0x78, 0xc0);
        put32(&mut bytes, 0x7c, 0x80);
        bytes[0x80..0x84].copy_from_slice(b"ACI0");
        put64(&mut bytes, 0x90, PROGRAM);
        bytes
    }
    fn nso(build: [u8; 4], extra: u8) -> Vec<u8> {
        let mut bytes = vec![extra; 256];
        bytes[..4].copy_from_slice(b"NSO0");
        bytes[0x40..0x44].copy_from_slice(&build);
        bytes
    }
    fn restbl(names: &[(&[u8], u32)]) -> Vec<u8> {
        let mut out = b"RESTBL".to_vec();
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&64u32.to_le_bytes());
        let crc = [(crc32_ieee(b"authored/crc.bin"), 4096u32)];
        out.extend_from_slice(&(crc.len() as u32).to_le_bytes());
        out.extend_from_slice(&(names.len() as u32).to_le_bytes());
        for (c, s) in crc {
            out.extend_from_slice(&c.to_le_bytes());
            out.extend_from_slice(&s.to_le_bytes());
        }
        for &(name, size) in names {
            let mut slot = vec![0u8; 64];
            slot[..name.len()].copy_from_slice(name);
            out.extend_from_slice(&slot);
            out.extend_from_slice(&size.to_le_bytes());
        }
        out
    }
    fn assemble_nup() -> Vec<u8> {
        let table_bytes = raw_zstd_frame(&restbl(&[(REQUIRED_ASSET.as_bytes(), 128)]));
        let dirs: [(&[u8], Vec<u32>); 7] = [
            (b"root", vec![1, 2]),
            (b"exefs", vec![7, 8, 9]),
            (b"romfs", vec![3, 5]),
            (b"System", vec![4]),
            (b"Resource", vec![10]),
            (b"Pack", vec![6]),
            (b"sub", vec![11]),
        ];
        let files: [(&[u8], Vec<u8>); 5] = [
            (b"main", nso(BUILD, 0x11)),
            (b"main.npdm", npdm()),
            (b"sdk", nso([1, 2, 3, 4], 0x22)),
            (TABLE, table_bytes),
            (b"data.bin", b"authored-data".to_vec()),
        ];
        let mut names = Vec::new();
        let mut dir_names = Vec::new();
        for (n, _) in &dirs {
            dir_names.push((names.len(), n.len()));
            names.extend_from_slice(n);
        }
        let mut file_names = Vec::new();
        for (n, _) in &files {
            file_names.push((names.len(), n.len()));
            names.extend_from_slice(n);
        }
        let children: Vec<u32> = dirs.iter().flat_map(|(_, c)| c.iter().copied()).collect();
        let dirs_at = TOC_HEADER + TITLE;
        let files_at = dirs_at + dirs.len() * DIR;
        let children_at = files_at + files.len() * FILE;
        let names_at = children_at + children.len() * 4;
        let toc_size = names_at + names.len();
        let blob = (HEADER + toc_size).next_multiple_of(16);
        let mut bytes = vec![0; blob];
        let mut extents = Vec::new();
        for (_, data) in &files {
            let at = bytes.len().next_multiple_of(16);
            bytes.resize(at, 0);
            extents.push((at as u64, data.len() as u64));
            bytes.extend_from_slice(data);
        }
        bytes[..4].copy_from_slice(b"NUP\x01");
        put64(&mut bytes, 8, HEADER as u64);
        put64(&mut bytes, 16, toc_size as u64);
        put64(&mut bytes, 0x38, blob as u64);
        let total_len = bytes.len() as u64;
        put64(&mut bytes, 0x40, total_len);
        let toc = HEADER;
        bytes[toc..toc + 4].copy_from_slice(b"TOC\x01");
        put32(&mut bytes, toc + 4, 1);
        put64(&mut bytes, toc + 8, dirs.len() as u64);
        put64(&mut bytes, toc + 16, files.len() as u64);
        put64(&mut bytes, toc + 24, names_at as u64);
        put64(&mut bytes, toc + 32, names.len() as u64);
        let title = toc + TOC_HEADER;
        put64(&mut bytes, title, PROGRAM);
        put32(&mut bytes, title + 8, 0);
        put32(&mut bytes, title + 12, 1);
        put32(&mut bytes, title + 16, 2);
        put32(&mut bytes, title + 20, VERSION);
        let mut first = 0u32;
        for (i, (_, ch)) in dirs.iter().enumerate() {
            let off = toc + dirs_at + i * DIR;
            let (no, nl) = dir_names[i];
            put32(&mut bytes, off, no as u32);
            put32(&mut bytes, off + 4, nl as u32);
            put32(&mut bytes, off + 8, first);
            put32(&mut bytes, off + 12, ch.len() as u32);
            first += ch.len() as u32;
        }
        for (i, &c) in children.iter().enumerate() {
            put32(&mut bytes, toc + children_at + i * 4, c);
        }
        bytes[toc + names_at..toc + names_at + names.len()].copy_from_slice(&names);
        for (i, (_, data)) in files.iter().enumerate() {
            let off = toc + files_at + i * FILE;
            let (no, nl) = file_names[i];
            let (offset, size) = extents[i];
            let digest: [u8; 32] = Sha256::digest(data).into();
            put32(&mut bytes, off, no as u32);
            put32(&mut bytes, off + 4, nl as u32);
            put64(&mut bytes, off + 8, size);
            put64(&mut bytes, off + 16, offset);
            put64(&mut bytes, off + 24, size);
            bytes[off + 32..off + 64].copy_from_slice(&digest);
            bytes[off + 64] = 0;
        }
        let digest = Sha256::digest(&bytes[HEADER..HEADER + toc_size]);
        bytes[0x18..0x38].copy_from_slice(&digest);
        bytes
    }
    fn write_exec(path: &std::path::Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args([
                "-c",
                "core.autocrlf=false",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    let root = TempDir::new("prod-shader-e2e");
    let base = &root.0;
    let nup_path = base.join("copy.nup");
    fs::write(&nup_path, assemble_nup()).unwrap();

    let repo = base.join("repo");
    fs::create_dir_all(repo.join("nx2")).unwrap();
    git(&repo, &["init", "-q"]);
    let before = "# donor\nV=1\n";
    let after = "# donor\nV=2\n";
    let patch_text = "diff --git a/nx2/make_game.py b/nx2/make_game.py\n--- a/nx2/make_game.py\n+++ b/nx2/make_game.py\n@@ -1,2 +1,2 @@\n # donor\n-V=1\n+V=2\n";
    fs::write(repo.join("nx2/make_game.py"), before).unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "pin"]);
    let pin = git(&repo, &["rev-parse", "HEAD"]);
    let patch_dir = base.join("patches");
    fs::create_dir_all(&patch_dir).unwrap();
    fs::write(patch_dir.join("0001.patch"), patch_text).unwrap();
    let manifest = PatchManifest {
        pin,
        patches: vec![PatchEntry {
            name: "0001.patch".to_owned(),
            sha256: sha_hex(patch_text.as_bytes()),
            before: vec![FileHash {
                path: "nx2/make_game.py".to_owned(),
                sha256: sha_hex(before.as_bytes()),
            }],
            after: vec![FileHash {
                path: "nx2/make_game.py".to_owned(),
                sha256: sha_hex(after.as_bytes()),
            }],
        }],
    };

    let bin_dir = base.join("bin");
    let clang_body = "case \"$1\" in --version) echo 'clang version 22.1.8';; -dumpmachine) echo x86_64-unknown-linux-gnu;; *) exit 3;; esac";
    write_exec(&bin_dir.join("clang"), clang_body);
    write_exec(&bin_dir.join("clang++"), clang_body);
    write_exec(&bin_dir.join("ld.lld"), "echo 'LLD 22.1.8'");
    write_exec(
        &bin_dir.join("pkg-config"),
        "case \"$2\" in sdl2) echo 2.32.74;; *) echo 60.26.103;; esac",
    );
    write_exec(&bin_dir.join("df"), "echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\necho 'fake 999999999 1 80000000 1% /fake'");

    fn host_tool(name: &str) -> PathBuf {
        let path_var = std::env::var_os("PATH").expect("PATH must be set");
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return candidate;
            }
        }
        panic!("required host POSIX utility `{name}` not found on PATH");
    }
    fn elf_so(salt: u8) -> Vec<u8> {
        let kinds: &[u32] = &[1, 2];
        let table_end = 64 + 56 * kinds.len();
        let total = table_end + 16;
        let mut bytes = vec![0_u8; total];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[6] = 1;
        bytes[16..18].copy_from_slice(&3_u16.to_le_bytes());
        bytes[18..20].copy_from_slice(&62_u16.to_le_bytes());
        bytes[20..24].copy_from_slice(&1_u32.to_le_bytes());
        bytes[32..40].copy_from_slice(&64_u64.to_le_bytes());
        bytes[52..54].copy_from_slice(&64_u16.to_le_bytes());
        bytes[54..56].copy_from_slice(&56_u16.to_le_bytes());
        bytes[56..58].copy_from_slice(&(kinds.len() as u16).to_le_bytes());
        for (index, kind) in kinds.iter().enumerate() {
            let at = 64 + 56 * index;
            bytes[at..at + 4].copy_from_slice(&kind.to_le_bytes());
            bytes[at + 32..at + 40].copy_from_slice(&(total as u64).to_le_bytes());
            bytes[at + 40..at + 48].copy_from_slice(&(total as u64).to_le_bytes());
        }
        bytes[total - 1] = salt;
        bytes
    }

    let relink_src = base.join("fake-relink");
    fs::copy(host_tool("true"), &relink_src).unwrap();
    fs::set_permissions(&relink_src, fs::Permissions::from_mode(0o755)).unwrap();
    let image_src = base.join("fake-image.bin");
    fs::write(&image_src, b"image-payload").unwrap();
    let vk_src = base.join("fake-relink_vk.so");
    fs::write(&vk_src, elf_so(2)).unwrap();

    write_exec(
        &bin_dir.join("python3"),
        &format!(
            "if [ \"${{1:-}}\" = \"-I\" ] && [ \"${{2:-}}\" = \"-c\" ]; then\n\
             echo 'python 3 14'\n\
             shift 3\n\
             for m in \"$@\"; do\n\
               if [ \"$m\" = \"unicorn\" ]; then echo \"missing $m\"; else echo \"ok $m\"; fi\n\
             done\n\
             exit 0\n\
             fi\n\
             out=\"\"\n\
             while [ $# -gt 0 ]; do case \"$1\" in --out) out=\"$2\"; shift 2;; *) shift;; esac; done\n\
             '{}' -p \"$out/romfs\"\n\
             '{}' '{}' \"$out/relink\"\n\
             '{}' 0755 \"$out/relink\"\n\
             '{}' '{}' \"$out/relink_vk.so\"\n\
             '{}' '{}' \"$out/image.bin\"\n\
             echo '@@done'\n",
            host_tool("mkdir").display(),
            host_tool("cp").display(),
            relink_src.display(),
            host_tool("chmod").display(),
            host_tool("cp").display(),
            vk_src.display(),
            host_tool("cp").display(),
            image_src.display(),
        ),
    );

    let rx_cpm = base.join("rx_cpm");
    for rel in [
        "vk/include/vulkan/vulkan.h",
        "sp/include/spirv/unified1/spirv.h",
        "vma/include/vk_mem_alloc.h",
    ] {
        let hp = rx_cpm.join(rel);
        fs::create_dir_all(hp.parent().unwrap()).unwrap();
        fs::write(hp, "").unwrap();
    }
    let work_dir = base.join("work");
    fs::create_dir_all(&work_dir).unwrap();
    let cpuinfo = base.join("cpuinfo");
    fs::write(&cpuinfo, "flags : fpu sse4_2 avx avx2 bmi2\n").unwrap();
    let mut tc = ToolchainSpec::new(vec![bin_dir], rx_cpm, work_dir);
    tc.cpuinfo_path = cpuinfo;

    let output_root = base.join("build-root");
    let data = base.join("data");
    let state = base.join("state");
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&state).unwrap();

    let prod_cfg = ProductionSetupConfig::new(
        base.join("extracted"),
        tc,
        repo.join(".git"),
        manifest,
        patch_dir,
        base.join("source-staging"),
        output_root.clone(),
    );

    // 1. Happy path with --prepare-shaders runs RuntimeShaderPrepHook and verifies generation.
    let ok_cfg = HeadlessConfig {
        auto_setup: true,
        production_setup: true,
        prepare_shaders: true,
        setup_nup: Some(nup_path.clone()),
        data_home: Some(data.clone()),
        state_home: Some(state.clone()),
        ..HeadlessConfig::default()
    };
    let ok = run_headless_with_production_setup(&ok_cfg, &[], prod_cfg.clone()).unwrap();
    assert!(
        ok.snapshot.generation_verified,
        "setup failed: {:?}",
        ok.snapshot.setup_view
    );
    assert_eq!(ok.snapshot.page, LauncherPage::Continue);
    // RuntimeShaderPrepHook creates `<generation>/cache` when invoked.
    let gen_dir = fs::read_dir(&output_root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.is_dir())
        .expect("verified generation directory");
    assert!(
        gen_dir.join("cache").is_dir(),
        "RuntimeShaderPrepHook must have created <generation>/cache"
    );

    // 2. Failing --prepare-shaders hook fails closed and preserves prior published generation.
    let prior_gen = output_root.join("generation-prior");
    fs::create_dir_all(&prior_gen).unwrap();
    fs::write(prior_gen.join("sentinel.txt"), b"keep-me").unwrap();
    fs::copy(host_tool("false"), &relink_src).unwrap();
    fs::set_permissions(&relink_src, fs::Permissions::from_mode(0o755)).unwrap();

    // Remove previously built generation so a fresh generation is built and then fails shader prep.
    for entry in fs::read_dir(&output_root).unwrap() {
        let p = entry.unwrap().path();
        if p != prior_gen {
            let _ = fs::remove_dir_all(&p);
        }
    }

    let fail_out = run_headless_with_production_setup(&ok_cfg, &[], prod_cfg).unwrap();
    assert!(!fail_out.snapshot.generation_verified);
    assert!(matches!(fail_out.snapshot.setup, SetupState::Failed { .. }));
    assert_eq!(
        fs::read(prior_gen.join("sentinel.txt")).unwrap(),
        b"keep-me"
    );
    let remaining: Vec<_> = fs::read_dir(&output_root)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(
        remaining.len(),
        1,
        "failed generation must be cleaned up: {remaining:?}"
    );
}

#[test]
fn cross_platform_continue_without_runtime_and_windows_path_redaction_behave_consistently() {
    use oot_launcher::headless::redact_host_paths;

    #[cfg(any(target_os = "linux", windows))]
    {
        use oot_launcher::headless::run_headless;

        let dir = TempDir::new("xplat-missing-runtime");
        let data = dir.0.join("data");
        let state = dir.0.join("state");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&state).unwrap();

        let err = run_headless(
            &HeadlessConfig {
                verified: true,
                trigger_continue: true,
                data_home: Some(data),
                state_home: Some(state),
                runtime: None,
                ..HeadlessConfig::default()
            },
            &[],
        )
        .unwrap_err();
        assert!(matches!(err, HeadlessError::MissingRuntimePath));
    }

    for sample in [
        r"save step failed: C:\Users\ExamplePlayer\AppData\Roaming\OOT-Universal\saves\slot1.sav",
        r"I/O error: \\fileserver\share\OOT-Universal\state\save.lock",
    ] {
        let redacted = redact_host_paths(sample);
        assert!(!redacted.contains("ExamplePlayer"), "{redacted}");
        assert!(!redacted.contains("fileserver"), "{redacted}");
        assert!(!redacted.contains('\\'), "{redacted}");
    }
}

#[cfg(windows)]
mod windows_e2e {
    use super::*;
    use oot_contracts::continue_session::{
        ContinueSession, Effect as SessionEffect, Event as SessionEvent,
    };
    use oot_contracts::SaveSyncStatus;
    use oot_launcher::headless::{
        build_saves_view_model, execute_saves_effect, init_settings_service,
        prepare_windows_session_invocation, resolve_user_dir_for_config,
        resolve_windows_layout_for_config, run_windows_session_push_blocking,
    };
    use oot_launcher::services::SettingsStore;

    /// Writes a minimal `.cmd` fake runtime script on Windows for CLI Continue tests.
    fn write_windows_fake_runtime(path: &std::path::Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("@echo off\r\n{body}\r\n")).unwrap();
    }

    #[test]
    fn windows_layout_settings_store_saves_effects_and_push_retry_round_trip() {
        let dir = TempDir::new("win-layout-saves");
        let data = dir.0.join("LocalData");
        let cfg_home = dir.0.join("LocalCfg");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&cfg_home).unwrap();

        // 1. `--data-home` without `--state-home` defaults state_dir to `<data_home>\OOT-Universal\state`.
        let cfg = HeadlessConfig {
            config_home: Some(cfg_home.clone()),
            data_home: Some(data.clone()),
            ..HeadlessConfig::default()
        };
        let layout = resolve_windows_layout_for_config(&cfg)
            .expect("resolve windows layout")
            .expect("layout present");
        assert_eq!(layout.saves, data.join(r"OOT-Universal\saves"));
        assert_eq!(layout.backups, data.join(r"OOT-Universal\save-backups"));
        assert_eq!(layout.state_dir, data.join(r"OOT-Universal\state"));

        let user_dir = resolve_user_dir_for_config(&cfg, Some(&layout));
        assert_eq!(user_dir.as_deref(), Some(layout.saves.as_path()));

        // 2. `init_settings_service` uses `SettingsStore::WindowsLocalAppData(Some(cfg_home))`.
        let mut settings_svc = init_settings_service(&cfg, user_dir.as_deref())
            .expect("init settings")
            .expect("settings service active");
        assert!(matches!(
            settings_svc.store(),
            SettingsStore::WindowsLocalAppData(Some(_))
        ));
        settings_svc
            .apply(oot_contracts::Settings::default())
            .expect("persist settings");
        assert!(cfg_home.join(r"OOT-Universal\settings.json").is_file());

        // 3. Nested save backup, non-reparse directory restore, RetrySync, and push retry.
        layout.ensure_layout().unwrap();
        let nested = layout.saves.join(r"nand\user\save\slot1.sav");
        fs::create_dir_all(nested.parent().unwrap()).unwrap();
        fs::write(&nested, b"ocarina-win-v1").unwrap();

        let vm_before = build_saves_view_model(Some(&layout.saves), Some(&layout));
        assert_eq!(vm_before.slots().len(), 1);
        assert!(!vm_before.slots()[0].has_backup);

        let backup_res = execute_saves_effect(
            oot_contracts::SavesEffect::BackupSlot { slot_index: 0 },
            SaveSyncStatus::Synced,
            Some(&layout),
        )
        .unwrap();
        assert_eq!(backup_res.summary, "backup:1");
        assert_eq!(backup_res.backups.len(), 1);

        fs::write(&nested, b"corrupted-win-v2").unwrap();
        let restore_res = execute_saves_effect(
            oot_contracts::SavesEffect::RestoreBackup { backup_index: 0 },
            SaveSyncStatus::Synced,
            Some(&layout),
        )
        .unwrap();
        assert_eq!(restore_res.summary, "restore:1");
        assert_eq!(fs::read(&nested).unwrap(), b"ocarina-win-v1");

        oot_saves::write_session_state_atomic(
            &layout.session_state,
            &oot_saves::RelaySessionState {
                pending_push: true,
                ..Default::default()
            },
        )
        .unwrap();
        let retry_res = execute_saves_effect(
            oot_contracts::SavesEffect::RetrySync,
            SaveSyncStatus::PendingPush,
            Some(&layout),
        )
        .unwrap();
        assert_eq!(retry_res.sync_status, SaveSyncStatus::OfflineDeferred);

        let Some(SessionEffect::Pull { operation: op }) = ContinueSession::new().start().ok()
        else {
            panic!("expected Pull operation id");
        };
        let push_out = run_windows_session_push_blocking(&layout, op);
        assert_eq!(
            push_out.event,
            SessionEvent::PushCompleted { operation: op }
        );
        assert_eq!(push_out.sync_status, SaveSyncStatus::OfflineDeferred);

        let game_gen = dir.0.join("game");
        fs::create_dir_all(game_gen.join("bin")).unwrap();
        let binned_exe = game_gen.join(r"bin\relink-game.exe");
        fs::write(&binned_exe, b"MZ-fake-relink-game").unwrap();
        let resolved_exe = oot_launcher::headless::resolve_generation_runtime_executable(&game_gen);
        assert_eq!(resolved_exe, binned_exe);
        let inv = prepare_windows_session_invocation(
            &resolved_exe,
            &layout,
            Some(&settings_svc),
            &oot_contracts::Settings::default(),
        )
        .unwrap();
        assert_eq!(inv.executable, binned_exe);
    }

    #[test]
    fn windows_cli_continue_sanitizes_fossilize_env_and_delivers_settings() {
        let dir = TempDir::new("win-cli-continue");
        let data = dir.0.join("DataHome");
        let state = dir.0.join("StateHome");
        let cfg_home = dir.0.join("ConfigHome");
        let game = dir.0.join("game");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&cfg_home).unwrap();
        fs::create_dir_all(game.join("romfs")).unwrap();

        let runtime = game.join("fake-runtime.cmd");
        write_windows_fake_runtime(
            &runtime,
            ">env_seen.txt echo %ENABLE_VK_LAYER_VALVE_steam_fossilize_1%:%STEAM_DISABLE_SHADER_PRECACHE%:%HOS_FPS_CAP%:%RELINK_NO_UPDATE_CHECK%\r\nexit /b 0",
        );

        let script = "Menu\nDown\nDown\nDown\nDown\nConfirm\nDown\nDown\nConfirm\n";
        let mut child = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .env("SteamAppId", "12345")
            .env("ENABLE_VK_LAYER_VALVE_steam_fossilize_1", "1")
            .arg("--verified")
            .arg("--stdin")
            .arg("--continue")
            .arg("--print-state")
            .arg("--config-home")
            .arg(&cfg_home)
            .arg("--data-home")
            .arg(&data)
            .arg("--state-home")
            .arg(&state)
            .arg("--runtime")
            .arg(&runtime)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("session_report.exit=Clean"), "{stdout}");
        assert!(
            stdout.contains("continue_card.sync_status=OfflineDeferred"),
            "{stdout}"
        );
        assert_eq!(
            fs::read_to_string(game.join("env_seen.txt"))
                .unwrap()
                .trim(),
            "0:1:30:1"
        );
        assert!(cfg_home.join(r"OOT-Universal\settings.json").is_file());
    }
}

#[test]
fn cross_platform_windows_generation_runtime_resolver_prioritizes_relink_game_exe_and_fails_closed()
{
    use oot_launcher::headless::{
        resolve_generation_runtime_executable, resolve_windows_game_executable,
        resolve_windows_generation_runtime_executable,
    };
    use std::io::ErrorKind;

    let dir = TempDir::new("win-gen-exe");
    let gen_dir = dir.0.join("generation-01");
    fs::create_dir_all(gen_dir.join("bin")).unwrap();

    // Missing all candidates: raw resolver returns NotFound; runtime helper defaults to `relink-game.exe`.
    assert_eq!(
        resolve_windows_game_executable(&gen_dir)
            .unwrap_err()
            .kind(),
        ErrorKind::NotFound
    );
    assert_eq!(
        resolve_windows_generation_runtime_executable(&gen_dir),
        gen_dir.join("relink-game.exe")
    );

    let direct = gen_dir.join("relink-game.exe");
    let in_bin = gen_dir.join("bin").join("relink-game.exe");
    let legacy = gen_dir.join("relink.exe");
    fs::write(&direct, b"MZ-direct").unwrap();
    fs::write(&in_bin, b"MZ-in-bin").unwrap();
    fs::write(&legacy, b"MZ-legacy").unwrap();

    // 1. `<gen>/relink-game.exe` has top priority.
    assert_eq!(
        resolve_windows_generation_runtime_executable(&gen_dir),
        direct
    );

    // 2. `<gen>/bin/relink-game.exe` is second priority.
    fs::remove_file(&direct).unwrap();
    assert_eq!(
        resolve_windows_generation_runtime_executable(&gen_dir),
        in_bin
    );

    // 3. `<gen>/relink.exe` is third priority.
    fs::remove_file(&in_bin).unwrap();
    assert_eq!(
        resolve_windows_generation_runtime_executable(&gen_dir),
        legacy
    );

    // 4. Platform-dispatched `resolve_generation_runtime_executable` returns `relink` on non-Windows
    // and the resolved Windows executable on Windows.
    #[cfg(not(windows))]
    assert_eq!(
        resolve_generation_runtime_executable(&gen_dir),
        gen_dir.join("relink")
    );
    #[cfg(windows)]
    assert_eq!(resolve_generation_runtime_executable(&gen_dir), legacy);

    // 5. Poisoned symlink in `bin/relink-game.exe` must NOT fall through to `relink.exe`;
    // `resolve_windows_generation_runtime_executable` defaults back to `<gen>/relink-game.exe`.
    #[cfg(unix)]
    {
        let outside = dir.0.join("outside.exe");
        fs::write(&outside, b"MZ-outside").unwrap();
        std::os::unix::fs::symlink(&outside, &in_bin).unwrap();
        assert_eq!(
            resolve_windows_game_executable(&gen_dir)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            resolve_windows_generation_runtime_executable(&gen_dir),
            direct
        );
    }
}
