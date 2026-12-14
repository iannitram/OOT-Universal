//! Bounded retention for per-update session backups.
//!
//! [`crate::run_after_verified_backup`] gives every pull, crash recovery and
//! conflict its own `update-<pid>-<nanos>-<seq>` child under the backup root and
//! never removes one. [`prune_backups`] keeps the newest verified children (five
//! by default, owner ruling R14), every child an open conflict still points at,
//! and removes interrupted `staging-*` leftovers and unpublished children older
//! than a bound. Age and order come from the wall-clock time embedded in each name,
//! not from file times, so they survive copies but share the clock's faults: the
//! caller names the backup it just made and that one is always kept. A child whose
//! receipt cannot be checked is reported and never removed.
//! Only entries with exactly our names are touched; symlinks are never followed.
//! The caller must hold the [`SaveRootLock`], which this function demands as proof.

use crate::snapshot::{is_link_like, require_absolute, require_not_nested, require_real_dir};
use crate::{read_receipt, BackupError, BackupLimits, SaveRootLock};
use std::{
    ffi::{OsStr, OsString},
    fmt, fs, io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// Newest verified update backups kept by default (owner ruling R14).
pub const DEFAULT_KEEP_NEWEST: usize = 5;
/// Unpublished or interrupted backup leftovers older than this are removed.
pub const DEFAULT_ORPHAN_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// How far past `now` a stamp may be and still count as an ordinary stamp. Smaller
/// steps of a wall clock (time sync, drift correction) must not reorder backups.
pub const CLOCK_SKEW_TOLERANCE: Duration = Duration::from_secs(5 * 60);

/// Directory entries examined per scan; a larger root is handled over several passes.
pub const MAX_SCAN_ENTRIES: usize = 1024;

/// How many backups to keep and how old an orphan must be before removal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetentionPolicy {
    /// Verified backups to keep, not counting protected ones. At least 1.
    pub keep_newest: usize,
    /// Orphans (staging or unpublished children) older than this are removed.
    pub orphan_max_age: Duration,
}

impl Default for RetentionPolicy {
    /// Returns the default policy keeping [`DEFAULT_KEEP_NEWEST`] backups and expiring orphans
    /// after [`DEFAULT_ORPHAN_MAX_AGE`].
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
    /// Children whose receipt could not be read or checked (limits, I/O, damage).
    /// They are left in place and do not count toward the kept bound.
    pub unverifiable: Vec<PathBuf>,
    /// The scan stopped at [`MAX_SCAN_ENTRIES`]; call again to continue.
    pub truncated: bool,
}

#[derive(Debug)]
pub enum RetentionError {
    InvalidPolicy(&'static str),
    /// A protected or just-created path is not a direct child of the backup root as given.
    NotAChild(PathBuf),
    Backup(BackupError),
    Io(io::Error),
}

impl fmt::Display for RetentionError {
    /// Formats a human-readable retention policy or pruning error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPolicy(reason) => write!(f, "invalid retention policy: {reason}"),
            Self::NotAChild(path) => write!(
                f,
                "protected path is not a direct child of the backup root: {}",
                path.display()
            ),
            Self::Backup(error) => write!(f, "{error}"),
            Self::Io(error) => write!(f, "retention I/O error: {error}"),
        }
    }
}

impl std::error::Error for RetentionError {}

impl From<io::Error> for RetentionError {
    /// Wraps an OS I/O error in `RetentionError::Io`.
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<BackupError> for RetentionError {
    /// Wraps a backup-verification error in `RetentionError::Backup`.
    fn from(error: BackupError) -> Self {
        Self::Backup(error)
    }
}

/// Prunes `backup_root` under `lock`.
///
/// `just_created` is the child [`crate::run_after_verified_backup`] just returned.
/// It always counts among the kept newest, because the embedded time is wall-clock
/// time and a clock reset can make the fresh backup look oldest. Children stamped
/// more than [`CLOCK_SKEW_TOLERANCE`] later than `now` (left by a clock that has since
/// gone backwards) rank below all others on every pass, so they cannot hold slots against newer real backups.
/// `protected` lists children that an open conflict still references; they are kept
/// in addition to the newest `policy.keep_newest`. Both must be spelled
/// `backup_root.join(name)` exactly as `backup_root` is given here, otherwise
/// [`RetentionError::NotAChild`] is returned and nothing is removed, so a
/// protection can never be silently lost to a different spelling.
///
/// Children whose receipt cannot be read or checked are never removed: they are
/// listed in [`RetentionReport::unverifiable`]. A pass examines at most
/// [`MAX_SCAN_ENTRIES`] entries per directory and sets [`RetentionReport::truncated`]
/// when it stopped early; removals are always correct for the entries seen, so
/// calling again continues the work. `now` is a parameter so tests need no waiting.
pub fn prune_backups(
    lock: &SaveRootLock,
    backup_root: &Path,
    just_created: Option<&Path>,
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
    let fresh = just_created
        .map(|path| child_name(backup_root, path))
        .transpose()?;
    let protected = protected
        .iter()
        .map(|path| child_name(backup_root, path))
        .collect::<Result<Vec<_>, _>>()?;
    let pinned =
        |name: &OsStr| protected.iter().any(|p| p == name) || fresh.as_deref() == Some(name);

    let now_nanos = now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let is_stale =
        |stamp: &Stamp| now_nanos.saturating_sub(stamp.nanos) > policy.orphan_max_age.as_nanos();

    let mut report = RetentionReport::default();
    let mut verified: Vec<(Stamp, PathBuf)> = Vec::new();
    let (entries, truncated) = scan(backup_root)?;
    report.truncated = truncated;
    for entry in entries {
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
            match check(&path, limits) {
                Check::Verified => verified.push((stamp, path)),
                Check::Unpublished => {
                    if !pinned(OsStr::new(&name)) && is_stale(&stamp) {
                        fs::remove_dir_all(&path)?;
                        report.removed_orphans.push(path);
                    }
                }
                Check::Unverifiable => report.unverifiable.push(path),
            }
        }
    }

