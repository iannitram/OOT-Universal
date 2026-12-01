use oot_saves::{restore, run_after_verified_backup, BackupError, BackupLimits, UpdateError};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Tree(PathBuf);
impl Tree {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "oot-saves-update-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn dir(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir(&path).unwrap();
        path
    }
}
impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn authored_save(path: &Path) {
    fs::write(path.join("slot.bin"), b"authored fake save bytes\0v1").unwrap();
}

#[test]
fn rejected_backup_never_invokes_update() {
    let tree = Tree::new();
    let saves = tree.dir("saves");
    let backups = tree.dir("backups");
    authored_save(&saves);
    let limits = BackupLimits {
        max_entries: 0,
        ..BackupLimits::default()
    };
    let mut called = false;
    let result = run_after_verified_backup(&saves, &backups, &limits, || {
        called = true;
        Ok::<_, ()>(())
    });
    assert!(!called);
    assert_eq!(fs::read_dir(&backups).unwrap().count(), 0);
    assert!(matches!(
        result,
        Err(UpdateError::Backup(BackupError::LimitExceeded { .. }))
    ));
}

#[test]
fn update_failure_returns_receipt_that_restores_exact_bytes() {
    let tree = Tree::new();
    let saves = tree.dir("saves");
    let backups = tree.dir("backups");
    let recovered = tree.dir("recovered");
    authored_save(&saves);
    let original = fs::read(saves.join("slot.bin")).unwrap();
    let result = run_after_verified_backup(&saves, &backups, &BackupLimits::default(), || {
        fs::write(saves.join("slot.bin"), b"partial update output").unwrap();
        Err::<(), _>("synthetic update failed")
    });
    let (failed_root, receipt) = match result {
        Err(UpdateError::Update {
            backup_root,
            receipt,
            error,
        }) => {
            assert_eq!(error, "synthetic update failed");
            (backup_root, receipt)
        }
        other => panic!("unexpected result: {other:?}"),
    };
    let next = run_after_verified_backup(&saves, &backups, &BackupLimits::default(), || {
        Ok::<_, ()>(())
    })
    .unwrap();
    assert_ne!(failed_root, next.backup_root);
    assert_eq!(
        receipt,
        oot_saves::read_receipt(&failed_root, &BackupLimits::default()).unwrap()
    );
    restore(&failed_root, &recovered, &BackupLimits::default()).unwrap();
    assert_eq!(fs::read(recovered.join("slot.bin")).unwrap(), original);
}

#[test]
fn successful_update_returns_value_and_receipt() {
    let tree = Tree::new();
    let saves = tree.dir("saves");
    let backups = tree.dir("backups");
    authored_save(&saves);
    let outcome = run_after_verified_backup(&saves, &backups, &BackupLimits::default(), || {
        Ok::<_, ()>("updated")
    })
    .unwrap();
    assert_eq!(outcome.value, "updated");
    assert_eq!(
        outcome.receipt,
        oot_saves::read_receipt(&outcome.backup_root, &BackupLimits::default()).unwrap()
    );
}
