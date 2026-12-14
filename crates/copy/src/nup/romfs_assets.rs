//! Bounded streaming verification of caller-requested files in one selected RomFS.
//!
//! This checks selected title metadata and complete requested records only. It
//! does not validate the NSO build ID, the rest of the RomFS, nested asset
//! formats, or acceptance of an owner copy.

use super::{
    check_name_range, compressed, directory_child_range, read_checked_toc_snapshot,
    selected_update, u32_at, u64_at, validate_reachable_tree, NupMetadataError, CHILD_BYTES,
    DIRECTORY_BYTES, FILE_BYTES, MAIN_VERIFY_BUFFER_BYTES,
};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Seek, SeekFrom};

/// Maximum number of requested asset paths (64).
pub const ROMFS_ASSETS_MAX_COUNT: usize = 64;
/// Maximum UTF-8 bytes in one portable relative asset path (512).
pub const ROMFS_ASSETS_MAX_PATH_BYTES: usize = 512;
/// Maximum combined UTF-8 bytes in all requested paths (16 KiB).
pub const ROMFS_ASSETS_MAX_TOTAL_PATH_BYTES: usize = 16 * 1024;
/// Maximum stored bytes in one requested record (1 GiB).
pub const ROMFS_ASSETS_MAX_STORED_BYTES: u64 = 1024 * 1024 * 1024;
/// Maximum decoded bytes in one requested record (1 GiB).
pub const ROMFS_ASSETS_MAX_LOGICAL_BYTES: u64 = 1024 * 1024 * 1024;
/// Maximum aggregate stored bytes across requested records (2 GiB).
pub const ROMFS_ASSETS_MAX_AGGREGATE_STORED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Maximum aggregate decoded bytes across requested records (2 GiB).
pub const ROMFS_ASSETS_MAX_AGGREGATE_LOGICAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Maximum Zstandard blocks across requested compressed records (65,536).
pub const ROMFS_ASSETS_MAX_BLOCKS: usize = 65_536;
/// Maximum Zstandard blocks in one requested compressed record (65,536).
pub const ROMFS_ASSET_MAX_BLOCKS: usize = 65_536;
/// Maximum concurrently live aggregate Zstandard history window (64 MiB).
pub const ROMFS_ASSETS_MAX_WINDOW_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum Zstandard history window in one requested compressed record (64 MiB).
pub const ROMFS_ASSET_MAX_WINDOW_BYTES: u64 = 64 * 1024 * 1024;
const _: () = assert!(ROMFS_ASSETS_MAX_WINDOW_BYTES == super::MAIN_VERIFY_MAX_WINDOW_BYTES);
const _: () = assert!(ROMFS_ASSET_MAX_WINDOW_BYTES == ROMFS_ASSETS_MAX_WINDOW_BYTES);

/// Count and byte totals from complete requested RomFS record verification.
///
/// The count and byte totals do not include asset paths or record bodies.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NupRomFsAssetsVerification {
    pub asset_count: u32,
    pub compressed_asset_count: u32,
    pub stored_bytes: u64,
    pub logical_bytes: u64,
}

#[derive(Clone)]
struct RequestPath {
    original: String,
    components: Vec<String>,
    folded_components: Vec<String>,
}

#[derive(Clone, Copy)]
struct AssetRecord {
    file_index: u64,
    logical_size: u64,
    offset: u64,
    stored_size: u64,
    sha256: [u8; 32],
    codec: u8,
    flags: u8,
    reserved: [u8; 14],
}

struct SelectedAsset {
    record: AssetRecord,
}

