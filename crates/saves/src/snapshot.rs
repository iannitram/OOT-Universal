//! Local verified backup of a caller-supplied save directory.
//!
//! `back_up` walks the save directory under explicit limits, copies every file
//! into a private `staging-<id>` directory under the backup root, re-reads the
//! staged tree and re-checks the source against what was copied, then renames
//! staging to `generation-<id>` and replaces `backup_root/receipt` with a new
//! receipt. The receipt is the only pointer to the current backup. A failure
//! before the receipt rename removes staging and the unpublished generation
//! and leaves the prior generation and receipt untouched. The previous
//! generation is removed only after the new receipt is in place, and a failure
//! to remove it is ignored.
//!
//! `restore` copies the generation named by the receipt into an empty
//! directory, checking every byte against the receipt before and after.
//!
//! Portable `std` APIs do not sync parent directories, so a power loss may
//! still lose a rename. This module does not choose save locations.

mod sha256;
#[cfg(test)]
mod tests;

use sha256::Sha256;
use std::{
    collections::HashSet,
    fmt, fs,
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// Default maximum number of files plus directories.
pub const DEFAULT_MAX_ENTRIES: usize = 1024;
/// Default maximum size of one file in bytes.
pub const DEFAULT_MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Default maximum total size of all files in bytes.
pub const DEFAULT_MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
/// Default maximum path depth (a top-level entry has depth 1).
pub const DEFAULT_MAX_DEPTH: usize = 16;
/// Default maximum length of one name in UTF-8 bytes.
pub const DEFAULT_MAX_NAME_BYTES: usize = 255;

const RECEIPT_FILE: &str = "receipt";
const RECEIPT_HEADER: &str = "oot-saves-receipt v1";
const MAX_RECEIPT_BYTES: u64 = 4 * 1024 * 1024;
const CREATE_ATTEMPTS: usize = 128;
const COPY_BUFFER: usize = 64 * 1024;

static ID_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Bounds enforced while walking, copying and verifying.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupLimits {
    pub max_entries: usize,
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub max_depth: usize,
    pub max_name_bytes: usize,
}

impl Default for BackupLimits {
    /// Returns the default backup traversal bounds (`DEFAULT_MAX_*`).
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_ENTRIES,
            max_file_bytes: DEFAULT_MAX_FILE_BYTES,
            max_total_bytes: DEFAULT_MAX_TOTAL_BYTES,
            max_depth: DEFAULT_MAX_DEPTH,
            max_name_bytes: DEFAULT_MAX_NAME_BYTES,
        }
    }
}

/// What a receipt entry is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Dir,
    File { len: u64, sha256: [u8; 32] },
}

/// One directory or file, addressed by a `/`-separated relative path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReceiptEntry {
    pub path: String,
    pub kind: EntryKind,
}

/// The published description of one backup generation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Receipt {
    /// Directory name under the backup root, `generation-<id>`.
    pub generation: String,
    /// Every directory and file, sorted by path, parents first.
    pub entries: Vec<ReceiptEntry>,
}

