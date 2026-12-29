// SPDX-License-Identifier: MIT
// Adapted from `iannitram/universal-libs` `v0.5.0+`
// (`crates/universal-core/src/relay_pull.rs` @ `4ee2657d7fec9f88ab388bb25038e9a4c47a4044`).
//
// Pure-`std` adaptation for `oot-platform-support` (zero external dependencies):
// uses `crate::fsutil::sha256_hex` / `size_and_sha256` and a minimal bounded JSON parser
// for `save-relay` game-files manifests, with `M10` host-path and bearer/token redaction
// on every error message.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

//! Crash-safe, resumable thin-installer pull engine (`M18`).
//!
//! Downloads a verified game-files manifest from a [`Source`] (such as [`DirSource`] or
//! [`DropboxSource`]) into `<dest>/game.partial/` with `started.txt`, `verified.txt`, and
//! `previous.json` checkpoints so interrupted pulls resume without re-fetching verified
//! entries. Preserves user-owned [`KEEP`] entries across atomic swap and enforces [`SPARE`]
//! free-space headroom, symlink refusal, path-traversal refusal, and ASCII case-collision
//! refusal.

use crate::app_dirs::redact_host_paths;
use crate::fsutil;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

/// User-owned paths preserved across atomic thin-install swaps.
pub const KEEP: &[&str] = &["user/", "config.ini", "logs/"];

/// Required spare disk space margin (bytes) above pending download size (`500 MB`).
pub const SPARE: u64 = 500_000_000;

/// Staging directory name created under the install root during a pull.
pub const PARTIAL_DIR_NAME: &str = "game.partial";

/// Marker written when a pull starts or resumes.
pub const STARTED_FILE_NAME: &str = "started.txt";

/// Append-only ledger of verified relative paths (`<sha256> <size> <path>`).
pub const VERIFIED_FILE_NAME: &str = "verified.txt";

/// Previous manifest snapshot recorded for rollback/resume comparison.
pub const PREVIOUS_MANIFEST_NAME: &str = "previous.json";

/// Maximum accepted manifest JSON size (4 MiB).
pub const MAX_MANIFEST_BYTES: usize = 4 * 1024 * 1024;

/// Single file entry inside a thin-installer [`Manifest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestEntry {
    /// Forward-slash relative path inside the install root (no `..`, leading `/`, or NUL).
    pub path: String,
    /// Exact byte length expected for the entry.
    pub size: u64,
    /// Lowercase 64-character hexadecimal SHA-256 digest.
    pub sha256: String,
}

/// Verified game-files manifest pulled by [`pull`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    /// Game identifier (e.g. `"oot-universal"`).
    pub game_id: String,
    /// Build or release version string.
    pub version: String,
    /// Ordered list of file entries.
    pub files: Vec<ManifestEntry>,
}

/// Progress event emitted during [`pull`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullProgress {
    /// Current entry relative path.
    pub path: String,
    /// Number of entries already verified/present (including current).
    pub completed_files: usize,
    /// Total entries in the manifest.
    pub total_files: usize,
    /// Cumulative bytes verified/downloaded so far.
    pub completed_bytes: u64,
    /// Total bytes across all manifest entries.
    pub total_bytes: u64,
    /// `true` when this entry was satisfied from resume checkpoint without re-downloading.
    pub resumed_from_cache: bool,
}

/// Summary returned on successful completion of [`pull`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullSummary {
    /// Number of files downloaded during this invocation.
    pub downloaded_files: usize,
    /// Number of files reused from the resume checkpoint.
    pub reused_files: usize,
    /// Number of bytes downloaded during this invocation.
    pub downloaded_bytes: u64,
    /// Total bytes represented by the completed manifest.
    pub total_bytes: u64,
    /// Entries under [`KEEP`] detected and preserved at the destination.
    pub kept_entries: Vec<String>,
}