// Validate and normalize caller-requested RomFS paths before reading any NUP data,
// rejecting empty/oversized lists, non-portable segments, exact duplicates, and
// case/ancestor path collisions.
fn prepare_requests(paths: &[&str]) -> Result<Vec<RequestPath>, NupMetadataError> {
    if paths.is_empty() || paths.len() > ROMFS_ASSETS_MAX_COUNT {
        return Err(NupMetadataError::RomFsAssetLimit("1 to 64 requested paths"));
    }
    let mut total = 0usize;
    let mut requests = Vec::with_capacity(paths.len());
    for &path in paths {
        let bytes = path.as_bytes();
        if bytes.is_empty() || bytes.len() > ROMFS_ASSETS_MAX_PATH_BYTES {
            return Err(NupMetadataError::RomFsAssetLimit("512-byte path"));
        }
        total = total
            .checked_add(bytes.len())
            .filter(|&size| size <= ROMFS_ASSETS_MAX_TOTAL_PATH_BYTES)
            .ok_or(NupMetadataError::RomFsAssetLimit("16 KiB total path bytes"))?;
        let mut components = Vec::new();
        for component in path.split('/') {
            if !portable_component(component) {
                return Err(NupMetadataError::RomFsAssetInvalidPath);
            }
            components.push(component.to_owned());
        }
        if requests
            .iter()
            .any(|known: &RequestPath| known.original == path)
        {
            return Err(NupMetadataError::RomFsAssetDuplicateRequest);
        }
        let folded_components: Vec<String> = components
            .iter()
            .map(|component| component.to_ascii_lowercase())
            .collect();
        if requests
            .iter()
            .any(|known| paths_collide(known, &components, &folded_components))
        {
            return Err(NupMetadataError::RomFsAssetPathCollision);
        }
        requests.push(RequestPath {
            original: path.to_owned(),
            components,
            folded_components,
        });
    }
    Ok(requests)
}

// Return true if two normalized paths collide case-insensitively on a shared
// prefix or if one is an ancestor directory of the other.
fn paths_collide(known: &RequestPath, components: &[String], folded_components: &[String]) -> bool {
    let common = known.folded_components.len().min(folded_components.len());
    let mut shared_prefix = 0;
    while shared_prefix < common
        && known.folded_components[shared_prefix] == folded_components[shared_prefix]
    {
        shared_prefix += 1;
    }
    let case_collision =
        (0..shared_prefix).any(|index| known.components[index] != components[index]);
    let ancestor = shared_prefix == common;
    case_collision || ancestor
}

// Check that a single path segment uses portable ASCII characters and avoids
// traversal, trailing dots/spaces, and Windows reserved device stems.
fn portable_component(component: &str) -> bool {
    if component.is_empty()
        || component.len() > 255
        || component == "."
        || component == ".."
        || component.ends_with('.')
        || component.ends_with(' ')
        || !component
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return false;
    }
    let folded = component.to_ascii_lowercase();
    let stem = folded.split('.').next().unwrap_or(&folded);
    !super::is_windows_reserved_stem(stem.as_bytes())
}

// Decode an 80-byte TOC file entry into an `AssetRecord`.
fn record_from_file(file: &[u8], file_index: u64) -> AssetRecord {
    AssetRecord {
        file_index,
        logical_size: u64_at(file, 8),
        offset: u64_at(file, 16),
        stored_size: u64_at(file, 24),
        sha256: file[32..64].try_into().expect("fixed NUP digest field"),
        codec: file[64],
        flags: file[65],
        reserved: file[66..80].try_into().expect("fixed NUP reserved field"),
    }
}

// Slice and bounds-check the UTF-8/raw name bytes of a TOC file record.
fn name_for_file<'a>(file: &[u8], names: &'a [u8]) -> Result<&'a [u8], NupMetadataError> {
    let offset = u32_at(file, 0);
    let length = u32_at(file, 4);
    check_name_range(offset, length, names.len())?;
    let start = offset as usize;
    Ok(&names[start..start + length as usize])
}

// Slice and bounds-check the UTF-8/raw name bytes of a TOC directory record.
fn name_for_directory<'a>(directory: &[u8], names: &'a [u8]) -> Result<&'a [u8], NupMetadataError> {
    let offset = u32_at(directory, 0);
    let length = u32_at(directory, 4);
    check_name_range(offset, length, names.len())?;
    let start = offset as usize;
    Ok(&names[start..start + length as usize])
}

