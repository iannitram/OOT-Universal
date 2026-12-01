//! Read-only NUP v1 title and update preflight.
//!
//! The fixed metadata layout and range checks follow ProjectReLink's
//! nx2/nup.py at 16cba0845075868d211c63674156fa37401d852e (GPL-3.0-or-later).

use crate::{SUPPORTED_BUILD_ID, SUPPORTED_PROGRAM_ID, SUPPORTED_VERSION};
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::{self, BufReader, Read, Seek, SeekFrom};

mod compressed;

const HEADER_BYTES: usize = 0x80;
const TOC_HEADER_BYTES: usize = 0x30;
const TITLE_BYTES: usize = 0x40;
const DIRECTORY_BYTES: u64 = 24;
const FILE_BYTES: u64 = 80;
const CHILD_BYTES: u64 = 4;
const MAX_TITLE_COUNT: u32 = 4096;
const MAX_TOC_BYTES: u64 = 64 * 1024 * 1024;
const NSO_HEADER_BYTES: usize = 96;
const NSO_BUILD_ID_OFFSET: usize = 0x40;
// ProjectReLink's pinned make_game.py ROMFS_TABLE, selected in nx2/nup.py
// through resource_names(path, title) at 16cba0845075868d211c63674156fa37401d852e.
const ROMFS_TABLE_NAME: &[u8] = b"ResourceSizeTable.Product.111.Nin_Ounce_NVN2.rsizetable.zs";

/// One exact program and update match in the checked NUP table of contents.
///
/// This reports metadata only. A supported copy also needs the actual module
/// build ID, tree and asset validation before anything is installed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NupUpdate {
    pub program_id: u64,
    pub version: u32,
    pub title_index: u32,
    pub root_directory: u32,
    pub exefs_directory: u32,
    pub romfs_directory: u32,
}

/// The supported program/update tuple and build prefix verified from ExeFS `main`.
///
/// Copy acceptance also requires whole-record and asset validation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NupMainIdentity {
    pub update: NupUpdate,
    pub build_id: [u8; 4],
}

/// Full, streaming verification result for the selected ExeFS `main` record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NupMainVerification {
    pub identity: NupMainIdentity,
    pub logical_size: u64,
    pub sha256: [u8; 32],
}

/// Metadata-only result for the required selected-RomFS resource size table.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NupResourceTableMetadata {
    pub update: NupUpdate,
    pub logical_size: u64,
    pub stored_size: u64,
    pub codec: u8,
}

/// Full integrity result for the selected RomFS resource-size table record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NupResourceTableVerification {
    pub update: NupUpdate,
    pub logical_size: u64,
    pub stored_size: u64,
    pub sha256: [u8; 32],
    pub inner_logical_size: u64,
}

