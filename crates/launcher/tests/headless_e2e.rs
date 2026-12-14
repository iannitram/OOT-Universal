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
}
