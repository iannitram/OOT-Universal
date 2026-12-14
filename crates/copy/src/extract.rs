//! Verified atomic extraction of an accepted NUP into `exefs/` and `romfs/`.
//!
//! Takes an unforgeable [`AcceptedCopy`] token and the guarded [`StableSource`]
//! it was accepted from, verifies every byte by SHA-256 while streaming into
//! `<dst>.part`, syncs to disk, and atomically renames to `<dst>`. Existing
//! files on resume are never skipped by size alone; their SHA-256 is verified
//! before skipping. Planted symlinks/reparse points and unsafe paths are
//! refused, and cancellation/errors clean up active `.part` files.

#[cfg(unix)]
use crate::nup::nofollow_flag;
use crate::nup::{
    blame_change, file_identity, is_reparse_point, open_read_only, read_checked_toc_snapshot,
    stream_raw_to_writer, stream_zstd_to_writer, validate_portable_segment, AcceptedCopy,
    AcceptedSourceRecord, FileSource, NupMetadataError, StableSource, StreamWriteError,
    MAIN_VERIFY_BUFFER_BYTES, ROMFS_ALL_MAX_BLOCKS_PER_RECORD, ROMFS_ALL_MAX_DEPTH,
    ROMFS_ALL_MAX_PATH_BYTES,
};
use sha2::{Digest, Sha256};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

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
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Nup(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ExtractError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<NupMetadataError> for ExtractError {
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
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for PartFileGuard {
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
    check_dest_root_arg(dest_root)?;
    check_existing_dir_not_link(dest_root)?;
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
    check_dest_root_arg(dest_root)?;

    let before = source.fingerprint()?;
    verify_source_matches_accepted(source, accepted, before)?;

    // Validate every path in memory before mutating the destination tree.
    for record in accepted.exefs_sources() {
        validate_relative_extract_path(&record.path, true)?;
    }
    for record in accepted.romfs_sources() {
        validate_relative_extract_path(&record.path, false)?;
    }

    // Check/create <root>, <root>/exefs, <root>/romfs without following symlinks.
    ensure_real_dir(dest_root)?;
    let exefs_root = dest_root.join("exefs");
    let romfs_root = dest_root.join("romfs");
    ensure_real_dir(&exefs_root)?;
    ensure_real_dir(&romfs_root)?;

    let manifest_path = dest_root.join(EXTRACT_MANIFEST_NAME);
    let manifest_part = dest_root.join(format!("{EXTRACT_MANIFEST_NAME}.part"));
    check_file_not_symlink_or_dir(&manifest_path)?;
    check_file_not_symlink_or_dir(&manifest_part)?;

    let exefs_files = accepted.exefs_sources().len();
    let romfs_files = accepted.romfs_sources().len();
    let total_files = exefs_files + romfs_files;
    let total_logical_bytes = accepted
        .exefs_sources()
        .iter()
        .chain(accepted.romfs_sources().iter())
        .try_fold(0u64, |acc, r| acc.checked_add(r.logical_size))
        .ok_or(ExtractError::UnsafePath(
            "total logical size overflow".to_owned(),
        ))?;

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

    for (area_root, single_segment, records) in [
        (&exefs_root, true, accepted.exefs_sources()),
        (&romfs_root, false, accepted.romfs_sources()),
    ] {
        for record in records {
            if cancelled.load(Ordering::Relaxed) {
                return Err(ExtractError::Cancelled);
            }
            let segments = validate_relative_extract_path(&record.path, single_segment)?;
            let dst = ensure_parent_dirs(area_root, &segments)?;
            let part = part_path_for(&dst)?;

            if verify_existing_and_clear_part(
                &dst,
                &part,
                record.logical_size,
                &record.sha256,
                cancelled,
            )? {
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
    write_manifest_atomic(
        dest_root,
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

fn verify_existing_and_clear_part(
    dst: &Path,
    part: &Path,
    expected_size: u64,
    expected_sha256: &[u8; 32],
    cancelled: &AtomicBool,
) -> Result<bool, ExtractError> {
    remove_stale_part(part)?;

    let link_meta = match fs::symlink_metadata(dst) {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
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
        return Ok(false);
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
        return Ok(false);
    }

    let mut hasher = Sha256::new();
    let mut buffer = [0u8; MAIN_VERIFY_BUFFER_BYTES];
    let mut total = 0u64;
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err(ExtractError::Cancelled);
        }
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        total = total.saturating_add(count as u64);
        if total > expected_size {
            return Ok(false);
        }
        hasher.update(&buffer[..count]);
    }
    if total != expected_size {
        return Ok(false);
    }
    let digest: [u8; 32] = hasher.finalize().into();
    Ok(digest == *expected_sha256)
}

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

fn check_dest_root_arg(dest_root: &Path) -> Result<(), ExtractError> {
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
    Ok(())
}

fn check_existing_dir_not_link(dir: &Path) -> Result<(), ExtractError> {
    let meta = fs::symlink_metadata(dir)?;
    if meta.file_type().is_symlink() || is_reparse_point(&meta) {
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

fn ensure_real_dir(dir: &Path) -> Result<(), ExtractError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || is_reparse_point(&meta) {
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

fn ensure_parent_dirs(base: &Path, segments: &[&str]) -> Result<PathBuf, ExtractError> {
    let mut current = base.to_path_buf();
    for &segment in &segments[..segments.len() - 1] {
        current.push(segment);
        ensure_real_dir(&current)?;
    }
    current.push(segments[segments.len() - 1]);
    Ok(current)
}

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

fn part_path_for(dst: &Path) -> Result<PathBuf, ExtractError> {
    let file_name = dst
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| ExtractError::UnsafePath(dst.display().to_string()))?;
    let mut part = dst.to_path_buf();
    part.set_file_name(format!("{file_name}.part"));
    Ok(part)
}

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

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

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

fn parse_kv_u32(line: Option<&str>, key: &str) -> Result<u32, ExtractError> {
    parse_kv(line, key)?
        .parse()
        .map_err(|_| ExtractError::InvalidManifest("invalid u32 field"))
}

fn parse_kv_u64(line: Option<&str>, key: &str) -> Result<u64, ExtractError> {
    parse_kv(line, key)?
        .parse()
        .map_err(|_| ExtractError::InvalidManifest("invalid u64 field"))
}

fn parse_kv_usize(line: Option<&str>, key: &str) -> Result<usize, ExtractError> {
    parse_kv(line, key)?
        .parse()
        .map_err(|_| ExtractError::InvalidManifest("invalid usize field"))
}

fn parse_kv_hex_u64(line: Option<&str>, key: &str) -> Result<u64, ExtractError> {
    let bytes = decode_hex::<8>(parse_kv(line, key)?)
        .ok_or(ExtractError::InvalidManifest("invalid hex u64 field"))?;
    Ok(u64::from_be_bytes(bytes))
}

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
}