/// Maximum stored bytes accepted by full selected-main verification (1 GiB).
pub const MAIN_VERIFY_MAX_STORED_BYTES: u64 = 1024 * 1024 * 1024;
/// Maximum decoded bytes accepted by full selected-main verification (1 GiB).
pub const MAIN_VERIFY_MAX_LOGICAL_BYTES: u64 = 1024 * 1024 * 1024;
/// Maximum Zstandard decoder window for full selected-main verification (64 MiB).
pub const MAIN_VERIFY_MAX_WINDOW_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum Zstandard blocks processed by full selected-main verification.
pub const MAIN_VERIFY_MAX_BLOCKS: usize = 65_536;
/// Streaming working buffer used by full selected-main verification (64 KiB).
pub const MAIN_VERIFY_BUFFER_BYTES: usize = 64 * 1024;
/// Maximum logical record bytes accepted by resource-table verification.
pub const RESOURCE_TABLE_VERIFY_MAX_LOGICAL_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum stored bytes accepted while validating the table record.
pub const RESOURCE_TABLE_VERIFY_MAX_STORED_BYTES: u64 = 64 * 1024 * 1024;
#[derive(Debug)]
pub enum NupMetadataError {
    Io(io::Error),
    Invalid(&'static str),
    TocTooLarge,
    DigestMismatch,
    MissingUpdate,
    DuplicateUpdate,
    MissingMain,
    DuplicateMain,
    UnsupportedCodec { codec: u8 },
    UnsupportedResourceTableCodec { codec: u8 },
    CompressedMain(io::Error),
    CompressedPrefixLimit(&'static str),
    MainVerificationLimit(&'static str),
    ShortCompressedMainHeader,
    MainDigestMismatch,
    MainTrailingData,
    MainLogicalSizeMismatch,
    ZstdChecksumMismatch,
    ResourceTableLimit(&'static str),
    ResourceTableSizeMismatch,
    ResourceTableDigestMismatch,
    ResourceTableOuterTrailingData,
    ResourceTableInnerTrailingData,
    ResourceTableFrame(io::Error),
    MissingResourceTable,
    DuplicateResourceTable,
    InvalidNsoMagic([u8; 4]),
    UnsupportedBuildId([u8; 4]),
}

impl fmt::Display for NupMetadataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "could not read NUP metadata: {error}"),
            Self::Invalid(reason) => write!(f, "invalid NUP metadata: {reason}"),
            Self::TocTooLarge => write!(f, "NUP metadata exceeds the {MAX_TOC_BYTES}-byte TOC limit"),
            Self::DigestMismatch => f.write_str("NUP TOC SHA-256 mismatch"),
            Self::MissingUpdate => write!(
                f,
                "NUP has no matching program {SUPPORTED_PROGRAM_ID:016X} update v{SUPPORTED_VERSION}"
            ),
            Self::DuplicateUpdate => f.write_str("NUP has more than one supported update record"),
            Self::MissingMain => f.write_str("selected ExeFS has no direct main file"),
            Self::DuplicateMain => f.write_str("selected ExeFS has more than one direct main file"),
            Self::UnsupportedCodec { codec } => {
                write!(f, "selected ExeFS main uses unsupported NUP codec {codec}")
            }
            Self::UnsupportedResourceTableCodec { codec } => {
                write!(f, "required resource table uses unsupported NUP codec {codec}")
            }
            Self::CompressedMain(error) => write!(f, "cannot read compressed ExeFS main: {error}"),
            Self::CompressedPrefixLimit(limit) => write!(f, "compressed ExeFS main header exceeds the {limit} limit"),
            Self::MainVerificationLimit(limit) => write!(f, "ExeFS main verification exceeds the {limit} limit"),
            Self::ShortCompressedMainHeader => f.write_str("compressed ExeFS main has fewer than 96 decoded header bytes"),
            Self::MainDigestMismatch => f.write_str("ExeFS main SHA-256 does not match its NUP file record"),
            Self::MainTrailingData => f.write_str("selected ExeFS main frame has trailing bytes"),
            Self::MainLogicalSizeMismatch => f.write_str("decoded ExeFS main size does not match its NUP file record"),
            Self::ZstdChecksumMismatch => f.write_str("Zstandard main frame checksum mismatch"),
            Self::ResourceTableLimit(limit) => write!(f, "RomFS resource table exceeds the {limit} limit"),
            Self::ResourceTableSizeMismatch => f.write_str("RomFS resource table logical size does not match its NUP file record"),
            Self::ResourceTableDigestMismatch => f.write_str("RomFS resource table SHA-256 does not match its NUP file record"),
            Self::ResourceTableOuterTrailingData => f.write_str("RomFS resource table outer frame does not consume the selected stored extent"),
            Self::ResourceTableInnerTrailingData => f.write_str("RomFS resource table has trailing data after its inner frame"),
            Self::ResourceTableFrame(error) => write!(f, "cannot verify RomFS resource table: {error}"),
            Self::MissingResourceTable => f.write_str("selected RomFS has no required resource size table"),
            Self::DuplicateResourceTable => f.write_str("selected RomFS has ambiguous required resource size table metadata"),
            Self::InvalidNsoMagic(found) => write!(
                f,
                "selected ExeFS main has invalid NSO magic {:02x}{:02x}{:02x}{:02x}",
                found[0], found[1], found[2], found[3]
            ),
            Self::UnsupportedBuildId(found) => write!(
                f,
                "unsupported NSO build ID prefix {:02x}{:02x}{:02x}{:02x}; expected {:02x}{:02x}{:02x}{:02x}",
                found[0], found[1], found[2], found[3], SUPPORTED_BUILD_ID[0], SUPPORTED_BUILD_ID[1],
                SUPPORTED_BUILD_ID[2], SUPPORTED_BUILD_ID[3]
            ),
        }
    }
}

/// Checks metadata and physical bounds for the required versioned RomFS table.
/// The table payload is never read or decoded.
pub fn inspect_nup_resource_table<R: Read + Seek>(
    reader: &mut R,
) -> Result<NupResourceTableMetadata, NupMetadataError> {
    let snapshot = read_checked_toc_snapshot(reader)?;
    let toc = &snapshot.toc;
    let layout = &snapshot.layout;
    let update = selected_update(toc, layout)?;
    let record = resolve_resource_table(toc, layout, update)?;
    validate_resource_table_extent(&record, snapshot.blob_offset, snapshot.physical_size)?;
    Ok(NupResourceTableMetadata {
        update,
        logical_size: record.logical_size,
        stored_size: record.stored_size,
        codec: record.codec,
    })
}

