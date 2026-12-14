//! A [`RelayBackend`] with no network: the remote is always offline.
//!
//! This is the interim backend that lets [`crate::SaveRelaySession`] run its
//! whole lifecycle (dirty-session tracking, crash backups, deferred pushes)
//! around each launch before a live relay exists. The local revision is a
//! content fingerprint of the save folder, so it changes exactly when a save
//! file's name, structure or bytes change.
//!
//! Because the remote is offline, a clean exit records a deferred push and
//! takes no backup; verified backups come from crash handling (an unclean exit
//! or a dirty session found at the next launch). Transfers are refused.

use crate::session::{RelayBackend, RemoteState, TransferMode, TransferResult};
use crate::snapshot::{fingerprint, BackupError, BackupLimits};
use std::fmt;
use std::path::Path;

/// Failure from [`LocalOnlyBackend`].
#[derive(Debug)]
pub enum LocalOnlyError {
    /// The save folder could not be read under the backup rules.
    Backup(BackupError),
    /// A pull or push was requested, but there is no remote.
    NoRemote,
}

impl fmt::Display for LocalOnlyError {
    /// Formats a human-readable offline-backend error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Backup(error) => write!(f, "cannot read the save folder: {error}"),
            Self::NoRemote => write!(f, "no remote relay is configured"),
        }
    }
}

impl std::error::Error for LocalOnlyError {}

impl From<BackupError> for LocalOnlyError {
    /// Wraps a `BackupError` in `LocalOnlyError::Backup`.
    fn from(error: BackupError) -> Self {
        Self::Backup(error)
    }
}

/// Offline relay backend deriving the local revision from the save folder.
#[derive(Clone, Copy, Debug, Default)]
pub struct LocalOnlyBackend {
    limits: BackupLimits,
}

impl LocalOnlyBackend {
    /// Uses `limits` when reading the save folder; keep them equal to the
    /// session's limits so both accept the same trees.
    pub fn new(limits: BackupLimits) -> Self {
        Self { limits }
    }
}

impl RelayBackend for LocalOnlyBackend {
    type Error = LocalOnlyError;

    /// Computes a deterministic local revision token (`local-<sha256>`) from `save_dir`, or
    /// `Ok(None)` when the directory does not exist.
    fn observe_local(&mut self, save_dir: &Path) -> Result<Option<String>, Self::Error> {
        if !save_dir.exists() {
            return Ok(None);
        }
        Ok(fingerprint(save_dir, &self.limits)?.map(|digest| format!("local-{digest}")))
    }

    /// Always reports the remote relay as offline with no revision or lock held.
    fn observe_remote(&mut self) -> Result<RemoteState, Self::Error> {
        Ok(RemoteState {
            online: false,
            revision: None,
            held: None,
        })
    }

    /// Refuses remote pulls because no remote relay is configured.
    fn pull(
        &mut self,
        _save_dir: &Path,
        _mode: TransferMode,
    ) -> Result<TransferResult, Self::Error> {
        Err(LocalOnlyError::NoRemote)
    }

    /// Refuses remote pushes because no remote relay is configured.
    fn push(
        &mut self,
        _save_dir: &Path,
        _mode: TransferMode,
    ) -> Result<TransferResult, Self::Error> {
        Err(LocalOnlyError::NoRemote)
    }
}