// Compare two byte slices for ASCII case-insensitive equality.
fn names_fold_equal(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .all(|(a, b)| a.eq_ignore_ascii_case(b))
}

// Walk from `root` along `path.components` inside the validated TOC tree,
// rejecting case-ambiguous sibling matches and directory/file kind mismatches.
fn resolve_requested_path(
    toc: &[u8],
    layout: &super::TocLayout,
    tree: &super::ReachableTree<'_>,
    root: u32,
    path: &RequestPath,
) -> Result<AssetRecord, NupMetadataError> {
    let mut directory = root as u64;
    for (component_index, component) in path.components.iter().enumerate() {
        let wanted = component.as_bytes();
        let (first, end) = directory_child_range(
            toc,
            tree.dirs_start,
            directory,
            tree.child_count,
            tree.names.len(),
        )?;
        let mut folded_matches = 0usize;
        let mut exact_directory = None;
        let mut exact_file = None;
        for child_index in first..end {
            let child_at = usize::try_from(tree.children_start + child_index * CHILD_BYTES)
                .map_err(|_| NupMetadataError::RomFsAssetAmbiguous)?;
            let child = u64::from(u32_at(toc, child_at));
            if child < layout.directory_count {
                let dir_at = usize::try_from(tree.dirs_start + child * DIRECTORY_BYTES)
                    .map_err(|_| NupMetadataError::RomFsAssetAmbiguous)?;
                let dir = &toc[dir_at..dir_at + DIRECTORY_BYTES as usize];
                let name = name_for_directory(dir, tree.names)?;
                if names_fold_equal(name, wanted) {
                    folded_matches += 1;
                    if name == wanted {
                        exact_directory = Some(child as u32);
                    }
                }
            } else if child < layout.directory_count + layout.file_count {
                let file_index = child - layout.directory_count;
                let file_at = usize::try_from(tree.files_start + file_index * FILE_BYTES)
                    .map_err(|_| NupMetadataError::RomFsAssetAmbiguous)?;
                let file = &toc[file_at..file_at + FILE_BYTES as usize];
                let name = name_for_file(file, tree.names)?;
                if names_fold_equal(name, wanted) {
                    folded_matches += 1;
                    if name == wanted {
                        exact_file = Some(record_from_file(file, file_index));
                    }
                }
            } else {
                return Err(NupMetadataError::RomFsAssetAmbiguous);
            }
        }
        if folded_matches > 1 {
            return Err(NupMetadataError::RomFsAssetPathCollision);
        }
        let last = component_index + 1 == path.components.len();
        if last {
            if exact_directory.is_some() {
                return Err(NupMetadataError::RomFsAssetAmbiguous);
            }
            return exact_file.ok_or(NupMetadataError::RomFsAssetMissing);
        }
        if exact_file.is_some() {
            return Err(NupMetadataError::RomFsAssetAmbiguous);
        }
        directory = exact_directory.ok_or(NupMetadataError::RomFsAssetMissing)? as u64;
    }
    Err(NupMetadataError::RomFsAssetInvalidPath)
}

// Count how many reachable directories reference `file_index`, so shared or
// aliased file records are rejected as ambiguous.
fn selected_file_reference_count(
    toc: &[u8],
    layout: &super::TocLayout,
    tree: &super::ReachableTree<'_>,
    file_index: u64,
) -> Result<usize, NupMetadataError> {
    let selected_child = layout
        .directory_count
        .checked_add(file_index)
        .ok_or(NupMetadataError::RomFsAssetAmbiguous)?;
    let mut references = 0usize;
    for (directory, &reached) in tree.reached.iter().enumerate() {
        if !reached {
            continue;
        }
        let (first, end) = directory_child_range(
            toc,
            tree.dirs_start,
            directory as u64,
            tree.child_count,
            tree.names.len(),
        )?;
        for child_index in first..end {
            let child_at = usize::try_from(tree.children_start + child_index * CHILD_BYTES)
                .map_err(|_| NupMetadataError::RomFsAssetAmbiguous)?;
            if u64::from(u32_at(toc, child_at)) == selected_child {
                references = references
                    .checked_add(1)
                    .ok_or(NupMetadataError::RomFsAssetAmbiguous)?;
            }
        }
    }
    Ok(references)
}

