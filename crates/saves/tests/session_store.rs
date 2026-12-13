use oot_saves::{
    BackupLimits, HeldBy, PersistedSaveRelaySession, PersistedSessionError, PostExitOutcome,
    PreLaunchOutcome, RelayBackend, RelaySessionState, RemoteState, RetryOutcome,
    SessionStoreError, TransferMode, TransferResult, MAX_REVISION_BYTES, MAX_SESSION_STORE_BYTES,
};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Tree(PathBuf);

impl Tree {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "oot-session-store-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct FakeBackend {
    online: bool,
    local: Option<String>,
    remote: Option<String>,
    pushes: usize,
    pulls: usize,
    remote_observations: usize,
    fail_remote_observation: bool,
    held: Option<HeldBy>,
    modes: Vec<TransferMode>,
    files: BTreeMap<String, Vec<u8>>,
}

impl RelayBackend for FakeBackend {
    type Error = &'static str;

    fn observe_local(&mut self, _save_dir: &Path) -> Result<Option<String>, Self::Error> {
        Ok(self.local.clone())
    }

    fn observe_remote(&mut self) -> Result<RemoteState, Self::Error> {
        self.remote_observations += 1;
        if self.fail_remote_observation {
            return Err("remote observation failed");
        }
        Ok(RemoteState {
            online: self.online,
            revision: self.remote.clone(),
            held: self.held.clone(),
        })
    }

    fn pull(&mut self, save_dir: &Path, mode: TransferMode) -> Result<TransferResult, Self::Error> {
        self.pulls += 1;
        self.modes.push(mode);
        fs::create_dir_all(save_dir).map_err(|_| "create save directory")?;
        for (name, bytes) in &self.files {
            fs::write(save_dir.join(name), bytes).map_err(|_| "write fake save")?;
        }
        let revision = self.remote.clone().unwrap_or_else(|| "remote".into());
        Ok(TransferResult {
            revision,
            backup: None,
        })
    }

    fn push(
        &mut self,
        _save_dir: &Path,
        mode: TransferMode,
    ) -> Result<TransferResult, Self::Error> {
        self.pushes += 1;
        self.modes.push(mode);
        let revision = self.local.clone().unwrap_or_else(|| "local".into());
        self.remote = Some(revision.clone());
        Ok(TransferResult {
            revision,
            backup: None,
        })
    }
}

fn open(tree: &Tree, backend: &mut FakeBackend) -> PersistedSaveRelaySession {
    let _ = backend;
    PersistedSaveRelaySession::open(
        tree.path("saves"),
        tree.path("backups"),
        tree.path("relay-state.json"),
        BackupLimits::default(),
    )
    .unwrap()
}

#[test]
fn codec_enforces_bounds_schema_and_strict_fields() {
    let state = RelaySessionState {
        baseline: Some("revision-1".into()),
        pending_push: true,
        dirty_session: true,
    };
    let bytes = oot_saves::encode_session_state(&state).unwrap();
    assert_eq!(oot_saves::decode_session_state(&bytes).unwrap(), state);
    assert!(bytes.len() <= MAX_SESSION_STORE_BYTES);

    let duplicate = br#"{"schema_version":1,"schema_version":1,"baseline":null,"pending_push":false,"dirty_session":false}"#;
    assert!(oot_saves::decode_session_state(duplicate).is_err());
    let missing = br#"{"schema_version":1,"baseline":null,"pending_push":false}"#;
    assert!(oot_saves::decode_session_state(missing).is_err());
    let missing_baseline = br#"{"schema_version":1,"pending_push":false,"dirty_session":false}"#;
    assert!(oot_saves::decode_session_state(missing_baseline).is_err());
    let positional = br#"[1,null,false,false]"#;
    assert!(oot_saves::decode_session_state(positional).is_err());
    let unknown = br#"{"schema_version":1,"baseline":null,"pending_push":false,"dirty_session":false,"future":true}"#;
    assert!(oot_saves::decode_session_state(unknown).is_err());
    let unsupported =
        br#"{"schema_version":99,"baseline":null,"pending_push":false,"dirty_session":false}"#;
    assert!(matches!(
        oot_saves::decode_session_state(unsupported),
        Err(oot_saves::SessionCodecError::UnsupportedVersion(99))
    ));
    let oversized = vec![b' '; MAX_SESSION_STORE_BYTES + 1];
    assert!(oot_saves::decode_session_state(&oversized).is_err());
    let too_long = RelaySessionState {
        baseline: Some("r".repeat(MAX_REVISION_BYTES + 1)),
        ..RelaySessionState::default()
    };
    assert!(oot_saves::encode_session_state(&too_long).is_err());
}

