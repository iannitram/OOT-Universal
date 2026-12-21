// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Staged, byte-verified save backup, retention pruning, and scoped restore.
//!
//! Adapted from `iannitram/universal-libs` `v0.4.0` @
//! `b9766eba18fad132cf24f34225b66f62abd141dc` (`crates/universal-core/src/backup.rs`
//! & `tests/backup.rs`, commit `73bd18389b1fe31d080c07c7a636b5fc2bc9dd2f`).
//!
//! Lineage: `iannitram/Uncharted-Universal` @ `52e8ea74fdbd`,
//! `iannitram/ACNH-Universal` @ `b7cc8f74405e32454a227ebd36d80239091b688a`
//! (commits `b6e25d08`, `ea0a37d3`, `49a09474`), and `iannitram/totk-universal`.
//!
//! Pure `std`, zero `unsafe`, enforces `R14` (`KEEP = 5`) and `M19` safety backups.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// Default number of backups retained by `OOT-Universal` (`R14`).
pub const KEEP: usize = 5;

/// Upstream donor default retention count.
pub const UPSTREAM_KEEP: usize = 10;

/// Streaming comparison buffer size (64 KiB).
const COMPARE_BUF_BYTES: usize = 64 * 1024;

/// Prefix for temporary backup staging directories inside `backup_root`.
const BACKUP_STAGING_PREFIX: &str = ".backup-staging-";

/// Prefix for temporary restore staging directories beside `save_root`.
const RESTORE_STAGING_PREFIX: &str = ".restore-staging-";

/// Format a Unix timestamp in seconds as `YYYYmmdd-HHMMSS` in UTC.
///
/// Self-contained proleptic Gregorian calculation (Howard Hinnant's public-domain
/// `civil_from_days`) so this module compiles standalone.
pub fn stamp(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let secs_of_day = unix % 86_400;
    let hour = (secs_of_day / 3_600) as u32;
    let minute = ((secs_of_day % 3_600) / 60) as u32;
    let second = (secs_of_day % 60) as u32;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = y + i64::from(month <= 2);

    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

/// Extract chronological sort key `(date_8, time_6)` from a valid backup stamp.
fn parse_stamp_key(name: &str) -> Option<(&str, &str)> {
    if name.contains('/') || name.contains('\\') || name.contains('.') {
        return None;
    }
    let bytes = name.as_bytes();
    if bytes.len() < 15 {
        return None;
    }
    let date = &name[..8];
    if !date.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (time, suffix_start) = match bytes[8] {
        b'-' => (&name[9..15], 15usize),
        b'T' => {
            if bytes.len() < 16 || bytes[15] != b'Z' {
                return None;
            }
            (&name[9..15], 16usize)
        }
        _ => return None,
    };
    if !time.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let month: u32 = date[4..6].parse().ok()?;
    let day: u32 = date[6..8].parse().ok()?;
    let hour: u32 = time[0..2].parse().ok()?;
    let minute: u32 = time[2..4].parse().ok()?;
    let second: u32 = time[4..6].parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    if suffix_start < name.len() {
        let rest = &name[suffix_start..];
        let suffix = rest.strip_prefix('-')?;
        if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
    }
    Some((date, time))
}

/// Return `true` if `name` is a valid backup stamp (`YYYYmmdd-HHMMSS` or
/// `YYYYmmddTHHMMSSZ`, optionally followed by `-<ascii_alphanumeric+>`).
pub fn is_stamp(name: &str) -> bool {
    parse_stamp_key(name).is_some()
}

/// Return `true` if `dir` contains at least one regular file recursively.
fn contains_regular_file(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        if ft.is_file() {
            return true;
        }
        if ft.is_dir() && contains_regular_file(&entry.path()) {
            return true;
        }
    }
    false
}

/// Return `true` if `snapshot_dir` is a real directory (not a symlink)
/// containing at least one regular file recursively.
pub fn is_complete(snapshot_dir: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(snapshot_dir) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return false;
    }
    contains_regular_file(snapshot_dir)
}

/// Stream-compare two files in 64 KiB chunks for byte-for-byte equality.
pub fn same_contents(a: &Path, b: &Path) -> io::Result<bool> {
    let len_a = fs::metadata(a)?.len();
    let len_b = fs::metadata(b)?.len();
    if len_a != len_b {
        return Ok(false);
    }
    let mut fa = File::open(a)?;
    let mut fb = File::open(b)?;
    let mut buf_a = vec![0u8; COMPARE_BUF_BYTES];
    let mut buf_b = vec![0u8; COMPARE_BUF_BYTES];
    loop {
        let n_a = fa.read(&mut buf_a)?;
        if n_a == 0 {
            return Ok(true);
        }
        let mut read_b = 0usize;
        while read_b < n_a {
            let n = fb.read(&mut buf_b[read_b..n_a])?;
            if n == 0 {
                return Ok(false);
            }
            read_b += n;
        }
        if buf_a[..n_a] != buf_b[..n_a] {
            return Ok(false);
        }
    }
}