/// Verifies the selected RomFS table record and its nested `.zs` payload.
///
/// Reads one stable NUP. The verifier streams the selected stored extent,
/// checks the logical length and recorded SHA-256, and verifies the optional
/// checksum of a Zstandard-stored record. The record must contain one complete
/// standard Zstandard frame that decodes without a supplied dictionary, with
/// no trailing bytes and matching content size and checksum when declared.
/// The decoded table bytes are discarded. Table schema and entries, other
/// assets, and full copy acceptance require separate checks.
pub fn verify_nup_resource_table<R: Read + Seek>(
    reader: &mut R,
) -> Result<NupResourceTableVerification, NupMetadataError> {
    let snapshot = read_checked_toc_snapshot(reader)?;
    let update = selected_update(&snapshot.toc, &snapshot.layout)?;
    let record = resolve_resource_table(&snapshot.toc, &snapshot.layout, update)?;
    validate_resource_table_extent(&record, snapshot.blob_offset, snapshot.physical_size)?;
    if record.stored_size > RESOURCE_TABLE_VERIFY_MAX_STORED_BYTES {
        return Err(NupMetadataError::ResourceTableLimit("64 MiB stored record"));
    }
    if record.logical_size > RESOURCE_TABLE_VERIFY_MAX_LOGICAL_BYTES {
        return Err(NupMetadataError::ResourceTableLimit(
            "64 MiB logical record",
        ));
    }
    reader.seek(SeekFrom::Start(record.offset))?;
    let mut extent = reader.take(record.stored_size);
    let (logical_size, digest, inner_logical_size) = if record.codec == 0 {
        compressed::verify_resource_table_inner(&mut extent)?
    } else {
        let mut outer = compressed::TableFrame::new(
            &mut extent,
            "outer",
            record.logical_size,
            Some(record.logical_size),
        )
        .map_err(NupMetadataError::ResourceTableFrame)?;
        compressed::verify_resource_table_inner(&mut outer)?
    };
    if extent.limit() != 0 {
        return Err(NupMetadataError::ResourceTableOuterTrailingData);
    }
    if logical_size != record.logical_size {
        return Err(NupMetadataError::ResourceTableSizeMismatch);
    }
    if digest != record.sha256 {
        return Err(NupMetadataError::ResourceTableDigestMismatch);
    }
    Ok(NupResourceTableVerification {
        update,
        logical_size: record.logical_size,
        stored_size: record.stored_size,
        sha256: digest,
        inner_logical_size,
    })
}

impl std::error::Error for NupMetadataError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) | Self::CompressedMain(error) | Self::ResourceTableFrame(error) => {
                Some(error)
            }
            _ => None,
        }
    }
}

impl From<io::Error> for NupMetadataError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Checks the fixed NUP header, TOC table spans and digest in a bounded pass.
///
/// The reader must point to one stable package. This function starts at offset
/// zero, seeks to determine physical length and reads only the header and TOC.
pub fn inspect_nup_update<R: Read + Seek>(reader: &mut R) -> Result<NupUpdate, NupMetadataError> {
    let (header, _, _, toc_size, _) = read_nup_header(reader)?;

    let mut toc = BufReader::new(reader.take(toc_size));
    let mut toc_header = [0; TOC_HEADER_BYTES];
    toc.read_exact(&mut toc_header)?;
    let layout = parse_toc_layout(&toc_header, toc_size)?;

    let mut hash = Sha256::new();
    hash.update(toc_header);
    let mut found = None;
    let mut duplicate = false;
    let mut title = [0; TITLE_BYTES];
    for title_index in 0..layout.title_count {
        toc.read_exact(&mut title)?;
        hash.update(title);
        let program_id = u64_at(&title, 0);
        let version = u32_at(&title, 0x14);
        if program_id == SUPPORTED_PROGRAM_ID && version == SUPPORTED_VERSION {
            duplicate |= found
                .replace(parse_update_title(&title, title_index))
                .is_some();
        }
    }

    let mut remaining = layout.tail_bytes;
    let mut chunk = [0; 8192];
    while remaining > 0 {
        let count = remaining.min(chunk.len() as u64) as usize;
        toc.read_exact(&mut chunk[..count])?;
        hash.update(&chunk[..count]);
        remaining -= count as u64;
    }
    if hash.finalize()[..] != header[0x18..0x38] {
        return Err(NupMetadataError::DigestMismatch);
    }
    if duplicate {
        return Err(NupMetadataError::DuplicateUpdate);
    }

    let update = found.ok_or(NupMetadataError::MissingUpdate)?;
    if [
        update.root_directory,
        update.exefs_directory,
        update.romfs_directory,
    ]
    .iter()
    .any(|&index| u64::from(index) >= layout.directory_count)
    {
        return Err(NupMetadataError::Invalid(
            "supported update is missing a valid root, ExeFS or RomFS directory",
        ));
    }
    Ok(update)
}

/// Verifies the exact supported update and ExeFS `main` NSO build prefix.
///
/// This higher-level check reads one TOC snapshot, bounded to 64 MiB, verifies
/// its SHA-256 before parsing any table, then resolves the selected title's
/// reachable ExeFS and unique direct `main` file from that snapshot. It reads
/// only the first 96 bytes of a raw record or decodes the first 96 bytes of one
/// Zstandard frame under input, window and block limits. This checks the NSO
/// identity prefix. Whole-record hashes, checksums and assets require separate
/// validation.
pub fn inspect_nup_main_identity<R: Read + Seek>(
    reader: &mut R,
) -> Result<NupMainIdentity, NupMetadataError> {
    let selection = read_main_selection(reader)?;
    validate_main_extent(
        &selection.main,
        selection.blob_offset,
        selection.physical_size,
    )?;

    let mut nso_header = [0; NSO_HEADER_BYTES];
    reader.seek(SeekFrom::Start(selection.main.offset))?;
    if selection.main.codec == 0 {
        reader.read_exact(&mut nso_header)?;
    } else {
        compressed::read_header(
            reader,
            selection.main.stored_size,
            selection.main.logical_size,
            &mut nso_header,
        )?;
    }
    verify_nso_identity(selection.update, nso_header)
}

