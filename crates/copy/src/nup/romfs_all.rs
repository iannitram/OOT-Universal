//! Bounded whole-RomFS streaming verification with progress and cancellation.
//!
//! Walks the selected title's reachable RomFS iteratively (without recursion),
//! enforces the file-count cap and caller byte budget before reading payloads,
//! checks for unsafe/colliding paths and overlapping extents, deduplicates
//! identical extents, streams every unique extent through a 64 KiB buffer,
//! and checks a cancellation flag between records and 64 KiB chunks.

use super::{
    check_name_range, compressed, directory_child_range, is_windows_reserved_stem,
    read_checked_toc_snapshot, selected_update, stream_raw_to_writer, u32_at, u64_at,
    validate_reachable_tree, CheckedTocSnapshot, NupMetadataError, NupUpdate, CHILD_BYTES,
    DIRECTORY_BYTES, FILE_BYTES, MAIN_VERIFY_MAX_WINDOW_BYTES,
};
use compressed::StreamWriteError;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};

/// Maximum number of reachable files in the selected RomFS (200,000).
pub const ROMFS_ALL_MAX_FILES: usize = 200_000;
/// Maximum UTF-8 bytes in one portable relative RomFS path (1,024).
pub const ROMFS_ALL_MAX_PATH_BYTES: usize = 1024;
/// Maximum directory depth under the selected RomFS root (256).
pub const ROMFS_ALL_MAX_DEPTH: usize = 256;
/// Maximum stored bytes in a single RomFS record (4 GiB).
pub const ROMFS_ALL_MAX_RECORD_STORED_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Maximum decoded logical bytes in a single RomFS record (4 GiB).
pub const ROMFS_ALL_MAX_RECORD_LOGICAL_BYTES: u64 = 4 * 1024 * 1024 * 1024;
/// Maximum Zstandard blocks in a single RomFS record (131,072).
pub const ROMFS_ALL_MAX_BLOCKS_PER_RECORD: usize = 131_072;
/// Maximum Zstandard decoder history window for RomFS verification (64 MiB).
pub const ROMFS_ALL_MAX_WINDOW_BYTES: u64 = MAIN_VERIFY_MAX_WINDOW_BYTES;
/// Default aggregate stored byte budget for whole-RomFS verification (64 GiB).
pub const ROMFS_ALL_DEFAULT_MAX_STORED_BYTES: u64 = 64 * 1024 * 1024 * 1024;
/// Default aggregate logical byte budget for whole-RomFS verification (64 GiB).
pub const ROMFS_ALL_DEFAULT_MAX_LOGICAL_BYTES: u64 = 64 * 1024 * 1024 * 1024;

const ROMFS_MANIFEST_DOMAIN: &[u8] = b"OOT-Universal romfs manifest v1\0";

/// Caller-supplied aggregate byte budgets for whole-RomFS verification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RomFsByteBudget {
    /// Maximum unique stored bytes read across the RomFS extents.
    pub max_stored_bytes: u64,
    /// Maximum aggregate logical bytes across all reachable RomFS files.
    pub max_logical_bytes: u64,
}

impl Default for RomFsByteBudget {
    // Default to the 64 GiB stored and logical whole-RomFS verification caps.
    fn default() -> Self {
        Self {
            max_stored_bytes: ROMFS_ALL_DEFAULT_MAX_STORED_BYTES,
            max_logical_bytes: ROMFS_ALL_DEFAULT_MAX_LOGICAL_BYTES,
        }
    }
}

/// Progress snapshot emitted during whole-RomFS verification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RomFsVerifyProgress {
    pub files_verified: usize,
    pub total_files: usize,
    pub unique_extents_verified: usize,
    pub total_unique_extents: usize,
    pub logical_bytes_verified: u64,
    pub total_logical_bytes: u64,
}

/// Whole-RomFS verification summary and canonical manifest digest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NupRomFsAllVerification {
    pub update: NupUpdate,
    pub file_count: u32,
    pub unique_extent_count: u32,
    pub compressed_file_count: u32,
    pub stored_bytes: u64,
    pub logical_bytes: u64,
    pub manifest_sha256: [u8; 32],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct VerifiedRomFsEntry {
    pub path: String,
    pub logical_size: u64,
    pub offset: u64,
    pub stored_size: u64,
    pub codec: u8,
    pub sha256: [u8; 32],
}

