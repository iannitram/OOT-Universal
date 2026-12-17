//! Verified atomic extraction of an accepted NUP into `exefs/` and `romfs/`.
//!
//! Takes an unforgeable [`AcceptedCopy`] token and the guarded [`StableSource`]
//! it was accepted from, verifies every byte by SHA-256 while streaming into
//! `<dst>.part`, syncs to disk, and atomically renames to `<dst>`. Existing
//! files on resume are never skipped by size alone; their SHA-256 is verified
//! before skipping. Planted symlinks/reparse points and unsafe paths are
//! refused, and cancellation/errors clean up active `.part` files.
//!
//! ## Remaining / Implementation Guide (`U03`, `U12`, `M7`, `M10`, `M17`, `M18`, `O5`)
//! - **Implemented today:** Verified atomic NUP extraction (`extract_nup`,
//!   `verify_extracted_copy_cancellable`) from a `Path`-backed `StableSource`, with per-file
//!   SHA-256 verification, resume safety, symlink/reparse refusal, and `extract.manifest`.
//! - **Missing:**
//!   1. **Mobile SAF / security-scoped FD ingestion (`U12`, `M17`, `M18`):** Support
//!      constructing a `StableSource` from an already-opened `File` / `OwnedFd` (bridging
//!      Android Storage Access Framework `content://` descriptors via
//!      `oot_platform_support::android_saf_copy` and iOS `UIDocumentPickerViewController`
//!      security-scoped URLs) without requiring a direct filesystem path to the user's NUP.
//!   2. **Host-path redaction (`M10`):** Redact raw host prefixes in
//!      `ExtractError::SymlinkRefused` before surfacing diagnostics to launcher logs or UI.
//!   3. **Owner-copy hardware acceptance (`M7`, `O5`):** Verify full NUP acceptance and
//!      extraction on the owner's real copy (`0400486024DEC000`, `v131072`, `e0f3ccfa`).
//! - **Invariants to preserve:** Never weaken single-pass TOC acceptance (`AcceptedCopy`),
//!   always verify SHA-256 on resume rather than trusting file size, and never log or retain
//!   game payload bytes or keys (`R28`, `M10`).

#[cfg(unix)]
use crate::nup::nofollow_flag;
use crate::nup::{
    blame_change, file_identity, is_reparse_point, open_read_only, read_checked_toc_snapshot,
    stream_raw_to_writer, stream_zstd_to_writer, validate_portable_segment, AcceptedCopy,
    AcceptedSourceRecord, FileSource, NupMetadataError, StableSource, StreamWriteError,
    MAIN_VERIFY_BUFFER_BYTES, ROMFS_ALL_MAX_BLOCKS_PER_RECORD, ROMFS_ALL_MAX_DEPTH,
    ROMFS_ALL_MAX_FILES, ROMFS_ALL_MAX_PATH_BYTES,
};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

static NEXT_PART_ID: AtomicU64 = AtomicU64::new(0);

/// Filename of the extraction completion manifest written atomically last.
pub const EXTRACT_MANIFEST_NAME: &str = "extract.manifest";
/// Current format version of [`ExtractManifest`].
pub const EXTRACT_MANIFEST_FORMAT_VERSION: u32 = 1;
const MAX_MANIFEST_BYTES: usize = 4096;

/// Progress snapshot reported during verified extraction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ExtractProgress {
    pub files_completed: usize,
    pub total_files: usize,
    pub bytes_written: u64,
    pub bytes_verified_existing: u64,
    pub total_logical_bytes: u64,
}

/// Summary returned after complete verified extraction and manifest publication.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtractReport {
    pub exefs_files: usize,
    pub romfs_files: usize,
    pub extracted_files: usize,
    pub skipped_existing_files: usize,
    pub total_logical_bytes: u64,
    pub manifest_path: PathBuf,
}

/// Parsed contents of `<root>/extract.manifest`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExtractManifest {
    pub format_version: u32,
    pub program_id: u64,
    pub version: u32,
    pub build_id: [u8; 4],
    pub toc_sha256: [u8; 32],
    pub accepted_digest: [u8; 32],
    pub romfs_manifest_sha256: [u8; 32],
    pub exefs_files: usize,
    pub romfs_files: usize,
    pub total_logical_bytes: u64,
}

/// Failure during verified NUP extraction.
#[derive(Debug)]
pub enum ExtractError {
    Cancelled,
    Io(io::Error),
    Nup(NupMetadataError),
    SourceMismatch,
    UnsafePath(String),
    SymlinkRefused(PathBuf),
    SizeMismatch { path: String },
    DigestMismatch { path: String },
    InvalidManifest(&'static str),
}

impl fmt::Display for ExtractError {
    // Format a descriptive error message for extraction or post-extract verification failures.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("extraction cancelled"),
            Self::Io(error) => write!(f, "extraction I/O error: {error}"),
            Self::Nup(error) => write!(f, "NUP verification error during extraction: {error}"),
            Self::SourceMismatch => {
                f.write_str("NUP source does not match the accepted copy token")
            }
            Self::UnsafePath(path) => write!(f, "unsafe extraction path: {path}"),
            Self::SymlinkRefused(path) => {
                write!(f, "refused symlink or reparse point at {}", path.display())
            }
            Self::SizeMismatch { path } => {
                write!(f, "extracted size mismatch for `{path}`")
            }
            Self::DigestMismatch { path } => {
                write!(f, "extracted SHA-256 mismatch for `{path}`")
            }
            Self::InvalidManifest(reason) => write!(f, "invalid extraction manifest: {reason}"),
        }
    }
}

