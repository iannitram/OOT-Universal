//! Gate a caller-owned update on a newly verified save backup.

use crate::snapshot::create_update_backup_root;
use crate::{back_up, BackupError, BackupLimits, Receipt};
use std::{
    fs,
    path::{Path, PathBuf},
};

/// Result of an update that ran after its save backup was verified.
#[derive(Debug)]
pub struct UpdateSuccess<T> {
    /// The value returned by the caller-owned update.
    pub value: T,
    /// Root of this update's verified backup. Pass it to [`crate::restore`].
    pub backup_root: PathBuf,
    /// Receipt for the verified pre-update save generation.
    pub receipt: Receipt,
}

/// A backup rejection or an update failure with the recovery receipt retained.
#[derive(Debug)]
pub enum UpdateError<E> {
    /// No verified backup was published; the update closure was not called.
    Backup(BackupError),
    /// The update failed after backup. Pass this update's root to [`crate::restore`].
    Update {
        backup_root: PathBuf,
        receipt: Receipt,
        error: E,
    },
}

/// Backs up `save_dir`, then invokes `update` only after backup verification succeeds.
///
/// Each update owns a fresh child under the supplied backup root, so later backups
/// cannot replace its receipt. The caller serializes operations
/// that modify the same save directory and bounds growth with
/// [`crate::prune_backups`] under the save-root lock. Restore from the returned child root.
pub fn run_after_verified_backup<T, E>(
    save_dir: &Path,
    backup_root: &Path,
    limits: &BackupLimits,
    update: impl FnOnce() -> Result<T, E>,
) -> Result<UpdateSuccess<T>, UpdateError<E>> {
    let backup_root =
        create_update_backup_root(save_dir, backup_root).map_err(UpdateError::Backup)?;
    let receipt = match back_up(save_dir, &backup_root, limits) {
        Ok(receipt) => receipt,
        Err(error) => {
            let _ = fs::remove_dir(&backup_root);
            return Err(UpdateError::Backup(error));
        }
    };
    match update() {
        Ok(value) => Ok(UpdateSuccess {
            value,
            backup_root,
            receipt,
        }),
        Err(error) => Err(UpdateError::Update {
            backup_root,
            receipt,
            error,
        }),
    }
}