struct WalkDir {
    dir_index: u32,
    prefix: String,
    depth: usize,
}

#[derive(Clone, Copy)]
struct ExtentJob {
    offset: u64,
    stored_size: u64,
    logical_size: u64,
    codec: u8,
    sha256: [u8; 32],
    file_count: usize,
    logical_total: u64,
}

/// Checks whether `bytes` is a single portable path segment safe for extraction
/// across Linux, macOS, Windows, and Android filesystems.
pub(crate) fn validate_portable_segment(bytes: &[u8]) -> Option<&str> {
    let name = std::str::from_utf8(bytes).ok()?;
    if name.is_empty()
        || name.len() > 255
        || name == "."
        || name == ".."
        || name.ends_with('.')
        || name.ends_with(' ')
    {
        return None;
    }
    if name.bytes().any(|b| {
        b < 0x20
            || b == 0x7f
            || matches!(
                b,
                b'/' | b'\\' | b'<' | b'>' | b':' | b'"' | b'|' | b'?' | b'*'
            )
    }) {
        return None;
    }
    let folded = name.to_ascii_lowercase();
    if folded.ends_with(".part") {
        return None;
    }
    let stem = folded
        .split('.')
        .next()
        .unwrap_or(&folded)
        .trim_end_matches(' ');
    if is_windows_reserved_stem(stem.as_bytes()) {
        return None;
    }
    Some(name)
}

// Read and validate a single portable directory/file name from the TOC string table.
fn read_name<'a>(entry: &[u8], names: &'a [u8]) -> Result<&'a str, NupMetadataError> {
    let offset = u32_at(entry, 0);
    let len = u32_at(entry, 4);
    check_name_range(offset, len, names.len())?;
    let start = offset as usize;
    let slice = &names[start..start + len as usize];
    validate_portable_segment(slice).ok_or(NupMetadataError::RomFsAllInvalidPath)
}

// Validate codec/flags/reserved fields, empty-file invariants, 16-byte alignment,
// physical container bounds, and per-record size caps for one RomFS file entry.
fn validate_romfs_record(
    entry: &VerifiedRomFsEntry,
    blob_offset: u64,
    physical_size: u64,
    flags: u8,
    reserved: &[u8],
) -> Result<(), NupMetadataError> {
    if entry.codec > 1 || flags != 0 || reserved.iter().any(|&b| b != 0) {
        return Err(NupMetadataError::RomFsAllUnsafeRecord);
    }
    if entry.logical_size == 0 {
        if entry.stored_size != 0 || entry.offset != 0 || entry.codec != 0 {
            return Err(NupMetadataError::RomFsAllUnsafeRecord);
        }
        return Ok(());
    }
    if entry.stored_size == 0
        || (entry.codec == 0 && entry.stored_size != entry.logical_size)
        || entry.offset < blob_offset
        || !entry.offset.is_multiple_of(16)
        || entry.offset > physical_size
        || entry.stored_size > physical_size - entry.offset
    {
        return Err(NupMetadataError::RomFsAllUnsafeRecord);
    }
    if entry.stored_size > ROMFS_ALL_MAX_RECORD_STORED_BYTES {
        return Err(NupMetadataError::RomFsAllLimit(
            "4 GiB per-record stored bytes",
        ));
    }
    if entry.logical_size > ROMFS_ALL_MAX_RECORD_LOGICAL_BYTES {
        return Err(NupMetadataError::RomFsAllLimit(
            "4 GiB per-record logical bytes",
        ));
    }
    Ok(())
}

/// Stream-verifies every file in the selected title's reachable RomFS.
///
/// Validates the TOC once, walks the reachable RomFS iteratively under the
/// file-count and caller byte budgets, checks path safety, checks sorted extents
/// for overlaps, deduplicates identical extents, streams every unique extent
/// through a fixed 64 KiB buffer, emits progress, and honours `cancelled`
/// between records and between 64 KiB chunks.
pub fn verify_nup_romfs_all<R: Read + Seek>(
    reader: &mut R,
    budget: RomFsByteBudget,
    mut progress: impl FnMut(RomFsVerifyProgress),
    cancelled: &AtomicBool,
) -> Result<NupRomFsAllVerification, NupMetadataError> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(NupMetadataError::Cancelled);
    }
    let snapshot = read_checked_toc_snapshot(reader)?;
    let update = selected_update(&snapshot.toc, &snapshot.layout)?;
    let (verification, _) =
        verify_romfs_all_in_snapshot(reader, &snapshot, update, budget, &mut progress, cancelled)?;
    Ok(verification)
}

