//! Kill-the-holder test, alone in its own test binary: spawning a child while
//! sibling tests hold locks in this process lets the child briefly inherit
//! their descriptors (and so their locks) between fork and exec.

use oot_saves::{LockError, SaveRootLock};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::PathBuf,
    process::{Command, Stdio},
};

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
    let root = std::env::temp_dir().join(format!("oot-save-lock-kill-{}", std::process::id()));
    let saves = root.join("saves");
    let lock = root.join("state").join("save.lock");
    fs::create_dir_all(&saves).unwrap();
    fs::create_dir_all(lock.parent().unwrap()).unwrap();
    let mut child = Command::new(helper_path())
        .arg(&lock)
        .arg(&saves)
        .stdout(Stdio::piped())
        .spawn()
        .expect("spawn the hold_lock example");
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    assert_eq!(line.trim(), "locked");

    assert!(matches!(
        SaveRootLock::acquire(&lock, &saves),
        Err(LockError::Busy)
    ));
    child.kill().unwrap(); // SIGKILL on Unix: no cleanup code runs.
    child.wait().unwrap();
    SaveRootLock::acquire(&lock, &saves).expect("kernel released the dead holder");
    let _ = fs::remove_dir_all(&root);
}