/// Failure while backing up or restoring.
#[derive(Debug)]
pub enum BackupError {
    Io(io::Error),
    NotAbsolute(PathBuf),
    NotADirectory(PathBuf),
    Overlap { first: PathBuf, second: PathBuf },
    InvalidName { path: String, reason: &'static str },
    DuplicateName { path: String },
    Unsupported { path: String, kind: &'static str },
    LimitExceeded { what: &'static str, path: String },
    Verification { path: String, reason: &'static str },
    SourceChanged { path: String },
    Receipt(&'static str),
    NoBackup,
    DestinationNotEmpty(PathBuf),
}

impl fmt::Display for BackupError {
    /// Formats a human-readable snapshot backup, verification, or restore error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "backup I/O error: {error}"),
            Self::NotAbsolute(path) => {
                write!(f, "path must be absolute without `..`: {}", path.display())
            }
            Self::NotADirectory(path) => {
                write!(f, "path is not an existing directory: {}", path.display())
            }
            Self::Overlap { first, second } => write!(
                f,
                "directories must not contain each other: {} and {}",
                first.display(),
                second.display()
            ),
            Self::InvalidName { path, reason } => write!(f, "invalid name at `{path}`: {reason}"),
            Self::DuplicateName { path } => {
                write!(f, "name differs only by case from a sibling at `{path}`")
            }
            Self::Unsupported { path, kind } => write!(f, "unsupported entry at `{path}`: {kind}"),
            Self::LimitExceeded { what, path } => {
                write!(f, "limit exceeded ({what}) at `{path}`")
            }
            Self::Verification { path, reason } => {
                write!(f, "verification failed at `{path}`: {reason}")
            }
            Self::SourceChanged { path } => {
                write!(f, "source changed while it was being backed up at `{path}`")
            }
            Self::Receipt(reason) => write!(f, "invalid backup receipt: {reason}"),
            Self::NoBackup => write!(f, "no published backup receipt"),
            Self::DestinationNotEmpty(path) => {
                write!(f, "restore destination is not empty: {}", path.display())
            }
        }
    }
}

impl std::error::Error for BackupError {
    /// Returns the underlying OS I/O error when wrapped in `BackupError::Io`.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for BackupError {
    /// Wraps an OS I/O error in `BackupError::Io`.
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Test seam for injecting faults into the copy and verification steps.
pub(crate) trait BackupIo {
    /// Runs after a file was copied, synced and hashed. An error aborts the backup.
    fn after_file_copied(&mut self, _rel: &str, _staged: &Path) -> io::Result<()> {
        Ok(())
    }
    /// Runs after all copying and before the staged tree and source are verified.
    fn before_verify(&mut self, _staging: &Path) -> io::Result<()> {
        Ok(())
    }
    /// Runs just before staging is renamed to `generation_path`.
    fn before_publish(&mut self, _generation_path: &Path) -> io::Result<()> {
        Ok(())
    }
    /// Runs after the generation rename and before the receipt is written.
    fn before_receipt(&mut self, _generation_path: &Path) -> io::Result<()> {
        Ok(())
    }
}

struct RealIo;
impl BackupIo for RealIo {}

/// Backs up `save_dir` into a new generation under `backup_root` and publishes it.
pub fn back_up(
    save_dir: &Path,
    backup_root: &Path,
    limits: &BackupLimits,
) -> Result<Receipt, BackupError> {
    back_up_with(save_dir, backup_root, limits, &mut RealIo)
}

/// Hashes the names, kinds, lengths and bytes of everything under `save_dir`
/// under the same limits and entry rules as [`back_up`], without copying.
/// Returns lowercase hex SHA-256, or `None` when the directory holds nothing.
/// The digest does not depend on the directory's own path or on file times.
pub fn fingerprint(save_dir: &Path, limits: &BackupLimits) -> Result<Option<String>, BackupError> {
    require_absolute(save_dir)?;
    require_real_dir(save_dir)?;
    let plan = scan(save_dir, limits)?;
    if plan.is_empty() {
        return Ok(None);
    }
    let mut hasher = Sha256::new();
    hasher.update(b"oot-saves-fingerprint v1\n");
    for item in &plan {
        if item.is_dir {
            hasher.update(format!("dir {}\n", item.rel).as_bytes());
        } else {
            let (len, digest) = hash_file(&rel_to_path(save_dir, &item.rel), &item.rel, limits)?;
            if len != item.len {
                return Err(BackupError::SourceChanged {
                    path: item.rel.clone(),
                });
            }
            hasher.update(format!("file {len} {} {}\n", hex(&digest), item.rel).as_bytes());
        }
    }
    Ok(Some(hex(&hasher.finish())))
}

/// Restores the generation named by the receipt into an existing empty directory.
pub fn restore(
    backup_root: &Path,
    dest_empty_dir: &Path,
    limits: &BackupLimits,
) -> Result<Receipt, BackupError> {
    require_absolute(backup_root)?;
    require_absolute(dest_empty_dir)?;
    require_real_dir(backup_root)?;
    require_real_dir(dest_empty_dir)?;
    require_not_nested(backup_root, dest_empty_dir)?;
    if fs::read_dir(dest_empty_dir)?.next().is_some() {
        return Err(BackupError::DestinationNotEmpty(dest_empty_dir.to_owned()));
    }
    let receipt = read_receipt(backup_root, limits)?;
    let generation = backup_root.join(&receipt.generation);
    match fs::symlink_metadata(&generation) {
        Ok(metadata) if metadata.is_dir() && !is_link_like(&metadata) => {}
        Ok(_) | Err(_) => {
            return Err(BackupError::Verification {
                path: receipt.generation.clone(),
                reason: "generation is missing or not a directory",
            })
        }
    }
    verify_tree(&generation, &receipt, limits)?;
    let result = copy_out(&generation, dest_empty_dir, &receipt, limits)
        .and_then(|()| verify_tree(dest_empty_dir, &receipt, limits));
    if let Err(error) = result {
        clear_dir(dest_empty_dir);
        return Err(error);
    }
    Ok(receipt)
}

/// Reads and strictly parses `backup_root/receipt`.
pub fn read_receipt(backup_root: &Path, limits: &BackupLimits) -> Result<Receipt, BackupError> {
    let path = backup_root.join(RECEIPT_FILE);
    let file = match open_regular(&path, RECEIPT_FILE) {
        Ok(file) => file,
        Err(BackupError::Unsupported { .. }) => {
            return Err(BackupError::Receipt("receipt is not a regular file"))
        }
        Err(BackupError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            return Err(BackupError::NoBackup)
        }
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.take(MAX_RECEIPT_BYTES + 1).read_to_end(&mut bytes)?;
    Receipt::parse(&bytes, limits)
}

impl Receipt {
    /// Encodes the line format: header, `generation <name>`, `entries <n>`, then
    /// `dir <path>` or `file <len> <sha256-hex> <path>` lines, each ending in `\n`.
    pub fn encode(&self) -> Vec<u8> {
        let mut text = format!(
            "{RECEIPT_HEADER}\ngeneration {}\nentries {}\n",
            self.generation,
            self.entries.len()
        );
        for entry in &self.entries {
            match &entry.kind {
                EntryKind::Dir => text.push_str(&format!("dir {}\n", entry.path)),
                EntryKind::File { len, sha256 } => {
                    text.push_str(&format!("file {len} {} {}\n", hex(sha256), entry.path))
                }
            }
        }
        text.into_bytes()
    }

    /// Strictly parses a receipt: exact header, bounded size, sorted unique
    /// valid paths with their parent directories present, and exact entry count.
    pub fn parse(bytes: &[u8], limits: &BackupLimits) -> Result<Self, BackupError> {
        let bad = BackupError::Receipt;
        if bytes.len() as u64 > MAX_RECEIPT_BYTES {
            return Err(bad("receipt is too large"));
        }
        let text = std::str::from_utf8(bytes).map_err(|_| bad("receipt is not UTF-8"))?;
        let body = text
            .strip_suffix('\n')
            .ok_or(bad("receipt does not end in a newline"))?;
        if body.contains('\r') {
            return Err(bad("receipt contains a carriage return"));
        }
        let mut lines = body.split('\n');
        if lines.next() != Some(RECEIPT_HEADER) {
            return Err(bad("unknown receipt format version"));
        }
        let generation = lines
            .next()
            .and_then(|line| line.strip_prefix("generation "))
            .ok_or(bad("missing generation line"))?;
        if !valid_generation_name(generation) {
            return Err(bad("invalid generation name"));
        }
        let count = lines
            .next()
            .and_then(|line| line.strip_prefix("entries "))
            .ok_or(bad("missing entries line"))?;
        if count.is_empty() || count.len() > 9 || !count.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad("invalid entry count"));
        }
        let count: usize = count.parse().map_err(|_| bad("invalid entry count"))?;
        if count > limits.max_entries {
            return Err(bad("entry count exceeds the limit"));
        }

        let mut entries: Vec<ReceiptEntry> = Vec::with_capacity(count.min(bytes.len() / 6));
        let mut dirs: HashSet<String> = HashSet::new();
        let mut folded: HashSet<String> = HashSet::new();
        let mut total = 0u64;
        for _ in 0..count {
            let line = lines.next().ok_or(bad("fewer entries than declared"))?;
            let (kind_word, rest) = line.split_once(' ').ok_or(bad("malformed entry"))?;
            let (kind, path) = match kind_word {
                "dir" => (EntryKind::Dir, rest),
                "file" => {
                    let mut parts = rest.splitn(3, ' ');
                    let len = parts.next().ok_or(bad("malformed file entry"))?;
                    let digest = parts.next().ok_or(bad("malformed file entry"))?;
                    let path = parts.next().ok_or(bad("malformed file entry"))?;
                    if len.is_empty() || len.len() > 20 || !len.bytes().all(|b| b.is_ascii_digit())
                    {
                        return Err(bad("invalid file length"));
                    }
                    let len: u64 = len.parse().map_err(|_| bad("invalid file length"))?;
                    if len > limits.max_file_bytes {
                        return Err(bad("file length exceeds the limit"));
                    }
                    total = total.saturating_add(len);
                    if total > limits.max_total_bytes {
                        return Err(bad("total length exceeds the limit"));
                    }
                    let sha256 = unhex(digest).ok_or(bad("invalid SHA-256"))?;
                    (EntryKind::File { len, sha256 }, path)
                }
                _ => return Err(bad("unknown entry kind")),
            };
            let depth = validate_rel_path(path, limits)?;
            if depth > limits.max_depth {
                return Err(bad("path depth exceeds the limit"));
            }
            if let Some(previous) = entries.last() {
                if previous.path.as_str() >= path {
                    return Err(bad("entries are not strictly sorted"));
                }
            }
            if let Some((parent, _)) = path.rsplit_once('/') {
                if !dirs.contains(parent) {
                    return Err(bad("entry has no parent directory entry"));
                }
            }
            if !folded.insert(path.to_lowercase()) {
                return Err(bad("case-insensitive duplicate path"));
            }
            if kind == EntryKind::Dir {
                dirs.insert(path.to_owned());
            }
            entries.push(ReceiptEntry {
                path: path.to_owned(),
                kind,
            });
        }
        if lines.next().is_some() {
            return Err(bad("more entries than declared"));
        }
        Ok(Self {
            generation: generation.to_owned(),
            entries,
        })
    }
}

/// Stages a backup of `save_dir` under `backup_root`, verifies both staged copy and source,
/// publishes `generation-<id>`, writes `receipt`, and cleans up the previous generation on success.
fn back_up_with(
    save_dir: &Path,
    backup_root: &Path,
    limits: &BackupLimits,
    io: &mut dyn BackupIo,
) -> Result<Receipt, BackupError> {
    require_absolute(save_dir)?;
    require_absolute(backup_root)?;
    require_real_dir(save_dir)?;
    require_real_dir(backup_root)?;
    require_not_nested(save_dir, backup_root)?;
    let plan = scan(save_dir, limits)?;
    let prior = read_receipt(backup_root, limits).ok();

    let (staging, id) = create_unique_dir(backup_root, "staging")?;
    let generation = format!("generation-{id}");
    let generation_path = backup_root.join(&generation);
    let mut published = false;
    let result = stage_verify_publish(
        save_dir,
        backup_root,
        &staging,
        &generation,
        &generation_path,
        &id,
        &plan,
        limits,
        io,
        &mut published,
    );
    match result {
        Ok(receipt) => {
            if let Some(prior) = prior {
                if prior.generation != receipt.generation {
                    // Best effort: a leftover old generation is harmless.
                    let _ = fs::remove_dir_all(backup_root.join(prior.generation));
                }
            }
            Ok(receipt)
        }
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            // Only a generation this call renamed into place is ours to remove.
            if published {
                let _ = fs::remove_dir_all(&generation_path);
            }
            Err(error)
        }
    }
}

/// Copies `plan` into `staging`, verifies both `staging` and `save_dir` against the computed
/// receipt, renames `staging` to `generation_path`, and atomically writes `receipt`.
#[allow(clippy::too_many_arguments)]
fn stage_verify_publish(
    save_dir: &Path,
    backup_root: &Path,
    staging: &Path,
    generation: &str,
    generation_path: &Path,
    id: &str,
    plan: &[Scanned],
    limits: &BackupLimits,
    io: &mut dyn BackupIo,
    published: &mut bool,
) -> Result<Receipt, BackupError> {
    let mut entries = Vec::with_capacity(plan.len());
    let mut total = 0u64;
    for item in plan {
        let source = rel_to_path(save_dir, &item.rel);
        let staged = rel_to_path(staging, &item.rel);
        if item.is_dir {
            create_private_dir(&staged)?;
            entries.push(ReceiptEntry {
                path: item.rel.clone(),
                kind: EntryKind::Dir,
            });
        } else {
            let (len, sha256) = copy_file(&source, &staged, &item.rel, limits, &mut total, true)?;
            io.after_file_copied(&item.rel, &staged)?;
            entries.push(ReceiptEntry {
                path: item.rel.clone(),
                kind: EntryKind::File { len, sha256 },
            });
        }
    }
    let receipt = Receipt {
        generation: generation.to_owned(),
        entries,
    };

    // Verify the staged copy first, then re-verify `save_dir` to detect concurrent mutation.
    io.before_verify(staging)?;
    verify_tree(staging, &receipt, limits)?;
    verify_tree(save_dir, &receipt, limits).map_err(|error| match error {
        BackupError::Verification { path, .. } => BackupError::SourceChanged { path },
        other => other,
    })?;

    // Publish the generation directory before replacing the pointer `receipt` file.
    io.before_publish(generation_path)?;
    if fs::symlink_metadata(generation_path).is_ok() {
        return Err(io::Error::new(io::ErrorKind::AlreadyExists, "generation exists").into());
    }
    fs::rename(staging, generation_path)?;
    *published = true;
    io.before_receipt(generation_path)?;
    write_receipt(backup_root, id, &receipt)?;
    Ok(receipt)
}

/// Atomically publishes `receipt` via an exclusive (`0o600`) temporary file, `sync_all`, and
/// `rename` over `backup_root/receipt`.
fn write_receipt(backup_root: &Path, id: &str, receipt: &Receipt) -> Result<(), BackupError> {
    let encoded = receipt.encode();
    let mut created = None;
    for attempt in 0..CREATE_ATTEMPTS {
        let path = backup_root.join(format!("receipt-{id}-{attempt}.tmp"));
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => {
                created = Some((path, file));
                break;
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    let (temporary, mut file) = created.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate a unique receipt staging file",
        )
    })?;
    let written = file.write_all(&encoded).and_then(|()| file.sync_all());
    drop(file);
    let result = written.and_then(|()| fs::rename(&temporary, backup_root.join(RECEIPT_FILE)));
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary);
        return Err(error.into());
    }
    Ok(())
}