/// Streams and verifies every logical byte of the selected ExeFS `main`.
///
/// Uses one digest-verified TOC snapshot and compares the decoded main SHA-256
/// with its NUP file record. It never retains or emits the full record. Stored
/// and logical data are each limited to 1 GiB; Zstandard uses a 64 MiB maximum
/// window and at most 65,536 blocks, with a 64 KiB application buffer. Optional
/// frame checksums are compared after draining complete output. One frame only
/// is accepted, with no trailing bytes.
pub fn verify_nup_main_record<R: Read + Seek>(
    reader: &mut R,
) -> Result<NupMainVerification, NupMetadataError> {
    let selection = read_main_selection(reader)?;
    validate_verification_limits(&selection.main)?;
    validate_main_extent(
        &selection.main,
        selection.blob_offset,
        selection.physical_size,
    )?;
    reader.seek(SeekFrom::Start(selection.main.offset))?;

    let streamed = if selection.main.codec == 0 {
        stream_raw_main(reader, &selection.main)?
    } else {
        compressed::verify_main(
            reader,
            selection.main.stored_size,
            selection.main.logical_size,
        )?
    };
    if streamed.logical_size != selection.main.logical_size {
        return Err(NupMetadataError::MainLogicalSizeMismatch);
    }
    if streamed.sha256 != selection.main.sha256 {
        return Err(NupMetadataError::MainDigestMismatch);
    }
    let identity = verify_nso_identity(selection.update, streamed.header)?;
    Ok(NupMainVerification {
        identity,
        logical_size: streamed.logical_size,
        sha256: streamed.sha256,
    })
}

struct MainSelection {
    update: NupUpdate,
    main: MainRecord,
    physical_size: u64,
    blob_offset: u64,
}

fn read_main_selection<R: Read + Seek>(reader: &mut R) -> Result<MainSelection, NupMetadataError> {
    let snapshot = read_checked_toc_snapshot(reader)?;
    let toc = snapshot.toc;
    let layout = snapshot.layout;
    let physical_size = snapshot.physical_size;
    let blob_offset = snapshot.blob_offset;

    let update = selected_update(&toc, &layout)?;
    let main = resolve_direct_main(&toc, &layout, update)?;
    Ok(MainSelection {
        update,
        main,
        physical_size,
        blob_offset,
    })
}

struct CheckedTocSnapshot {
    toc: Vec<u8>,
    layout: TocLayout,
    physical_size: u64,
    blob_offset: u64,
}

fn read_checked_toc_snapshot<R: Read + Seek>(
    reader: &mut R,
) -> Result<CheckedTocSnapshot, NupMetadataError> {
    let (package_header, physical_size, toc_offset, toc_size, blob_offset) =
        read_nup_header(reader)?;
    let toc_len = usize::try_from(toc_size)
        .map_err(|_| NupMetadataError::Invalid("TOC size does not fit memory address space"))?;
    let mut toc = vec![0; toc_len];
    reader.seek(SeekFrom::Start(toc_offset))?;
    reader.read_exact(&mut toc)?;
    if Sha256::digest(&toc)[..] != package_header[0x18..0x38] {
        return Err(NupMetadataError::DigestMismatch);
    }
    let toc_header: &[u8; TOC_HEADER_BYTES] = toc[..TOC_HEADER_BYTES]
        .try_into()
        .expect("fixed TOC header length");
    let layout = parse_toc_layout(toc_header, toc_size)?;
    Ok(CheckedTocSnapshot {
        toc,
        layout,
        physical_size,
        blob_offset,
    })
}

fn verify_nso_identity(
    update: NupUpdate,
    nso_header: [u8; NSO_HEADER_BYTES],
) -> Result<NupMainIdentity, NupMetadataError> {
    let magic: [u8; 4] = nso_header[..4].try_into().expect("fixed NSO magic length");
    if &magic != b"NSO0" {
        return Err(NupMetadataError::InvalidNsoMagic(magic));
    }
    let build_id: [u8; 4] = nso_header[NSO_BUILD_ID_OFFSET..NSO_BUILD_ID_OFFSET + 4]
        .try_into()
        .expect("fixed NSO build ID prefix length");
    if build_id != SUPPORTED_BUILD_ID {
        return Err(NupMetadataError::UnsupportedBuildId(build_id));
    }
    Ok(NupMainIdentity { update, build_id })
}

pub(super) struct StreamedMain {
    pub header: [u8; NSO_HEADER_BYTES],
    pub logical_size: u64,
    pub sha256: [u8; 32],
}

fn validate_verification_limits(record: &MainRecord) -> Result<(), NupMetadataError> {
    if record.stored_size > MAIN_VERIFY_MAX_STORED_BYTES {
        return Err(NupMetadataError::MainVerificationLimit(
            "1 GiB stored input",
        ));
    }
    if record.logical_size > MAIN_VERIFY_MAX_LOGICAL_BYTES {
        return Err(NupMetadataError::MainVerificationLimit(
            "1 GiB decoded output",
        ));
    }
    Ok(())
}