#[test]
fn missing_corrupt_and_symlink_states_fail_closed_without_reset_or_writes() {
    let tree = Tree::new();
    let missing = tree.path("missing.json");
    let missing_parent = tree.path("absent/state.json");
    assert!(matches!(
        oot_saves::read_session_state(&missing),
        Ok(state) if state == RelaySessionState::default()
    ));
    assert_eq!(
        oot_saves::read_session_state(&missing_parent).unwrap(),
        RelaySessionState::default()
    );
    assert!(!missing.exists());
    assert!(!tree.path("absent").exists());
    let opened_missing = PersistedSaveRelaySession::open(
        tree.path("fresh-saves"),
        tree.path("fresh-backups"),
        tree.path("fresh-state.json"),
        BackupLimits::default(),
    )
    .unwrap();
    assert_eq!(opened_missing.state(), &RelaySessionState::default());
    assert!(!tree.path("fresh-state.json").exists());

    let corrupt = tree.path("corrupt.json");
    fs::write(&corrupt, b"not json").unwrap();
    assert!(oot_saves::read_session_state(&corrupt).is_err());
    assert_eq!(fs::read(&corrupt).unwrap(), b"not json");

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let target = tree.path("target.json");
        fs::write(&target, b"target").unwrap();
        let link = tree.path("link.json");
        symlink(&target, &link).unwrap();
        assert!(oot_saves::read_session_state(&link).is_err());
        assert!(
            oot_saves::write_session_state_atomic(&link, &RelaySessionState::default()).is_err()
        );
        assert_eq!(fs::read(&target).unwrap(), b"target");
    }
}

#[test]
fn persisted_store_rejects_path_inside_actual_save_root() {
    let tree = Tree::new();
    let save_dir = tree.path("saves");
    fs::create_dir(&save_dir).unwrap();
    let result = PersistedSaveRelaySession::open(
        save_dir.clone(),
        tree.path("backups"),
        save_dir.join(".relay-state.json"),
        BackupLimits::default(),
    );
    assert!(matches!(result, Err(SessionStoreError::InvalidPath(_))));
    assert!(!save_dir.join(".relay-state.json").exists());
}

#[cfg(unix)]
#[test]
fn persisted_store_rejects_overlap_through_symlink_ancestor_and_missing_suffix() {
    use std::os::unix::fs::symlink;

    let tree = Tree::new();
    let real = tree.path("real");
    fs::create_dir(&real).unwrap();
    let alias = tree.path("alias");
    symlink(&real, &alias).unwrap();
    let save_dir = alias.join("future-save");
    let state_path = real.join("future-save");

    let result = PersistedSaveRelaySession::open(
        save_dir,
        tree.path("backups"),
        state_path.clone(),
        BackupLimits::default(),
    );
    assert!(matches!(result, Err(SessionStoreError::InvalidPath(_))));
    assert!(!state_path.exists());
}

#[test]
fn failed_encoding_keeps_previous_receipt_and_publication_cleans_staging() {
    let tree = Tree::new();
    let path = tree.path("state.json");
    let prior = RelaySessionState {
        baseline: Some("safe-receipt".into()),
        ..RelaySessionState::default()
    };
    oot_saves::write_session_state_atomic(&path, &prior).unwrap();

    let invalid = RelaySessionState {
        baseline: Some("x".repeat(MAX_REVISION_BYTES + 1)),
        ..RelaySessionState::default()
    };
    assert!(oot_saves::write_session_state_atomic(&path, &invalid).is_err());
    assert_eq!(oot_saves::read_session_state(&path).unwrap(), prior);
    assert_eq!(fs::read_dir(&tree.0).unwrap().count(), 1);
}