impl std::error::Error for ExtractError {
    // Expose wrapped I/O or NUP metadata errors for error-chain inspection.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Nup(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ExtractError {
    // Wrap I/O errors in `ExtractError::Io`.
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<NupMetadataError> for ExtractError {
    // Promote NUP cancellation to `ExtractError::Cancelled` and wrap other NUP errors.
    fn from(error: NupMetadataError) -> Self {
        match error {
            NupMetadataError::Cancelled => Self::Cancelled,
            other => Self::Nup(other),
        }
    }
}

struct PartFileGuard {
    path: Option<PathBuf>,
}

impl PartFileGuard {
    // Arm a cleanup guard that removes `path` on drop unless disarmed after rename.
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    // Disarm the guard once the temporary `.part` file has been atomically renamed.
    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for PartFileGuard {
    // Best-effort removal of an unfinished `.part` file when extraction aborts early.
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Validates a relative extraction path (`exefs` single segment or `romfs`
/// multi-segment path) against traversal (`..`), absolute paths, NULs,
/// `.part` collisions, and Windows-unsafe names.
pub fn validate_relative_extract_path(
    rel: &str,
    single_segment: bool,
) -> Result<Vec<&str>, ExtractError> {
    if rel.is_empty()
        || rel.len() > ROMFS_ALL_MAX_PATH_BYTES
        || rel.contains('\0')
        || rel.contains('\\')
        || rel.starts_with('/')
        || rel.ends_with('/')
    {
        return Err(ExtractError::UnsafePath(rel.to_owned()));
    }
    let path = Path::new(rel);
    if !path.is_relative() {
        return Err(ExtractError::UnsafePath(rel.to_owned()));
    }
    if !path
        .components()
        .all(|component| matches!(component, Component::Normal(_)))
    {
        return Err(ExtractError::UnsafePath(rel.to_owned()));
    }
    let segments: Vec<&str> = rel.split('/').collect();
    if (single_segment && segments.len() != 1) || segments.len() > ROMFS_ALL_MAX_DEPTH {
        return Err(ExtractError::UnsafePath(rel.to_owned()));
    }
    for &segment in &segments {
        if validate_portable_segment(segment.as_bytes()).is_none() {
            return Err(ExtractError::UnsafePath(rel.to_owned()));
        }
    }
    Ok(segments)
}

impl ExtractManifest {
    /// Encodes the manifest into deterministic key=value lines ending with `\n`.
    pub fn encode(&self) -> String {
        format!(
            "format_version={}\n\
             program_id={:016x}\n\
             version={}\n\
             build_id={}\n\
             toc_sha256={}\n\
             accepted_digest={}\n\
             romfs_manifest_sha256={}\n\
             exefs_files={}\n\
             romfs_files={}\n\
             total_logical_bytes={}\n",
            self.format_version,
            self.program_id,
            self.version,
            encode_hex(&self.build_id),
            encode_hex(&self.toc_sha256),
            encode_hex(&self.accepted_digest),
            encode_hex(&self.romfs_manifest_sha256),
            self.exefs_files,
            self.romfs_files,
            self.total_logical_bytes,
        )
    }

    /// Strictly parses an encoded extraction manifest.
    pub fn parse(bytes: &[u8]) -> Result<Self, ExtractError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(ExtractError::InvalidManifest("manifest exceeds size limit"));
        }
        let text =
            std::str::from_utf8(bytes).map_err(|_| ExtractError::InvalidManifest("not UTF-8"))?;
        let body = text
            .strip_suffix('\n')
            .ok_or(ExtractError::InvalidManifest("missing trailing newline"))?;
        if body.contains('\r') {
            return Err(ExtractError::InvalidManifest("contains carriage return"));
        }
        let mut lines = body.split('\n');
        let format_version = parse_kv_u32(lines.next(), "format_version")?;
        if format_version != EXTRACT_MANIFEST_FORMAT_VERSION {
            return Err(ExtractError::InvalidManifest("unsupported format version"));
        }
        let program_id = parse_kv_hex_u64(lines.next(), "program_id")?;
        let version = parse_kv_u32(lines.next(), "version")?;
        let build_id = parse_kv_hex_array::<4>(lines.next(), "build_id")?;
        let toc_sha256 = parse_kv_hex_array::<32>(lines.next(), "toc_sha256")?;
        let accepted_digest = parse_kv_hex_array::<32>(lines.next(), "accepted_digest")?;
        let romfs_manifest_sha256 =
            parse_kv_hex_array::<32>(lines.next(), "romfs_manifest_sha256")?;
        let exefs_files = parse_kv_usize(lines.next(), "exefs_files")?;
        let romfs_files = parse_kv_usize(lines.next(), "romfs_files")?;
        let total_logical_bytes = parse_kv_u64(lines.next(), "total_logical_bytes")?;
        if lines.next().is_some() {
            return Err(ExtractError::InvalidManifest("unexpected trailing lines"));
        }
        Ok(Self {
            format_version,
            program_id,
            version,
            build_id,
            toc_sha256,
            accepted_digest,
            romfs_manifest_sha256,
            exefs_files,
            romfs_files,
            total_logical_bytes,
        })
    }
}

/// Reads and parses `<dest_root>/extract.manifest` without following symlinks.
pub fn read_extract_manifest(dest_root: &Path) -> Result<ExtractManifest, ExtractError> {
    let dest_root = normalize_dest_root(dest_root)?;
    check_existing_dir_not_link(&dest_root)?;
    let path = dest_root.join(EXTRACT_MANIFEST_NAME);
    let link_meta = fs::symlink_metadata(&path)?;
    if link_meta.file_type().is_symlink() || is_reparse_point(&link_meta) {
        return Err(ExtractError::SymlinkRefused(path));
    }
    if !link_meta.is_file() {
        return Err(ExtractError::InvalidManifest(
            "manifest is not a regular file",
        ));
    }
    let file = open_read_only(&path)?;
    let opened = file.metadata()?;
    if !opened.is_file()
        || is_reparse_point(&opened)
        || file_identity(&opened) != file_identity(&link_meta)
    {
        return Err(ExtractError::SymlinkRefused(path));
    }
    if opened.len() > MAX_MANIFEST_BYTES as u64 {
        return Err(ExtractError::InvalidManifest("manifest exceeds size limit"));
    }
    let mut bytes = Vec::new();
    file.take((MAX_MANIFEST_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    ExtractManifest::parse(&bytes)
}

/// Opens `nup_path` with the B4 guarded source opener and extracts into `dest_root`.
pub fn extract_nup_file(
    accepted: &AcceptedCopy,
    nup_path: &Path,
    dest_root: &Path,
    progress: impl FnMut(ExtractProgress),
    cancelled: &AtomicBool,
) -> Result<ExtractReport, ExtractError> {
    let mut source = FileSource::open(nup_path)?;
    extract_nup(accepted, &mut source, dest_root, progress, cancelled)
}

// Validate every ExeFS/RomFS source path and reject case-folded collisions before writing to disk.
fn validate_extract_sources(
    exefs_sources: &[AcceptedSourceRecord],
    romfs_sources: &[AcceptedSourceRecord],
) -> Result<(), ExtractError> {
    let mut seen_exefs = HashSet::with_capacity(exefs_sources.len());
    for record in exefs_sources {
        validate_relative_extract_path(&record.path, true)?;
        if !seen_exefs.insert(record.path.to_lowercase()) {
            return Err(ExtractError::UnsafePath(format!(
                "case-colliding ExeFS name: {}",
                record.path
            )));
        }
    }
    let mut seen_romfs = HashSet::with_capacity(romfs_sources.len());
    for record in romfs_sources {
        validate_relative_extract_path(&record.path, false)?;
        if !seen_romfs.insert(record.path.to_lowercase()) {
            return Err(ExtractError::UnsafePath(format!(
                "case-colliding RomFS path: {}",
                record.path
            )));
        }
    }
    Ok(())
}

/// Extracts all accepted ExeFS and RomFS records from `source` into `dest_root`.
///
/// Verifies that `source` matches `accepted` before and after extraction (like
/// B4), streams ExeFS into `<dest_root>/exefs/` and RomFS into
/// `<dest_root>/romfs/` (the layout `make_game.py --romfs` expects), verifies
/// SHA-256 while writing `.part` files (and before skipping existing files on
/// resume), refuses symlinks/reparse points and unsafe paths, cleans up `.part`
/// files on error/cancel, and writes `<dest_root>/extract.manifest` last and
/// atomically.
pub fn extract_nup<R: StableSource>(
    accepted: &AcceptedCopy,
    source: &mut R,
    dest_root: &Path,
    mut progress: impl FnMut(ExtractProgress),
    cancelled: &AtomicBool,
) -> Result<ExtractReport, ExtractError> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(ExtractError::Cancelled);
    }
    let dest_root = normalize_dest_root(dest_root)?;

    // 1. Confirm `source` still matches the accepted TOC digest and package size.
    let before = source.fingerprint()?;
    verify_source_matches_accepted(source, accepted, before)?;

    // Validate every path and case-folded uniqueness in memory before mutating disk.
    validate_extract_sources(accepted.exefs_sources(), accepted.romfs_sources())?;

    // Check/create <root>, <root>/exefs, <root>/romfs without following symlinks.
    ensure_real_dir(&dest_root)?;
    let exefs_root = dest_root.join("exefs");
    let romfs_root = dest_root.join("romfs");
    ensure_real_dir(&exefs_root)?;
    ensure_real_dir(&romfs_root)?;

    let manifest_path = dest_root.join(EXTRACT_MANIFEST_NAME);
    check_file_not_symlink_or_dir(&manifest_path)?;
    // Remove any prior manifest before mutating exefs/ or romfs/ so a failed or
    // cancelled re-extraction never leaves a stale completion manifest behind.
    match fs::remove_file(&manifest_path) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(ExtractError::Io(error)),
    }
    // 2. Sweep stale `.part` staging files from previous interrupted runs.
    sweep_stale_parts(&dest_root)?;
    sweep_stale_parts(&exefs_root)?;
    let mut swept_dirs = HashSet::new();
    sweep_stale_parts(&romfs_root)?;
    swept_dirs.insert(romfs_root.clone());