// Verify codec, reserved fields, alignment, container bounds, and per-record
// stored/logical limits for a selected RomFS asset record.
fn validate_record(
    record: &AssetRecord,
    blob_offset: u64,
    physical_size: u64,
) -> Result<(), NupMetadataError> {
    if record.codec > 1
        || record.flags != 0
        || record.reserved.iter().any(|&byte| byte != 0)
        || record.logical_size == 0
        || record.stored_size == 0
        || (record.codec == 0 && record.stored_size != record.logical_size)
        || record.offset < blob_offset
        || !record.offset.is_multiple_of(16)
        || record.offset > physical_size
        || record.stored_size > physical_size - record.offset
    {
        return Err(NupMetadataError::RomFsAssetUnsafeRecord);
    }
    if record.stored_size > ROMFS_ASSETS_MAX_STORED_BYTES {
        return Err(NupMetadataError::RomFsAssetLimit(
            "1 GiB per-record stored bytes",
        ));
    }
    if record.logical_size > ROMFS_ASSETS_MAX_LOGICAL_BYTES {
        return Err(NupMetadataError::RomFsAssetLimit(
            "1 GiB per-record logical bytes",
        ));
    }
    Ok(())
}

// Stream an uncompressed asset record through SHA-256 and check exact length.
fn stream_raw<R: Read>(reader: &mut R, record: &AssetRecord) -> Result<[u8; 32], NupMetadataError> {
    let mut source = reader.take(record.stored_size);
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    let mut buffer = [0u8; MAIN_VERIFY_BUFFER_BYTES];
    loop {
        let count = source.read(&mut buffer).map_err(NupMetadataError::Io)?;
        if count == 0 {
            break;
        }
        total = total
            .checked_add(count as u64)
            .ok_or(NupMetadataError::RomFsAssetSizeMismatch)?;
        hasher.update(&buffer[..count]);
    }
    if total != record.logical_size || total != record.stored_size {
        return Err(NupMetadataError::RomFsAssetSizeMismatch);
    }
    Ok(hasher.finalize().into())
}