/// Creates a unique `update-<id>` subdirectory under `backup_root` after validating that
/// `save_dir` and `backup_root` are non-overlapping real directories.
pub(crate) fn create_update_backup_root(
    save_dir: &Path,
    backup_root: &Path,
) -> Result<PathBuf, BackupError> {
    require_absolute(save_dir)?;
    require_absolute(backup_root)?;
    require_real_dir(save_dir)?;
    require_real_dir(backup_root)?;
    require_not_nested(save_dir, backup_root)?;
    create_unique_dir(backup_root, "update").map(|(path, _)| path)
}

/// Allocates a new private directory `<root>/<prefix>-<id>`, retrying on name collision.
fn create_unique_dir(root: &Path, prefix: &str) -> Result<(PathBuf, String), BackupError> {
    for _ in 0..CREATE_ATTEMPTS {
        let id = next_id();
        let path = root.join(format!("{prefix}-{id}"));
        match create_private_dir(&path) {
            Ok(()) => return Ok((path, id)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique backup directory",
    )
    .into())
}

/// Generates a hex `<pid>-<nanos>-<seq>` identifier for staging, generation, and update dirs.
fn next_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let sequence = ID_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{:x}-{nanos:x}-{sequence:x}", std::process::id())
}

/// Creates a directory on Unix with owner-only `0o700` permissions.
#[cfg(unix)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700).create(path)
}