    let exefs_files = accepted.exefs_sources().len();
    let romfs_files = accepted.romfs_sources().len();
    let total_files = exefs_files + romfs_files;
    let total_logical_bytes = expected_total_logical_bytes(accepted)?;

    let mut files_completed = 0usize;
    let mut extracted_files = 0usize;
    let mut skipped_existing_files = 0usize;
    let mut bytes_written = 0u64;
    let mut bytes_verified_existing = 0u64;

    progress(ExtractProgress {
        files_completed,
        total_files,
        bytes_written,
        bytes_verified_existing,
        total_logical_bytes,
    });

    // 3. Stream every ExeFS then RomFS file: skip only after verifying SHA-256 of existing files.
    for (area_root, single_segment, records) in [
        (&exefs_root, true, accepted.exefs_sources()),
        (&romfs_root, false, accepted.romfs_sources()),
    ] {
        for record in records {
            if cancelled.load(Ordering::Relaxed) {
                return Err(ExtractError::Cancelled);
            }
            let segments = validate_relative_extract_path(&record.path, single_segment)?;
            let dst = ensure_parent_dirs(area_root, &segments, &mut swept_dirs)?;
            let part = part_path_for(&dst)?;

            if verify_existing(&dst, record.logical_size, &record.sha256, cancelled)? {
                skipped_existing_files += 1;
                bytes_verified_existing += record.logical_size;
            } else {
                extract_one_record(source, before, record, &dst, &part, cancelled)?;
                extracted_files += 1;
                bytes_written += record.logical_size;
            }

            files_completed += 1;
            progress(ExtractProgress {
                files_completed,
                total_files,
                bytes_written,
                bytes_verified_existing,
                total_logical_bytes,
            });
        }
    }