fn stream_raw_main<R: Read>(
    reader: &mut R,
    record: &MainRecord,
) -> Result<StreamedMain, NupMetadataError> {
    let mut source = reader.take(record.stored_size);
    let mut hasher = Sha256::new();
    let mut header = [0; NSO_HEADER_BYTES];
    let mut buffer = [0; MAIN_VERIFY_BUFFER_BYTES];
    let mut logical_size = 0u64;
    loop {
        let remaining = record.logical_size.saturating_sub(logical_size);
        let request = usize::try_from(remaining.saturating_add(1))
            .unwrap_or(usize::MAX)
            .min(buffer.len());
        let count = source.read(&mut buffer[..request])?;
        if count == 0 {
            break;
        }
        let new_size = logical_size + count as u64;
        if new_size > record.logical_size {
            return Err(NupMetadataError::MainLogicalSizeMismatch);
        }
        copy_prefix(&mut header, logical_size, &buffer[..count]);
        hasher.update(&buffer[..count]);
        logical_size = new_size;
    }
    if logical_size != record.logical_size {
        return Err(NupMetadataError::MainLogicalSizeMismatch);
    }
    Ok(StreamedMain {
        header,
        logical_size,
        sha256: hasher.finalize().into(),
    })
}

fn copy_prefix(header: &mut [u8; NSO_HEADER_BYTES], offset: u64, bytes: &[u8]) {
    let offset = offset as usize;
    if offset < header.len() {
        let count = bytes.len().min(header.len() - offset);
        header[offset..offset + count].copy_from_slice(&bytes[..count]);
    }
}

#[derive(Clone, Copy)]
struct MainRecord {
    offset: u64,
    logical_size: u64,
    stored_size: u64,
    codec: u8,
    flags: u8,
    reserved: [u8; 14],
    sha256: [u8; 32],
}

fn selected_update(toc: &[u8], layout: &TocLayout) -> Result<NupUpdate, NupMetadataError> {
    let title_count = usize::try_from(layout.title_count)
        .map_err(|_| NupMetadataError::Invalid("title count does not fit memory address space"))?;
    let mut found = None;
    for title_index in 0..title_count {
        let offset = TOC_HEADER_BYTES + title_index * TITLE_BYTES;
        let title = &toc[offset..offset + TITLE_BYTES];
        let program_id = u64_at(title, 0);
        let version = u32_at(title, 0x14);
        if program_id == SUPPORTED_PROGRAM_ID && version == SUPPORTED_VERSION {
            if found.is_some() {
                return Err(NupMetadataError::DuplicateUpdate);
            }
            found = Some(parse_update_title(title, title_index as u32));
        }
    }
    let update = found.ok_or(NupMetadataError::MissingUpdate)?;
    if [
        update.root_directory,
        update.exefs_directory,
        update.romfs_directory,
    ]
    .iter()
    .any(|&index| u64::from(index) >= layout.directory_count)
    {
        return Err(NupMetadataError::Invalid(
            "supported update is missing a valid root, ExeFS or RomFS directory",
        ));
    }
    Ok(update)
}

fn resolve_direct_main(
    toc: &[u8],
    layout: &TocLayout,
    update: NupUpdate,
) -> Result<MainRecord, NupMetadataError> {
    let title_count = u64::from(layout.title_count);
    let dirs_start = TOC_HEADER_BYTES as u64 + title_count * TITLE_BYTES as u64;
    let files_start = dirs_start + layout.directory_count * DIRECTORY_BYTES;
    let children_start = files_start + layout.file_count * FILE_BYTES;
    let tree = validate_reachable_tree(toc, layout, update)?;
    let child_count = tree.child_count;
    let names = tree.names;
    let dir_count = layout.directory_count;
    let file_count = layout.file_count;
    if !tree.reached[update.exefs_directory as usize] {
        return Err(NupMetadataError::Invalid(
            "selected ExeFS is not reachable from the title root",
        ));
    }

    let (first_child, child_end) = directory_child_range(
        toc,
        dirs_start,
        u64::from(update.exefs_directory),
        child_count,
        names.len(),
    )?;

    let mut main = None;
    for child_index in first_child..child_end {
        let at = usize::try_from(children_start + child_index * CHILD_BYTES)
            .map_err(|_| NupMetadataError::Invalid("child offset does not fit address space"))?;
        let child = u64::from(u32_at(toc, at));
        if child >= dir_count && child < dir_count + file_count {
            let file_index = child - dir_count;
            let file_offset = usize::try_from(files_start + file_index * FILE_BYTES)
                .map_err(|_| NupMetadataError::Invalid("file offset does not fit address space"))?;
            let file = &toc[file_offset..file_offset + FILE_BYTES as usize];
            let name_offset = u32_at(file, 0);
            let name_len = u32_at(file, 4);
            check_name_range(name_offset, name_len, names.len())?;
            let start = name_offset as usize;
            let end = start + name_len as usize;
            if &names[start..end] == b"main" {
                if main.is_some() {
                    return Err(NupMetadataError::DuplicateMain);
                }
                main = Some(MainRecord {
                    logical_size: u64_at(file, 8),
                    offset: u64_at(file, 16),
                    stored_size: u64_at(file, 24),
                    codec: file[64],
                    flags: file[65],
                    reserved: file[66..80]
                        .try_into()
                        .expect("fixed NUP file reserved field"),
                    sha256: file[32..64]
                        .try_into()
                        .expect("fixed NUP file SHA-256 field"),
                });
            }
        }
    }
    main.ok_or(NupMetadataError::MissingMain)
}

struct ReachableTree<'a> {
    dirs_start: u64,
    files_start: u64,
    children_start: u64,
    child_count: u64,
    names: &'a [u8],
    reached: Vec<bool>,
}

