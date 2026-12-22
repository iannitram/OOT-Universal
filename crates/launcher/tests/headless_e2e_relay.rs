//! Headless launcher E2E tests for `SelectedRelayBackend` wiring (`D12`/`D13`).

use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use oot_launcher::headless::{
    parse_args, resolve_save_relay_env_from, HeadlessConfig, HeadlessError,
};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        #[cfg(windows)]
        let base = std::env::temp_dir();
        #[cfg(not(windows))]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let dir = base.join(format!(
            "oot-headless-relay-{prefix}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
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
fn cli_and_env_parsing_for_save_relay_flags() {
    let dir = TempDir::new("cli-parse");
    let bin = dir.0.join("save-relay");
    let manifest = dir.0.join("manifest.json");
    let sha = "a".repeat(64);

    let cfg = parse_args([
        "--save-relay-bin".to_owned(),
        bin.to_string_lossy().into_owned(),
        "--save-relay-sha256".to_owned(),
        sha.to_ascii_uppercase(),
        "--save-relay-manifest".to_owned(),
        manifest.to_string_lossy().into_owned(),
    ])
    .unwrap();
    let relay = cfg.save_relay.expect("save_relay should be populated");
    assert_eq!(relay.binary_path, bin);
    assert_eq!(relay.expected_sha256, sha);
    assert_eq!(relay.manifest_path.as_deref(), Some(manifest.as_path()));

    // Missing --save-relay-sha256 fails closed
    let err = parse_args([
        "--save-relay-bin".to_owned(),
        bin.to_string_lossy().into_owned(),
    ])
    .unwrap_err();
    assert!(matches!(err, HeadlessError::Usage(_)));

    // Bad SHA-256 format fails closed
    let bad_sha = parse_args([
        "--save-relay-bin".to_owned(),
        bin.to_string_lossy().into_owned(),
        "--save-relay-sha256".to_owned(),
        "xyz".to_owned(),
    ])
    .unwrap_err();
    assert!(matches!(bad_sha, HeadlessError::Usage(_)));

    // Env resolution populates save_relay when CLI did not set it
    let mut env_cfg = HeadlessConfig::default();
    resolve_save_relay_env_from(
        &mut env_cfg,
        Some(bin.as_os_str()),
        Some(OsStr::new(&sha)),
        None,
    )
    .unwrap();
    assert_eq!(
        env_cfg.save_relay.as_ref().map(|r| r.binary_path.as_path()),
        Some(bin.as_path())
    );

    // Partial env fails closed
    let mut partial_cfg = HeadlessConfig::default();
    let partial_err =
        resolve_save_relay_env_from(&mut partial_cfg, Some(bin.as_os_str()), None, None)
            .unwrap_err();
    assert!(matches!(partial_err, HeadlessError::Usage(_)));
}