#[test]
fn restart_preserves_dirty_crash_and_offline_pending_push() {
    let tree = Tree::new();
    let mut backend = FakeBackend::default();
    let mut session = open(&tree, &mut backend);
    session.pre_launch(&mut backend).unwrap();
    assert!(session.state().dirty_session);
    drop(session);

    // The dirty marker survives a crash/restart before finish_session runs.
    let mut session = open(&tree, &mut backend);
    assert!(session.state().dirty_session);
    backend.online = false;
    backend.local = Some("local-offline".into());
    assert!(session.finish_session(&mut backend, true).is_ok());
    assert!(!session.state().dirty_session);
    assert!(session.state().pending_push);
    drop(session);

    let session = open(&tree, &mut backend);
    assert!(session.state().pending_push);
    assert!(!session.state().dirty_session);
    assert_eq!(backend.pushes, 0);
}

#[test]
fn persistence_failure_prevents_launch_outcome() {
    let tree = Tree::new();
    let state_path = tree.path("relay-state.json");
    oot_saves::write_session_state_atomic(&state_path, &RelaySessionState::default()).unwrap();
    let mut backend = FakeBackend {
        online: true,
        ..FakeBackend::default()
    };
    let mut session = PersistedSaveRelaySession::open(
        tree.path("saves"),
        tree.path("backups"),
        state_path.clone(),
        BackupLimits::default(),
    )
    .unwrap();

    fs::remove_file(&state_path).unwrap();
    fs::create_dir(&state_path).unwrap();
    let result = session.pre_launch(&mut backend);
    assert!(matches!(result, Err(PersistedSessionError::Store(_))));
    assert!(session.state().dirty_session);
    assert!(session.recovery_required());
    assert!(fs::symlink_metadata(&state_path)
        .unwrap()
        .file_type()
        .is_dir());
    let observations_before_retry = backend.remote_observations;
    assert!(matches!(
        session.pre_launch(&mut backend),
        Err(PersistedSessionError::RecoveryRequired)
    ));
    assert_eq!(backend.remote_observations, observations_before_retry);
}

#[test]
fn backend_error_after_clean_exit_poison_instance_and_reopens_dirty() {
    let tree = Tree::new();
    let mut backend = FakeBackend {
        online: true,
        ..FakeBackend::default()
    };
    let mut session = open(&tree, &mut backend);
    session.pre_launch(&mut backend).unwrap();
    assert!(session.state().dirty_session);

    backend.fail_remote_observation = true;
    assert!(matches!(
        session.finish_session(&mut backend, true),
        Err(PersistedSessionError::Session(_))
    ));
    assert!(!session.state().dirty_session);
    assert!(session.recovery_required());

    backend.fail_remote_observation = false;
    let calls_before_retry = backend.remote_observations;
    assert!(matches!(
        session.pre_launch(&mut backend),
        Err(PersistedSessionError::RecoveryRequired)
    ));
    assert_eq!(backend.remote_observations, calls_before_retry);

    drop(session);
    let reopened = open(&tree, &mut backend);
    assert!(reopened.state().dirty_session);
}

#[test]
fn post_transfer_store_failure_blocks_replay_in_same_instance() {
    let tree = Tree::new();
    let state_path = tree.path("relay-state.json");
    let mut backend = FakeBackend {
        online: true,
        ..FakeBackend::default()
    };
    let mut session = open(&tree, &mut backend);
    session.pre_launch(&mut backend).unwrap();

    fs::remove_file(&state_path).unwrap();
    fs::create_dir(&state_path).unwrap();
    backend.local = Some("local-revision".into());
    assert!(matches!(
        session.finish_session(&mut backend, true),
        Err(PersistedSessionError::Store(_))
    ));
    assert_eq!(backend.pushes, 1);
    assert!(session.recovery_required());

    let observations_before_retry = backend.remote_observations;
    assert!(matches!(
        session.retry_pending_push(&mut backend),
        Err(PersistedSessionError::RecoveryRequired)
    ));
    assert_eq!(backend.pushes, 1);
    assert_eq!(backend.remote_observations, observations_before_retry);
}

