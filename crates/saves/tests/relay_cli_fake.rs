//! `SaveRelayCli` against an authored scripted fake `save-relay` executable. The fake prints
//! canned envelopes the test writes beforehand; no real binary, network, save or game copy is
//! involved. Unix only: the fake is a shell script.
#![cfg(unix)]

use oot_saves::relay::cli::{RelayCliError, SaveRelayCli};
use oot_saves::relay::envelope::EnvelopeError;
use oot_saves::relay::manifest::provisional;
use oot_saves::{BackupLimits, PreLaunchOutcome, RelayBackend, SaveRelaySession, TransferMode};
use serde_json::{json, Value};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const GAME: &str = "oot-universal";
static NEXT: AtomicU64 = AtomicU64::new(0);

struct Rig {
    root: PathBuf,
    state: PathBuf,
    saves: PathBuf,
    cli: SaveRelayCli,
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn rig() -> Rig {
    let root = std::env::temp_dir().join(format!(
        "oot-relay-cli-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&root);
    let (state, saves) = (root.join("state"), root.join("saves"));
    for dir in [&state, &saves] {
        fs::create_dir_all(dir).unwrap();
    }
    // Run the fixture in place: copying it per test races with other tests' forks (ETXTBSY).
    let exe =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-save-relay/save-relay");
    let mode = fs::metadata(&exe).unwrap().permissions().mode();
    assert!(mode & 0o111 != 0, "fixture must keep its executable bit");
    let manifest = provisional();
    let manifest_path = root.join("manifest.json");
    manifest.write_atomic(&manifest_path).unwrap();
    let cli = SaveRelayCli::new(&exe, &manifest_path, &saves, &manifest)
        .unwrap()
        .with_env("FAKE_RELAY_DIR", state.to_str().unwrap());
    Rig {
        root,
        state,
        saves,
        cli,
    }
}

impl Rig {
    fn script(&self, cmd: &str, body: &[u8], code: i32) {
        fs::write(self.state.join(format!("{cmd}.out")), body).unwrap();
        fs::write(self.state.join(format!("{cmd}.code")), code.to_string()).unwrap();
    }

    fn flag(&self, cmd: &str, ext: &str, content: &str) {
        fs::write(self.state.join(format!("{cmd}.{ext}")), content).unwrap();
    }

    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.state.join("calls.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn side(revision: Value) -> Value {
    json!({"device": "deck-a", "time": "2026-12-01T10:00:00Z", "revision": revision})
}

fn status(would: &str, server: Option<u64>, local: Option<u64>, last: Option<u64>) -> Value {
    json!({
        "game": GAME, "service": "nextcloud", "reachable": would != "offline",
        "would": would,
        "server": server.map(|r| side(json!(r))),
        "local": local.map(|r| side(json!(r))),
        "last_synced_revision": last,
        "local_changed": false,
        "message": "m"
    })
}

fn env_ok(command: &str, data: Value) -> Vec<u8> {
    json!({"ok": true, "command": command, "data": data})
        .to_string()
        .into_bytes()
}

fn status_env(data: Value) -> Vec<u8> {
    env_ok("status", data)
}

fn sync_data(action: &str, revision: Option<u64>) -> Value {
    json!({
        "game": GAME, "action": action, "revision": revision,
        "server": side(json!(7)), "local": null, "backup": null,
        "counts": {"uploaded": 0, "downloaded": 0, "deleted": 0},
        "message": "m", "held": null, "server_card": null, "local_card": null
    })
}

fn failure(command: &str, code: &str) -> Vec<u8> {
    json!({"ok": false, "command": command, "error": {"code": code, "message": "no"}})
        .to_string()
        .into_bytes()
}

#[test]
fn in_sync_status_observes_equal_revisions_with_one_status_call() {
    let mut rig = rig();
    rig.script(
        "status",
        &status_env(status("noop", Some(7), Some(7), Some(7))),
        0,
    );
    let saves = rig.saves.clone();
    let local = rig.cli.observe_local(&saves).unwrap();
    let remote = rig.cli.observe_remote().unwrap();
    assert_eq!(local.as_deref(), Some("7"));
    assert_eq!(remote.revision.as_deref(), Some("7"));
    assert!(remote.online);
    assert!(remote.held.is_none());
    let calls = rig.calls();
    assert_eq!(calls.len(), 1, "{calls:?}");
    let call = &calls[0];
    assert!(
        call.starts_with(&format!("status {GAME} --manifest ")),
        "{call}"
    );
    assert!(call.contains(" --saves-dir "), "{call}");
    assert!(call.ends_with(" --json"), "{call}");
    // The pair is consumed: a later observation asks again.
    rig.cli.observe_remote().unwrap();
    assert_eq!(rig.calls().len(), 2);
}

#[test]
fn a_lone_observation_never_leaks_a_stale_answer_into_a_later_pair() {
    let rig = rig();
    rig.script(
        "status",
        &status_env(status("noop", Some(7), Some(7), Some(7))),
        0,
    );
    let mut cli = rig.cli.clone().with_cache_ttl(Duration::from_millis(100));
    let saves = rig.saves.clone();
    // A lone remote observation (a poll, or a keep-remote resolution) caches the answer.
    cli.observe_remote().unwrap();
    // The game is played; the local side changes before the session observes it again.
    std::thread::sleep(Duration::from_millis(300));
    let mut changed = status("push", Some(7), Some(7), Some(7));
    changed["local_changed"] = json!(true);
    rig.script("status", &status_env(changed), 0);
    let local = cli.observe_local(&saves).unwrap();
    assert_eq!(rig.calls().len(), 2, "the stale answer was reused");
    assert_ne!(local.as_deref(), Some("7"));
}

#[test]
fn observation_order_does_not_matter_for_the_shared_call() {
    let mut rig = rig();
    rig.script(
        "status",
        &status_env(status("noop", Some(7), Some(7), Some(7))),
        0,
    );
    let saves = rig.saves.clone();
    rig.cli.observe_remote().unwrap();
    rig.cli.observe_local(&saves).unwrap();
    assert_eq!(rig.calls().len(), 1);
}

#[test]
fn local_changed_never_looks_agreed() {
    let mut rig = rig();
    let mut data = status("push", Some(7), Some(7), Some(7));
    data["local_changed"] = json!(true);
    rig.script("status", &status_env(data), 0);
    let saves = rig.saves.clone();
    let local = rig.cli.observe_local(&saves).unwrap();
    let remote = rig.cli.observe_remote().unwrap();
    assert!(local.is_some());
    assert_ne!(local, remote.revision);
}

#[test]
fn pull_before_start_runs_a_real_session() {
    let mut rig = rig();
    fs::write(rig.saves.join("slot.bin"), b"authored").unwrap();
    rig.script(
        "status",
        &status_env(status("pull", Some(8), Some(7), Some(7))),
        0,
    );
    rig.script("pull", &env_ok("pull", sync_data("pulled", Some(8))), 0);
    let backups = rig.root.join("backups");
    fs::create_dir_all(&backups).unwrap();
    let mut session = SaveRelaySession::with_state(
        rig.saves.clone(),
        backups,
        BackupLimits::default(),
        oot_saves::RelaySessionState {
            baseline: Some("7".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let outcome = session.pre_launch(&mut rig.cli).unwrap();
    assert!(
        matches!(&outcome, PreLaunchOutcome::PulledAndLaunch { .. }),
        "{outcome:?}"
    );
    assert_eq!(session.state().baseline.as_deref(), Some("8"));
    let calls = rig.calls();
    let last = calls.last().unwrap();
    assert!(last.starts_with(&format!("pull {GAME} --manifest ")));
    assert!(!last.contains("--anyway"));
}

#[test]
fn push_after_clean_quit_reports_the_new_revision() {
    let mut rig = rig();
    rig.script("push", &env_ok("push", sync_data("pushed", Some(9))), 0);
    let saves = rig.saves.clone();
    let done = rig.cli.push(&saves, TransferMode::Auto).unwrap();
    assert_eq!(done.revision, "9");
    assert!(done.backup.is_none());
    let call = &rig.calls()[0];
    assert!(
        call.starts_with(&format!("push {GAME} --manifest ")),
        "{call}"
    );
    assert!(
        !call.contains("--resolve") && !call.contains("--anyway"),
        "{call}"
    );
}

#[test]
fn modes_become_flags_and_a_push_never_carries_anyway() {
    let mut rig = rig();
    let saves = rig.saves.clone();
    rig.script("pull", &env_ok("pull", sync_data("pulled", Some(8))), 0);
    rig.script("push", &env_ok("push", sync_data("pushed", Some(9))), 0);
    rig.cli.pull(&saves, TransferMode::KeepServer).unwrap();
    rig.cli.pull(&saves, TransferMode::Anyway).unwrap();
    rig.cli
        .pull(&saves, TransferMode::KeepServerAnyway)
        .unwrap();
    rig.cli.push(&saves, TransferMode::KeepLocal).unwrap();
    rig.cli.push(&saves, TransferMode::Anyway).unwrap();
    let calls = rig.calls();
    assert!(calls[0].contains(" --resolve keep-server") && !calls[0].contains("--anyway"));
    assert!(calls[1].contains(" --anyway") && !calls[1].contains("--resolve"));
    assert!(calls[2].contains(" --resolve keep-server") && calls[2].contains(" --anyway"));
    assert!(calls[3].contains(" --resolve keep-local") && !calls[3].contains("--anyway"));
    assert!(!calls[4].contains("--anyway") && !calls[4].contains("--resolve"));
}

#[test]
fn conflict_then_resolve_keep_local() {
    let mut rig = rig();
    let saves = rig.saves.clone();
    rig.script("push", &env_ok("push", sync_data("conflict", None)), 3);
    assert!(matches!(
        rig.cli.push(&saves, TransferMode::Auto),
        Err(RelayCliError::Conflict)
    ));
    let mut resolved = sync_data("pushed", Some(10));
    resolved["backup"] = json!("history-entry-3");
    rig.script("push", &env_ok("push", resolved), 0);
    let done = rig.cli.push(&saves, TransferMode::KeepLocal).unwrap();
    assert_eq!(done.revision, "10");
    assert_eq!(done.backup.as_deref(), Some("history-entry-3"));
}

#[test]
fn held_pull_is_a_typed_error_naming_the_holder() {
    let mut rig = rig();
    let saves = rig.saves.clone();
    let mut held = sync_data("held", None);
    held["held"] = json!({"device": "deck-b", "since": "2026-12-01T09:00:00Z"});
    rig.script("pull", &env_ok("pull", held), 6);
    match rig.cli.pull(&saves, TransferMode::Auto) {
        Err(RelayCliError::Held { device, since }) => {
            assert_eq!(device, "deck-b");
            assert_eq!(since, "2026-12-01T09:00:00Z");
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn held_status_surfaces_the_mark_to_the_session() {
    let mut rig = rig();
    let mut data = status("held", Some(8), Some(7), Some(7));
    data["held"] = json!({"device": "deck-b", "since": "2026-12-01T09:00:00Z"});
    rig.script("status", &status_env(data), 0);
    let held = rig.cli.observe_remote().unwrap().held.unwrap();
    assert_eq!(held.device, "deck-b");
    assert_eq!(held.since, "2026-12-01T09:00:00Z");
}

#[test]
fn offline_and_deferred_are_errors_so_the_baseline_cannot_advance() {
    let mut rig = rig();
    let saves = rig.saves.clone();
    rig.script("pull", &env_ok("pull", sync_data("offline", None)), 0);
    assert!(matches!(
        rig.cli.pull(&saves, TransferMode::Auto),
        Err(RelayCliError::Offline)
    ));
    rig.script("push", &env_ok("push", sync_data("deferred", None)), 0);
    assert!(matches!(
        rig.cli.push(&saves, TransferMode::Auto),
        Err(RelayCliError::Deferred)
    ));
}

#[test]
fn offline_status_is_not_online() {
    let mut rig = rig();
    rig.script(
        "status",
        &status_env(status("offline", None, Some(7), Some(7))),
        0,
    );
    assert!(!rig.cli.observe_remote().unwrap().online);
}

#[test]
fn exit_four_is_not_set_up() {
    let mut rig = rig();
    rig.script("status", &failure("status", "not_set_up"), 4);
    assert!(matches!(
        rig.cli.observe_remote(),
        Err(RelayCliError::NotSetUp { .. })
    ));
}

#[test]
fn other_failures_keep_their_envelope_error() {
    let mut rig = rig();
    rig.script("status", &failure("status", "server_error"), 5);
    assert!(matches!(
        rig.cli.observe_remote(),
        Err(RelayCliError::Envelope(EnvelopeError::Failed {
            exit_code: 5,
            ..
        }))
    ));
}

#[test]
fn wrong_game_is_refused() {
    let mut rig = rig();
    let mut data = status("noop", Some(7), Some(7), Some(7));
    data["game"] = json!("another-game");
    rig.script("status", &status_env(data), 0);
    assert!(matches!(
        rig.cli.observe_remote(),
        Err(RelayCliError::Envelope(EnvelopeError::GameMismatch { .. }))
    ));
}

#[test]
fn non_json_output_is_refused() {
    let mut rig = rig();
    rig.script("status", b"this is not json", 0);
    assert!(matches!(
        rig.cli.observe_remote(),
        Err(RelayCliError::Envelope(EnvelopeError::Malformed(_)))
    ));
}

#[test]
fn oversize_output_is_cut_off() {
    let mut rig = rig();
    rig.flag("status", "big", "50000000");
    let started = Instant::now();
    assert!(matches!(
        rig.cli.observe_remote(),
        Err(RelayCliError::OutputTooLarge)
    ));
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[test]
fn a_cli_that_closes_stdout_and_lingers_is_killed_at_the_timeout() {
    let rig = rig();
    rig.flag("status", "closed", "");
    let mut cli = rig.cli.clone().with_timeout(Duration::from_millis(300));
    let started = Instant::now();
    assert!(matches!(cli.observe_remote(), Err(RelayCliError::Timeout)));
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_cli_that_trickles_output_is_killed_at_the_timeout() {
    let rig = rig();
    rig.flag("status", "trickle", "");
    let mut cli = rig.cli.clone().with_timeout(Duration::from_millis(300));
    let started = Instant::now();
    assert!(matches!(cli.observe_remote(), Err(RelayCliError::Timeout)));
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_hung_cli_is_killed_at_the_timeout() {
    let rig = rig();
    rig.flag("status", "hang", "");
    let mut cli = rig.cli.clone().with_timeout(Duration::from_millis(300));
    let started = Instant::now();
    assert!(matches!(cli.observe_remote(), Err(RelayCliError::Timeout)));
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn the_child_sees_only_allowlisted_environment() {
    let mut rig = rig();
    rig.script(
        "status",
        &status_env(status("noop", Some(7), Some(7), Some(7))),
        0,
    );
    rig.cli.observe_remote().unwrap();
    let env = fs::read_to_string(rig.state.join("env.log")).unwrap();
    let keys: Vec<&str> = env
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, _)| k))
        .collect();
    assert!(keys.contains(&"FAKE_RELAY_DIR"));
    let shell_added = ["PWD", "OLDPWD", "SHLVL", "_"];
    for key in keys {
        assert!(
            SaveRelayCli::ENV_ALLOWLIST.contains(&key)
                || key == "FAKE_RELAY_DIR"
                || shell_added.contains(&key),
            "leaked {key}"
        );
    }
}

#[test]
fn a_save_dir_other_than_the_configured_one_is_refused() {
    let mut rig = rig();
    let other = rig.root.join("other");
    fs::create_dir_all(&other).unwrap();
    assert!(matches!(
        rig.cli.observe_local(&other),
        Err(RelayCliError::WrongSaveDir)
    ));
    assert!(matches!(
        rig.cli.push(&other, TransferMode::Auto),
        Err(RelayCliError::WrongSaveDir)
    ));
    assert!(rig.calls().is_empty());
}

#[test]
fn relative_paths_are_refused_at_construction() {
    let manifest = provisional();
    let abs = std::env::temp_dir();
    assert!(SaveRelayCli::new("save-relay", &abs, &abs, &manifest).is_err());
    assert!(SaveRelayCli::new(&abs, "m.json", &abs, &manifest).is_err());
    assert!(SaveRelayCli::new(&abs, &abs, "saves", &manifest).is_err());
}
