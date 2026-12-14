//! Bounded retention for per-update session backups.
//!
//! [`crate::run_after_verified_backup`] gives every pull, crash recovery and
//! conflict its own `update-<pid>-<nanos>-<seq>` child under the backup root and
//! never removes one. [`prune_backups`] keeps the newest verified children (five
//! by default, owner ruling R14), every child an open conflict still points at,
//! and removes interrupted `staging-*` leftovers and unpublished children older
//! than a bound. Age and order come from the time embedded in each name, not
//! from file times, so they survive copies and need no clock-skew handling.
//! Only entries with exactly our names are touched; symlinks are never followed.
//! The caller must hold the [`SaveRootLock`], which this function demands as proof.

use crate::snapshot::{is_link_like, require_absolute, require_not_nested, require_real_dir};
use crate::{read_receipt, BackupError, BackupLimits, SaveRootLock};
use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Newest verified update backups kept by default (owner ruling R14).
pub const DEFAULT_KEEP_NEWEST: usize = 5;
/// Unpublished or interrupted backup leftovers older than this are removed.
pub const DEFAULT_ORPHAN_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// How many backups to keep and how old an orphan must be before removal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetentionPolicy {
    /// Verified backups to keep, not counting protected ones. At least 1.
    pub keep_newest: usize,
    /// Orphans (staging or unpublished children) older than this are removed.
    pub orphan_max_age: Duration,
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            keep_newest: DEFAULT_KEEP_NEWEST,
            orphan_max_age: DEFAULT_ORPHAN_MAX_AGE,
        }
    }
}

/// What one pruning pass kept and removed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RetentionReport {
    /// Verified backups left in place, newest first.
    pub kept: Vec<PathBuf>,
    /// Verified backups removed because they fell outside the bound.
    pub removed_backups: Vec<PathBuf>,
    /// Staging directories and unpublished children removed as stale.
    pub removed_orphans: Vec<PathBuf>,
}

#[derive(Debug)]
pub enum RetentionError {
    InvalidPolicy(&'static str),
    Backup(BackupError),
    Io(io::Error),
}

impl fmt::Display for RetentionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPolicy(reason) => write!(f, "invalid retention policy: {reason}"),
            Self::Backup(error) => write!(f, "{error}"),
            Self::Io(error) => write!(f, "retention I/O error: {error}"),
        }
    }
}

impl std::error::Error for RetentionError {}

impl From<io::Error> for RetentionError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<BackupError> for RetentionError {
    fn from(error: BackupError) -> Self {
        Self::Backup(error)
    }
}

/// Prunes `backup_root` under `lock`.
///
/// `protected` lists backup children (as returned in a `SnapshotRecovery`, i.e.
/// `backup_root.join(name)`) that an open conflict still references. They are
/// kept in addition to the newest `policy.keep_newest` verified children.
/// `now` is a parameter so tests need no real waiting.
pub fn prune_backups(
    lock: &SaveRootLock,
    backup_root: &Path,
    protected: &[PathBuf],
    policy: &RetentionPolicy,
    limits: &BackupLimits,
    now: SystemTime,
) -> Result<RetentionReport, RetentionError> {
    if policy.keep_newest == 0 {
        return Err(RetentionError::InvalidPolicy(
            "keep_newest must be at least 1",
        ));
    }
    require_absolute(backup_root)?;
    require_real_dir(backup_root)?;
    require_not_nested(lock.save_dir(), backup_root)?;

    let now_nanos = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let is_stale =
        |stamp: &Stamp| now_nanos.saturating_sub(stamp.nanos) > policy.orphan_max_age.as_nanos();

    let mut report = RetentionReport::default();
    let mut verified: Vec<(Stamp, PathBuf)> = Vec::new();
    for entry in fs::read_dir(backup_root)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let path = entry.path();
        if !is_real_dir(&path)? {
            continue;
        }
        if let Some(stamp) = Stamp::parse(&name, "staging-") {
            if is_stale(&stamp) {
                fs::remove_dir_all(&path)?;
                report.removed_orphans.push(path);
            }
        } else if let Some(stamp) = Stamp::parse(&name, "update-") {
            if is_verified(&path, limits) {
                verified.push((stamp, path));
            } else if !protected.contains(&path) && is_stale(&stamp) {
                fs::remove_dir_all(&path)?;
                report.removed_orphans.push(path);
            }
        }
    }

    verified.sort_by(|a, b| b.cmp(a));
    let mut unprotected_kept = 0;
    for (_, path) in verified {
        if protected.contains(&path) {
            report.kept.push(path);
        } else if unprotected_kept < policy.keep_newest {
            unprotected_kept += 1;
            report.kept.push(path);
        } else {
            fs::remove_dir_all(&path)?;
            report.removed_backups.push(path);
        }
    }

    for child in &report.kept {
        for entry in fs::read_dir(child)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let path = entry.path();
            let stale = Stamp::parse(&name, "staging-").is_some_and(|stamp| is_stale(&stamp));
            if stale && is_real_dir(&path)? {
                fs::remove_dir_all(&path)?;
                report.removed_orphans.push(path);
            }
        }
    }
    Ok(report)
}

/// The time and sequence embedded in `<prefix><pid>-<nanos>-<seq>` (all hex).
/// Field order gives chronological order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Stamp {
    nanos: u128,
    seq: u64,
    pid: u64,
}

impl Stamp {
    fn parse(name: &str, prefix: &str) -> Option<Self> {
        let mut parts = name.strip_prefix(prefix)?.split('-');
        let pid = u64::from_str_radix(hex(parts.next()?)?, 16).ok()?;
        let nanos = u128::from_str_radix(hex(parts.next()?)?, 16).ok()?;
        let seq = u64::from_str_radix(hex(parts.next()?)?, 16).ok()?;
        parts.next().is_none().then_some(Self { nanos, seq, pid })
    }
}

fn hex(part: &str) -> Option<&str> {
    (!part.is_empty() && part.bytes().all(|b| b.is_ascii_hexdigit())).then_some(part)
}

fn is_real_dir(path: &Path) -> io::Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    Ok(metadata.is_dir() && !is_link_like(&metadata))
}

/// A child counts as verified when its receipt parses and names a real generation directory.
fn is_verified(child: &Path, limits: &BackupLimits) -> bool {
    read_receipt(child, limits)
        .map(|receipt| is_real_dir(&child.join(&receipt.generation)).unwrap_or(false))
        .unwrap_or(false)
}
