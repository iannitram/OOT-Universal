// SPDX-License-Identifier: MIT
//! Crash-safe atomic file writes, private file creation, and the canonical
//! 4-platform fleet ledger.
//!
//! Adapted from `iannitram/universal-libs` `v0.4.0`
//! (`b9766eba18fad132cf24f34225b66f62abd141dc`), commit
//! `aa61feb0949596a9c03f49a81f70c931f1bbc410` (MIT).
//! Lineage:
//! - `iannitram/ACNH-Universal` @ `b7cc8f74405e32454a227ebd36d80239091b688a` (MIT)
//! - `iannitram/craft-libs` `crates/atomic` @
//!   `f3327e14ca55e6ff65ab82e629917b38a6590e3a` (MIT OR Apache-2.0, taken under MIT;
//!   Copyright (c) 2026 ArtCraft Team and the craft-libs contributors)
//! - `fleet.rs` base from `iannitram/Uncharted-Universal` @ `52e8ea74fdbd` and
//!   `iannitram/totk-native` (MIT)
//!
//! Scope (`M17`): [`ActiveOs`] covers only the four 1.0 target platforms
//! (`Linux`, `Windows`, `Mac`, `Android`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;

/// Number of rename retry attempts on Windows sharing violations.
pub const WINDOWS_RENAME_RETRIES: u32 = 7;

/// Windows OS error codes treated as transient rename sharing violations
/// (`ERROR_SHARING_VIOLATION = 32`, `ERROR_LOCK_VIOLATION = 33`).
pub const WINDOWS_RENAME_SHARING_ERRORS: [i32; 2] = [32, 33];

/// macOS `fcntl(F_FULLFSYNC)` errno codes treated as unsupported rather than fatal
/// (`ENOTTY = 25`, `ENOTSUP = 45`).
pub const MACOS_FULLFSYNC_REFUSED: [i32; 2] = [25, 45];

/// Maximum attempts to allocate a unique sibling temporary file name.
pub const TEMP_TRIES: u32 = 8;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Returns `true` when `err` represents a Windows sharing/lock violation.
pub fn is_windows_sharing_violation(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::PermissionDenied
        || err
            .raw_os_error()
            .is_some_and(|code| WINDOWS_RENAME_SHARING_ERRORS.contains(&code))
}

/// Returns `true` when `err` matches a macOS `F_FULLFSYNC` refusal errno (`25` or `45`).
pub fn is_macos_fullfsync_refused(err: &io::Error) -> bool {
    err.raw_os_error()
        .is_some_and(|code| MACOS_FULLFSYNC_REFUSED.contains(&code))
}

/// Creates a new file exclusively (`create_new(true)`) with owner-only `0o600`
/// permissions on Unix, creating missing parent directories first.
pub fn create_private_file(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Atomically replaces `path` with `bytes` via a synced sibling temp file.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    atomic_write_with(path, |file| file.write_all(bytes))
}

fn sync_file(file: &File) -> io::Result<()> {
    match file.sync_all() {
        Ok(()) => Ok(()),
        Err(err) if cfg!(target_os = "macos") && is_macos_fullfsync_refused(&err) => Ok(()),
        Err(err) => Err(err),
    }
}

fn retry_rename(from: &Path, to: &Path) -> io::Result<()> {
    let mut delay = Duration::from_millis(10);
    let mut attempt = 0u32;
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(err)
                if cfg!(windows)
                    && attempt < WINDOWS_RENAME_RETRIES
                    && is_windows_sharing_violation(&err) =>
            {
                thread::sleep(delay);
                delay = (delay * 2).min(Duration::from_millis(200));
                attempt += 1;
            }
            Err(err) => return Err(err),
        }
    }
}