/// Creates a directory on non-Unix hosts using default platform permissions.
#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

/// Validates that a receipt generation name matches `generation-<lower/digit/hyphen>`.
fn valid_generation_name(name: &str) -> bool {
    match name.strip_prefix("generation-") {
        Some(id) => {
            !id.is_empty()
                && id.len() <= 64
                && id
                    .bytes()
                    .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || b == b'-')
        }
        None => false,
    }
}

// ---- path checks ----

/// Requires `path` to be absolute and free of `..` parent-directory components.
pub(crate) fn require_absolute(path: &Path) -> Result<(), BackupError> {
    if path.is_absolute() && !path.components().any(|c| matches!(c, Component::ParentDir)) {
        Ok(())
    } else {
        Err(BackupError::NotAbsolute(path.to_owned()))
    }
}

/// The directory itself must be a directory, not a symlink, junction or other reparse point.
pub(crate) fn require_real_dir(path: &Path) -> Result<(), BackupError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if is_link_like(&metadata) => Err(BackupError::Unsupported {
            path: ".".to_owned(),
            kind: "symbolic link or reparse point",
        }),
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(BackupError::NotADirectory(path.to_owned())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Err(BackupError::NotADirectory(path.to_owned()))
        }
        Err(error) => Err(error.into()),
    }
}