/// List valid backup snapshot directories inside `backup_root`, sorted oldest-first.
///
/// Interleaves `YYYYmmdd-HHMMSS` and `YYYYmmddTHHMMSSZ` snapshots chronologically
/// by `(date_8, time_6, full_name)`.
pub fn list(backup_root: &Path) -> io::Result<Vec<PathBuf>> {
    if !backup_root.exists() {
        return Ok(Vec::new());
    }
    let mut found: Vec<(String, String, String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(backup_root)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some((date, time)) = parse_stamp_key(name_str) {
            found.push((
                date.to_string(),
                time.to_string(),
                name_str.to_string(),
                entry.path(),
            ));
        }
    }
    found.sort_by(|a, b| {
        (a.0.as_str(), a.1.as_str(), a.2.as_str()).cmp(&(b.0.as_str(), b.1.as_str(), b.2.as_str()))
    });
    Ok(found.into_iter().map(|(_, _, _, p)| p).collect())
}

/// Remove abandoned `.backup-staging-*` directories in `backup_root`.
fn clean_staging(backup_root: &Path) {
    let Ok(entries) = fs::read_dir(backup_root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if let Some(s) = name.to_str() {
            if s.starts_with(BACKUP_STAGING_PREFIX) {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
}

/// Clean stale `.backup-staging-*` directories and prune older snapshots beyond
/// `keep` newest. Returns the number of snapshots removed.
pub fn prune(backup_root: &Path, keep: usize) -> io::Result<usize> {
    if !backup_root.exists() {
        return Ok(0);
    }
    clean_staging(backup_root);
    let snapshots = list(backup_root)?;
    if snapshots.len() <= keep {
        return Ok(0);
    }
    let to_remove = snapshots.len() - keep;
    let mut removed = 0usize;
    for path in snapshots.into_iter().take(to_remove) {
        if fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

/// Collect relative paths of regular files under `root` matching `filter`.
///
/// Ignores symlinks and refuses non-UTF-8 relative filenames.
fn collect_matching_files<F>(
    root: &Path,
    rel: &Path,
    filter: &F,
    out: &mut Vec<PathBuf>,
) -> io::Result<()>
where
    F: Fn(&Path) -> bool,
{
    let current = if rel.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        if name.to_str().is_none() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "non-UTF-8 filename in save directory",
            ));
        }
        let child_rel = rel.join(&name);
        if ft.is_dir() {
            collect_matching_files(root, &child_rel, filter, out)?;
        } else if ft.is_file() && filter(&child_rel) {
            out.push(child_rel);
        }
    }
    Ok(())
}

/// Copy `files` from `src_root` to `dst_root`, byte-verifying every copied file.
fn copy_and_verify_files(src_root: &Path, dst_root: &Path, files: &[PathBuf]) -> io::Result<()> {
    fs::create_dir_all(dst_root)?;
    for rel in files {
        let src = src_root.join(rel);
        let dst = dst_root.join(rel);
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&src, &dst)?;
        if !same_contents(&src, &dst)? {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "backup byte verification failed",
            ));
        }
    }
    Ok(())
}

/// Stage, byte-verify, and atomically commit a backup snapshot of matching files
/// from `save_root` into `backup_root`.
///
/// Returns `Ok(None)` if `save_root` does not exist or contains no matching files.
pub fn backup_saves_with<F>(
    save_root: &Path,
    backup_root: &Path,
    unix: u64,
    filter: F,
) -> io::Result<Option<PathBuf>>
where
    F: Fn(&Path) -> bool,
{
    if !save_root.exists() {
        return Ok(None);
    }
    let mut files = Vec::new();
    collect_matching_files(save_root, Path::new(""), &filter, &mut files)?;
    if files.is_empty() {
        return Ok(None);
    }
    fs::create_dir_all(backup_root)?;
    clean_staging(backup_root);

    let base = stamp(unix);
    let mut chosen = base.clone();
    let mut counter = 2usize;
    while backup_root.join(&chosen).exists() {
        chosen = format!("{base}-{counter}");
        counter += 1;
    }

    let staging = backup_root.join(format!("{BACKUP_STAGING_PREFIX}{chosen}"));
    let _ = fs::remove_dir_all(&staging);
    if let Err(err) = copy_and_verify_files(save_root, &staging, &files) {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }

    let final_path = backup_root.join(&chosen);
    if let Err(err) = fs::rename(&staging, &final_path) {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }
    Ok(Some(final_path))
}