#[cfg(unix)]
fn sync_parent_dir(parent: &Path) {
    if let Ok(dir) = File::open(parent) {
        let _ = dir.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_parent: &Path) {}

/// Atomically replaces `path` with `bytes` via a synced sibling temp file with explicit Unix mode.
pub(crate) fn atomic_write_with_mode(
    path: &Path,
    bytes: &[u8],
    #[cfg_attr(not(unix), allow(unused_variables))] mode: u32,
) -> io::Result<()> {
    atomic_write_with_inner(path, mode, |file| file.write_all(bytes))
}

/// Atomically replaces `path` using a caller-provided writer closure.
///
/// Allocates a unique sibling `.atomic-<pid>-<seq>.tmp` file, invokes `write`,
/// flushes and syncs (treating macOS `F_FULLFSYNC` refusals `[25, 45]` as
/// non-fatal), drops the handle before renaming, retries transient sharing
/// violations on Windows, performs a best-effort parent-dir sync on Unix, and
/// removes the temp file on any error.
pub fn atomic_write_with<F>(path: &Path, write: F) -> io::Result<()>
where
    F: FnOnce(&mut File) -> io::Result<()>,
{
    atomic_write_with_inner(path, 0o600, write)
}

fn atomic_write_with_inner<F>(
    path: &Path,
    #[cfg_attr(not(unix), allow(unused_variables))] mode: u32,
    write: F,
) -> io::Result<()>
where
    F: FnOnce(&mut File) -> io::Result<()>,
{
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;

    let pid = std::process::id();
    let mut tmp_path = None;
    let mut tmp_file = None;
    for _ in 0..TEMP_TRIES {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = parent.join(format!(".atomic-{pid}-{seq}.tmp"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        match opts.open(&candidate) {
            Ok(file) => {
                tmp_path = Some(candidate);
                tmp_file = Some(file);
                break;
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }

    let (Some(tmp_path), Some(mut file)) = (tmp_path, tmp_file) else {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate unique atomic temp file",
        ));
    };

    let result = (|| {
        write(&mut file)?;
        file.flush()?;
        sync_file(&file)?;
        drop(file);
        retry_rename(&tmp_path, path)?;
        sync_parent_dir(parent);
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

// ---------------------------------------------------------------------------
// 4-Platform Fleet Ledger (M17: Linux, Windows, Mac, Android only)
// ---------------------------------------------------------------------------

/// Active 1.0 target platform identifiers in the fleet ledger (`M17`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveOs {
    /// Linux desktop and SteamOS.
    Linux,
    /// Windows desktop and handhelds.
    Windows,
    /// macOS (Apple silicon).
    Mac,
    /// Android handhelds and foldables.
    Android,
}

impl ActiveOs {
    /// Canonical lowercase string written to the fleet ledger.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Windows => "windows",
            Self::Mac => "mac",
            Self::Android => "android",
        }
    }

    /// Parses a fleet ledger OS token, accepting `"mac"` or `"macos"` for
    /// [`ActiveOs::Mac`] and rejecting retired or unknown names.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "linux" => Some(Self::Linux),
            "windows" => Some(Self::Windows),
            "mac" | "macos" => Some(Self::Mac),
            "android" => Some(Self::Android),
            _ => None,
        }
    }

    /// Returns the active [`ActiveOs`] for the compiled target, or `None`
    /// outside the 4-platform 1.0 scope.
    pub fn current() -> Option<Self> {
        if cfg!(target_os = "android") {
            Some(Self::Android)
        } else if cfg!(target_os = "linux") {
            Some(Self::Linux)
        } else if cfg!(target_os = "windows") {
            Some(Self::Windows)
        } else if cfg!(target_os = "macos") {
            Some(Self::Mac)
        } else {
            None
        }
    }
}

/// One device's recorded build/patch state in the fleet ledger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceRecord {
    /// Human-readable device identifier (no tabs or newlines).
    pub device: String,
    /// Active 1.0 platform for this device.
    pub os: ActiveOs,
    /// Build identifier string (no tabs or newlines).
    pub build_id: String,
    /// Integer patch level revision.
    pub patch_level: u32,
    /// Unix epoch timestamp (seconds) of the last successful sync.
    pub last_sync_unix: u64,
    /// Available free storage bytes reported at sync time.
    pub free_bytes: u64,
}

/// Drift classification comparing a peer [`DeviceRecord`] against a reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Drift {
    /// Both `build_id` and `patch_level` match.
    Same,
    /// Only `patch_level` differs.
    PatchChanged,
    /// Only `build_id` differs.
    BuildChanged,
    /// Both `build_id` and `patch_level` differ.
    Both,
}

/// Path-neutral error returned by fleet ledger operations (`M10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FleetError {
    /// A record field failed validation.
    InvalidField(&'static str),
    /// A ledger line could not be parsed.
    ParseLine(String),
    /// Reading or writing the ledger file failed.
    Io(String),
}

impl fmt::Display for FleetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidField(field) => write!(f, "invalid fleet record field: {field}"),
            Self::ParseLine(reason) => write!(f, "invalid fleet ledger line: {reason}"),
            Self::Io(detail) => write!(f, "fleet ledger I/O error: {detail}"),
        }
    }
}

impl std::error::Error for FleetError {}

/// Compares `peer` against `reference` and returns the [`Drift`] classification.
pub fn drift_for(reference: &DeviceRecord, peer: &DeviceRecord) -> Drift {
    let build_diff = reference.build_id != peer.build_id;
    let patch_diff = reference.patch_level != peer.patch_level;
    match (build_diff, patch_diff) {
        (false, false) => Drift::Same,
        (false, true) => Drift::PatchChanged,
        (true, false) => Drift::BuildChanged,
        (true, true) => Drift::Both,
    }
}

