//! Cross-process lock for one save directory and its session state.
//!
//! The lock is an advisory OS file lock (`File::try_lock`) on a caller-chosen
//! file outside the save directory, normally the layout's `save.lock`. The
//! kernel drops it when the holder exits for any reason, including SIGKILL, so
//! a crashed launcher never leaves a stale lock. The lock file is never
//! removed: deleting it while held would let a second process lock a new inode.

use crate::session_store::{normalize_for_compare, StoreError};
use std::{
    fmt,
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub enum LockError {
    /// Another holder (this or another process) has the lock.
    Busy,
    InvalidPath(&'static str),
    Io(io::Error),
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => write!(f, "the save directory is in use by another session"),
            Self::InvalidPath(reason) => write!(f, "invalid save lock path: {reason}"),
            Self::Io(error) => write!(f, "save lock I/O error: {error}"),
        }
    }
}

impl std::error::Error for LockError {}

impl From<io::Error> for LockError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<StoreError> for LockError {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Io(error) => Self::Io(error),
            StoreError::InvalidPath(reason) => Self::InvalidPath(reason),
            _ => Self::InvalidPath("path could not be resolved"),
        }
    }
}

/// Guard for the lock on one save directory. Released on drop.
#[derive(Debug)]
pub struct SaveRootLock {
    // Held only to keep the OS lock; closing the handle releases it.
    _file: File,
    save_dir: PathBuf,
}

impl SaveRootLock {
    /// Take the lock without waiting. `lock_path` must be outside and not
    /// overlapping `save_dir`, its parent must exist, and it must not be a
    /// symlink or non-regular file. The file is created if absent.
    pub fn acquire(
        lock_path: impl AsRef<Path>,
        save_dir: impl AsRef<Path>,
    ) -> Result<Self, LockError> {
        let lock_path = lock_path.as_ref();
        let save_dir = normalize_for_compare(save_dir.as_ref())?;
        let parent = lock_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let leaf = lock_path
            .file_name()
            .ok_or(LockError::InvalidPath("lock path has no file name"))?;
        let resolved = fs::canonicalize(parent)?.join(leaf);
        if resolved.starts_with(&save_dir) || save_dir.starts_with(&resolved) {
            return Err(LockError::InvalidPath(
                "lock file must be outside and non-overlapping with the save directory",
            ));
        }
        match fs::symlink_metadata(&resolved) {
            Ok(metadata) if !metadata.file_type().is_file() => {
                return Err(LockError::InvalidPath(
                    "lock path must be a regular file, not a link or directory",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&resolved)?;
        match file.try_lock() {
            Ok(()) => Ok(Self {
                _file: file,
                save_dir,
            }),
            Err(TryLockError::WouldBlock) => Err(LockError::Busy),
            Err(TryLockError::Error(error)) => Err(error.into()),
        }
    }

    /// The normalized save directory this lock was taken for.
    pub fn save_dir(&self) -> &Path {
        &self.save_dir
    }
}