    // 4. Re-confirm source stability, then write and fsync `extract.manifest` last.
    if cancelled.load(Ordering::Relaxed) {
        return Err(ExtractError::Cancelled);
    }
    verify_source_matches_accepted(source, accepted, before)?;

    let manifest = ExtractManifest {
        format_version: EXTRACT_MANIFEST_FORMAT_VERSION,
        program_id: accepted.update().program_id,
        version: accepted.update().version,
        build_id: accepted.identity().build_id,
        toc_sha256: accepted.toc_sha256(),
        accepted_digest: accepted.accepted_digest(),
        romfs_manifest_sha256: accepted.romfs().manifest_sha256,
        exefs_files,
        romfs_files,
        total_logical_bytes,
    };
    let manifest_part = part_path_for(&manifest_path)?;
    write_manifest_atomic(
        &dest_root,
        &manifest_path,
        &manifest_part,
        &manifest,
        cancelled,
    )?;

    Ok(ExtractReport {
        exefs_files,
        romfs_files,
        extracted_files,
        skipped_existing_files,
        total_logical_bytes,
        manifest_path,
    })
}

// Re-hash the source TOC and check fingerprint stability against the accepted token.
fn verify_source_matches_accepted<R: StableSource>(
    source: &mut R,
    accepted: &AcceptedCopy,
    expected_fp: crate::nup::SourceFingerprint,
) -> Result<(), ExtractError> {
    let now = source.fingerprint()?;
    if now != expected_fp {
        return Err(ExtractError::Nup(NupMetadataError::SourceChanged));
    }
    let snapshot = match read_checked_toc_snapshot(source) {
        Ok(snapshot) => snapshot,
        Err(error) => return Err(ExtractError::Nup(blame_change(source, expected_fp, error))),
    };
    let after = source.fingerprint()?;
    if after != expected_fp {
        return Err(ExtractError::Nup(NupMetadataError::SourceChanged));
    }
    if snapshot.toc_sha256 != accepted.toc_sha256()
        || snapshot.physical_size != accepted.package_size()
    {
        return Err(ExtractError::SourceMismatch);
    }
    Ok(())
}

// Stream one accepted NUP record into a temporary `.part` file, verify size and
// SHA-256, sync to disk, and atomically rename to `dst`.
fn extract_one_record<R: StableSource>(
    source: &mut R,
    expected_fp: crate::nup::SourceFingerprint,
    record: &AcceptedSourceRecord,
    dst: &Path,
    part: &Path,
    cancelled: &AtomicBool,
) -> Result<(), ExtractError> {
    let mut guard = PartFileGuard::new(part.to_path_buf());
    let mut out = create_part_file(part)?;

    if record.logical_size == 0 {
        let empty_digest: [u8; 32] = Sha256::digest(b"").into();
        if record.stored_size != 0 || record.codec != 0 || record.sha256 != empty_digest {
            return Err(ExtractError::DigestMismatch {
                path: record.path.clone(),
            });
        }
    } else {
        if let Err(error) = source.seek(SeekFrom::Start(record.offset)) {
            return Err(ExtractError::Nup(blame_change(
                source,
                expected_fp,
                NupMetadataError::Io(error),
            )));
        }
        let stream_result = if record.codec == 0 {
            stream_raw_to_writer(
                source,
                &mut out,
                record.stored_size,
                record.logical_size,
                cancelled,
                |_, _| {},
            )
        } else {
            stream_zstd_to_writer(
                source,
                &mut out,
                record.stored_size,
                record.logical_size,
                ROMFS_ALL_MAX_BLOCKS_PER_RECORD,
                "131,072 Zstandard blocks per record",
                cancelled,
                |_, _| {},
            )
        };
        let streamed = match stream_result {
            Ok(streamed) => streamed,
            Err(StreamWriteError::Cancelled) => return Err(ExtractError::Cancelled),
            Err(StreamWriteError::Write(error)) => return Err(ExtractError::Io(error)),
            Err(StreamWriteError::Metadata(error)) => {
                return Err(ExtractError::Nup(blame_change(source, expected_fp, error)));
            }
        };
        if streamed.logical_size != record.logical_size {
            return Err(ExtractError::SizeMismatch {
                path: record.path.clone(),
            });
        }
        if streamed.sha256 != record.sha256 {
            return Err(ExtractError::DigestMismatch {
                path: record.path.clone(),
            });
        }
    }

    // Flush and fsync the `.part` file before replacing `dst` so crash-recovery
    // never observes a truncated or empty target file.
    out.flush()?;
    out.sync_all()?;
    drop(out);

    if cancelled.load(Ordering::Relaxed) {
        return Err(ExtractError::Cancelled);
    }
    check_file_not_symlink_or_dir(dst)?;
    fs::rename(part, dst)?;
    guard.disarm();
    Ok(())
}

// Remove an unlinked-safe regular `.part` staging file if present, refusing links.
fn remove_stale_part(part: &Path) -> Result<(), ExtractError> {
    match fs::symlink_metadata(part) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                return Err(ExtractError::SymlinkRefused(part.to_path_buf()));
            }
            if !meta.is_file() {
                return Err(ExtractError::UnsafePath(format!(
                    "{} is not a regular file",
                    part.display()
                )));
            }
            fs::remove_file(part)?;
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ExtractError::Io(error)),
    }
}