/// Verifies complete raw or Zstandard records at the requested portable paths.
///
/// Requests are validated before NUP metadata or payload work. The selected
/// title's TOC is read and SHA-256 checked once, and all requested paths must
/// resolve beneath its reachable RomFS. Complete selected extents are streamed
/// through a fixed 64 KiB buffer; no body is retained, returned, or read for an
/// unrelated record. The result contains counts and byte totals only. This API
/// selects the exact supported title/update metadata, but it does not verify
/// the NSO build ID or establish copy acceptance by itself.
pub fn verify_nup_romfs_assets<R: Read + Seek>(
    reader: &mut R,
    requested_paths: &[&str],
) -> Result<NupRomFsAssetsVerification, NupMetadataError> {
    // 1. Validate caller paths before touching the reader, then verify TOC once.
    let requests = prepare_requests(requested_paths)?;
    let snapshot = read_checked_toc_snapshot(reader)?;
    let update = selected_update(&snapshot.toc, &snapshot.layout)?;
    let tree = validate_reachable_tree(&snapshot.toc, &snapshot.layout, update)?;
    if !tree.reached[update.romfs_directory as usize] {
        return Err(NupMetadataError::Invalid(
            "selected RomFS is not reachable from the title root",
        ));
    }

    // 2. Resolve each path uniquely, validate its record, and enforce aggregate budgets.
    let mut assets = Vec::with_capacity(requests.len());
    let mut stored_bytes = 0u64;
    let mut logical_bytes = 0u64;
    for path in &requests {
        let record = resolve_requested_path(
            &snapshot.toc,
            &snapshot.layout,
            &tree,
            update.romfs_directory,
            path,
        )?;
        if selected_file_reference_count(&snapshot.toc, &snapshot.layout, &tree, record.file_index)?
            != 1
        {
            return Err(NupMetadataError::RomFsAssetAmbiguous);
        }
        validate_record(&record, snapshot.blob_offset, snapshot.physical_size)?;
        stored_bytes = stored_bytes
            .checked_add(record.stored_size)
            .filter(|&total| total <= ROMFS_ASSETS_MAX_AGGREGATE_STORED_BYTES)
            .ok_or(NupMetadataError::RomFsAssetLimit(
                "2 GiB aggregate stored bytes",
            ))?;
        logical_bytes = logical_bytes
            .checked_add(record.logical_size)
            .filter(|&total| total <= ROMFS_ASSETS_MAX_AGGREGATE_LOGICAL_BYTES)
            .ok_or(NupMetadataError::RomFsAssetLimit(
                "2 GiB aggregate logical bytes",
            ))?;
        assets.push(SelectedAsset { record });
    }

    // 3. Reject overlapping payload extents across selected assets before reading bodies.
    let mut extents: Vec<(u64, u64)> = assets
        .iter()
        .map(|asset| {
            let end = asset
                .record
                .offset
                .checked_add(asset.record.stored_size)
                .ok_or(NupMetadataError::RomFsAssetUnsafeRecord)?;
            Ok((asset.record.offset, end))
        })
        .collect::<Result<_, NupMetadataError>>()?;
    extents.sort_unstable_by_key(|extent| extent.0);
    if extents.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return Err(NupMetadataError::RomFsAssetUnsafeRecord);
    }

    // The shared decoder's fixed window cap is compile-time coupled to this
    // API's exposed per-record/aggregate live-window budget above.
    let mut blocks = 0usize;
    let mut compressed_asset_count = 0u32;
    for asset in &assets {
        reader.seek(SeekFrom::Start(asset.record.offset))?;
        let digest = if asset.record.codec == 0 {
            stream_raw(reader, &asset.record)?
        } else {
            let remaining = ROMFS_ASSETS_MAX_BLOCKS.checked_sub(blocks).ok_or(
                NupMetadataError::RomFsAssetLimit("65,536 aggregate Zstandard blocks"),
            )?;
            if remaining == 0 {
                return Err(NupMetadataError::RomFsAssetLimit(
                    "65,536 aggregate Zstandard blocks",
                ));
            }
            let streamed = compressed::verify_main_with_block_limit(
                reader,
                asset.record.stored_size,
                asset.record.logical_size,
                remaining.min(ROMFS_ASSET_MAX_BLOCKS),
                "65,536 aggregate Zstandard blocks",
            )
            .map_err(|error| match error {
                NupMetadataError::MainVerificationLimit(limit) if limit.contains("window") => {
                    NupMetadataError::RomFsAssetLimit("64 MiB decoder window")
                }
                NupMetadataError::MainVerificationLimit(_) => {
                    NupMetadataError::RomFsAssetLimit("65,536 aggregate Zstandard blocks")
                }
                other => NupMetadataError::RomFsAssetFrame(io::Error::other(other)),
            })?;
            blocks = blocks
                .checked_add(streamed.blocks)
                .filter(|&total| total <= ROMFS_ASSETS_MAX_BLOCKS)
                .ok_or(NupMetadataError::RomFsAssetLimit(
                    "65,536 aggregate Zstandard blocks",
                ))?;
            compressed_asset_count += 1;
            if streamed.logical_size != asset.record.logical_size {
                return Err(NupMetadataError::RomFsAssetSizeMismatch);
            }
            streamed.sha256
        };
        if digest != asset.record.sha256 {
            return Err(NupMetadataError::RomFsAssetDigestMismatch);
        }
    }

    Ok(NupRomFsAssetsVerification {
        asset_count: u32::try_from(assets.len())
            .map_err(|_| NupMetadataError::RomFsAssetLimit("64 requested paths"))?,
        compressed_asset_count,
        stored_bytes,
        logical_bytes,
    })
}