/// Error returned by [`Manifest`], [`Source`], [`Http`], and [`pull`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullError {
    /// Invalid manifest structure, missing field, or bad digest.
    InvalidManifest(String),
    /// Unsafe relative path (traversal, absolute, backslash, NUL, or empty).
    UnsafePath(String),
    /// Two manifest entries collide under ASCII case-insensitive comparison.
    CaseCollision(String),
    /// Symlink encountered in source or destination tree.
    SymlinkRefused(String),
    /// Size or SHA-256 mismatch after download or checkpoint verification.
    IntegrityMismatch {
        /// Relative path that failed verification.
        path: String,
        /// Redacted reason.
        reason: String,
    },
    /// Destination lacks required free space (`pending + SPARE`).
    InsufficientSpace {
        /// Required bytes.
        needed: u64,
        /// Available bytes.
        available: u64,
    },
    /// Underlying I/O or HTTP transport failure with redacted message (`M10`).
    Io(String),
}

impl fmt::Display for PullError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidManifest(msg) => write!(f, "invalid manifest: {}", redact_message(msg)),
            Self::UnsafePath(msg) => write!(f, "unsafe path: {}", redact_message(msg)),
            Self::CaseCollision(msg) => write!(f, "case collision: {}", redact_message(msg)),
            Self::SymlinkRefused(msg) => write!(f, "symlink refused: {}", redact_message(msg)),
            Self::IntegrityMismatch { path, reason } => write!(
                f,
                "integrity mismatch for {}: {}",
                redact_message(path),
                redact_message(reason)
            ),
            Self::InsufficientSpace { needed, available } => write!(
                f,
                "insufficient disk space: need {needed} bytes, have {available} bytes"
            ),
            Self::Io(msg) => write!(f, "pull I/O error: {}", redact_message(msg)),
        }
    }
}

impl std::error::Error for PullError {}

/// Redacts host paths and bearer/query tokens from arbitrary error strings (`M10`).
#[must_use]
pub fn redact_message(raw: &str) -> String {
    let mut s = redact_host_paths(raw);
    const KEYS: [&str; 7] = [
        "bearer ",
        "access_token=",
        "refresh_token=",
        "client_secret=",
        "password=",
        "token=",
        "secret=",
    ];
    for key in KEYS {
        let mut cursor = 0usize;
        while cursor < s.len() {
            let lower = s[cursor..].to_ascii_lowercase();
            let Some(rel_idx) = lower.find(key) else {
                break;
            };
            let idx = cursor + rel_idx;
            let start = idx + key.len();
            if start > s.len() || !s.is_char_boundary(start) {
                cursor = idx + 1;
                continue;
            }
            let end = s[start..]
                .find(|c: char| c.is_whitespace() || c == '&' || c == '"' || c == '\'')
                .map_or(s.len(), |off| start + off);
            if &s[start..end] != "[REDACTED]" {
                s.replace_range(start..end, "[REDACTED]");
            }
            cursor = start + "[REDACTED]".len();
        }
    }
    s
}

/// Abstract download source for [`pull`].
pub trait Source {
    /// Fetches raw bytes for a validated manifest entry relative path.
    fn read_entry(&self, rel_path: &str) -> Result<Vec<u8>, PullError>;
}

/// Minimal HTTP transport trait enabling [`DropboxSource`] without requiring `ureq`.
pub trait Http {
    /// Performs an HTTP GET request with optional bearer authorization token.
    fn get(&self, url: &str, bearer_token: Option<&str>) -> Result<Vec<u8>, PullError>;
}

/// Local directory [`Source`] for offline mirrors and deterministic tests.
#[derive(Debug, Clone)]
pub struct DirSource {
    root: PathBuf,
}

impl DirSource {
    /// Creates a new [`DirSource`] rooted at `root`.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
}

impl Source for DirSource {
    fn read_entry(&self, rel_path: &str) -> Result<Vec<u8>, PullError> {
        let safe = validate_rel_path(rel_path)?;
        let target = self.root.join(&safe);
        let meta = fs::symlink_metadata(&target)
            .map_err(|e| PullError::Io(redact_message(&e.to_string())))?;
        if is_symlink_or_reparse(&meta) {
            return Err(PullError::SymlinkRefused(safe));
        }
        if !meta.is_file() {
            return Err(PullError::Io("source entry is not a regular file".into()));
        }
        fs::read(&target).map_err(|e| PullError::Io(redact_message(&e.to_string())))
    }
}