// Delete any leftover `.oot-extract-*.part` or `extract.manifest.part` files in `dir`.
fn sweep_stale_parts(dir: &Path) -> Result<(), ExtractError> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(ExtractError::Io(error)),
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if (name_str.starts_with(".oot-extract-") && name_str.ends_with(".part"))
            || name_str == "extract.manifest.part"
        {
            remove_stale_part(&entry.path())?;
        }
    }
    Ok(())
}

/// Re-verifies an already extracted ExeFS/RomFS tree and `extract.manifest`
/// against `accepted`.
///
/// Refuses any manifest mismatch (including `accepted_digest`), missing or
/// tampered files, unexpected extra files or directories (drift), and any
/// symlinks or reparse points inside `dest_root`.
pub fn verify_extracted_copy(
    dest_root: &Path,
    accepted: &AcceptedCopy,
    cancelled: &AtomicBool,
) -> Result<ExtractManifest, ExtractError> {
    verify_extracted_copy_cancellable(dest_root, accepted, || cancelled.load(Ordering::Relaxed))
}

/// Re-verifies an already extracted ExeFS/RomFS tree and `extract.manifest`
/// against `accepted`, polling `cancelled` during directory walks and hashing.
pub fn verify_extracted_copy_cancellable<F: FnMut() -> bool>(
    dest_root: &Path,
    accepted: &AcceptedCopy,
    mut cancelled: F,
) -> Result<ExtractManifest, ExtractError> {
    verify_extracted_copy_inner(dest_root, accepted, &mut cancelled)
}

// Validate `extract.manifest`, top-level layout (no drift or symlinks), and every
// extracted file's SHA-256 in `exefs/` and `romfs/`.
fn verify_extracted_copy_inner(
    dest_root: &Path,
    accepted: &AcceptedCopy,
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<ExtractManifest, ExtractError> {
    if cancelled() {
        return Err(ExtractError::Cancelled);
    }
    let dest_root = normalize_dest_root(dest_root)?;
    check_existing_dir_not_link(&dest_root)?;
    let manifest = read_extract_manifest(&dest_root)?;
    let expected_bytes = expected_total_logical_bytes(accepted)?;
    if manifest.toc_sha256 != accepted.toc_sha256()
        || manifest.accepted_digest != accepted.accepted_digest()
        || manifest.romfs_manifest_sha256 != accepted.romfs().manifest_sha256
    {
        return Err(ExtractError::DigestMismatch {
            path: EXTRACT_MANIFEST_NAME.to_owned(),
        });
    }
    if manifest.total_logical_bytes != expected_bytes {
        return Err(ExtractError::SizeMismatch {
            path: EXTRACT_MANIFEST_NAME.to_owned(),
        });
    }
    if manifest.program_id != accepted.update().program_id
        || manifest.version != accepted.update().version
        || manifest.build_id != accepted.identity().build_id
        || manifest.exefs_files != accepted.exefs_sources().len()
        || manifest.romfs_files != accepted.romfs_sources().len()
    {
        return Err(ExtractError::InvalidManifest(
            "manifest does not match accepted copy",
        ));
    }

    validate_extract_sources(accepted.exefs_sources(), accepted.romfs_sources())?;

    let mut seen_top = HashSet::new();
    for entry in fs::read_dir(&dest_root)? {
        if cancelled() {
            return Err(ExtractError::Cancelled);
        }
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if meta.file_type().is_symlink() || is_reparse_point(&meta) {
            return Err(ExtractError::SymlinkRefused(path));
        }
        let name = entry.file_name().into_string().map_err(|_| {
            ExtractError::UnsafePath("non-UTF-8 entry in extraction root".to_owned())
        })?;
        let allowed = match name.as_str() {
            EXTRACT_MANIFEST_NAME => meta.is_file(),
            "exefs" | "romfs" => meta.is_dir(),
            _ => false,
        };
        if !allowed {
            return Err(ExtractError::UnsafePath(format!(
                "unexpected entry in extraction root: {name}"
            )));
        }
        seen_top.insert(name);
    }
    if !seen_top.contains("exefs") || !seen_top.contains("romfs") {
        return Err(ExtractError::InvalidManifest(
            "extraction root is missing exefs or romfs",
        ));
    }

    let exefs_root = dest_root.join("exefs");
    let romfs_root = dest_root.join("romfs");
    check_existing_dir_not_link(&exefs_root)?;
    check_existing_dir_not_link(&romfs_root)?;

    for (area_root, area_name, single_segment, records) in [
        (&exefs_root, "exefs", true, accepted.exefs_sources()),
        (&romfs_root, "romfs", false, accepted.romfs_sources()),
    ] {
        verify_extracted_area(area_root, area_name, single_segment, records, cancelled)?;
    }

    Ok(manifest)
}

// Sum logical byte sizes across all accepted ExeFS and RomFS records with overflow check.
fn expected_total_logical_bytes(accepted: &AcceptedCopy) -> Result<u64, ExtractError> {
    accepted
        .exefs_sources()
        .iter()
        .chain(accepted.romfs_sources().iter())
        .try_fold(0u64, |acc, r| acc.checked_add(r.logical_size))
        .ok_or_else(|| ExtractError::UnsafePath("total logical size overflow".to_owned()))
}

// Walk `area_root` without following symlinks to reject unexpected files/dirs,
// then check the exact size and SHA-256 of every expected record.
fn verify_extracted_area(
    area_root: &Path,
    area_name: &str,
    single_segment: bool,
    records: &[AcceptedSourceRecord],
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<(), ExtractError> {
    let mut expected_files = HashSet::with_capacity(records.len());
    let mut expected_dirs = HashSet::new();
    for record in records {
        let segments = validate_relative_extract_path(&record.path, single_segment)?;
        expected_files.insert(record.path.as_str());
        let mut dir_rel = String::new();
        for &seg in &segments[..segments.len() - 1] {
            if !dir_rel.is_empty() {
                dir_rel.push('/');
            }
            dir_rel.push_str(seg);
            expected_dirs.insert(dir_rel.clone());
        }
    }

    // Walk without following symlinks and reject any unexpected file, directory, or link.
    let max_entries = ROMFS_ALL_MAX_FILES
        .saturating_add(expected_dirs.len())
        .saturating_add(64);
    let mut visited = 0usize;
    let mut stack = vec![(area_root.to_path_buf(), String::new(), 0usize)];
    while let Some((dir, prefix, depth)) = stack.pop() {
        if depth > ROMFS_ALL_MAX_DEPTH {
            return Err(ExtractError::UnsafePath(format!(
                "directory depth exceeded in {area_name}"
            )));
        }
        for entry in fs::read_dir(&dir)? {
            if cancelled() {
                return Err(ExtractError::Cancelled);
            }
            visited += 1;
            if visited > max_entries {
                return Err(ExtractError::UnsafePath(format!(
                    "entry count exceeded in {area_name}"
                )));
            }
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                return Err(ExtractError::SymlinkRefused(path));
            }
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| ExtractError::UnsafePath(format!("non-UTF-8 entry in {area_name}")))?;
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if meta.is_dir() {
                if !expected_dirs.contains(&rel) {
                    return Err(ExtractError::UnsafePath(format!(
                        "unexpected directory in {area_name}: {rel}"
                    )));
                }
                stack.push((path, rel, depth + 1));
            } else if meta.is_file() {
                if !expected_files.contains(rel.as_str()) {
                    return Err(ExtractError::UnsafePath(format!(
                        "unexpected file in {area_name}: {rel}"
                    )));
                }
            } else {
                return Err(ExtractError::UnsafePath(format!(
                    "non-regular entry in {area_name}: {rel}"
                )));
            }
        }
    }

    for record in records {
        if cancelled() {
            return Err(ExtractError::Cancelled);
        }
        let mut dst = area_root.to_path_buf();
        for seg in record.path.split('/') {
            dst.push(seg);
        }
        let logical_path = format!("{area_name}/{}", record.path);
        match check_regular_file_sha256(&dst, record.logical_size, &record.sha256, cancelled)? {
            FileMatch::Match => {}
            FileMatch::Missing => {
                return Err(ExtractError::Io(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("missing extracted file: {logical_path}"),
                )));
            }
            FileMatch::SizeMismatch => {
                return Err(ExtractError::SizeMismatch { path: logical_path });
            }
            FileMatch::DigestMismatch => {
                return Err(ExtractError::DigestMismatch { path: logical_path });
            }
        }
    }
    Ok(())
}