fn validate_reachable_tree<'a>(
    toc: &'a [u8],
    layout: &TocLayout,
    update: NupUpdate,
) -> Result<ReachableTree<'a>, NupMetadataError> {
    if update.exefs_directory == update.romfs_directory {
        return Err(NupMetadataError::Invalid(
            "selected ExeFS and RomFS refer to the same directory",
        ));
    }
    let titles_end = TOC_HEADER_BYTES as u64 + u64::from(layout.title_count) * TITLE_BYTES as u64;
    let dirs_start = titles_end;
    let files_start = dirs_start + layout.directory_count * DIRECTORY_BYTES;
    let children_start = files_start + layout.file_count * FILE_BYTES;
    let child_count = (layout.names_offset - children_start) / CHILD_BYTES;
    let names_start = usize::try_from(layout.names_offset)
        .map_err(|_| NupMetadataError::Invalid("name table offset does not fit address space"))?;
    let names_end = usize::try_from(layout.names_offset + layout.names_bytes)
        .map_err(|_| NupMetadataError::Invalid("name table end does not fit address space"))?;
    let names = &toc[names_start..names_end];
    let dir_count = layout.directory_count;
    let file_count = layout.file_count;
    let mut active = vec![
        false;
        usize::try_from(dir_count).map_err(|_| {
            NupMetadataError::Invalid("directory count does not fit memory address space")
        })?
    ];
    let mut reached = vec![false; active.len()];
    let child_count_usize = usize::try_from(child_count)
        .map_err(|_| NupMetadataError::Invalid("child table does not fit address space"))?;
    let mut visited_child_rows = vec![false; child_count_usize];
    let root = update.root_directory as usize;
    let (root_start, root_end) =
        directory_child_range(toc, dirs_start, root as u64, child_count, names.len())?;
    active[root] = true;
    let mut stack = vec![(root, root_start, root_end)];
    while let Some((directory, cursor, end)) = stack.last_mut() {
        if *cursor == *end {
            let finished = *directory;
            stack.pop();
            active[finished] = false;
            reached[finished] = true;
            continue;
        }
        let child_index = *cursor;
        *cursor += 1;
        let child_row = usize::try_from(child_index)
            .map_err(|_| NupMetadataError::Invalid("child index does not fit address space"))?;
        if visited_child_rows[child_row] {
            return Err(NupMetadataError::Invalid("directory child ranges overlap"));
        }
        visited_child_rows[child_row] = true;
        let at = usize::try_from(children_start + child_index * CHILD_BYTES)
            .map_err(|_| NupMetadataError::Invalid("child offset does not fit address space"))?;
        let child = u64::from(u32_at(toc, at));
        if child >= dir_count + file_count {
            return Err(NupMetadataError::Invalid(
                "child index is outside directory and file tables",
            ));
        }
        if child < dir_count {
            let index = child as usize;
            if active[index] {
                return Err(NupMetadataError::Invalid(
                    "directory cycle in selected title",
                ));
            }
            if reached[index] {
                return Err(NupMetadataError::Invalid(
                    "directory has more than one reference in the selected title",
                ));
            }
            let (first, child_end) =
                directory_child_range(toc, dirs_start, child, child_count, names.len())?;
            active[index] = true;
            stack.push((index, first, child_end));
        }
    }
    Ok(ReachableTree {
        dirs_start,
        files_start,
        children_start,
        child_count,
        names,
        reached,
    })
}

#[derive(Clone, Copy)]
struct ResourceTableRecord {
    logical_size: u64,
    offset: u64,
    stored_size: u64,
    sha256: [u8; 32],
    codec: u8,
    flags: u8,
    reserved: [u8; 14],
}

fn resolve_resource_table(
    toc: &[u8],
    layout: &TocLayout,
    update: NupUpdate,
) -> Result<ResourceTableRecord, NupMetadataError> {
    let tree = validate_reachable_tree(toc, layout, update)?;
    if !tree.reached[update.romfs_directory as usize] {
        return Err(NupMetadataError::Invalid(
            "selected RomFS is not reachable from the title root",
        ));
    }
    let system = unique_directory_named(toc, layout, &tree, update.romfs_directory, b"System")?;
    let resource = unique_directory_named(toc, layout, &tree, system, b"Resource")?;
    let (first, end) = directory_child_range(
        toc,
        tree.dirs_start,
        u64::from(resource),
        tree.child_count,
        tree.names.len(),
    )?;
    let mut found = None;
    for child_index in first..end {
        let child_at = usize::try_from(tree.children_start + child_index * CHILD_BYTES)
            .map_err(|_| NupMetadataError::Invalid("child offset does not fit address space"))?;
        let child = u64::from(u32_at(toc, child_at));
        if child < layout.directory_count {
            let dir_at =
                usize::try_from(tree.dirs_start + child * DIRECTORY_BYTES).map_err(|_| {
                    NupMetadataError::Invalid("directory offset does not fit address space")
                })?;
            let dir = &toc[dir_at..dir_at + DIRECTORY_BYTES as usize];
            let offset = u32_at(dir, 0);
            let len = u32_at(dir, 4);
            check_name_range(offset, len, tree.names.len())?;
            let start = offset as usize;
            let finish = start + len as usize;
            if &tree.names[start..finish] == ROMFS_TABLE_NAME {
                return Err(NupMetadataError::DuplicateResourceTable);
            }
            continue;
        }
        if child >= layout.directory_count + layout.file_count {
            continue;
        }
        let file_index = child - layout.directory_count;
        let file_at = usize::try_from(tree.files_start + file_index * FILE_BYTES)
            .map_err(|_| NupMetadataError::Invalid("file offset does not fit address space"))?;
        let file = &toc[file_at..file_at + FILE_BYTES as usize];
        let name_offset = u32_at(file, 0);
        let name_len = u32_at(file, 4);
        check_name_range(name_offset, name_len, tree.names.len())?;
        let name_start = name_offset as usize;
        let name_end = name_start + name_len as usize;
        if &tree.names[name_start..name_end] == ROMFS_TABLE_NAME {
            if found.is_some() {
                return Err(NupMetadataError::DuplicateResourceTable);
            }
            found = Some(ResourceTableRecord {
                logical_size: u64_at(file, 8),
                offset: u64_at(file, 16),
                stored_size: u64_at(file, 24),
                sha256: file[32..64].try_into().expect("fixed NUP digest field"),
                codec: file[64],
                flags: file[65],
                reserved: file[66..80].try_into().expect("fixed NUP reserved field"),
            });
        }
    }
    found.ok_or(NupMetadataError::MissingResourceTable)
}