/// Canonicalizes both directories and rejects pairs where one is nested inside the other.
pub(crate) fn require_not_nested(first: &Path, second: &Path) -> Result<(), BackupError> {
    let a = fs::canonicalize(first)?;
    let b = fs::canonicalize(second)?;
    if a.starts_with(&b) || b.starts_with(&a) {
        return Err(BackupError::Overlap {
            first: first.to_owned(),
            second: second.to_owned(),
        });
    }
    Ok(())
}

/// Returns `true` if `metadata` describes a symbolic link or a Windows reparse point.
pub(crate) fn is_link_like(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink() || is_reparse_point(metadata)
}

/// Checks Windows `FILE_ATTRIBUTE_REPARSE_POINT` (0x400) so junctions/symlinks are refused.
#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

/// Non-Windows stub: non-Windows platforms report symlinks via `FileType::is_symlink`.
#[cfg(not(windows))]
fn is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

// ---- names ----

const RESERVED_DEVICE_NAMES: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];

/// Validates a single portable filename component across Linux, macOS, and Windows (no
/// separators, colons, control chars, trailing dots/spaces, or Windows reserved device names).
pub(crate) fn validate_name(name: &str, max_bytes: usize) -> Result<(), &'static str> {
    if name.is_empty() {
        return Err("name is empty");
    }
    if name == "." || name == ".." {
        return Err("name is `.` or `..`");
    }
    if name.len() > max_bytes {
        return Err("name is too long");
    }
    for c in name.chars() {
        if c == '/' || c == '\\' {
            return Err("name contains a path separator");
        }
        if c == ':' {
            return Err("name contains `:`");
        }
        if c.is_control() {
            return Err("name contains a control character");
        }
        if matches!(c, '<' | '>' | '"' | '|' | '?' | '*') {
            return Err("name contains a character Windows rejects");
        }
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err("name ends in a dot or space");
    }
    let stem = name.split('.').next().unwrap_or("").trim_end_matches(' ');
    let reserved_numbered = |prefix: &str| {
        stem.len() == 4
            && stem[..3].eq_ignore_ascii_case(prefix)
            && matches!(stem.as_bytes()[3], b'1'..=b'9')
    };
    if RESERVED_DEVICE_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
        || reserved_numbered("COM")
        || reserved_numbered("LPT")
        || stem.eq_ignore_ascii_case("CONIN$")
        || stem.eq_ignore_ascii_case("CONOUT$")
    {
        return Err("name is a Windows reserved device name");
    }
    Ok(())
}