enum FileMatch {
    Match,
    Missing,
    SizeMismatch,
    DigestMismatch,
}

// Return true iff `dst` exists as a non-symlink regular file matching size and SHA-256.
fn verify_existing(
    dst: &Path,
    expected_size: u64,
    expected_sha256: &[u8; 32],
    cancelled: &AtomicBool,
) -> Result<bool, ExtractError> {
    let mut check_cancelled = || cancelled.load(Ordering::Relaxed);
    Ok(matches!(
        check_regular_file_sha256(dst, expected_size, expected_sha256, &mut check_cancelled)?,
        FileMatch::Match
    ))
}

// Open `dst` safely (`O_NOFOLLOW` / reparse check), confirm `(dev, ino)` did not
// swap after `symlink_metadata`, and stream SHA-256 to classify match vs mismatch.
fn check_regular_file_sha256(
    dst: &Path,
    expected_size: u64,
    expected_sha256: &[u8; 32],
    cancelled: &mut dyn FnMut() -> bool,
) -> Result<FileMatch, ExtractError> {
    let link_meta = match fs::symlink_metadata(dst) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(FileMatch::Missing),
        Err(error) => return Err(ExtractError::Io(error)),
    };
    if link_meta.file_type().is_symlink() || is_reparse_point(&link_meta) {
        return Err(ExtractError::SymlinkRefused(dst.to_path_buf()));
    }
    if !link_meta.is_file() {
        return Err(ExtractError::UnsafePath(format!(
            "{} is not a regular file",
            dst.display()
        )));
    }
    if link_meta.len() != expected_size {
        return Ok(FileMatch::SizeMismatch);
    }

    let mut file = open_read_only(dst)?;
    let opened = file.metadata()?;
    if !opened.is_file()
        || is_reparse_point(&opened)
        || file_identity(&opened) != file_identity(&link_meta)
    {
        return Err(ExtractError::SymlinkRefused(dst.to_path_buf()));
    }
    if opened.len() != expected_size {
        return Ok(FileMatch::SizeMismatch);
    }

    let mut hasher = Sha256::new();
    let mut buffer = [0u8; MAIN_VERIFY_BUFFER_BYTES];
    let mut total = 0u64;
    loop {
        if cancelled() {
            return Err(ExtractError::Cancelled);
        }
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total = total.saturating_add(count as u64);
        if total > expected_size {
            return Ok(FileMatch::SizeMismatch);
        }
        hasher.update(&buffer[..count]);
    }
    if total != expected_size {
        return Ok(FileMatch::SizeMismatch);
    }
    let digest: [u8; 32] = hasher.finalize().into();
    if digest == *expected_sha256 {
        Ok(FileMatch::Match)
    } else {
        Ok(FileMatch::DigestMismatch)
    }
}