/// Generic HTTP-backed Dropbox [`Source`] carrying a redacted bearer token.
#[derive(Debug, Clone)]
pub struct DropboxSource<H: Http> {
    http: H,
    base_url: String,
    bearer_token: String,
}

impl<H: Http> DropboxSource<H> {
    /// Creates a new [`DropboxSource`].
    #[must_use]
    pub fn new(http: H, base_url: impl Into<String>, bearer_token: impl Into<String>) -> Self {
        Self {
            http,
            base_url: base_url.into(),
            bearer_token: bearer_token.into(),
        }
    }
}

impl<H: Http> Source for DropboxSource<H> {
    fn read_entry(&self, rel_path: &str) -> Result<Vec<u8>, PullError> {
        let safe = validate_rel_path(rel_path)?;
        let url = format!("{}/{}", self.base_url.trim_end_matches('/'), safe);
        self.http
            .get(&url, Some(&self.bearer_token))
            .map_err(|e| PullError::Io(redact_message(&e.to_string())))
    }
}

fn is_windows_reserved_name(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg);
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink() || has_win32_reparse_attribute(meta)
}

#[cfg(windows)]
fn has_win32_reparse_attribute(meta: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(not(windows))]
fn has_win32_reparse_attribute(_meta: &fs::Metadata) -> bool {
    false
}

fn ensure_real_dir_chain(root: &Path, dir: &Path) -> Result<(), PullError> {
    let mut current = root.to_path_buf();
    let root_meta = match fs::symlink_metadata(&current) {
        Ok(m) => Some(m),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(PullError::Io(redact_message(&e.to_string()))),
    };
    if let Some(m) = root_meta {
        if is_symlink_or_reparse(&m) {
            return Err(PullError::SymlinkRefused("destination root".into()));
        }
        if !m.is_dir() {
            return Err(PullError::Io("destination root is not a directory".into()));
        }
    } else {
        fs::create_dir_all(&current).map_err(|e| PullError::Io(redact_message(&e.to_string())))?;
    }

    let Ok(rel) = dir.strip_prefix(root) else {
        return Ok(());
    };
    for comp in rel.components() {
        current.push(comp);
        match fs::symlink_metadata(&current) {
            Ok(m) => {
                if is_symlink_or_reparse(&m) {
                    return Err(PullError::SymlinkRefused(
                        rel.to_string_lossy().into_owned(),
                    ));
                }
                if !m.is_dir() {
                    return Err(PullError::Io("parent path is not a directory".into()));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&current)
                    .map_err(|e| PullError::Io(redact_message(&e.to_string())))?;
            }
            Err(e) => return Err(PullError::Io(redact_message(&e.to_string()))),
        }
    }
    Ok(())
}

/// Validates that `rel` is a safe forward-slash relative path without traversal or NUL bytes.
pub fn validate_rel_path(rel: &str) -> Result<String, PullError> {
    if rel.is_empty() || rel.contains('\0') || rel.contains('\\') || rel.starts_with('/') {
        return Err(PullError::UnsafePath("invalid relative path".into()));
    }
    let mut parts = Vec::new();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg
                    .to_str()
                    .ok_or_else(|| PullError::UnsafePath("non-utf8 path segment".into()))?;
                if s.is_empty() {
                    return Err(PullError::UnsafePath("empty segment".into()));
                }
                if s.ends_with('.') || s.ends_with(' ') || is_windows_reserved_name(s) {
                    return Err(PullError::UnsafePath("unsafe Windows path segment".into()));
                }
                parts.push(s);
            }
            _ => return Err(PullError::UnsafePath("traversal component refused".into())),
        }
    }
    if parts.is_empty() {
        return Err(PullError::UnsafePath("empty path".into()));
    }
    Ok(parts.join("/"))
}

/// Returns `true` when `rel_path` falls under one of the user-owned [`KEEP`] entries.
#[must_use]
pub fn is_kept_path(rel_path: &str) -> bool {
    let lower = rel_path.to_ascii_lowercase();
    KEEP.iter().any(|keep| {
        let k = keep.to_ascii_lowercase();
        if k.ends_with('/') {
            lower.starts_with(&k) || lower == k.trim_end_matches('/')
        } else {
            lower == k
        }
    })
}