#[test]
fn bundled_save_relay_auto_discovery_covers_all_desktop_layouts_and_fail_closed() {
    use oot_launcher::headless::try_resolve_bundled_save_relay;
    use oot_saves::sha256_hex_bytes;

    // 1. Linux: bin/save-relay + bin/save-relay.sha256
    let linux_dir = TempDir::new("auto-linux");
    let linux_bin = linux_dir.0.join("bin");
    fs::create_dir_all(&linux_bin).unwrap();
    let linux_launcher = linux_bin.join("oot-universal");
    let linux_relay = linux_bin.join("save-relay");
    let linux_bytes = b"linux-bundled-relay";
    let linux_sha = sha256_hex_bytes(linux_bytes);
    fs::write(&linux_launcher, b"launcher").unwrap();
    fs::write(&linux_relay, linux_bytes).unwrap();
    fs::write(
        linux_bin.join("save-relay.sha256"),
        format!("{linux_sha}  save-relay\n"),
    )
    .unwrap();
    let mut cfg = HeadlessConfig::default();
    try_resolve_bundled_save_relay(&mut cfg, Some(&linux_launcher)).unwrap();
    assert_eq!(
        cfg.save_relay.as_ref().map(|r| r.binary_path.as_path()),
        Some(linux_relay.as_path())
    );
    assert_eq!(
        cfg.save_relay.as_ref().map(|r| r.expected_sha256.as_str()),
        Some(linux_sha.as_str())
    );

    // 2. Windows: oot-universal.exe -> save-relay.exe + save-relay.exe.sha256
    let win_dir = TempDir::new("auto-win");
    let win_launcher = win_dir.0.join("oot-universal.exe");
    let win_relay = win_dir.0.join("save-relay.exe");
    let win_bytes = b"windows-bundled-relay";
    let win_sha = sha256_hex_bytes(win_bytes);
    fs::write(&win_launcher, b"launcher").unwrap();
    fs::write(&win_relay, win_bytes).unwrap();
    fs::write(
        win_dir.0.join("save-relay.exe.sha256"),
        format!("{win_sha}  save-relay.exe\n"),
    )
    .unwrap();
    let mut win_cfg = HeadlessConfig::default();
    try_resolve_bundled_save_relay(&mut win_cfg, Some(&win_launcher)).unwrap();
    assert_eq!(
        win_cfg.save_relay.as_ref().map(|r| r.binary_path.as_path()),
        Some(win_relay.as_path())
    );

    // 3. macOS: Contents/MacOS/save-relay + Contents/Resources/save-relay.sha256
    let mac_dir = TempDir::new("auto-mac");
    let mac_macos = mac_dir.0.join("OOT Universal.app/Contents/MacOS");
    let mac_res = mac_dir.0.join("OOT Universal.app/Contents/Resources");
    fs::create_dir_all(&mac_macos).unwrap();
    fs::create_dir_all(&mac_res).unwrap();
    let mac_launcher = mac_macos.join("oot-universal");
    let mac_relay = mac_macos.join("save-relay");
    let mac_bytes = b"macos-bundled-relay";
    let mac_sha = sha256_hex_bytes(mac_bytes);
    fs::write(&mac_launcher, b"launcher").unwrap();
    fs::write(&mac_relay, mac_bytes).unwrap();
    fs::write(
        mac_res.join("save-relay.sha256"),
        format!("{mac_sha}  ../MacOS/save-relay\n"),
    )
    .unwrap();
    let mut mac_cfg = HeadlessConfig::default();
    try_resolve_bundled_save_relay(&mut mac_cfg, Some(&mac_launcher)).unwrap();
    assert_eq!(
        mac_cfg.save_relay.as_ref().map(|r| r.binary_path.as_path()),
        Some(mac_relay.as_path())
    );

    // 4. Tampered binary fails closed with M10 host-path redaction
    let tamper_dir = TempDir::new("auto-tamper");
    let tamper_launcher = tamper_dir.0.join("oot-universal");
    let tamper_relay = tamper_dir.0.join("save-relay");
    fs::write(&tamper_launcher, b"launcher").unwrap();
    fs::write(&tamper_relay, b"tampered-bytes").unwrap();
    fs::write(
        tamper_dir.0.join("save-relay.sha256"),
        format!("{linux_sha}  save-relay\n"),
    )
    .unwrap();
    let mut tamper_cfg = HeadlessConfig::default();
    let err = try_resolve_bundled_save_relay(&mut tamper_cfg, Some(&tamper_launcher)).unwrap_err();
    assert!(matches!(err, HeadlessError::Saves(_)));
    assert!(
        !err.to_string().contains(tamper_dir.0.to_str().unwrap()),
        "M10 violation: raw host path leaked in error: {err}"
    );
}

#[cfg(target_os = "linux")]
mod linux_e2e {
    use super::*;
    use oot_contracts::continue_session::{
        ContinueSession, Effect as SessionEffect, Event as SessionEvent, OperationId,
    };
    use oot_contracts::{SaveSyncFailure, SaveSyncStatus, SavesEffect};
    use oot_launcher::headless::{
        execute_saves_effect_with_relay, resolve_linux_layout_for_config, run_headless,
        run_linux_session_push_blocking_with_relay,
    };
    use oot_saves::{sha256_hex_file, RelayBackendConfig, DEFAULT_MAX_BINARY_BYTES};
    use std::os::unix::fs::PermissionsExt;

