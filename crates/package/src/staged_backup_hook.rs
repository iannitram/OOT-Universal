// SPDX-License-Identifier: GPL-3.0-only
//! Installer and updater pre-mutation staged backup hook enforcing `R14`
//! (`KEEP = 5`) retention, `M19` byte-verified backups with automatic rollback,
//! and atomic install receipt persistence (`Wave 28.1` / `#479`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fmt;
use std::path::{Path, PathBuf};

use oot_platform_support::atomic_io::atomic_write;
use oot_platform_support::staged_backup::{
    backup_before_replacing, list, prune, restore, same_contents, KEEP,
};

/// Canonical retention limit enforced across installer staged backups (`R14`).
pub const INSTALLER_BACKUP_KEEP: usize = KEEP;

/// Path-free error returned by installer staged backup hooks (`M10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StagedBackupHookError {
    /// Failed to create or verify the pre-mutation backup snapshot.
    BackupFailed(String),
    /// Installer mutation failed; pre-mutation snapshot rollback was attempted.
    MutationRolledBack {
        /// Reason the mutation failed (path-free).
        reason: String,
        /// Whether an automatic rollback restore succeeded.
        restored: bool,
    },
    /// Snapshot listing, verification, or pruning failed.
    VerifyOrPruneFailed(String),
    /// Atomic install receipt write failed.
    ReceiptWriteFailed(String),
}

impl fmt::Display for StagedBackupHookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BackupFailed(detail) => {
                write!(f, "installer pre-mutation backup failed: {detail}")
            }
            Self::MutationRolledBack { reason, restored } => write!(
                f,
                "installer mutation failed (rolled_back={restored}): {reason}"
            ),
            Self::VerifyOrPruneFailed(detail) => {
                write!(f, "installer backup verify/prune failed: {detail}")
            }
            Self::ReceiptWriteFailed(detail) => {
                write!(f, "atomic install receipt write failed: {detail}")
            }
        }
    }
}

impl std::error::Error for StagedBackupHookError {}

/// Executes an installer or updater mutation guarded by an `M19` byte-verified
/// pre-mutation backup pruned to `R14` (`KEEP = 5`).
///
/// If `mutate` returns `Err`, automatically restores the pre-mutation snapshot
/// when one was captured before returning [`StagedBackupHookError::MutationRolledBack`].
pub fn run_installer_mutation_with_staged_backup<T, E, F>(
    target_root: &Path,
    backup_root: &Path,
    unix_secs: u64,
    mutate: F,
) -> Result<(T, Option<PathBuf>), StagedBackupHookError>
where
    F: FnOnce(&Path) -> Result<T, E>,
    E: fmt::Display,
{
    let snapshot = backup_before_replacing(target_root, backup_root, unix_secs)
        .map_err(|e| StagedBackupHookError::BackupFailed(format!("I/O error ({})", e.kind())))?;

    match mutate(target_root) {
        Ok(value) => Ok((value, snapshot)),
        Err(err) => {
            let mut restored = false;
            if let Some(snap_path) = snapshot.as_deref() {
                if let Some(stamp_name) = snap_path.file_name().and_then(|n| n.to_str()) {
                    restored = restore(
                        backup_root,
                        stamp_name,
                        target_root,
                        unix_secs.saturating_add(1),
                    )
                    .is_ok();
                }
            }
            Err(StagedBackupHookError::MutationRolledBack {
                reason: err.to_string(),
                restored,
            })
        }
    }
}

/// Lists snapshots in `backup_root`, verifies that the newest snapshot matches
/// `reference_file` when provided, and prunes older snapshots beyond [`INSTALLER_BACKUP_KEEP`].
///
/// Returns `(pruned_count, remaining_count)`.
pub fn verify_and_prune_staged_backups(
    backup_root: &Path,
    verify_pair: Option<(&Path, &Path)>,
) -> Result<(usize, usize), StagedBackupHookError> {
    if let Some((a, b)) = verify_pair {
        let same = same_contents(a, b).map_err(|e| {
            StagedBackupHookError::VerifyOrPruneFailed(format!(
                "byte comparison failed ({})",
                e.kind()
            ))
        })?;
        if !same {
            return Err(StagedBackupHookError::VerifyOrPruneFailed(
                "byte verification mismatch".to_owned(),
            ));
        }
    }
    let pruned = prune(backup_root, INSTALLER_BACKUP_KEEP).map_err(|e| {
        StagedBackupHookError::VerifyOrPruneFailed(format!("prune failed ({})", e.kind()))
    })?;
    let remaining = list(backup_root)
        .map_err(|e| {
            StagedBackupHookError::VerifyOrPruneFailed(format!("list failed ({})", e.kind()))
        })?
        .len();
    Ok((pruned, remaining))
}

/// Atomically writes an installer/updater receipt file using `atomic_io::atomic_write`.
pub fn write_atomic_install_receipt(
    receipt_path: &Path,
    contents: &[u8],
) -> Result<(), StagedBackupHookError> {
    atomic_write(receipt_path, contents)
        .map_err(|e| StagedBackupHookError::ReceiptWriteFailed(format!("I/O error ({})", e.kind())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDirGuard(PathBuf);

    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("oot-w28-pkg-{label}-{}-{seq}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("create temp dir");
            Self(dir)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn installer_hook_rolls_back_prunes_and_writes_receipt() {
        let tmp = TempDirGuard::new("hook");
        let target = tmp.path().join("install");
        let backups = tmp.path().join("backups");
        let receipt = tmp.path().join("receipt.txt");
        fs::create_dir_all(&target).expect("mkdir target");
        fs::write(target.join("app.bin"), b"stable").expect("write stable");

        let err =
            run_installer_mutation_with_staged_backup(&target, &backups, 1_700_003_000, |dir| {
                fs::write(dir.join("app.bin"), b"broken").expect("corrupt");
                Err::<(), &str>("install step failed")
            })
            .expect_err("expected rollback");
        assert!(err.to_string().contains("rolled_back=true"));
        assert_eq!(fs::read(target.join("app.bin")).expect("read"), b"stable");

        let (pruned, remaining) =
            verify_and_prune_staged_backups(&backups, None).expect("verify and prune");
        assert_eq!(pruned, 0);
        assert!(remaining <= INSTALLER_BACKUP_KEEP);

        write_atomic_install_receipt(&receipt, b"ok:v1\n").expect("write receipt");
        assert_eq!(fs::read(&receipt).expect("read receipt"), b"ok:v1\n");
    }
}