/// Validates manifest invariants (safe paths, lowercase 64-hex SHA-256, no case collisions).
pub fn validate_manifest(manifest: &Manifest) -> Result<(), PullError> {
    if manifest.game_id.trim().is_empty() {
        return Err(PullError::InvalidManifest("missing game_id".into()));
    }
    let mut seen_ci = BTreeSet::new();
    for entry in &manifest.files {
        let safe = validate_rel_path(&entry.path)?;
        if !is_valid_sha256_hex(&entry.sha256) {
            return Err(PullError::InvalidManifest(format!(
                "invalid sha256 for {safe}"
            )));
        }
        let lower = safe.to_ascii_lowercase();
        if !seen_ci.insert(lower) {
            return Err(PullError::CaseCollision(safe));
        }
    }
    Ok(())
}

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Manifest {
    /// Parses a bounded `save-relay` `GameFilesManifest` JSON document using pure `std`.
    pub fn from_json(bytes: &[u8]) -> Result<Self, PullError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(PullError::InvalidManifest("manifest exceeds limit".into()));
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| PullError::InvalidManifest("manifest is not valid UTF-8".into()))?;
        let mut p = JsonParser::new(text);
        let root = p.parse_value()?;
        p.skip_ws();
        if !p.is_eof() {
            return Err(PullError::InvalidManifest("trailing JSON tokens".into()));
        }
        let obj = root
            .as_object()
            .ok_or_else(|| PullError::InvalidManifest("root must be a JSON object".into()))?;
        let game_id = obj
            .get("game_id")
            .and_then(JsonVal::as_str)
            .unwrap_or("")
            .to_owned();
        let version = obj
            .get("version")
            .and_then(JsonVal::as_str)
            .unwrap_or("")
            .to_owned();
        let files_arr = obj
            .get("files")
            .and_then(JsonVal::as_array)
            .ok_or_else(|| PullError::InvalidManifest("missing files array".into()))?;
        let mut files = Vec::with_capacity(files_arr.len());
        for item in files_arr {
            let fobj = item
                .as_object()
                .ok_or_else(|| PullError::InvalidManifest("file entry must be an object".into()))?;
            let path = fobj
                .get("path")
                .and_then(JsonVal::as_str)
                .ok_or_else(|| PullError::InvalidManifest("file entry missing path".into()))?
                .to_owned();
            let size = fobj
                .get("size")
                .and_then(JsonVal::as_u64)
                .ok_or_else(|| PullError::InvalidManifest("file entry missing size".into()))?;
            let sha256 = fobj
                .get("sha256")
                .and_then(JsonVal::as_str)
                .ok_or_else(|| PullError::InvalidManifest("file entry missing sha256".into()))?
                .to_ascii_lowercase();
            files.push(ManifestEntry { path, size, sha256 });
        }
        let manifest = Self {
            game_id,
            version,
            files,
        };
        validate_manifest(&manifest)?;
        Ok(manifest)
    }

    /// Serializes this manifest to canonical JSON bytes.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut out = String::new();
        out.push_str("{\"game_id\":\"");
        push_json_escaped(&mut out, &self.game_id);
        out.push_str("\",\"version\":\"");
        push_json_escaped(&mut out, &self.version);
        out.push_str("\",\"files\":[");
        for (i, entry) in self.files.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str("{\"path\":\"");
            push_json_escaped(&mut out, &entry.path);
            out.push_str("\",\"size\":");
            out.push_str(&entry.size.to_string());
            out.push_str(",\"sha256\":\"");
            out.push_str(&entry.sha256.to_ascii_lowercase());
            out.push_str("\"}");
        }
        out.push_str("]}");
        out
    }
}

fn push_json_escaped(out: &mut String, s: &str) {
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
}