    let is_fresh = |path: &Path| path.file_name() == fresh.as_deref();
    // A stamp far later than `now` came from a clock that has since gone
    // backwards, so it cannot be trusted to mean "newer": such children rank below
    // every other child, on every pass. Small skews stay in plain time order.
    let future_limit = now_nanos.saturating_add(CLOCK_SKEW_TOLERANCE.as_nanos());
    let is_future = |stamp: &Stamp| stamp.nanos > future_limit;
    verified.sort_by_key(|a| std::cmp::Reverse((is_fresh(&a.1), !is_future(&a.0), a.0)));
    let mut unprotected_kept = 0;
    for (_, path) in verified {
        let name = path.file_name().unwrap_or_default();
        if protected.iter().any(|p| p == name) {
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
        let (entries, truncated) = scan(child)?;
        report.truncated |= truncated;
        for entry in entries {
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

/// The final component of `path`, which must be `backup_root.join(name)`.
fn child_name(backup_root: &Path, path: &Path) -> Result<OsString, RetentionError> {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if parent == backup_root => Ok(name.to_owned()),
        _ => Err(RetentionError::NotAChild(path.to_owned())),
    }
}

/// At most [`MAX_SCAN_ENTRIES`] entries of `dir`, and whether more were left.
fn scan(dir: &Path) -> io::Result<(Vec<fs::DirEntry>, bool)> {
    let mut entries = fs::read_dir(dir)?;
    let mut seen = Vec::new();
    for entry in entries.by_ref().take(MAX_SCAN_ENTRIES) {
        seen.push(entry?);
    }
    let truncated = entries.next().is_some();
    Ok((seen, truncated))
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
    /// Parses `<prefix><pid>-<nanos>-<seq>` with lowercase/uppercase hex components.
    fn parse(name: &str, prefix: &str) -> Option<Self> {
        let mut parts = name.strip_prefix(prefix)?.split('-');
        let pid = u64::from_str_radix(hex(parts.next()?)?, 16).ok()?;
        let nanos = u128::from_str_radix(hex(parts.next()?)?, 16).ok()?;
        let seq = u64::from_str_radix(hex(parts.next()?)?, 16).ok()?;
        parts.next().is_none().then_some(Self { nanos, seq, pid })
    }
}

/// Validates a non-empty ASCII hexadecimal stamp segment.
fn hex(part: &str) -> Option<&str> {
    (!part.is_empty() && part.bytes().all(|b| b.is_ascii_hexdigit())).then_some(part)
}

/// Returns `true` if `path` exists as a real non-symlink directory via `symlink_metadata`.
fn is_real_dir(path: &Path) -> io::Result<bool> {
    let metadata = fs::symlink_metadata(path)?;
    Ok(metadata.is_dir() && !is_link_like(&metadata))
}

enum Check {
    /// The receipt parses and names a real generation directory.
    Verified,
    /// There is no receipt at all: the backup was never published.
    Unpublished,
    /// The receipt exists but cannot be read or checked; never remove on this.
    Unverifiable,
}

/// Classifies an `update-*` directory by reading its receipt and confirming its generation subdir.
fn check(child: &Path, limits: &BackupLimits) -> Check {
    match read_receipt(child, limits) {
        Ok(receipt) => match is_real_dir(&child.join(&receipt.generation)) {
            Ok(true) => Check::Verified,
            _ => Check::Unverifiable,
        },
        Err(BackupError::NoBackup) => Check::Unpublished,
        Err(_) => Check::Unverifiable,
    }
}
