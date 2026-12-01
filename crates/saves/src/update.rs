//! Gate a caller-owned update on a newly verified save backup.

use crate::{back_up, BackupError, BackupLimits, Receipt};
use std::path::Path;

/// Result of an update that ran after its save backup was verified.
#[derive(Debug)]
pub struct UpdateSuccess<T> {
    /// The value returned by the caller-owned update.
    pub value: T,
    /// Receipt for the verified pre-update save generation.
    pub receipt: Receipt,
}

/// A backup rejection or an update failure with the recovery receipt retained.
#[derive(Debug)]
pub enum UpdateError<E> {
    /// No verified backup was published; the update closure was not called.
    Backup(BackupError),
    /// The update failed after backup; use this receipt with `restore`.
    Update { receipt: Receipt, error: E },
}

/// Backs up `save_dir`, then invokes `update` only after backup verification succeeds.
///
/// On update failure, the published receipt is returned with the caller's error so
/// the caller can restore the exact pre-update bytes with [`crate::restore`].
pub fn run_after_verified_backup<T, E>(
    save_dir: &Path,
    backup_root: &Path,
    limits: &BackupLimits,
    update: impl FnOnce() -> Result<T, E>,
) -> Result<UpdateSuccess<T>, UpdateError<E>> {
    let receipt = back_up(save_dir, backup_root, limits).map_err(UpdateError::Backup)?;
    match update() {
        Ok(value) => Ok(UpdateSuccess { value, receipt }),
        Err(error) => Err(UpdateError::Update { receipt, error }),
    }
}
