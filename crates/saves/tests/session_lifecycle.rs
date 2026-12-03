use oot_saves::relay_decision::{RelayAction, Side};
use oot_saves::{
    BackupError, BackupLimits, ConflictResolution, ForbiddenCategory, PostExitOutcome,
    PreLaunchOutcome, RelayBackend, RelaySessionState, RemoteState, ResolutionOutcome,
    RetryOutcome, SaveRelaySession, SessionError, TransferResult,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Tree(PathBuf);

impl Tree {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "oot-saves-session-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    fn dir(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir_all(&path).unwrap();
        path
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug, Clone)]
struct FakeBackend {
    online: bool,
    local_rev: Option<String>,
    remote_rev: Option<String>,
    remote_files: BTreeMap<String, Vec<u8>>,
    fail_pull: bool,
    fail_push: bool,
    pull_calls: usize,
    push_calls: usize,
}

impl FakeBackend {
    fn new(online: bool) -> Self {
        Self {
            online,
            local_rev: None,
            remote_rev: None,
            remote_files: BTreeMap::new(),
            fail_pull: false,
            fail_push: false,
            pull_calls: 0,
            push_calls: 0,
        }
    }
}

impl RelayBackend for FakeBackend {
    type Error = &'static str;

    fn observe_local(&mut self, save_dir: &Path) -> Result<Option<String>, Self::Error> {
        if !save_dir.exists() {
            return Ok(None);
        }
        Ok(self.local_rev.clone())
    }

    fn observe_remote(&mut self) -> Result<RemoteState, Self::Error> {
        Ok(RemoteState {
            online: self.online,
            revision: self.remote_rev.clone(),
        })
    }