/// Executes a crash-safe, resumable thin-installer pull of `manifest` from `source` into `dest`.
pub fn pull<S: Source, F: FnMut(PullProgress)>(
    source: &S,
    manifest: &Manifest,
    dest: &Path,
    available_bytes: Option<u64>,
    mut on_progress: F,
) -> Result<PullSummary, PullError> {
    validate_manifest(manifest)?;
    ensure_real_dir_chain(dest, dest)?;

    let partial = dest.join(PARTIAL_DIR_NAME);
    ensure_real_dir_chain(dest, &partial)?;

    let verified_path = partial.join(VERIFIED_FILE_NAME);
    let started_path = partial.join(STARTED_FILE_NAME);
    let previous_path = partial.join(PREVIOUS_MANIFEST_NAME);

    fs::write(&started_path, manifest.version.as_bytes())
        .map_err(|e| PullError::Io(redact_message(&e.to_string())))?;
    fs::write(&previous_path, manifest.to_json().as_bytes())
        .map_err(|e| PullError::Io(redact_message(&e.to_string())))?;

    let mut verified_map = load_verified_ledger(&verified_path)?;
    let total_files = manifest.files.len();
    let total_bytes: u64 = manifest
        .files
        .iter()
        .fold(0u64, |acc, e| acc.saturating_add(e.size));

    let pending_bytes: u64 = manifest
        .files
        .iter()
        .filter(|e| verified_map.get(&e.path).is_none_or(|h| h != &e.sha256))
        .fold(0u64, |acc, e| acc.saturating_add(e.size));

    if let Some(avail) = available_bytes {
        let needed = pending_bytes.checked_add(SPARE).ok_or_else(|| {
            PullError::InvalidManifest("manifest pending byte count overflows u64".into())
        })?;
        if avail < needed {
            return Err(PullError::InsufficientSpace {
                needed,
                available: avail,
            });
        }
    }

    let mut downloaded_files = 0usize;
    let mut reused_files = 0usize;
    let mut downloaded_bytes = 0u64;
    let mut completed_bytes = 0u64;

    let mut ledger = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&verified_path)
        .map_err(|e| PullError::Io(redact_message(&e.to_string())))?;

    for (idx, entry) in manifest.files.iter().enumerate() {
        let rel = validate_rel_path(&entry.path)?;
        let want_sha = entry.sha256.to_ascii_lowercase();
        let staged = partial.join(&rel);
        let mut resumed = false;

        if verified_map.get(&rel).is_some_and(|h| h == &want_sha) && staged.is_file() {
            let meta = fs::symlink_metadata(&staged)
                .map_err(|e| PullError::Io(redact_message(&e.to_string())))?;
            if is_symlink_or_reparse(&meta) {
                return Err(PullError::SymlinkRefused(rel));
            }
            if let Ok((sz, got)) = fsutil::size_and_sha256(&staged) {
                if sz == entry.size && got.eq_ignore_ascii_case(&want_sha) {
                    resumed = true;
                    reused_files += 1;
                }
            }
        }

        if !resumed {
            let data = source.read_entry(&rel)?;
            if data.len() as u64 != entry.size {
                return Err(PullError::IntegrityMismatch {
                    path: rel,
                    reason: format!("expected {} bytes, got {}", entry.size, data.len()),
                });
            }
            let got_sha = fsutil::sha256_hex(&data);
            if !got_sha.eq_ignore_ascii_case(&want_sha) {
                return Err(PullError::IntegrityMismatch {
                    path: rel,
                    reason: "sha256 mismatch".into(),
                });
            }
            let parent = staged
                .parent()
                .ok_or_else(|| PullError::UnsafePath("staged entry has no parent".into()))?;
            ensure_real_dir_chain(&partial, parent)?;
            let file_name = staged
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| PullError::UnsafePath("staged entry has invalid name".into()))?;
            let tmp_path = parent.join(format!(".{file_name}.pull.tmp"));
            fs::write(&tmp_path, &data)
                .map_err(|e| PullError::Io(redact_message(&e.to_string())))?;
            fs::rename(&tmp_path, &staged)
                .map_err(|e| PullError::Io(redact_message(&e.to_string())))?;
            writeln!(ledger, "{want_sha} {} {rel}", entry.size)
                .map_err(|e| PullError::Io(redact_message(&e.to_string())))?;
            ledger
                .flush()
                .map_err(|e| PullError::Io(redact_message(&e.to_string())))?;
            verified_map.insert(rel.clone(), want_sha);
            downloaded_files += 1;
            downloaded_bytes = downloaded_bytes.saturating_add(entry.size);
        }

        completed_bytes = completed_bytes.saturating_add(entry.size);
        on_progress(PullProgress {
            path: rel,
            completed_files: idx + 1,
            total_files,
            completed_bytes,
            total_bytes,
            resumed_from_cache: resumed,
        });
    }

    // Record preserved KEEP entries at dest and promote non-KEEP staged files.
    let mut kept_entries = Vec::new();
    for keep in KEEP {
        let name = keep.trim_end_matches('/');
        if dest.join(name).exists() {
            kept_entries.push((*keep).to_owned());
        }
    }

    for entry in &manifest.files {
        let rel = validate_rel_path(&entry.path)?;
        if is_kept_path(&rel) && dest.join(&rel).exists() {
            continue;
        }
        let src_file = partial.join(&rel);
        let dst_file = dest.join(&rel);
        if let Some(parent) = dst_file.parent() {
            ensure_real_dir_chain(dest, parent)?;
        }
        match fs::symlink_metadata(&dst_file) {
            Ok(meta) if is_symlink_or_reparse(&meta) => {
                return Err(PullError::SymlinkRefused(rel));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(PullError::Io(redact_message(&e.to_string()))),
        }
        fs::rename(&src_file, &dst_file)
            .map_err(|e| PullError::Io(redact_message(&e.to_string())))?;
    }

    let _ = fs::remove_dir_all(&partial);

    Ok(PullSummary {
        downloaded_files,
        reused_files,
        downloaded_bytes,
        total_bytes,
        kept_entries,
    })
}