#[test]
fn held_pre_launch_leaves_the_durable_record_unchanged_and_anyway_persists_the_pull() {
    let tree = Tree::new();
    let mut backend = FakeBackend {
        online: true,
        remote: Some("r2".into()),
        held: Some(HeldBy {
            device: "other-device".into(),
            since: "2026-12-11T20:00:00Z".into(),
        }),
        ..FakeBackend::default()
    };
    let mut session = open(&tree, &mut backend);

    let held = session.pre_launch(&mut backend).unwrap();
    assert!(matches!(held, PreLaunchOutcome::HeldElsewhere { .. }));
    assert_eq!(backend.pulls, 0);
    assert_eq!(session.state(), &RelaySessionState::default());

    let pulled = session.pre_launch_anyway(&mut backend).unwrap();
    assert!(matches!(pulled, PreLaunchOutcome::PulledAndLaunch { .. }));
    assert_eq!(backend.modes, [TransferMode::Anyway]);
    drop(session);

    let reopened = open(&tree, &mut backend);
    assert_eq!(reopened.state().baseline.as_deref(), Some("r2"));
    assert!(reopened.state().dirty_session);
}

fn held_with_local_changes(tree: &Tree) -> (FakeBackend, PersistedSaveRelaySession) {
    fs::create_dir_all(tree.path("saves")).unwrap();
    fs::write(tree.path("saves").join("slot1.sav"), b"local").unwrap();
    let mut backend = FakeBackend {
        online: true,
        local: Some("l2".into()),
        remote: Some("r1".into()),
        held: Some(HeldBy {
            device: "other-device".into(),
            since: "2026-12-11T20:00:00Z".into(),
        }),
        ..FakeBackend::default()
    };
    // Baseline equals the remote revision, so only the local side changed.
    let seeded = RelaySessionState {
        baseline: Some("r1".into()),
        ..RelaySessionState::default()
    };
    fs::write(
        tree.path("relay-state.json"),
        oot_saves::encode_session_state(&seeded).unwrap(),
    )
    .unwrap();
    let session = open(tree, &mut backend);
    (backend, session)
}

#[test]
fn held_finish_session_persists_pending_and_anyway_pushes() {
    let tree = Tree::new();
    let (mut backend, mut session) = held_with_local_changes(&tree);

    let held = session.finish_session(&mut backend, true).unwrap();
    assert!(matches!(held, PostExitOutcome::HeldElsewhere { .. }));
    assert_eq!(backend.pushes, 0);
    assert!(session.state().pending_push);

    let pushed = session.finish_session_anyway(&mut backend, true).unwrap();
    assert!(matches!(pushed, PostExitOutcome::Pushed { .. }));
    assert_eq!(backend.modes, [TransferMode::Anyway]);
    assert!(!session.state().pending_push);
    drop(session);
    let reopened = open(&tree, &mut backend);
    assert!(!reopened.state().pending_push);
}

#[test]
fn held_retry_pending_push_persists_pending_and_anyway_pushes() {
    let tree = Tree::new();
    let (mut backend, mut session) = held_with_local_changes(&tree);
    session.finish_session(&mut backend, true).unwrap();
    drop(session);
    let mut session = open(&tree, &mut backend);
    assert!(session.state().pending_push);

    let held = session.retry_pending_push(&mut backend).unwrap();
    assert!(matches!(held, RetryOutcome::HeldElsewhere { .. }));
    assert_eq!(backend.pushes, 0);

    let pushed = session.retry_pending_push_anyway(&mut backend).unwrap();
    assert!(matches!(pushed, RetryOutcome::Pushed { .. }));
    assert_eq!(backend.modes, [TransferMode::Anyway]);
    drop(session);
    let reopened = open(&tree, &mut backend);
    assert!(!reopened.state().pending_push);
}