/// Validates every component of a `/`-separated path and returns its depth.
fn validate_rel_path(path: &str, limits: &BackupLimits) -> Result<usize, BackupError> {
    let mut depth = 0;
    for component in path.split('/') {
        validate_name(component, limits.max_name_bytes)
            .map_err(|_| BackupError::Receipt("invalid path in entry"))?;
        depth += 1;
    }
    Ok(depth)
}

/// Joins `prefix` and `name` with `/` while omitting a leading slash at the root.
fn join_rel(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    }
}

/// Resolves a `/`-separated receipt-relative path `rel` onto `root`.
fn rel_to_path(root: &Path, rel: &str) -> PathBuf {
    let mut path = root.to_owned();
    for component in rel.split('/') {
        path.push(component);
    }
    path
}

// ---- scanning ----

struct Scanned {
    rel: String,
    is_dir: bool,
    len: u64,
}

/// Walks `root` within `limits`, rejecting symlinks, special files, invalid names, and
/// case-folded sibling collisions, and returns entries sorted by relative path.
fn scan(root: &Path, limits: &BackupLimits) -> Result<Vec<Scanned>, BackupError> {
    let mut out = Vec::new();
    let mut total = 0u64;
    scan_dir(root, "", 1, limits, &mut out, &mut total)?;
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

/// Recursively walks one directory level, enforcing UTF-8 names, depth/entry/size caps, and
/// case-insensitive sibling uniqueness.
fn scan_dir(
    dir: &Path,
    prefix: &str,
    depth: usize,
    limits: &BackupLimits,
    out: &mut Vec<Scanned>,
    total: &mut u64,
) -> Result<(), BackupError> {
    let mut names = Vec::new();
    for entry in fs::read_dir(dir)? {
        // Never hold more names than the remaining entry budget allows.
        if names.len() >= limits.max_entries.saturating_sub(out.len()) {
            return Err(BackupError::LimitExceeded {
                what: "entry count",
                path: prefix.to_owned(),
            });
        }
        let os_name = entry?.file_name();
        match os_name.into_string() {
            Ok(name) => names.push(name),
            Err(os_name) => {
                return Err(BackupError::InvalidName {
                    path: join_rel(prefix, &os_name.to_string_lossy()),
                    reason: "name is not valid UTF-8",
                })
            }
        }
    }
    names.sort();
    let mut seen = HashSet::new();
    for name in names {
        let rel = join_rel(prefix, &name);
        validate_name(&name, limits.max_name_bytes).map_err(|reason| BackupError::InvalidName {
            path: rel.clone(),
            reason,
        })?;
        if !seen.insert(name.to_lowercase()) {
            return Err(BackupError::DuplicateName { path: rel });
        }
        if depth > limits.max_depth {
            return Err(BackupError::LimitExceeded {
                what: "path depth",
                path: rel,
            });
        }
        if out.len() >= limits.max_entries {
            return Err(BackupError::LimitExceeded {
                what: "entry count",
                path: rel,
            });
        }
        let path = dir.join(&name);
        let metadata = fs::symlink_metadata(&path)?;
        if is_link_like(&metadata) {
            return Err(BackupError::Unsupported {
                path: rel,
                kind: "symbolic link or reparse point",
            });
        } else if metadata.is_dir() {
            out.push(Scanned {
                rel: rel.clone(),
                is_dir: true,
                len: 0,
            });
            scan_dir(&path, &rel, depth + 1, limits, out, total)?;
        } else if metadata.is_file() {
            let len = metadata.len();
            if len > limits.max_file_bytes {
                return Err(BackupError::LimitExceeded {
                    what: "file size",
                    path: rel,
                });
            }
            *total = total.saturating_add(len);
            if *total > limits.max_total_bytes {
                return Err(BackupError::LimitExceeded {
                    what: "total size",
                    path: rel,
                });
            }
            out.push(Scanned {
                rel,
                is_dir: false,
                len,
            });
        } else {
            return Err(BackupError::Unsupported {
                path: rel,
                kind: "not a regular file or directory",
            });
        }
    }
    Ok(())
}

// ---- copying and verification ----

/// Opens a regular file without following a link, rechecking the handle.
fn open_regular(path: &Path, rel: &str) -> Result<fs::File, BackupError> {
    let unsupported = || BackupError::Unsupported {
        path: rel.to_owned(),
        kind: "not a regular file",
    };
    let before = fs::symlink_metadata(path)?;
    if is_link_like(&before) || !before.is_file() {
        return Err(unsupported());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_FLAG_OPEN_REPARSE_POINT: a link swapped in after the check is
        // opened as the link itself, not followed, and rejected below.
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path)?;
    // Judge the opened handle, not the path, so a swap after the check is caught.
    let opened = file.metadata()?;
    if is_link_like(&opened) || !opened.is_file() || !same_file_identity(&before, &opened) {
        return Err(unsupported());
    }
    Ok(file)
}

/// Confirms on Unix that the opened handle still refers to the same `(dev, ino)` as `before`.
#[cfg(unix)]
fn same_file_identity(before: &fs::Metadata, opened: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    before.dev() == opened.dev() && before.ino() == opened.ino()
}

/// Non-Unix stub: Windows uses `FILE_FLAG_OPEN_REPARSE_POINT` at open time.
#[cfg(not(unix))]
fn same_file_identity(_before: &fs::Metadata, _opened: &fs::Metadata) -> bool {
    true
}

/// Streams `file` up to `limits.max_file_bytes` and `limits.max_total_bytes`, feeding `sink` and
/// returning `(byte_len, sha256)`.
fn read_limited(
    file: fs::File,
    rel: &str,
    limits: &BackupLimits,
    total: &mut u64,
    mut sink: impl FnMut(&[u8]) -> io::Result<()>,
) -> Result<(u64, [u8; 32]), BackupError> {
    let mut reader = file.take(limits.max_file_bytes.saturating_add(1));
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; COPY_BUFFER];
    let mut len = 0u64;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        len = len.saturating_add(read as u64);
        if len > limits.max_file_bytes {
            return Err(BackupError::LimitExceeded {
                what: "file size",
                path: rel.to_owned(),
            });
        }
        *total = total.saturating_add(read as u64);
        if *total > limits.max_total_bytes {
            return Err(BackupError::LimitExceeded {
                what: "total size",
                path: rel.to_owned(),
            });
        }
        hasher.update(&buffer[..read]);
        sink(&buffer[..read])?;
    }
    Ok((len, hasher.finish()))
}

