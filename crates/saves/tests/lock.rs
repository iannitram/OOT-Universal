use oot_saves::{
    BackupLimits, LockError, PersistedSaveRelaySession, SaveRootLock, SessionStoreError,
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Tree(PathBuf);

impl Tree {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "oot-save-lock-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("saves")).unwrap();
        fs::create_dir_all(path.join("state")).unwrap();
        fs::create_dir_all(path.join("backups")).unwrap();
        Self(path)
    }
    fn saves(&self) -> PathBuf {
        self.0.join("saves")
    }
    fn lock(&self) -> PathBuf {
        self.0.join("state").join("save.lock")
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn second_acquire_in_the_same_process_is_busy_until_release() {
    let tree = Tree::new();
    let first = SaveRootLock::acquire(tree.lock(), tree.saves()).unwrap();
    assert!(matches!(
        SaveRootLock::acquire(tree.lock(), tree.saves()),
        Err(LockError::Busy)
    ));
    drop(first);
    SaveRootLock::acquire(tree.lock(), tree.saves()).expect("released on drop");
}

#[test]
fn lock_path_inside_or_equal_to_the_save_dir_is_rejected() {
    let tree = Tree::new();
    let inside = tree.saves().join("save.lock");
    assert!(matches!(
        SaveRootLock::acquire(&inside, tree.saves()),
        Err(LockError::InvalidPath(_))
    ));
    assert!(!inside.exists(), "nothing created inside the save dir");
    assert!(matches!(
        SaveRootLock::acquire(tree.saves(), tree.saves()),
        Err(LockError::InvalidPath(_))
    ));
}

#[test]
fn directory_lock_path_is_rejected() {
    let tree = Tree::new();
    assert!(SaveRootLock::acquire(tree.0.join("state"), tree.saves()).is_err());
}

#[cfg(unix)]
#[test]
fn symlinked_lock_file_is_rejected() {
    let tree = Tree::new();
    let target = tree.0.join("elsewhere");
    fs::write(&target, b"").unwrap();
    std::os::unix::fs::symlink(&target, tree.lock()).unwrap();
    assert!(matches!(
        SaveRootLock::acquire(tree.lock(), tree.saves()),
        Err(LockError::InvalidPath(_))
    ));
}

#[test]
fn persisted_session_holds_the_lock_from_open_until_dropped() {
    let tree = Tree::new();
    let state = tree.0.join("state").join("session.json");
    let lock = SaveRootLock::acquire(tree.lock(), tree.saves()).unwrap();
    let session = PersistedSaveRelaySession::open_locked(
        lock,
        tree.saves(),
        tree.0.join("backups"),
        state,
        BackupLimits::default(),
    )
    .unwrap();
    assert!(matches!(
        SaveRootLock::acquire(tree.lock(), tree.saves()),
        Err(LockError::Busy)
    ));
    drop(session);
    SaveRootLock::acquire(tree.lock(), tree.saves()).unwrap();
}

#[test]
fn open_locked_rejects_a_lock_for_another_save_dir() {
    let tree = Tree::new();
    let other = tree.0.join("other");
    fs::create_dir(&other).unwrap();
    let lock = SaveRootLock::acquire(tree.lock(), &other).unwrap();
    let result = PersistedSaveRelaySession::open_locked(
        lock,
        tree.saves(),
        tree.0.join("backups"),
        tree.0.join("state").join("session.json"),
        BackupLimits::default(),
    );
    assert!(matches!(result, Err(SessionStoreError::InvalidPath(_))));
    SaveRootLock::acquire(tree.lock(), &other).expect("guard dropped with the failed open");
}

#[test]
fn acquire_requires_the_fixed_lock_file_name() {
    let tree = Tree::new();
    let other = tree.0.join("state").join("session.json");
    assert!(matches!(
        SaveRootLock::acquire(&other, tree.saves()),
        Err(LockError::InvalidPath(_))
    ));
    assert!(!other.exists(), "nothing created for a rejected name");
}

#[test]
fn open_locked_rejects_state_in_another_directory_than_the_lock() {
    let tree = Tree::new();
    let elsewhere = tree.0.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    let lock = SaveRootLock::acquire(tree.lock(), tree.saves()).unwrap();
    let result = PersistedSaveRelaySession::open_locked(
        lock,
        tree.saves(),
        tree.0.join("backups"),
        elsewhere.join("session.json"),
        BackupLimits::default(),
    );
    assert!(matches!(result, Err(SessionStoreError::InvalidPath(_))));
}

#[test]
fn open_locked_rejects_the_lock_file_as_state_file() {
    let tree = Tree::new();
    let lock = SaveRootLock::acquire(tree.lock(), tree.saves()).unwrap();
    let result = PersistedSaveRelaySession::open_locked(
        lock,
        tree.saves(),
        tree.0.join("backups"),
        tree.lock(),
        BackupLimits::default(),
    );
    assert!(matches!(result, Err(SessionStoreError::InvalidPath(_))));
}

#[test]
fn different_state_dirs_cannot_both_lock_the_same_save_dir() {
    let tree = Tree::new();
    let other_state = tree.0.join("state-b");
    fs::create_dir(&other_state).unwrap();
    let first = SaveRootLock::acquire(tree.lock(), tree.saves()).unwrap();
    assert!(matches!(
        SaveRootLock::acquire(other_state.join("save.lock"), tree.saves()),
        Err(LockError::Busy)
    ));
    drop(first);
    SaveRootLock::acquire(other_state.join("save.lock"), tree.saves())
        .expect("free once the first holder is gone");
}

#[test]
fn failed_second_lock_does_not_keep_the_state_lock() {
    let tree = Tree::new();
    let other_state = tree.0.join("state-b");
    fs::create_dir(&other_state).unwrap();
    let _first = SaveRootLock::acquire(tree.lock(), tree.saves()).unwrap();
    assert!(SaveRootLock::acquire(other_state.join("save.lock"), tree.saves()).is_err());
    let other_saves = tree.0.join("saves-b");
    fs::create_dir(&other_saves).unwrap();
    SaveRootLock::acquire(other_state.join("save.lock"), &other_saves)
        .expect("state lock released after the failed attempt");
}
