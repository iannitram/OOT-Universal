use oot_saves::{
    BackupLimits, LockError, PersistedSaveRelaySession, SaveRootLock, SessionStoreError,
};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Command, Stdio},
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

/// Cargo builds examples before running integration tests, but where the test
/// binary sits relative to them depends on the cargo layout, so search upward.
fn helper_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let name = format!("hold_lock{}", std::env::consts::EXE_SUFFIX);
    exe.ancestors()
        .map(|dir| dir.join("examples").join(&name))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("hold_lock example not built near {}", exe.display()))
}

#[test]
fn killed_child_holder_releases_the_lock() {
    let tree = Tree::new();
    let mut child = Command::new(helper_path())
        .arg(tree.lock())
        .arg(tree.saves())
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn the hold_lock example");
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "locked");

    assert!(matches!(
        SaveRootLock::acquire(tree.lock(), tree.saves()),
        Err(LockError::Busy)
    ));
    child.kill().unwrap(); // SIGKILL on Unix: no cleanup code runs.
    child.wait().unwrap();
    SaveRootLock::acquire(tree.lock(), tree.saves()).expect("kernel released the dead holder");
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