    fn write_fake_runtime(path: &PathBuf) {
        fs::write(path, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn install_fake_save_relay(into_dir: &std::path::Path) -> PathBuf {
        let src = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../saves/tests/fixtures/fake-save-relay/save-relay");
        let dst = into_dir.join("save-relay");
        fs::copy(&src, &dst).unwrap();
        fs::set_permissions(&dst, fs::Permissions::from_mode(0o755)).unwrap();
        dst
    }

    fn sample_operation_id() -> OperationId {
        let mut session = ContinueSession::new();
        let SessionEffect::Pull { operation } = session.start().unwrap() else {
            panic!("expected Pull effect with OperationId");
        };
        operation
    }

    #[test]
    fn headless_continue_fails_closed_on_bad_save_relay_sha256() {
        let dir = TempDir::new("bad-sha");
        let data_home = dir.0.join("data");
        let state_home = dir.0.join("state");
        let config_home = dir.0.join("config");
        let runtime = dir.0.join("relink");
        let fake_relay = dir.0.join("tampered-save-relay");
        fs::create_dir_all(&data_home).unwrap();
        fs::create_dir_all(&state_home).unwrap();
        fs::create_dir_all(&config_home).unwrap();
        write_fake_runtime(&runtime);
        fs::write(&fake_relay, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&fake_relay, fs::Permissions::from_mode(0o755)).unwrap();

        let cfg = HeadlessConfig {
            trigger_continue: true,
            verified: true,
            config_home: Some(config_home),
            data_home: Some(data_home),
            state_home: Some(state_home),
            runtime: Some(runtime),
            save_relay: Some(RelayBackendConfig::new(&fake_relay, "0".repeat(64))),
            ..HeadlessConfig::default()
        };

        let err = run_headless(&cfg, &[]).unwrap_err();
        assert!(matches!(err, HeadlessError::Saves(_)));
        let msg = err.to_string();
        assert!(
            !msg.contains(dir.0.to_str().unwrap()),
            "M10 violation: raw host path leaked in error: {msg}"
        );

        // Push retry also fails closed without leaking host paths
        let layout = resolve_linux_layout_for_config(&cfg).unwrap().unwrap();
        layout.ensure_layout().unwrap();
        let op = sample_operation_id();
        let push_out =
            run_linux_session_push_blocking_with_relay(&layout, op, cfg.save_relay.as_ref());
        assert_eq!(push_out.event, SessionEvent::PushFailed { operation: op });
        assert_eq!(
            push_out.sync_status,
            SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable)
        );
        let push_err = push_out.error.unwrap();
        assert!(!push_err.contains(dir.0.to_str().unwrap()));
    }

    #[test]
    fn headless_continue_and_retry_sync_use_verified_fake_save_relay_cli() {
        let dir = TempDir::new("live-cli");
        let data_home = dir.0.join("data");
        let state_home = dir.0.join("state");
        let config_home = dir.0.join("config");
        let relay_state = dir.0.join("relay-state");
        let runtime = dir.0.join("relink");
        fs::create_dir_all(&data_home).unwrap();
        fs::create_dir_all(&state_home).unwrap();
        fs::create_dir_all(&config_home).unwrap();
        fs::create_dir_all(&relay_state).unwrap();
        write_fake_runtime(&runtime);

        let exe = install_fake_save_relay(&dir.0);
        let (exe_sha, _) = sha256_hex_file(&exe, DEFAULT_MAX_BINARY_BYTES).unwrap();

        // Script fake save-relay to report in-sync status (rev 3)
        let status_out = r#"{"ok":true,"command":"status","data":{"game":"oot-universal","service":"nextcloud","reachable":true,"would":"noop","server":{"device":"linux-host","time":"2026-12-17T10:00:00Z","revision":3},"local":{"device":"linux-host","time":"2026-12-17T10:00:00Z","revision":3},"last_synced_revision":3,"local_changed":false,"message":"in sync"}}"#;
        fs::write(relay_state.join("status.out"), status_out).unwrap();
        fs::write(relay_state.join("status.code"), "0").unwrap();

        let relay_cfg = RelayBackendConfig::new(&exe, &exe_sha)
            .with_env("FAKE_RELAY_DIR", relay_state.to_str().unwrap());

        let cfg = HeadlessConfig {
            trigger_continue: true,
            verified: true,
            config_home: Some(config_home),
            data_home: Some(data_home),
            state_home: Some(state_home),
            runtime: Some(runtime),
            save_relay: Some(relay_cfg.clone()),
            ..HeadlessConfig::default()
        };

        let outcome = run_headless(&cfg, &[]).unwrap();
        let summary = outcome.session_summary.expect("session summary present");
        assert_eq!(summary.exit, "Clean");
        assert_eq!(summary.sync_status, SaveSyncStatus::Synced);
        assert!(summary.error.is_none());

        let calls = fs::read_to_string(relay_state.join("calls.log")).unwrap_or_default();
        assert!(
            calls
                .lines()
                .any(|line| line.starts_with("status oot-universal ")),
            "expected fake save-relay status invocation, got: {calls:?}"
        );

        // SavesEffect::RetrySync with verified relay also succeeds cleanly
        let layout = resolve_linux_layout_for_config(&cfg).unwrap().unwrap();
        let retry_res = execute_saves_effect_with_relay(
            SavesEffect::RetrySync,
            SaveSyncStatus::OfflineDeferred,
            Some(&relay_cfg),
            Some(&layout),
        )
        .unwrap();
        assert_eq!(retry_res.sync_status, SaveSyncStatus::Synced);
    }
}

#[test]
fn builtin_relay_cli_flags_and_hermetic_status_signout_round_trip() {
    use oot_launcher::headless::{
        execute_relay_cli_action, resolve_relay_app_dirs_for_config, RelayCliAction,
    };
    use oot_saves::CloudRelayProvider;

    let dir = TempDir::new("builtin-cli");
    let cfg_home = dir.0.join("cfg");
    let data_home = dir.0.join("data");
    fs::create_dir_all(&cfg_home).unwrap();
    fs::create_dir_all(&data_home).unwrap();

    // 1. --relay-status parses cleanly and suppresses GUI delegation.
    let status_cfg = parse_args([
        "--relay-status".to_owned(),
        "--config-home".to_owned(),
        cfg_home.to_string_lossy().into_owned(),
        "--data-home".to_owned(),
        data_home.to_string_lossy().into_owned(),
    ])
    .unwrap();
    assert_eq!(status_cfg.relay_action, Some(RelayCliAction::Status));
    assert!(!status_cfg.should_delegate_to_gui());

    let out = execute_relay_cli_action(&status_cfg, &RelayCliAction::Status).unwrap();
    assert!(out.contains("relay.provider=Off"), "{out}");
    assert!(!out.contains(&dir.0.to_string_lossy().to_string()), "{out}");

    // 2. --relay-setup-nextcloud validates https:// URL and rejects http://.
    let nc_cfg = parse_args([
        "--relay-setup-nextcloud".to_owned(),
        "https://cloud.example.invalid".to_owned(),
        "player1".to_owned(),
    ])
    .unwrap();
    assert_eq!(
        nc_cfg.relay_action,
        Some(RelayCliAction::SetupNextcloud {
            server_url: "https://cloud.example.invalid".to_owned(),
            user: "player1".to_owned(),
        })
    );
    assert!(parse_args([
        "--relay-setup-nextcloud".to_owned(),
        "http://cloud.example.invalid".to_owned(),
        "player1".to_owned(),
    ])
    .is_err());

    // 3. --relay-signin accepts gdrive and dropbox, rejects unknown providers.
    let gd_cfg = parse_args(["--relay-signin".to_owned(), "gdrive".to_owned()]).unwrap();
    assert_eq!(
        gd_cfg.relay_action,
        Some(RelayCliAction::SignIn {
            provider: CloudRelayProvider::GoogleDrive
        })
    );
    let db_cfg = parse_args(["--relay-signin".to_owned(), "dropbox".to_owned()]).unwrap();
    assert_eq!(
        db_cfg.relay_action,
        Some(RelayCliAction::SignIn {
            provider: CloudRelayProvider::Dropbox
        })
    );
    assert!(parse_args(["--relay-signin".to_owned(), "onedrive".to_owned()]).is_err());

    // 4. Conflicting --relay-* flags fail closed.
    assert!(parse_args(["--relay-status".to_owned(), "--relay-signout".to_owned()]).is_err());

    // 5. Hermetic isolation: single-sided override with allow_host_ambient=false returns None.
    assert!(resolve_relay_app_dirs_for_config(Some(&cfg_home), None, false).is_none());
    assert!(resolve_relay_app_dirs_for_config(None, None, false).is_none());
    assert!(resolve_relay_app_dirs_for_config(Some(&cfg_home), Some(&data_home), false).is_some());

    // 6. --relay-signout succeeds cleanly even when already signed out.
    let signout_out = execute_relay_cli_action(&status_cfg, &RelayCliAction::SignOut).unwrap();
    assert!(signout_out.contains("relay.provider=Off"), "{signout_out}");
}
