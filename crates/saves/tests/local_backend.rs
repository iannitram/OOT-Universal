use oot_saves::{
    BackupError, BackupLimits, LocalOnlyBackend, LocalOnlyError, PostExitOutcome, PreLaunchOutcome,
    RelayBackend, RelaySessionState, RetryOutcome, SaveRelaySession, TransferMode,
};
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Tree(PathBuf);

impl Tree {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "oot-saves-local-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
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

#[test]
fn remote_is_always_offline_without_a_revision() {
    let mut backend = LocalOnlyBackend::default();
    let remote = backend.observe_remote().unwrap();
    assert!(!remote.online);
    assert_eq!(remote.revision, None);
}

#[test]
fn local_revision_is_none_for_missing_or_empty_folder() {
    let tree = Tree::new();
    let mut backend = LocalOnlyBackend::default();
    assert_eq!(backend.observe_local(&tree.0.join("absent")).unwrap(), None);
    assert_eq!(backend.observe_local(&tree.dir("empty")).unwrap(), None);
}

#[test]
fn local_revision_follows_content_names_and_structure() {
    let tree = Tree::new();
    let saves = tree.dir("saves");
    let mut backend = LocalOnlyBackend::default();

    fs::write(saves.join("slot1.sav"), b"alpha").unwrap();
    let first = backend.observe_local(&saves).unwrap().unwrap();
    assert_eq!(backend.observe_local(&saves).unwrap().unwrap(), first);

    fs::write(saves.join("slot1.sav"), b"alphb").unwrap();
    let edited = backend.observe_local(&saves).unwrap().unwrap();
    assert_ne!(edited, first);

    fs::rename(saves.join("slot1.sav"), saves.join("slot2.sav")).unwrap();
    let renamed = backend.observe_local(&saves).unwrap().unwrap();
    assert_ne!(renamed, edited);

    fs::create_dir(saves.join("extra")).unwrap();
    let with_dir = backend.observe_local(&saves).unwrap().unwrap();
    assert_ne!(with_dir, renamed);

    // The same bytes in another folder give the same revision.
    let other = tree.dir("other");
    fs::write(other.join("slot2.sav"), b"alphb").unwrap();
    fs::create_dir(other.join("extra")).unwrap();
    assert_eq!(backend.observe_local(&other).unwrap().unwrap(), with_dir);
}

#[test]
fn local_revision_respects_limits() {
    let tree = Tree::new();
    let saves = tree.dir("saves");
    fs::write(saves.join("big.sav"), vec![7u8; 64]).unwrap();
    let limits = BackupLimits {
        max_file_bytes: 16,
        ..BackupLimits::default()
    };
    let mut backend = LocalOnlyBackend::new(limits);
    assert!(matches!(
        backend.observe_local(&saves),
        Err(LocalOnlyError::Backup(BackupError::LimitExceeded { .. }))
    ));
}

#[test]
fn transfers_are_refused_and_leave_the_folder_alone() {
    let tree = Tree::new();
    let saves = tree.dir("saves");
    fs::write(saves.join("slot1.sav"), b"keep").unwrap();
    let mut backend = LocalOnlyBackend::default();
    assert!(matches!(
        backend.pull(&saves, TransferMode::Auto),
        Err(LocalOnlyError::NoRemote)
    ));
    assert!(matches!(
        backend.push(&saves, TransferMode::Auto),
        Err(LocalOnlyError::NoRemote)
    ));
    assert_eq!(fs::read(saves.join("slot1.sav")).unwrap(), b"keep");
}

#[test]
fn clean_launch_runs_offline_and_defers_the_push() {
    let tree = Tree::new();
    let saves = tree.dir("saves");
    let backups = tree.dir("backups");
    let mut backend = LocalOnlyBackend::default();
    let mut session =
        SaveRelaySession::new(saves.clone(), backups, BackupLimits::default()).unwrap();

    let launch = session.pre_launch(&mut backend).unwrap();
    assert_eq!(
        launch,
        PreLaunchOutcome::LaunchOffline {
            local_present: false,
            crash_backup: None
        }
    );
    assert!(session.state().dirty_session);

    fs::write(saves.join("slot1.sav"), b"progress").unwrap();
    let exit = session.finish_session(&mut backend, true).unwrap();
    assert_eq!(exit, PostExitOutcome::DeferredOffline);
    assert!(session.state().pending_push);
    assert!(!session.state().dirty_session);
    assert_eq!(
        session.retry_pending_push(&mut backend).unwrap(),
        RetryOutcome::StillOffline
    );

    let second = session.pre_launch(&mut backend).unwrap();
    assert_eq!(
        second,
        PreLaunchOutcome::LaunchOffline {
            local_present: true,
            crash_backup: None
        }
    );
}

#[test]
fn crash_takes_a_verified_backup_that_restores_the_save() {
    let tree = Tree::new();
    let saves = tree.dir("saves");
    let backups = tree.dir("backups");
    fs::write(saves.join("slot1.sav"), b"before").unwrap();
    let mut backend = LocalOnlyBackend::default();
    let mut session =
        SaveRelaySession::new(saves.clone(), backups.clone(), BackupLimits::default()).unwrap();

    session.pre_launch(&mut backend).unwrap();
    fs::write(saves.join("slot1.sav"), b"mid-session").unwrap();
    let exit = session.finish_session(&mut backend, false).unwrap();
    let PostExitOutcome::CrashPreserved {
        backup: Some(backup),
    } = exit
    else {
        panic!("expected a crash backup, got {exit:?}");
    };
    assert!(session.state().dirty_session);

    let restored = tree.dir("restored");
    session.restore_recovery(&backup, &restored).unwrap();
    assert_eq!(
        fs::read(restored.join("slot1.sav")).unwrap(),
        b"mid-session"
    );

    // A later process resuming the dirty state backs up again before launching.
    let state: RelaySessionState = session.state().clone();
    let mut resumed =
        SaveRelaySession::with_state(saves, backups, BackupLimits::default(), state).unwrap();
    let launch = resumed.pre_launch(&mut backend).unwrap();
    assert!(matches!(
        launch,
        PreLaunchOutcome::LaunchOffline {
            local_present: true,
            crash_backup: Some(_)
        }
    ));
}

#[cfg(unix)]
#[test]
fn local_revision_rejects_links() {
    let tree = Tree::new();
    let saves = tree.dir("saves");
    fs::write(saves.join("slot1.sav"), b"data").unwrap();
    std::os::unix::fs::symlink(saves.join("slot1.sav"), saves.join("link")).unwrap();
    let mut backend = LocalOnlyBackend::default();
    assert!(matches!(
        backend.observe_local(&saves),
        Err(LocalOnlyError::Backup(BackupError::Unsupported { .. }))
    ));
}