// Write `extract.manifest` to a `.part` file, fsync, atomically rename, and
// best-effort sync `dest_root` directory metadata on Unix.
fn write_manifest_atomic(
    dest_root: &Path,
    manifest_path: &Path,
    manifest_part: &Path,
    manifest: &ExtractManifest,
    cancelled: &AtomicBool,
) -> Result<(), ExtractError> {
    check_file_not_symlink_or_dir(manifest_path)?;
    remove_stale_part(manifest_part)?;

    let mut guard = PartFileGuard::new(manifest_part.to_path_buf());
    let mut file = create_part_file(manifest_part)?;
    let encoded = manifest.encode();
    file.write_all(encoded.as_bytes())?;
    file.flush()?;
    file.sync_all()?;
    drop(file);

    if cancelled.load(Ordering::Relaxed) {
        return Err(ExtractError::Cancelled);
    }
    check_file_not_symlink_or_dir(manifest_path)?;
    fs::rename(manifest_part, manifest_path)?;
    guard.disarm();

    #[cfg(unix)]
    if let Ok(dir) = File::open(dest_root) {
        let _ = dir.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dest_root;

    Ok(())
}

// Reject empty, NUL-containing, or `..`-containing destination root paths.
fn normalize_dest_root(dest_root: &Path) -> Result<PathBuf, ExtractError> {
    if dest_root.as_os_str().is_empty() {
        return Err(ExtractError::UnsafePath(
            "empty destination root".to_owned(),
        ));
    }
    if dest_root.to_str().is_some_and(|s| s.contains('\0')) {
        return Err(ExtractError::UnsafePath(
            "destination root contains NUL".to_owned(),
        ));
    }
    let mut normalized = PathBuf::new();
    for component in dest_root.components() {
        match component {
            Component::ParentDir => {
                return Err(ExtractError::UnsafePath(format!(
                    "destination root contains `..`: {}",
                    dest_root.display()
                )));
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(ExtractError::UnsafePath(
            "empty destination root".to_owned(),
        ));
    }
    Ok(normalized)
}

// Verify that `meta` describes a real directory and not a symlink or reparse point.
fn check_dir_meta(dir: &Path, meta: &fs::Metadata) -> Result<(), ExtractError> {
    if meta.file_type().is_symlink() || is_reparse_point(meta) {
        return Err(ExtractError::SymlinkRefused(dir.to_path_buf()));
    }
    if !meta.is_dir() {
        return Err(ExtractError::UnsafePath(format!(
            "{} is not a directory",
            dir.display()
        )));
    }
    Ok(())
}

// Verify via `symlink_metadata` that an existing directory is not a symlink/reparse point.
fn check_existing_dir_not_link(dir: &Path) -> Result<(), ExtractError> {
    let meta = fs::symlink_metadata(dir)?;
    check_dir_meta(dir, &meta)
}

// Create `dir` if missing and verify via `symlink_metadata` that it is a real directory.
fn ensure_real_dir(dir: &Path) -> Result<(), ExtractError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => check_dir_meta(dir, &meta),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if let Err(create_err) = fs::create_dir(dir) {
                if create_err.kind() != io::ErrorKind::AlreadyExists {
                    return Err(ExtractError::Io(create_err));
                }
            }
            check_existing_dir_not_link(dir)
        }
        Err(error) => Err(ExtractError::Io(error)),
    }
}

// Create intermediate parent directories safely without following symlinks and
// sweep any stale `.part` files once per newly visited directory.
fn ensure_parent_dirs(
    base: &Path,
    segments: &[&str],
    swept_dirs: &mut HashSet<PathBuf>,
) -> Result<PathBuf, ExtractError> {
    let mut current = base.to_path_buf();
    for &segment in &segments[..segments.len() - 1] {
        current.push(segment);
        ensure_real_dir(&current)?;
        if swept_dirs.insert(current.clone()) {
            sweep_stale_parts(&current)?;
        }
    }
    current.push(segments[segments.len() - 1]);
    Ok(current)
}

// If `path` exists, verify it is a regular file and not a symlink, reparse point, or dir.
fn check_file_not_symlink_or_dir(path: &Path) -> Result<(), ExtractError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || is_reparse_point(&meta) {
                return Err(ExtractError::SymlinkRefused(path.to_path_buf()));
            }
            if !meta.is_file() {
                return Err(ExtractError::UnsafePath(format!(
                    "{} is not a regular file",
                    path.display()
                )));
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(ExtractError::Io(error)),
    }
}

// Generate a unique `.oot-extract-<id>.part` sibling path in `dst`'s parent directory.
fn part_path_for(dst: &Path) -> Result<PathBuf, ExtractError> {
    let parent = dst
        .parent()
        .ok_or_else(|| ExtractError::UnsafePath(dst.display().to_string()))?;
    let id = NEXT_PART_ID.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(".oot-extract-{id}.part")))
}

// Exclusively create a new regular `.part` file on Unix using `O_NOFOLLOW` when known.
#[cfg(unix)]
fn create_part_file(path: &Path) -> Result<File, ExtractError> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    if let Some(nofollow) = nofollow_flag() {
        options.custom_flags(nofollow);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || is_reparse_point(&meta) {
        return Err(ExtractError::SymlinkRefused(path.to_path_buf()));
    }
    Ok(file)
}

// Exclusively create a new regular `.part` file on non-Unix targets and verify file type.
#[cfg(not(unix))]
fn create_part_file(path: &Path) -> Result<File, ExtractError> {
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || is_reparse_point(&meta) {
        return Err(ExtractError::SymlinkRefused(path.to_path_buf()));
    }
    Ok(file)
}

// Encode `bytes` as lowercase hexadecimal characters.
fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

// Decode exactly `N * 2` lowercase hex characters into a fixed-size byte array.
fn decode_hex<const N: usize>(text: &str) -> Option<[u8; N]> {
    if text.len() != N * 2 || !text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        return None;
    }
    let mut out = [0u8; N];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