/// Copies `source` to a brand-new `destination` (`0o600` on Unix when `private` is true),
/// fsyncs it, and returns `(byte_len, sha256)`.
fn copy_file(
    source: &Path,
    destination: &Path,
    rel: &str,
    limits: &BackupLimits,
    total: &mut u64,
    private: bool,
) -> Result<(u64, [u8; 32]), BackupError> {
    let input = open_regular(source, rel)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    let mut output = options.open(destination)?;
    let result = read_limited(input, rel, limits, total, |chunk| output.write_all(chunk))?;
    output.sync_all()?;
    Ok(result)
}

/// Computes `(byte_len, sha256)` for an existing regular file without modifying disk.
fn hash_file(
    path: &Path,
    rel: &str,
    limits: &BackupLimits,
) -> Result<(u64, [u8; 32]), BackupError> {
    let file = open_regular(path, rel)?;
    let mut total = 0;
    read_limited(file, rel, limits, &mut total, |_| Ok(()))
}

/// Checks that `root` holds exactly the receipt's entries with exact lengths and bytes.
fn verify_tree(root: &Path, receipt: &Receipt, limits: &BackupLimits) -> Result<(), BackupError> {
    let fail = |path: &str, reason| BackupError::Verification {
        path: path.to_owned(),
        reason,
    };
    let scanned = scan(root, limits)?;
    let mut actual = scanned.iter();
    let mut expected = receipt.entries.iter();
    loop {
        match (actual.next(), expected.next()) {
            (None, None) => break,
            (Some(found), None) => return Err(fail(&found.rel, "unexpected entry")),
            (None, Some(wanted)) => return Err(fail(&wanted.path, "missing entry")),
            (Some(found), Some(wanted)) => {
                if found.rel != wanted.path {
                    return Err(if found.rel < wanted.path {
                        fail(&found.rel, "unexpected entry")
                    } else {
                        fail(&wanted.path, "missing entry")
                    });
                }
                match &wanted.kind {
                    EntryKind::Dir if !found.is_dir => {
                        return Err(fail(&found.rel, "entry kind differs"))
                    }
                    EntryKind::File { .. } if found.is_dir => {
                        return Err(fail(&found.rel, "entry kind differs"))
                    }
                    EntryKind::File { len, .. } if *len != found.len => {
                        return Err(fail(&found.rel, "length differs"))
                    }
                    _ => {}
                }
            }
        }
    }
    for entry in &receipt.entries {
        if let EntryKind::File { len, sha256 } = &entry.kind {
            let (actual_len, digest) =
                hash_file(&rel_to_path(root, &entry.path), &entry.path, limits)?;
            if actual_len != *len {
                return Err(fail(&entry.path, "length differs"));
            }
            if digest != *sha256 {
                return Err(fail(&entry.path, "bytes differ"));
            }
        }
    }
    Ok(())
}