/// Back up all regular files from `save_root` into `backup_root`.
pub fn backup_saves(
    save_root: &Path,
    backup_root: &Path,
    unix: u64,
) -> io::Result<Option<PathBuf>> {
    backup_saves_with(save_root, backup_root, unix, |_| true)
}

/// Back up all regular files and prune older snapshots to `keep`.
pub fn backup_saves_pruned_with_keep(
    save_root: &Path,
    backup_root: &Path,
    unix: u64,
    keep: usize,
) -> io::Result<Option<PathBuf>> {
    let created = backup_saves(save_root, backup_root, unix)?;
    if created.is_some() {
        prune(backup_root, keep)?;
    }
    Ok(created)
}

/// Back up all regular files and prune older snapshots to [`KEEP`] (`5`).
pub fn backup_saves_pruned(
    save_root: &Path,
    backup_root: &Path,
    unix: u64,
) -> io::Result<Option<PathBuf>> {
    backup_saves_pruned_with_keep(save_root, backup_root, unix, KEEP)
}

/// Create a byte-verified, pruned backup before replacing `save_root` (`M19` / `R14`).
pub fn backup_before_replacing(
    save_root: &Path,
    backup_root: &Path,
    unix: u64,
) -> io::Result<Option<PathBuf>> {
    backup_saves_pruned(save_root, backup_root, unix)
}

/// Restore a validated snapshot from `backup_root/stamp_name` into `save_root`.
///
/// Takes an `M19` safety backup of existing matching files first, stages and
/// byte-verifies the snapshot in a sibling directory beside `save_root`, replaces
/// only files matching `is_synced_file` (preserving non-synced local files), and
/// prunes `backup_root` to `keep`.
pub fn restore_with_keep<F>(
    backup_root: &Path,
    stamp_name: &str,
    save_root: &Path,
    unix: u64,
    keep: usize,
    is_synced_file: F,
) -> io::Result<PathBuf>
where
    F: Fn(&Path) -> bool,
{
    if !is_stamp(stamp_name) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid backup stamp name",
        ));
    }
    let source = backup_root.join(stamp_name);
    if !source.exists() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "backup snapshot not found",
        ));
    }
    if !is_complete(&source) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "backup snapshot is incomplete",
        ));
    }

    let mut snap_files = Vec::new();
    collect_matching_files(&source, Path::new(""), &is_synced_file, &mut snap_files)?;
    if snap_files.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "backup snapshot contains no matching files",
        ));
    }

    // Step 1: M19 safety backup of existing synced files before mutation.
    if save_root.exists() {
        let _ = backup_saves_with(save_root, backup_root, unix, &is_synced_file)?;
    }

    // Step 2: Stage and byte-verify in a sibling directory beside save_root.
    let save_parent = save_root.parent().unwrap_or_else(|| Path::new("."));
    let save_folder = save_root
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("saves");
    let staging = save_parent.join(format!(
        "{RESTORE_STAGING_PREFIX}{save_folder}-{}",
        stamp(unix)
    ));
    let _ = fs::remove_dir_all(&staging);
    if let Err(err) = copy_and_verify_files(&source, &staging, &snap_files) {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }

    // Step 3: Scoped replacement preserving non-synced local files.
    fs::create_dir_all(save_root)?;
    let mut existing_synced = Vec::new();
    collect_matching_files(
        save_root,
        Path::new(""),
        &is_synced_file,
        &mut existing_synced,
    )?;
    for rel in existing_synced {
        let _ = fs::remove_file(save_root.join(rel));
    }
    if let Err(err) = copy_and_verify_files(&staging, save_root, &snap_files) {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }
    let _ = fs::remove_dir_all(&staging);
    let _ = prune(backup_root, keep)?;
    Ok(save_root.to_path_buf())
}

/// Restore all files from `backup_root/stamp_name` into `save_root`, pruning to [`KEEP`].
pub fn restore(
    backup_root: &Path,
    stamp_name: &str,
    save_root: &Path,
    unix: u64,
) -> io::Result<PathBuf> {
    restore_with_keep(backup_root, stamp_name, save_root, unix, KEEP, |_| true)
}