/// Returns a single-line warning when `peer` drifts from `reference`, or `None`
/// when [`drift_for`] returns [`Drift::Same`].
pub fn warning(reference: &DeviceRecord, peer: &DeviceRecord) -> Option<String> {
    match drift_for(reference, peer) {
        Drift::Same => None,
        Drift::PatchChanged => Some(format!(
            "device {} patch level {} differs from {} ({})",
            peer.device, peer.patch_level, reference.device, reference.patch_level
        )),
        Drift::BuildChanged => Some(format!(
            "device {} build {} differs from {} ({})",
            peer.device, peer.build_id, reference.device, reference.build_id
        )),
        Drift::Both => Some(format!(
            "device {} build {} (patch {}) differs from {} ({}, patch {})",
            peer.device,
            peer.build_id,
            peer.patch_level,
            reference.device,
            reference.build_id,
            reference.patch_level
        )),
    }
}

fn valid_text_field(value: &str) -> bool {
    !value.is_empty() && !value.contains(['\t', '\n', '\r'])
}

fn parse_canonical_u64(raw: &str, field: &'static str) -> Result<u64, FleetError> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return Err(FleetError::ParseLine(format!(
            "{field} must be canonical ASCII decimal digits"
        )));
    }
    if raw.len() > 1 && raw.starts_with('0') {
        return Err(FleetError::ParseLine(format!(
            "{field} must not have leading zeros"
        )));
    }
    raw.parse::<u64>()
        .map_err(|_| FleetError::ParseLine(format!("{field} out of range")))
}

/// Serializes `rec` to a single 6-field tab-separated ledger line.
pub fn to_line(rec: &DeviceRecord) -> Result<String, FleetError> {
    if !valid_text_field(&rec.device) {
        return Err(FleetError::InvalidField("device"));
    }
    if !valid_text_field(&rec.build_id) {
        return Err(FleetError::InvalidField("build_id"));
    }
    Ok(format!(
        "{}\t{}\t{}\t{}\t{}\t{}",
        rec.device,
        rec.os.as_str(),
        rec.build_id,
        rec.patch_level,
        rec.last_sync_unix,
        rec.free_bytes
    ))
}

/// Parses a single 6-field tab-separated fleet ledger line.
///
/// Numeric fields must be canonical ASCII decimal digits with no `+` sign and
/// no leading zeros except `"0"`.
pub fn from_line(line: &str) -> Result<DeviceRecord, FleetError> {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let fields: Vec<&str> = line.split('\t').collect();
    if fields.len() != 6 {
        return Err(FleetError::ParseLine(format!(
            "expected 6 tab-separated fields, found {}",
            fields.len()
        )));
    }
    if !valid_text_field(fields[0]) {
        return Err(FleetError::InvalidField("device"));
    }
    let os = ActiveOs::parse(fields[1])
        .ok_or_else(|| FleetError::ParseLine("unknown or retired OS".to_owned()))?;
    if !valid_text_field(fields[2]) {
        return Err(FleetError::InvalidField("build_id"));
    }
    let patch_raw = parse_canonical_u64(fields[3], "patch_level")?;
    let patch_level = u32::try_from(patch_raw)
        .map_err(|_| FleetError::ParseLine("patch_level out of range".to_owned()))?;
    let last_sync_unix = parse_canonical_u64(fields[4], "last_sync_unix")?;
    let free_bytes = parse_canonical_u64(fields[5], "free_bytes")?;

    Ok(DeviceRecord {
        device: fields[0].to_owned(),
        os,
        build_id: fields[2].to_owned(),
        patch_level,
        last_sync_unix,
        free_bytes,
    })
}

/// Replaces the existing entry matching `rec.device` in place, or appends `rec`.
pub fn upsert(records: &mut Vec<DeviceRecord>, rec: DeviceRecord) {
    if let Some(existing) = records.iter_mut().find(|r| r.device == rec.device) {
        *existing = rec;
    } else {
        records.push(rec);
    }
}

/// Reads all non-empty records from `path`, returning `Ok(Vec::new())` if missing.
pub fn read_records(path: &Path) -> Result<Vec<DeviceRecord>, FleetError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(FleetError::Io(err.kind().to_string())),
    };
    let mut records = Vec::new();
    for raw_line in text.split('\n') {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if line.is_empty() {
            continue;
        }
        records.push(from_line(line)?);
    }
    Ok(records)
}

/// Validates and atomically writes `records` to `path`.
pub fn write_records(path: &Path, records: &[DeviceRecord]) -> Result<(), FleetError> {
    let mut buf = String::new();
    for rec in records {
        let line = to_line(rec)?;
        buf.push_str(&line);
        buf.push('\n');
    }
    atomic_write(path, buf.as_bytes()).map_err(|err| FleetError::Io(err.kind().to_string()))
}

/// Reads `path`, upserts `rec`, atomically writes back, and returns the updated list.
pub fn upsert_file(path: &Path, rec: DeviceRecord) -> Result<Vec<DeviceRecord>, FleetError> {
    let mut records = read_records(path)?;
    upsert(&mut records, rec);
    write_records(path, &records)?;
    Ok(records)
}
