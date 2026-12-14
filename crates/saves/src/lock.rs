//! Cross-process lock for one save directory and its session state.
//!
//! The lock is an advisory OS file lock (`File::try_lock`) on a caller-chosen
//! file outside the save directory, normally the layout's `save.lock`, plus a
//! second lock file named for the save directory and placed beside it, so one
//! save directory has one guard whatever state directory a caller uses. The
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
    /// Formats a human-readable save-lock acquisition or path validation error.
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
    /// Wraps an OS I/O error in `LockError::Io`.
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<StoreError> for LockError {
    /// Maps a `session_store::StoreError` from path normalization into `LockError`.
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Io(error) => Self::Io(error),
            StoreError::InvalidPath(reason) => Self::InvalidPath(reason),
            _ => Self::InvalidPath("path could not be resolved"),
        }
    }
}

/// The only accepted lock file name. Pinning it means one state directory has
/// one lock file, so two callers cannot guard the same pair with different
/// files.
pub const LOCK_FILE_NAME: &str = "save.lock";

/// Guard for the locks on one save directory and its state directory. Released on drop.
#[derive(Debug)]
pub struct SaveRootLock {
    // Held only to keep the OS lock; closing the handle releases it.
    _file: File,
    _dir_file: File,
    save_dir: PathBuf,
    lock_path: PathBuf,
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
        if leaf != LOCK_FILE_NAME {
            return Err(LockError::InvalidPath("lock file must be named save.lock"));
        }
        let resolved = fs::canonicalize(parent)?.join(leaf);
        // Reject lock paths inside or enclosing `save_dir` to avoid self-locking or save-tree pollution.
        if resolved.starts_with(&save_dir) || save_dir.starts_with(&resolved) {
            return Err(LockError::InvalidPath(
                "lock file must be outside and non-overlapping with the save directory",
            ));
        }
        let state_file = lock_regular_file(&resolved)?;
        // A second lock keyed to the save directory itself, so two state
        // directories cannot both guard one save tree. It sits beside the save
        // directory, never inside it.
        let dir_lock_path = dir_lock_path(&save_dir)?;
        if dir_lock_path == resolved {
            return Err(LockError::InvalidPath(
                "state lock file must not be the save directory's own lock file",
            ));
        }
        let dir_file = lock_regular_file(&dir_lock_path)?;
        Ok(Self {
            _file: state_file,
            _dir_file: dir_file,
            save_dir,
            lock_path: resolved,
        })
    }

    /// The resolved lock file path.
    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    /// The descriptors holding the two OS locks. A child that keeps them open
    /// across exec keeps the save directory locked after this guard is gone, so
    /// the lock can follow a game that outlives its launcher. Valid only while
    /// this guard lives.
    #[cfg(unix)]
    pub fn raw_fds(&self) -> [std::os::fd::RawFd; 2] {
        use std::os::fd::AsRawFd;
        [self._file.as_raw_fd(), self._dir_file.as_raw_fd()]
    }

    /// The normalized save directory this lock was taken for.
    pub fn save_dir(&self) -> &Path {
        &self.save_dir
    }
}

/// Sibling lock file for a save directory: `.<name>.lock` in its parent.
fn dir_lock_path(save_dir: &Path) -> Result<PathBuf, LockError> {
    let parent = save_dir.parent().ok_or(LockError::InvalidPath(
        "save directory has no parent for its lock file",
    ))?;
    let leaf = save_dir.file_name().ok_or(LockError::InvalidPath(
        "save directory has no name for its lock file",
    ))?;
    let mut name = std::ffi::OsString::from(".");
    name.push(leaf);
    name.push(".lock");
    Ok(parent.join(name))
}

/// Check, open and try-lock one regular lock file.
fn lock_regular_file(path: &Path) -> Result<File, LockError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !metadata.file_type().is_file() => {
            return Err(LockError::InvalidPath(
                "lock path must be a regular file, not a link or directory",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let file = open_lock_file(path)?;
    verify_opened(&file, path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(LockError::Busy),
        Err(TryLockError::Error(error)) => Err(error.into()),
    }
}

/// Open without following a link into a new file: an existing leaf is opened
/// without `create` (nothing can be created through a link), and a missing one
/// is made with `create_new` (O_EXCL), which refuses to follow a link.
fn open_lock_file(path: &Path) -> Result<File, LockError> {
    for _ in 0..2 {
        match OpenOptions::new().read(true).write(true).open(path) {
            Ok(file) => return Ok(file),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        match OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)
        {
            Ok(file) => return Ok(file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    Err(LockError::InvalidPath("lock path changed while opening"))
}

/// Confirm the open handle is the regular file now at `path`, so a link
/// swapped in after the pre-check cannot redirect the lock.
fn verify_opened(file: &File, path: &Path) -> Result<(), LockError> {
    let now = fs::symlink_metadata(path)?;
    if !now.file_type().is_file() || !file.metadata()?.is_file() {
        return Err(LockError::InvalidPath(
            "lock path must be a regular file, not a link or directory",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let opened = file.metadata()?;
        if (opened.dev(), opened.ino()) != (now.dev(), now.ino()) {
            return Err(LockError::InvalidPath("lock path changed while opening"));
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn handle_reached_through_a_link_is_not_accepted() {
        let dir = std::env::temp_dir().join(format!("oot-lock-unit-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target");
        let link = dir.join("link");
        fs::write(&target, b"").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        // A handle opened through the link, as a racing swap would produce.
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&link)
            .unwrap();
        assert!(matches!(
            verify_opened(&file, &link),
            Err(LockError::InvalidPath(_))
        ));
        assert!(verify_opened(&file, &target).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }
}