    fn pull(&mut self, save_dir: &Path) -> Result<TransferResult, Self::Error> {
        self.pull_calls += 1;
        if self.fail_pull {
            fs::write(save_dir.join("corrupted.tmp"), b"partial").unwrap();
            return Err("network pull failed");
        }
        for entry in fs::read_dir(save_dir).unwrap() {
            let entry = entry.unwrap();
            let p = entry.path();
            if p.is_dir() {
                fs::remove_dir_all(p).unwrap();
            } else {
                fs::remove_file(p).unwrap();
            }
        }
        for (rel, bytes) in &self.remote_files {
            let dst = save_dir.join(rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(dst, bytes).unwrap();
        }
        let rev = self.remote_rev.clone().unwrap_or_else(|| "r1".to_string());
        self.local_rev = Some(rev.clone());
        Ok(TransferResult { revision: rev })
    }

    fn push(&mut self, save_dir: &Path) -> Result<TransferResult, Self::Error> {
        self.push_calls += 1;
        if self.fail_push {
            return Err("network push failed");
        }
        let mut collected = BTreeMap::new();
        for entry in fs::read_dir(save_dir).unwrap() {
            let entry = entry.unwrap();
            let p = entry.path();
            if p.is_file() {
                let name = entry.file_name().to_string_lossy().into_owned();
                collected.insert(name, fs::read(p).unwrap());
            }
        }
        self.remote_files = collected;
        let next_rev = self
            .local_rev
            .clone()
            .unwrap_or_else(|| "l-pushed".to_string());
        self.remote_rev = Some(next_rev.clone());
        Ok(TransferResult { revision: next_rev })
    }
}

#[test]
fn pre_launch_pull_on_fresh_dir_and_clean_exit_push() {
    let tree = Tree::new();
    let save_dir = tree.path("saves");
    let backup_root = tree.dir("backups");

    let mut backend = FakeBackend::new(true);
    backend.remote_rev = Some("r1".into());
    backend
        .remote_files
        .insert("slot1.sav".into(), b"remote-save-v1".to_vec());

    let mut session =
        SaveRelaySession::new(save_dir.clone(), backup_root, BackupLimits::default()).unwrap();

    let launch = session.pre_launch(&mut backend).unwrap();
    assert!(matches!(
        launch,
        PreLaunchOutcome::PulledAndLaunch {
            ref revision,
            pre_pull_backup: None,
            crash_backup: None,
        } if revision == "r1"
    ));
    assert_eq!(
        fs::read(save_dir.join("slot1.sav")).unwrap(),
        b"remote-save-v1"
    );
    assert_eq!(session.state().baseline.as_deref(), Some("r1"));
    assert!(session.state().dirty_session);

    // Simulate gameplay modifying save.
    fs::write(save_dir.join("slot1.sav"), b"local-save-v2").unwrap();
    backend.local_rev = Some("l2".into());

    let exit = session.finish_session(&mut backend, true).unwrap();
    assert_eq!(
        exit,
        PostExitOutcome::Pushed {
            revision: "l2".into()
        }
    );
    assert_eq!(session.state().baseline.as_deref(), Some("l2"));
    assert!(!session.state().dirty_session);
    assert!(!session.state().pending_push);
    assert_eq!(
        backend.remote_files.get("slot1.sav").unwrap(),
        b"local-save-v2"
    );
}

#[test]
fn pre_launch_pull_failure_retains_verified_local_backup() {
    let tree = Tree::new();
    let save_dir = tree.dir("saves");
    let backup_root = tree.dir("backups");
    let restore_dest = tree.dir("restored");

    fs::write(save_dir.join("slot1.sav"), b"precious-local-v1").unwrap();

    let mut backend = FakeBackend::new(true);
    backend.local_rev = Some("v1".into());
    backend.remote_rev = Some("r2".into());
    backend.fail_pull = true;

    let mut session = SaveRelaySession::with_state(
        save_dir,
        backup_root,
        BackupLimits::default(),
        RelaySessionState {
            baseline: Some("v1".into()),
            pending_push: false,
            dirty_session: false,
        },
    )
    .unwrap();

    let err = session.pre_launch(&mut backend).unwrap_err();
    let recovery = match err {
        SessionError::PullFailed {
            recovery: Some(r), ..
        } => r,
        other => panic!("expected PullFailed with recovery, got {other:?}"),
    };
    assert_eq!(session.state().baseline.as_deref(), Some("v1"));

    session.restore_recovery(&recovery, &restore_dest).unwrap();
    assert_eq!(
        fs::read(restore_dest.join("slot1.sav")).unwrap(),
        b"precious-local-v1"
    );
}

#[test]
fn crash_preserves_local_backup_and_gates_push() {
    let tree = Tree::new();
    let save_dir = tree.dir("saves");
    let backup_root = tree.dir("backups");
    let restore_dest = tree.dir("restored");

    fs::write(save_dir.join("slot1.sav"), b"crashed-progress").unwrap();

    let mut backend = FakeBackend::new(true);
    backend.local_rev = Some("l2".into());
    backend.remote_rev = Some("v1".into());

    let mut session = SaveRelaySession::with_state(
        save_dir.clone(),
        backup_root,
        BackupLimits::default(),
        RelaySessionState {
            baseline: Some("v1".into()),
            pending_push: false,
            dirty_session: true,
        },
    )
    .unwrap();

    // Unclean exit: must preserve backup and NEVER push.
    let exit = session.finish_session(&mut backend, false).unwrap();
    let backup = match exit {
        PostExitOutcome::CrashPreserved { backup: Some(b) } => b,
        other => panic!("expected CrashPreserved, got {other:?}"),
    };
    assert_eq!(backend.push_calls, 0);
    assert!(session.state().dirty_session);
    assert!(session.state().pending_push);
    assert_eq!(session.state().baseline.as_deref(), Some("v1"));

    session.restore_recovery(&backup, &restore_dest).unwrap();
    assert_eq!(
        fs::read(restore_dest.join("slot1.sav")).unwrap(),
        b"crashed-progress"
    );

    // Next pre_launch while dirty_session is still true preserves crash_backup
    // and pushes local without overwriting it.
    let relaunch = session.pre_launch(&mut backend).unwrap();
    assert!(matches!(
        relaunch,
        PreLaunchOutcome::PushedLocalAndLaunch {
            ref revision,
            crash_backup: Some(_),
        } if revision == "l2"
    ));
    assert_eq!(session.state().baseline.as_deref(), Some("l2"));
}

#[test]
fn offline_defer_and_retry_lifecycle() {
    let tree = Tree::new();
    let save_dir = tree.dir("saves");
    let backup_root = tree.dir("backups");
    fs::write(save_dir.join("slot1.sav"), b"v1").unwrap();

    let mut backend = FakeBackend::new(false);
    backend.local_rev = Some("v1".into());
    backend.remote_rev = Some("v1".into());

    let mut session = SaveRelaySession::with_state(
        save_dir.clone(),
        backup_root,
        BackupLimits::default(),
        RelaySessionState {
            baseline: Some("v1".into()),
            pending_push: false,
            dirty_session: false,
        },
    )
    .unwrap();

    // Offline launch keeps baseline intact.
    let launch = session.pre_launch(&mut backend).unwrap();
    assert_eq!(
        launch,
        PreLaunchOutcome::LaunchOffline {
            local_present: true,
            crash_backup: None,
        }
    );
    assert_eq!(session.state().baseline.as_deref(), Some("v1"));

    // Clean exit while offline defers push.
    fs::write(save_dir.join("slot1.sav"), b"offline-edit-v2").unwrap();
    backend.local_rev = Some("l2".into());
    let exit = session.finish_session(&mut backend, true).unwrap();
    assert_eq!(exit, PostExitOutcome::DeferredOffline);
    assert!(session.state().pending_push);
    assert!(!session.state().dirty_session);
    assert_eq!(session.state().baseline.as_deref(), Some("v1"));

    // Retry while still offline stays deferred.
    assert_eq!(
        session.retry_pending_push(&mut backend).unwrap(),
        RetryOutcome::StillOffline
    );
    assert!(session.state().pending_push);

    // Transient push failure also stays deferred.
    backend.online = true;
    backend.fail_push = true;
    assert_eq!(
        session.retry_pending_push(&mut backend).unwrap(),
        RetryOutcome::PushFailedDeferred
    );
    assert!(session.state().pending_push);

    // Retry succeeds once push works.
    backend.fail_push = false;
    assert_eq!(
        session.retry_pending_push(&mut backend).unwrap(),
        RetryOutcome::Pushed {
            revision: "l2".into()
        }
    );
    assert!(!session.state().pending_push);
    assert_eq!(session.state().baseline.as_deref(), Some("l2"));
    assert_eq!(
        session.retry_pending_push(&mut backend).unwrap(),
        RetryOutcome::NothingPending
    );
}

#[test]
fn conflict_never_overwrites_and_keep_remote_preserves_local_backup() {
    let tree = Tree::new();
    let save_dir = tree.dir("saves");
    let backup_root = tree.dir("backups");
    let restore_dest = tree.dir("restored");

    fs::write(save_dir.join("slot1.sav"), b"local-divergent").unwrap();

    let mut backend = FakeBackend::new(true);
    backend.local_rev = Some("l2".into());
    backend.remote_rev = Some("r2".into());
    backend
        .remote_files
        .insert("slot1.sav".into(), b"remote-divergent".to_vec());

    let mut session = SaveRelaySession::with_state(
        save_dir.clone(),
        backup_root,
        BackupLimits::default(),
        RelaySessionState {
            baseline: Some("v1".into()),
            pending_push: false,
            dirty_session: false,
        },
    )
    .unwrap();

    let launch = session.pre_launch(&mut backend).unwrap();
    assert!(matches!(
        launch,
        PreLaunchOutcome::Conflict {
            action: RelayAction::ResolveConflict,
            local: Some(ref l),
            remote: Some(ref r),
            baseline: Some(ref b),
            local_backup: Some(_),
            crash_backup: None,
        } if l == "l2" && r == "r2" && b == "v1"
    ));
    assert!(!session.state().dirty_session);
    assert_eq!(backend.pull_calls, 0);
    assert_eq!(backend.push_calls, 0);
    assert_eq!(
        fs::read(save_dir.join("slot1.sav")).unwrap(),
        b"local-divergent"
    );

    // Resolve with KeepRemote: must back up local first, then pull remote.
    let resolved = session
        .resolve_conflict(&mut backend, ConflictResolution::KeepRemote)
        .unwrap();
    let local_backup = match resolved {
        ResolutionOutcome::KeptRemote {
            revision,
            local_backup: Some(backup),
        } => {
            assert_eq!(revision, "r2");
            backup
        }
        other => panic!("expected KeptRemote with backup, got {other:?}"),
    };
    assert_eq!(
        fs::read(save_dir.join("slot1.sav")).unwrap(),
        b"remote-divergent"
    );
    assert_eq!(session.state().baseline.as_deref(), Some("r2"));

    // Losing local side is recoverable from local_backup.
    session
        .restore_recovery(&local_backup, &restore_dest)
        .unwrap();
    assert_eq!(
        fs::read(restore_dest.join("slot1.sav")).unwrap(),
        b"local-divergent"
    );
}

#[test]
fn missing_side_after_agreement_is_surfaced_as_conflict() {
    let tree = Tree::new();
    let save_dir = tree.dir("saves");
    let backup_root = tree.dir("backups");
    fs::write(save_dir.join("slot1.sav"), b"local-only").unwrap();

    let mut backend = FakeBackend::new(true);
    backend.local_rev = Some("v1".into());
    backend.remote_rev = None;

    let mut session = SaveRelaySession::with_state(
        save_dir,
        backup_root,
        BackupLimits::default(),
        RelaySessionState {
            baseline: Some("v1".into()),
            pending_push: false,
            dirty_session: false,
        },
    )
    .unwrap();

    let launch = session.pre_launch(&mut backend).unwrap();
    assert!(matches!(
        launch,
        PreLaunchOutcome::Conflict {
            action: RelayAction::ResolveMissingSide {
                missing: Side::Remote
            },
            ..
        }
    ));
    assert_eq!(backend.pull_calls, 0);
    assert_eq!(backend.push_calls, 0);
}

#[test]
fn rejects_caches_keys_game_libraries_and_reserved_relay_files() {
    let tree = Tree::new();
    let backup_root = tree.dir("backups");

    let cases = [
        ("shader_cache", ForbiddenCategory::Cache),
        ("caches", ForbiddenCategory::Cache),
        ("prod.keys", ForbiddenCategory::Keys),
        ("device.key", ForbiddenCategory::Keys),
        ("game_libraries", ForbiddenCategory::GameLibrary),
        ("roms", ForbiddenCategory::GameLibrary),
        (
            ".save-relay-meta.json",
            ForbiddenCategory::ReservedRelayMetadata,
        ),
    ];

    for (entry_name, expected_cat) in cases {
        let save_dir = tree.dir(&format!("saves-{entry_name}"));
        fs::write(save_dir.join("slot1.sav"), b"ok").unwrap();
        fs::write(save_dir.join(entry_name), b"forbidden").unwrap();

        let mut backend = FakeBackend::new(true);
        backend.local_rev = Some("l1".into());
        let mut session =
            SaveRelaySession::new(save_dir, backup_root.clone(), BackupLimits::default()).unwrap();

        let err = session.pre_launch(&mut backend).unwrap_err();
        assert!(
            matches!(
                err,
                SessionError::ForbiddenScopeEntry {
                    category,
                    ..
                } if category == expected_cat
            ),
            "expected {expected_cat:?} for {entry_name}, got {err:?}"
        );
        assert_eq!(backend.pull_calls, 0);
        assert_eq!(backend.push_calls, 0);
    }
}

#[test]
fn retry_pending_push_is_gated_while_dirty_session_is_true() {
    let tree = Tree::new();
    let save_dir = tree.dir("saves");
    let backup_root = tree.dir("backups");
    fs::write(save_dir.join("slot1.sav"), b"crashed-or-active").unwrap();

    let mut backend = FakeBackend::new(true);
    backend.local_rev = Some("l2".into());
    backend.remote_rev = Some("v1".into());

    let mut session = SaveRelaySession::with_state(
        save_dir,
        backup_root,
        BackupLimits::default(),
        RelaySessionState {
            baseline: Some("v1".into()),
            pending_push: true,
            dirty_session: true,
        },
    )
    .unwrap();

    assert_eq!(
        session.retry_pending_push(&mut backend).unwrap(),
        RetryOutcome::DeferredDirtySession
    );
    assert_eq!(backend.push_calls, 0);
    assert!(session.state().dirty_session);
    assert!(session.state().pending_push);
}

#[test]
fn rejects_deeply_nested_directory_beyond_max_depth() {
    let tree = Tree::new();
    let save_dir = tree.dir("saves");
    let backup_root = tree.dir("backups");
    let nested = save_dir.join("d1").join("d2");
    fs::create_dir_all(&nested).unwrap();
    fs::write(nested.join("shader_cache"), b"hidden").unwrap();

    let limits = BackupLimits {
        max_depth: 1,
        ..BackupLimits::default()
    };
    let mut backend = FakeBackend::new(true);
    backend.local_rev = Some("l1".into());

    let mut session = SaveRelaySession::new(save_dir, backup_root, limits).unwrap();
    let err = session.pre_launch(&mut backend).unwrap_err();
    assert!(matches!(
        err,
        SessionError::Backup(BackupError::LimitExceeded {
            what: "max_depth",
            ..
        })
    ));
    assert_eq!(backend.pull_calls, 0);
    assert_eq!(backend.push_calls, 0);
}