// Parse one `key=value` manifest line, requiring the exact expected `key`.
fn parse_kv<'a>(line: Option<&'a str>, key: &str) -> Result<&'a str, ExtractError> {
    let line = line.ok_or(ExtractError::InvalidManifest("missing expected field"))?;
    let (found_key, value) = line
        .split_once('=')
        .ok_or(ExtractError::InvalidManifest("malformed key=value line"))?;
    if found_key != key {
        return Err(ExtractError::InvalidManifest("unexpected field name"));
    }
    Ok(value)
}

// Parse a manifest field value as `u32`.
fn parse_kv_u32(line: Option<&str>, key: &str) -> Result<u32, ExtractError> {
    parse_kv(line, key)?
        .parse()
        .map_err(|_| ExtractError::InvalidManifest("invalid u32 field"))
}

// Parse a manifest field value as `u64`.
fn parse_kv_u64(line: Option<&str>, key: &str) -> Result<u64, ExtractError> {
    parse_kv(line, key)?
        .parse()
        .map_err(|_| ExtractError::InvalidManifest("invalid u64 field"))
}

// Parse a manifest field value as `usize`.
fn parse_kv_usize(line: Option<&str>, key: &str) -> Result<usize, ExtractError> {
    parse_kv(line, key)?
        .parse()
        .map_err(|_| ExtractError::InvalidManifest("invalid usize field"))
}

// Parse a 16-char big-endian hex manifest field value as `u64`.
fn parse_kv_hex_u64(line: Option<&str>, key: &str) -> Result<u64, ExtractError> {
    let bytes = decode_hex::<8>(parse_kv(line, key)?)
        .ok_or(ExtractError::InvalidManifest("invalid hex u64 field"))?;
    Ok(u64::from_be_bytes(bytes))
}

// Parse a `2 * N`-char lowercase hex manifest field value into `[u8; N]`.
fn parse_kv_hex_array<const N: usize>(
    line: Option<&str>,
    key: &str,
) -> Result<[u8; N], ExtractError> {
    decode_hex::<N>(parse_kv(line, key)?)
        .ok_or(ExtractError::InvalidManifest("invalid hex digest field"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_traversal_absolute_and_nul_paths() {
        for bad in [
            "",
            ".",
            "..",
            "../evil",
            "a/../b",
            "a/./b",
            "/etc/passwd",
            "C:/windows",
            "a\\b",
            "a//b",
            "a/b/",
            "a/b\0c",
            "foo.part",
            "foo.PART",
            "CON",
            "nul.txt",
            "trailing.",
            "trailing ",
        ] {
            assert!(
                validate_relative_extract_path(bad, false).is_err(),
                "expected {bad:?} to be rejected"
            );
        }
        assert!(validate_relative_extract_path("a/b", true).is_err());
        assert_eq!(
            validate_relative_extract_path("main.npdm", true).unwrap(),
            ["main.npdm"]
        );
        assert_eq!(
            validate_relative_extract_path("System/Resource/table.zs", false).unwrap(),
            ["System", "Resource", "table.zs"]
        );
    }

    #[test]
    fn manifest_round_trips_and_rejects_corruption() {
        let manifest = ExtractManifest {
            format_version: EXTRACT_MANIFEST_FORMAT_VERSION,
            program_id: 0x0400_4860_24de_c000,
            version: 131_072,
            build_id: [0xe0, 0xf3, 0xcc, 0xfa],
            toc_sha256: [0x11; 32],
            accepted_digest: [0x22; 32],
            romfs_manifest_sha256: [0x33; 32],
            exefs_files: 3,
            romfs_files: 12,
            total_logical_bytes: 123_456,
        };
        let encoded = manifest.encode();
        assert_eq!(
            ExtractManifest::parse(encoded.as_bytes()).unwrap(),
            manifest
        );
        assert!(ExtractManifest::parse(&encoded.as_bytes()[..encoded.len() - 1]).is_err());
        let mut bad_ver = encoded.replacen("format_version=1", "format_version=2", 1);
        assert!(ExtractManifest::parse(bad_ver.as_bytes()).is_err());
        bad_ver = format!("{encoded}extra=1\n");
        assert!(ExtractManifest::parse(bad_ver.as_bytes()).is_err());
    }

    #[test]
    fn normalizes_dest_root_and_rejects_parent_dir_and_nul() {
        assert_eq!(
            normalize_dest_root(Path::new("/tmp/link_root/")).unwrap(),
            PathBuf::from("/tmp/link_root")
        );
        assert_eq!(
            normalize_dest_root(Path::new("/tmp/link_root/.")).unwrap(),
            PathBuf::from("/tmp/link_root")
        );
        assert_eq!(
            normalize_dest_root(Path::new("/tmp/link_root/./")).unwrap(),
            PathBuf::from("/tmp/link_root")
        );
        assert!(normalize_dest_root(Path::new("")).is_err());
        assert!(normalize_dest_root(Path::new("/tmp/link_root/../real")).is_err());
        assert!(normalize_dest_root(Path::new("/tmp/bad\0root")).is_err());
    }

    #[test]
    fn validate_extract_sources_rejects_exefs_and_non_ascii_romfs_case_collisions() {
        let rec = |path: &str| AcceptedSourceRecord {
            path: path.to_owned(),
            offset: 0,
            logical_size: 0,
            stored_size: 0,
            codec: 0,
            sha256: [0; 32],
        };
        assert!(validate_extract_sources(&[rec("SDK"), rec("sdk")], &[]).is_err());
        assert!(
            validate_extract_sources(&[rec("main")], &[rec("CAFÉ.bin"), rec("café.bin")]).is_err()
        );
        assert!(validate_extract_sources(&[rec("main"), rec("sdk")], &[rec("CAFÉ.bin")]).is_ok());
    }
}