/// Walk and stream-verify every reachable RomFS file inside an already-checked TOC snapshot.
///
/// Used by both [`verify_nup_romfs_all`] and NUP extraction so the TOC is parsed
/// and hashed only once. Returns the verification summary along with the
/// lexicographically sorted list of verified file entries.
pub(super) fn verify_romfs_all_in_snapshot<R: Read + Seek>(
    reader: &mut R,
    snapshot: &CheckedTocSnapshot,
    update: NupUpdate,
    budget: RomFsByteBudget,
    progress: &mut dyn FnMut(RomFsVerifyProgress),
    cancelled: &AtomicBool,
) -> Result<(NupRomFsAllVerification, Vec<VerifiedRomFsEntry>), NupMetadataError> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(NupMetadataError::Cancelled);
    }
    let tree = validate_reachable_tree(&snapshot.toc, &snapshot.layout, update)?;
    if !tree.reached[update.romfs_directory as usize] {
        return Err(NupMetadataError::Invalid(
            "selected RomFS is not reachable from the title root",
        ));
    }

    // 1. Iteratively walk the reachable RomFS tree (DFS via explicit stack) and
    // enforce path-safety, sibling uniqueness, depth, file-count, and logical budgets.
    let mut entries = Vec::new();
    let mut compressed_file_count = 0u32;
    let mut total_logical_bytes = 0u64;
    let mut stack = vec![WalkDir {
        dir_index: update.romfs_directory,
        prefix: String::new(),
        depth: 0,
    }];

    while let Some(dir) = stack.pop() {
        if cancelled.load(Ordering::Relaxed) {
            return Err(NupMetadataError::Cancelled);
        }
        let (first, end) = directory_child_range(
            &snapshot.toc,
            tree.dirs_start,
            u64::from(dir.dir_index),
            tree.child_count,
            tree.names.len(),
        )?;
        let mut sibling_names = HashSet::new();
        let mut sub_dirs = Vec::new();

        for child_index in first..end {
            let child_at = usize::try_from(tree.children_start + child_index * CHILD_BYTES)
                .map_err(|_| NupMetadataError::RomFsAllUnsafeRecord)?;
            let child = u64::from(u32_at(&snapshot.toc, child_at));

            if child < snapshot.layout.directory_count {
                let dir_at = usize::try_from(tree.dirs_start + child * DIRECTORY_BYTES)
                    .map_err(|_| NupMetadataError::RomFsAllUnsafeRecord)?;
                let child_dir = &snapshot.toc[dir_at..dir_at + DIRECTORY_BYTES as usize];
                let name = read_name(child_dir, tree.names)?;
                if !sibling_names.insert(name.to_lowercase()) {
                    return Err(NupMetadataError::RomFsAllPathCollision);
                }
                let next_depth = dir
                    .depth
                    .checked_add(1)
                    .filter(|&d| d < ROMFS_ALL_MAX_DEPTH)
                    .ok_or(NupMetadataError::RomFsAllLimit(
                        "256-segment RomFS path depth",
                    ))?;
                let next_prefix = if dir.prefix.is_empty() {
                    name.to_owned()
                } else {
                    format!("{}/{name}", dir.prefix)
                };
                if next_prefix.len() > ROMFS_ALL_MAX_PATH_BYTES {
                    return Err(NupMetadataError::RomFsAllLimit("1024-byte RomFS path"));
                }
                sub_dirs.push(WalkDir {
                    dir_index: child as u32,
                    prefix: next_prefix,
                    depth: next_depth,
                });
            } else if child < snapshot.layout.directory_count + snapshot.layout.file_count {
                if entries.len() >= ROMFS_ALL_MAX_FILES {
                    return Err(NupMetadataError::RomFsAllLimit("200,000 RomFS files"));
                }
                if dir.depth >= ROMFS_ALL_MAX_DEPTH {
                    return Err(NupMetadataError::RomFsAllLimit(
                        "256-segment RomFS path depth",
                    ));
                }
                let file_index = child - snapshot.layout.directory_count;
                let file_at = usize::try_from(tree.files_start + file_index * FILE_BYTES)
                    .map_err(|_| NupMetadataError::RomFsAllUnsafeRecord)?;
                let file = &snapshot.toc[file_at..file_at + FILE_BYTES as usize];
                let name = read_name(file, tree.names)?;
                if !sibling_names.insert(name.to_lowercase()) {
                    return Err(NupMetadataError::RomFsAllPathCollision);
                }
                let rel_path = if dir.prefix.is_empty() {
                    name.to_owned()
                } else {
                    format!("{}/{name}", dir.prefix)
                };
                if rel_path.len() > ROMFS_ALL_MAX_PATH_BYTES {
                    return Err(NupMetadataError::RomFsAllLimit("1024-byte RomFS path"));
                }
                let entry = VerifiedRomFsEntry {
                    path: rel_path,
                    logical_size: u64_at(file, 8),
                    offset: u64_at(file, 16),
                    stored_size: u64_at(file, 24),
                    codec: file[64],
                    sha256: file[32..64].try_into().expect("fixed NUP digest field"),
                };
                validate_romfs_record(
                    &entry,
                    snapshot.blob_offset,
                    snapshot.physical_size,
                    file[65],
                    &file[66..80],
                )?;
                total_logical_bytes = total_logical_bytes
                    .checked_add(entry.logical_size)
                    .filter(|&total| total <= budget.max_logical_bytes)
                    .ok_or(NupMetadataError::RomFsAllLimit(
                        "caller logical byte budget",
                    ))?;
                if entry.codec == 1 {
                    compressed_file_count += 1;
                }
                entries.push(entry);
            } else {
                return Err(NupMetadataError::RomFsAllUnsafeRecord);
            }
        }

        // Push subdirectories in reverse order so the DFS stack visits them in TOC order.
        for sub in sub_dirs.into_iter().rev() {
            stack.push(sub);
        }
    }

    // 2. Canonicalize entry order for deterministic manifest hashing, then deduplicate
    // identical extents and reject overlapping non-identical extents.
    entries.sort_by(|a, b| a.path.cmp(&b.path));

    let empty_digest: [u8; 32] = Sha256::digest(b"").into();
    let mut empty_files = 0usize;
    let mut raw_extents: Vec<ExtentJob> = Vec::new();
    for entry in &entries {
        if entry.logical_size == 0 {
            if entry.sha256 != empty_digest {
                return Err(NupMetadataError::RomFsAllDigestMismatch);
            }
            empty_files += 1;
            continue;
        }
        raw_extents.push(ExtentJob {
            offset: entry.offset,
            stored_size: entry.stored_size,
            logical_size: entry.logical_size,
            codec: entry.codec,
            sha256: entry.sha256,
            file_count: 1,
            logical_total: entry.logical_size,
        });
    }

    raw_extents.sort_unstable_by_key(|extent| (extent.offset, extent.stored_size));
    let mut unique_extents: Vec<ExtentJob> = Vec::with_capacity(raw_extents.len());
    for extent in raw_extents {
        if let Some(prev) = unique_extents.last_mut() {
            if prev.offset == extent.offset && prev.stored_size == extent.stored_size {
                if prev.codec != extent.codec
                    || prev.logical_size != extent.logical_size
                    || prev.sha256 != extent.sha256
                {
                    return Err(NupMetadataError::RomFsAllUnsafeRecord);
                }
                prev.file_count += extent.file_count;
                prev.logical_total = prev
                    .logical_total
                    .checked_add(extent.logical_total)
                    .ok_or(NupMetadataError::RomFsAllUnsafeRecord)?;
                continue;
            }
            let prev_end = prev
                .offset
                .checked_add(prev.stored_size)
                .ok_or(NupMetadataError::RomFsAllUnsafeRecord)?;
            if prev_end > extent.offset {
                return Err(NupMetadataError::RomFsAllUnsafeRecord);
            }
        }
        unique_extents.push(extent);
    }

    // 3. Enforce aggregate stored-byte budget across deduplicated physical extents.
    let mut unique_stored_bytes = 0u64;
    for extent in &unique_extents {
        unique_stored_bytes = unique_stored_bytes
            .checked_add(extent.stored_size)
            .filter(|&total| total <= budget.max_stored_bytes)
            .ok_or(NupMetadataError::RomFsAllLimit("caller stored byte budget"))?;
    }

    let total_files = entries.len();
    let total_unique_extents = unique_extents.len();
    let mut files_verified = empty_files;
    let mut logical_bytes_verified = 0u64;

    if total_unique_extents == 0 {
        progress(RomFsVerifyProgress {
            files_verified,
            total_files,
            unique_extents_verified: 0,
            total_unique_extents,
            logical_bytes_verified,
            total_logical_bytes,
        });
    }

    // 4. Stream and SHA-256 verify each unique extent, checking cancellation between records.
    for (index, extent) in unique_extents.iter().enumerate() {
        if cancelled.load(Ordering::Relaxed) {
            return Err(NupMetadataError::Cancelled);
        }
        reader.seek(SeekFrom::Start(extent.offset))?;
        let digest = if extent.codec == 0 {
            let streamed = stream_raw_to_writer(
                reader,
                &mut io::sink(),
                extent.stored_size,
                extent.logical_size,
                cancelled,
                |_, _| {},
            )
            .map_err(map_stream_error)?;
            streamed.sha256
        } else {
            let streamed = compressed::stream_zstd_to_writer(
                reader,
                &mut io::sink(),
                extent.stored_size,
                extent.logical_size,
                ROMFS_ALL_MAX_BLOCKS_PER_RECORD,
                "131,072 Zstandard blocks per RomFS record",
                cancelled,
                |_, _| {},
            )
            .map_err(map_stream_error)?;
            streamed.sha256
        };
        if digest != extent.sha256 {
            return Err(NupMetadataError::RomFsAllDigestMismatch);
        }
        files_verified += extent.file_count;
        logical_bytes_verified += extent.logical_total;
        progress(RomFsVerifyProgress {
            files_verified,
            total_files,
            unique_extents_verified: index + 1,
            total_unique_extents,
            logical_bytes_verified,
            total_logical_bytes,
        });
    }

    let manifest_sha256 = romfs_manifest_digest(&entries);
    let verification = NupRomFsAllVerification {
        update,
        file_count: u32::try_from(total_files)
            .map_err(|_| NupMetadataError::RomFsAllLimit("200,000 RomFS files"))?,
        unique_extent_count: u32::try_from(total_unique_extents)
            .map_err(|_| NupMetadataError::RomFsAllLimit("200,000 RomFS files"))?,
        compressed_file_count,
        stored_bytes: unique_stored_bytes,
        logical_bytes: total_logical_bytes,
        manifest_sha256,
    };
    Ok((verification, entries))
}

