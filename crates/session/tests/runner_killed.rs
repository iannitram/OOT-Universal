//! Kill the launcher while the game runs, alone in its own test binary (the
//! same reason as the save lock's kill test: no sibling test may fork while
//! this one inspects who holds which descriptor).
#![cfg(target_os = "linux")]

use oot_contracts::continue_session::ContinueSession;
use oot_contracts::relink_invocation::RuntimeInvocation;
use oot_contracts::RuntimeLaunchConfig;
use oot_platform_support::linux_launch::ScopeOptions;
use oot_platform_support::linux_paths::resolve_linux_save_layout;
use oot_saves::{
    read_session_state, BackupLimits, LocalOnlyBackend, LockError, PreLaunchOutcome, SaveRootLock,
};
use oot_session::{run_continue, SessionRequest};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

/// Cargo builds examples before running integration tests, but where the test
/// binary sits relative to them depends on the cargo layout, so search upward.
fn helper_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    exe.ancestors()
        .map(|dir| dir.join("examples").join("run_session"))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("run_session example not built near {}", exe.display()))
}

fn wait_for<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        if let Some(value) = probe() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn the_save_lock_outlives_a_killed_launcher_until_the_game_exits() {
    let root = std::env::temp_dir().join(format!("oot-session-kill-{}", std::process::id()));
    let data = root.join("data");
    let state = root.join("state");
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&state).unwrap();
    let layout = resolve_linux_save_layout(
        Some(data.as_os_str()),
        Some(state.as_os_str()),
        Some(root.as_os_str()),
    )
    .unwrap();
    layout.ensure_layout().unwrap();
    fs::write(layout.saves.join("slot.bin"), b"progress").unwrap();

    let game = root.join("game");
    fs::create_dir_all(&game).unwrap();
    let runtime = game.join("fake-runtime");
    // Records its pid, then idles as the game would.
    fs::write(
        &runtime,
        "#!/bin/sh\necho $$ > pid.tmp\nmv pid.tmp pid\nexec sleep 60\n",
    )
    .unwrap();
    fs::set_permissions(&runtime, fs::Permissions::from_mode(0o755)).unwrap();

    let mut launcher = Command::new(helper_path())
        .arg(&data)
        .arg(&state)
        .arg(&runtime)
        .stdout(Stdio::null())
        .spawn()
        .expect("spawn the run_session example");
    let pid = wait_for("the game to start", || {
        fs::read_to_string(game.join("pid")).ok()
    });
    let pid = pid.trim().to_owned();

    assert!(matches!(
        SaveRootLock::acquire(&layout.lock, &layout.saves),
        Err(LockError::Busy)
    ));
    launcher.kill().unwrap(); // SIGKILL: no cleanup code runs.
    launcher.wait().unwrap();

    // The game is still alive, so the lock must still be held.
    assert!(Command::new("kill")
        .args(["-0", &pid])
        .status()
        .unwrap()
        .success());
    assert!(matches!(
        SaveRootLock::acquire(&layout.lock, &layout.saves),
        Err(LockError::Busy)
    ));
    // The launcher died after pre-launch persisted the dirty state.
    assert!(
        read_session_state(&layout.session_state)
            .unwrap()
            .dirty_session
    );

    assert!(Command::new("kill")
        .args(["-9", &pid])
        .status()
        .unwrap()
        .success());
    drop(wait_for("the lock to be released", || {
        SaveRootLock::acquire(&layout.lock, &layout.saves).ok()
    }));

    // The next launch finds the dirty session and takes a crash backup.
    fs::write(&runtime, "#!/bin/sh\nexit 0\n").unwrap();
    let invocation =
        RuntimeInvocation::new(&RuntimeLaunchConfig::default(), &runtime, &layout.saves).unwrap();
    let cancel = AtomicBool::new(false);
    let mut flow = ContinueSession::new();
    let report = run_continue(
        &SessionRequest {
            layout: &layout,
            invocation: &invocation,
            scope: &ScopeOptions::default(),
            limits: BackupLimits::default(),
            cancel: &cancel,
        },
        &mut LocalOnlyBackend::new(BackupLimits::default()),
        &mut flow,
    );
    match report.pre_launch {
        Some(PreLaunchOutcome::LaunchOffline {
            crash_backup: Some(_),
            ..
        }) => {}
        other => panic!("expected a crash backup, got {other:?}"),
    }
    let _ = fs::remove_dir_all(&root);
}
