// SPDX-License-Identifier: GPL-3.0-only
//! End-to-end integration tests for `oot-launcher` sibling GUI binary delegation.
//!
//! Verifies that headless flags (`--headless`, `--print-state`, `--help`, `-h`) stay
//! in CLI mode, that a verified sibling `oot-launcher-ui` is delegated to on graphical
//! sessions, and that symlinked or missing sibling binaries produce `M10` path-free
//! diagnostics without executing untrusted targets.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

/// Executes `cmd`, retrying transient Linux `ETXTBSY` (`ExecutableFileBusy`) races that
/// occur when a parallel test thread forks while this test just closed a newly written binary.
fn output_retrying_etxtbsy(cmd: &mut Command) -> Output {
    for attempt in 0..20 {
        match cmd.output() {
            Ok(out) => return out,
            Err(err) if err.kind() == io::ErrorKind::ExecutableFileBusy && attempt < 19 => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(err) => panic!("failed to execute command: {err}"),
        }
    }
    unreachable!("loop returns on success or final error")
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        #[cfg(unix)]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap();
        #[cfg(not(unix))]
        let base = std::env::temp_dir();

        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = base.join(format!(
            "oot-launcher-gui-delegation-{tag}-{}-{seq}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn headless_and_help_flags_never_delegate_to_gui() {
    let bin = env!("CARGO_BIN_EXE_oot-launcher");

    let headless_out = Command::new(bin)
        .args(["--headless", "--print-state"])
        .env("OOT_NO_HOST_AUTODISCOVER", "1")
        .env("WAYLAND_DISPLAY", "wayland-0")
        .output()
        .unwrap();
    assert!(
        headless_out.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&headless_out.stderr)
    );
    let stdout = String::from_utf8_lossy(&headless_out.stdout);
    assert!(
        stdout.contains("page="),
        "expected headless state: {stdout}"
    );

    let help_out = Command::new(bin)
        .arg("--help")
        .env("WAYLAND_DISPLAY", "wayland-0")
        .output()
        .unwrap();
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&help_out.stdout),
        String::from_utf8_lossy(&help_out.stderr)
    );
    assert!(
        combined.contains("--headless") || combined.contains("Usage") || combined.contains("usage"),
        "expected CLI help output, got: {combined}"
    );
}

#[test]
fn missing_sibling_gui_binary_emits_path_free_diagnostic_and_falls_back() {
    let dir = TempDir::new("missing-sibling");
    let exe_name = if cfg!(windows) {
        "oot-launcher.exe"
    } else {
        "oot-launcher"
    };
    let copied_launcher = dir.path().join(exe_name);
    fs::copy(env!("CARGO_BIN_EXE_oot-launcher"), &copied_launcher).unwrap();

    let mut cmd = Command::new(&copied_launcher);
    cmd.env("OOT_NO_HOST_AUTODISCOVER", "1")
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("OOT_NO_GUI", "0");
    let out = output_retrying_etxtbsy(&mut cmd);
    assert!(
        out.status.success(),
        "expected clean headless fallback, stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("GUI delegation unavailable"),
        "expected missing sibling diagnostic, got: {stderr}"
    );
    // M10: host directory path must never appear in stderr.
    assert!(
        !stderr.contains(&dir.path().to_string_lossy().to_string()),
        "host path leaked in stderr: {stderr}"
    );
}

#[cfg(unix)]
#[test]
fn unix_graphical_session_delegates_to_verified_sibling_and_refuses_symlinks() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let dir = TempDir::new("unix-delegate");
    let copied_launcher = dir.path().join("oot-launcher");
    let sibling_ui = dir.path().join("oot-launcher-ui");
    fs::copy(env!("CARGO_BIN_EXE_oot-launcher"), &copied_launcher).unwrap();

    // Fake sibling GUI executable echoes a sentinel and forwards args.
    fs::write(
        &sibling_ui,
        "#!/bin/sh\necho \"DELEGATED_TO_GUI args=$*\"\nexit 42\n",
    )
    .unwrap();
    fs::set_permissions(&sibling_ui, fs::Permissions::from_mode(0o755)).unwrap();

    let mut delegated_cmd = Command::new(&copied_launcher);
    delegated_cmd
        .arg("--game-mode")
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env_remove("OOT_NO_GUI");
    let delegated = output_retrying_etxtbsy(&mut delegated_cmd);
    assert_eq!(delegated.status.code(), Some(42));
    let stdout = String::from_utf8_lossy(&delegated.stdout);
    assert!(
        stdout.contains("DELEGATED_TO_GUI args=--game-mode"),
        "unexpected stdout: {stdout}"
    );

    // Passing `--headless` suppresses delegation even when sibling GUI exists.
    let mut headless_cmd = Command::new(&copied_launcher);
    headless_cmd
        .args(["--headless", "--print-state"])
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env_remove("OOT_NO_GUI");
    let headless = output_retrying_etxtbsy(&mut headless_cmd);
    assert!(headless.status.success());
    assert!(!String::from_utf8_lossy(&headless.stdout).contains("DELEGATED_TO_GUI"));

    // Replacing sibling with a symlink must be refused and must NOT execute the target.
    fs::remove_file(&sibling_ui).unwrap();
    let decoy = dir.path().join("decoy-ui");
    fs::write(&decoy, "#!/bin/sh\necho SHOULD_NOT_RUN\nexit 99\n").unwrap();
    fs::set_permissions(&decoy, fs::Permissions::from_mode(0o755)).unwrap();
    symlink(&decoy, &sibling_ui).unwrap();

    let mut symlink_cmd = Command::new(&copied_launcher);
    symlink_cmd
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env_remove("OOT_NO_GUI");
    let symlink_run = output_retrying_etxtbsy(&mut symlink_cmd);
    assert!(symlink_run.status.success());
    assert!(!String::from_utf8_lossy(&symlink_run.stdout).contains("SHOULD_NOT_RUN"));
    let stderr = String::from_utf8_lossy(&symlink_run.stderr);
    assert!(stderr.contains("refusing symlink or reparse point"));
    assert!(!stderr.contains(&dir.path().to_string_lossy().to_string()));
}