// Translate low-level streaming/Zstandard errors into RomFS-specific metadata errors.
fn map_stream_error(error: StreamWriteError) -> NupMetadataError {
    match error {
        StreamWriteError::Cancelled => NupMetadataError::Cancelled,
        StreamWriteError::Write(error) => NupMetadataError::Io(error),
        StreamWriteError::Metadata(NupMetadataError::Io(error)) => NupMetadataError::Io(error),
        StreamWriteError::Metadata(NupMetadataError::MainLogicalSizeMismatch) => {
            NupMetadataError::RomFsAllSizeMismatch
        }
        StreamWriteError::Metadata(NupMetadataError::ZstdChecksumMismatch) => {
            NupMetadataError::ZstdChecksumMismatch
        }
        StreamWriteError::Metadata(NupMetadataError::MainVerificationLimit(limit)) => {
            if limit.contains("window") {
                NupMetadataError::RomFsAllLimit("64 MiB decoder window")
            } else {
                NupMetadataError::RomFsAllLimit("131,072 Zstandard blocks per RomFS record")
            }
        }
        StreamWriteError::Metadata(other) => {
            NupMetadataError::RomFsAllFrame(io::Error::other(other))
        }
    }
}

// Compute the domain-separated SHA-256 digest over sorted verified RomFS entries.
fn romfs_manifest_digest(entries: &[VerifiedRomFsEntry]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(ROMFS_MANIFEST_DOMAIN);
    hash.update((entries.len() as u64).to_le_bytes());
    for entry in entries {
        hash.update((entry.path.len() as u64).to_le_bytes());
        hash.update(entry.path.as_bytes());
        hash.update(entry.logical_size.to_le_bytes());
        hash.update(entry.stored_size.to_le_bytes());
        hash.update([entry.codec]);
        hash.update(entry.sha256);
    }
    hash.finalize().into()
}