fn load_verified_ledger(path: &Path) -> Result<BTreeMap<String, String>, PullError> {
    let mut out = BTreeMap::new();
    let Ok(mut file) = File::open(path) else {
        return Ok(out);
    };
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| PullError::Io(redact_message(&e.to_string())))?;
    for line in text.lines() {
        let mut parts = line.splitn(3, ' ');
        let (Some(sha), Some(_size), Some(rel)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if is_valid_sha256_hex(sha) && validate_rel_path(rel).is_ok() {
            out.insert(rel.to_owned(), sha.to_ascii_lowercase());
        }
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Minimal bounded pure-std JSON parser
// ---------------------------------------------------------------------------

enum JsonVal {
    Object(BTreeMap<String, JsonVal>),
    Array(Vec<JsonVal>),
    Str(String),
    Num(u64),
    Bool,
    Null,
}

impl JsonVal {
    fn as_object(&self) -> Option<&BTreeMap<String, JsonVal>> {
        match self {
            Self::Object(m) => Some(m),
            _ => None,
        }
    }
    fn as_array(&self) -> Option<&[JsonVal]> {
        match self {
            Self::Array(v) => Some(v),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Num(n) => Some(*n),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next(&mut self) -> Option<u8> {
        let b = self.bytes.get(self.pos).copied()?;
        self.pos += 1;
        Some(b)
    }

    fn parse_value(&mut self) -> Result<JsonVal, PullError> {
        self.depth += 1;
        if self.depth > 32 {
            return Err(PullError::InvalidManifest("JSON nesting too deep".into()));
        }
        self.skip_ws();
        let val = match self.peek() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => self.parse_string().map(JsonVal::Str),
            Some(b'0'..=b'9') => self.parse_u64().map(JsonVal::Num),
            Some(b't') => self.consume_lit(b"true", JsonVal::Bool),
            Some(b'f') => self.consume_lit(b"false", JsonVal::Bool),
            Some(b'n') => self.consume_lit(b"null", JsonVal::Null),
            _ => Err(PullError::InvalidManifest("unexpected JSON token".into())),
        }?;
        self.depth -= 1;
        Ok(val)
    }

    fn consume_lit(&mut self, lit: &[u8], out: JsonVal) -> Result<JsonVal, PullError> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(out)
        } else {
            Err(PullError::InvalidManifest("invalid JSON literal".into()))
        }
    }

    fn parse_object(&mut self) -> Result<JsonVal, PullError> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonVal::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            self.skip_ws();
            if self.next() != Some(b':') {
                return Err(PullError::InvalidManifest("expected ':' in object".into()));
            }
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match self.next() {
                Some(b',') => continue,
                Some(b'}') => return Ok(JsonVal::Object(map)),
                _ => return Err(PullError::InvalidManifest("expected ',' or '}'".into())),
            }
        }
    }

    fn parse_array(&mut self) -> Result<JsonVal, PullError> {
        self.pos += 1; // '['
        let mut out = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonVal::Array(out));
        }
        loop {
            out.push(self.parse_value()?);
            self.skip_ws();
            match self.next() {
                Some(b',') => continue,
                Some(b']') => return Ok(JsonVal::Array(out)),
                _ => return Err(PullError::InvalidManifest("expected ',' or ']'".into())),
            }
        }
    }

    fn parse_hex4(&mut self) -> Result<u16, PullError> {
        let mut val: u16 = 0;
        for _ in 0..4 {
            let b = self
                .next()
                .ok_or_else(|| PullError::InvalidManifest("truncated \\uXXXX escape".into()))?;
            let digit = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => {
                    return Err(PullError::InvalidManifest(
                        "invalid \\uXXXX hex digit".into(),
                    ))
                }
            };
            val = (val << 4) | digit;
        }
        Ok(val)
    }

    fn parse_string(&mut self) -> Result<String, PullError> {
        if self.next() != Some(b'"') {
            return Err(PullError::InvalidManifest("expected string".into()));
        }
        let mut out = Vec::new();
        while let Some(b) = self.next() {
            match b {
                b'"' => {
                    return String::from_utf8(out)
                        .map_err(|_| PullError::InvalidManifest("invalid UTF-8 in string".into()));
                }
                b'\\' => match self.next() {
                    Some(b'"') => out.push(b'"'),
                    Some(b'\\') => out.push(b'\\'),
                    Some(b'/') => out.push(b'/'),
                    Some(b'b') => out.push(0x08),
                    Some(b'f') => out.push(0x0c),
                    Some(b'n') => out.push(b'\n'),
                    Some(b'r') => out.push(b'\r'),
                    Some(b't') => out.push(b'\t'),
                    Some(b'u') => {
                        let code = self.parse_hex4()?;
                        let ch = if (0xD800..=0xDBFF).contains(&code) {
                            if self.next() != Some(b'\\') || self.next() != Some(b'u') {
                                return Err(PullError::InvalidManifest(
                                    "missing low surrogate in \\uXXXX escape".into(),
                                ));
                            }
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err(PullError::InvalidManifest(
                                    "invalid low surrogate in \\uXXXX escape".into(),
                                ));
                            }
                            let scalar =
                                0x10000 + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                            char::from_u32(scalar).ok_or_else(|| {
                                PullError::InvalidManifest("invalid Unicode scalar value".into())
                            })?
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            return Err(PullError::InvalidManifest(
                                "unpaired low surrogate in \\uXXXX escape".into(),
                            ));
                        } else {
                            char::from_u32(code as u32).ok_or_else(|| {
                                PullError::InvalidManifest("invalid Unicode scalar value".into())
                            })?
                        };
                        let mut buf = [0u8; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    }
                    _ => return Err(PullError::InvalidManifest("unsupported JSON escape".into())),
                },
                c => out.push(c),
            }
        }
        Err(PullError::InvalidManifest("unterminated string".into()))
    }

    fn parse_u64(&mut self) -> Result<u64, PullError> {
        let start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| PullError::InvalidManifest("invalid integer".into()))?;
        slice
            .parse::<u64>()
            .map_err(|_| PullError::InvalidManifest("integer overflow".into()))
    }
}

/// Ensures `io::Error` is referenced cleanly for downstream adapters.
#[allow(dead_code)]
fn _io_err_kind(err: &io::Error) -> io::ErrorKind {
    err.kind()
}