fn unique_directory_named(
    toc: &[u8],
    layout: &TocLayout,
    tree: &ReachableTree<'_>,
    parent: u32,
    wanted: &[u8],
) -> Result<u32, NupMetadataError> {
    let (first, end) = directory_child_range(
        toc,
        tree.dirs_start,
        u64::from(parent),
        tree.child_count,
        tree.names.len(),
    )?;
    let mut found = None;
    for child_index in first..end {
        let child_at = usize::try_from(tree.children_start + child_index * CHILD_BYTES)
            .map_err(|_| NupMetadataError::Invalid("child offset does not fit address space"))?;
        let child = u64::from(u32_at(toc, child_at));
        if child >= layout.directory_count {
            let file_index = child - layout.directory_count;
            let file_at = usize::try_from(tree.files_start + file_index * FILE_BYTES)
                .map_err(|_| NupMetadataError::Invalid("file offset does not fit address space"))?;
            let file = &toc[file_at..file_at + FILE_BYTES as usize];
            let offset = u32_at(file, 0);
            let len = u32_at(file, 4);
            check_name_range(offset, len, tree.names.len())?;
            let start = offset as usize;
            let finish = start + len as usize;
            if &tree.names[start..finish] == wanted {
                return Err(NupMetadataError::Invalid(
                    "selected RomFS path is ambiguous",
                ));
            }
            continue;
        }
        let dir_at = usize::try_from(tree.dirs_start + child * DIRECTORY_BYTES).map_err(|_| {
            NupMetadataError::Invalid("directory offset does not fit address space")
        })?;
        let dir = &toc[dir_at..dir_at + DIRECTORY_BYTES as usize];
        let offset = u32_at(dir, 0);
        let len = u32_at(dir, 4);
        check_name_range(offset, len, tree.names.len())?;
        let start = offset as usize;
        let finish = start + len as usize;
        if &tree.names[start..finish] == wanted {
            if found.is_some() {
                return Err(NupMetadataError::Invalid(
                    "selected RomFS path is ambiguous",
                ));
            }
            found = Some(child as u32);
        }
    }
    found.ok_or(NupMetadataError::MissingResourceTable)
}

fn validate_resource_table_extent(
    record: &ResourceTableRecord,
    blob_offset: u64,
    physical_size: u64,
) -> Result<(), NupMetadataError> {
    if record.codec > 1 {
        return Err(NupMetadataError::UnsupportedResourceTableCodec {
            codec: record.codec,
        });
    }
    if record.flags != 0 || record.reserved.iter().any(|&byte| byte != 0) {
        return Err(NupMetadataError::Invalid(
            "resource table record has unsupported flags or reserved bytes",
        ));
    }
    if record.logical_size == 0
        || record.stored_size == 0
        || (record.codec == 0 && record.logical_size != record.stored_size)
        || record.offset < blob_offset
        || !record.offset.is_multiple_of(16)
        || record.offset > physical_size
        || record.stored_size > physical_size - record.offset
    {
        return Err(NupMetadataError::Invalid(
            "resource table extent has invalid sizes, alignment or physical bounds",
        ));
    }
    Ok(())
}

fn check_name_range(offset: u32, len: u32, names_len: usize) -> Result<(), NupMetadataError> {
    let end = (offset as usize)
        .checked_add(len as usize)
        .ok_or(NupMetadataError::Invalid("name range overflows"))?;
    if end > names_len {
        return Err(NupMetadataError::Invalid(
            "directory or file name is outside the string table",
        ));
    }
    Ok(())
}

fn directory_child_range(
    toc: &[u8],
    dirs_start: u64,
    directory: u64,
    child_count: u64,
    names_len: usize,
) -> Result<(u64, u64), NupMetadataError> {
    let dir_offset = usize::try_from(dirs_start + directory * DIRECTORY_BYTES)
        .map_err(|_| NupMetadataError::Invalid("directory offset does not fit address space"))?;
    let dir = &toc[dir_offset..dir_offset + DIRECTORY_BYTES as usize];
    check_name_range(u32_at(dir, 0), u32_at(dir, 4), names_len)?;
    let first_child = u64::from(u32_at(dir, 8));
    let child_len = u64::from(u32_at(dir, 12));
    let end = first_child
        .checked_add(child_len)
        .filter(|&end| end <= child_count)
        .ok_or(NupMetadataError::Invalid(
            "directory child range is outside the TOC table",
        ))?;
    Ok((first_child, end))
}