/// Copies verified directories and files from `generation` into an empty `dest`, confirming
/// every copied file's length and SHA-256 match `receipt`.
fn copy_out(
    generation: &Path,
    dest: &Path,
    receipt: &Receipt,
    limits: &BackupLimits,
) -> Result<(), BackupError> {
    let mut total = 0u64;
    for entry in &receipt.entries {
        let target = rel_to_path(dest, &entry.path);
        match &entry.kind {
            EntryKind::Dir => fs::create_dir(&target)?,
            EntryKind::File { len, sha256 } => {
                let source = rel_to_path(generation, &entry.path);
                let (copied, digest) =
                    copy_file(&source, &target, &entry.path, limits, &mut total, false)?;
                if copied != *len || digest != *sha256 {
                    return Err(BackupError::Verification {
                        path: entry.path.clone(),
                        reason: "bytes differ",
                    });
                }
            }
        }
    }
    Ok(())
}

/// Best-effort cleanup of `dir` contents after a failed restore, without following symlinks.
fn clear_dir(dir: &Path) {
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_dir = fs::symlink_metadata(&path)
                .map(|m| m.is_dir() && !is_link_like(&m))
                .unwrap_or(false);
            let _ = if is_dir {
                fs::remove_dir_all(&path)
            } else {
                fs::remove_file(&path)
            };
        }
    }
}

// ---- hex ----

/// Encodes a 32-byte digest as 64 lowercase hexadecimal ASCII characters.
fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Decodes 64 lowercase hexadecimal characters into a 32-byte digest, rejecting uppercase or
/// malformed input.
fn unhex(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (slot, pair) in out.iter_mut().zip(text.as_bytes().chunks(2)) {
        let digit = |b: u8| match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            _ => None,
        };
        *slot = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(out)
}