fn parse_update_title(title: &[u8], title_index: u32) -> NupUpdate {
    NupUpdate {
        program_id: u64_at(title, 0),
        version: u32_at(title, 0x14),
        title_index,
        root_directory: u32_at(title, 0x08),
        exefs_directory: u32_at(title, 0x0c),
        romfs_directory: u32_at(title, 0x10),
    }
}

fn read_nup_header<R: Read + Seek>(
    reader: &mut R,
) -> Result<([u8; HEADER_BYTES], u64, u64, u64, u64), NupMetadataError> {
    let file_size = reader.seek(SeekFrom::End(0))?;
    reader.seek(SeekFrom::Start(0))?;
    let mut header = [0; HEADER_BYTES];
    reader.read_exact(&mut header)?;
    if &header[..4] != b"NUP\x01" {
        return Err(NupMetadataError::Invalid("expected a NUP v1 header"));
    }
    let toc_offset = u64_at(&header, 0x08);
    let toc_size = u64_at(&header, 0x10);
    let blob_offset = u64_at(&header, 0x38);
    let toc_end = toc_offset.checked_add(toc_size);
    if u64_at(&header, 0x40) != file_size
        || toc_offset != HEADER_BYTES as u64
        || toc_size < TOC_HEADER_BYTES as u64
        || !toc_end.is_some_and(|end| end <= blob_offset)
        || blob_offset > file_size
        || !blob_offset.is_multiple_of(16)
    {
        return Err(NupMetadataError::Invalid(
            "inconsistent file, TOC or payload bounds",
        ));
    }
    if toc_size > MAX_TOC_BYTES {
        return Err(NupMetadataError::TocTooLarge);
    }
    Ok((header, file_size, toc_offset, toc_size, blob_offset))
}

fn validate_main_extent(
    record: &MainRecord,
    blob_offset: u64,
    physical_size: u64,
) -> Result<(), NupMetadataError> {
    if record.codec > 1 {
        return Err(NupMetadataError::UnsupportedCodec {
            codec: record.codec,
        });
    }
    if record.flags != 0 || record.reserved.iter().any(|&byte| byte != 0) {
        return Err(NupMetadataError::Invalid(
            "main record has unsupported flags or reserved bytes",
        ));
    }
    if record.logical_size < NSO_HEADER_BYTES as u64
        || record.stored_size == 0
        || (record.codec == 0 && record.stored_size != record.logical_size)
        || record.offset < blob_offset
        || !record.offset.is_multiple_of(16)
        || record.offset > physical_size
        || record.stored_size > physical_size - record.offset
    {
        return Err(NupMetadataError::Invalid(
            "main extent has invalid logical size, stored size or physical bounds",
        ));
    }
    Ok(())
}

struct TocLayout {
    title_count: u32,
    directory_count: u64,
    file_count: u64,
    names_offset: u64,
    names_bytes: u64,
    tail_bytes: u64,
}

fn parse_toc_layout(
    header: &[u8; TOC_HEADER_BYTES],
    toc_size: u64,
) -> Result<TocLayout, NupMetadataError> {
    if &header[..4] != b"TOC\x01" {
        return Err(NupMetadataError::Invalid("expected a TOC v1 header"));
    }
    let title_count = u32_at(header, 0x04);
    if !(1..=MAX_TITLE_COUNT).contains(&title_count) {
        return Err(NupMetadataError::Invalid(
            "title count is outside preflight limits",
        ));
    }
    let directory_count = u64_at(header, 0x08);
    let file_count = u64_at(header, 0x10);
    let names_offset = u64_at(header, 0x18);
    let names_bytes = u64_at(header, 0x20);
    let titles_end = TOC_HEADER_BYTES as u64 + u64::from(title_count) * TITLE_BYTES as u64;
    let tables_end = directory_count
        .checked_mul(DIRECTORY_BYTES)
        .and_then(|bytes| titles_end.checked_add(bytes))
        .and_then(|end| end.checked_add(file_count.checked_mul(FILE_BYTES)?))
        .ok_or(NupMetadataError::Invalid("TOC table counts overflow"))?;
    if !names_offset
        .checked_sub(tables_end)
        .is_some_and(|bytes| bytes.is_multiple_of(CHILD_BYTES))
        || !names_offset
            .checked_add(names_bytes)
            .is_some_and(|end| end <= toc_size)
    {
        return Err(NupMetadataError::Invalid(
            "TOC table spans are inconsistent",
        ));
    }
    Ok(TocLayout {
        title_count,
        directory_count,
        file_count,
        names_offset,
        names_bytes,
        tail_bytes: toc_size - titles_end,
    })
}

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(
        bytes[offset..offset + 4]
            .try_into()
            .expect("fixed metadata field"),
    )
}

fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(
        bytes[offset..offset + 8]
            .try_into()
            .expect("fixed metadata field"),
    )
}
