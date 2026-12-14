//! Read-only NUP v1 title and update preflight.
//!
//! The fixed metadata layout and range checks follow ProjectReLink's
//! nx2/nup.py at 16cba0845075868d211c63674156fa37401d852e (GPL-3.0-or-later).

use crate::{SUPPORTED_BUILD_ID, SUPPORTED_PROGRAM_ID, SUPPORTED_VERSION};
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicBool, Ordering};

mod accept;
mod compressed;
mod npdm;
mod resource_table;
mod romfs_all;
mod romfs_assets;

#[cfg(unix)]
pub(crate) use accept::nofollow_flag;
pub use accept::{
    accept_nup, accept_nup_file, accept_nup_file_with_options, accept_nup_stable,
    accept_nup_stable_with_options, accept_nup_with_options, AcceptedArea, AcceptedCopy,
    AcceptedRecord, FileSource, SourceFingerprint, StableSource,
};
pub(crate) use accept::{
    blame_change, identity as file_identity, is_reparse_point, open_read_only, AcceptedSourceRecord,
};
pub(crate) use compressed::{stream_zstd_to_writer, StreamWriteError};
pub use npdm::{verify_nup_npdm, NPDM_VERIFY_MAX_LOGICAL_BYTES};
pub(crate) use romfs_all::validate_portable_segment;

pub use resource_table::{
    crc32_ieee, verify_resource_table_contents, ResourceTableContentsSummary,
    RESOURCE_TABLE_CONTENT_MAX_BYTES, RESOURCE_TABLE_FORMAT_VERSION, RESOURCE_TABLE_HEADER_BYTES,
    RESOURCE_TABLE_MAX_ENTRIES, RESOURCE_TABLE_MAX_ENTRY_BODY_BYTES, RESOURCE_TABLE_MAX_PATH_BYTES,
};
pub use romfs_all::{
    verify_nup_romfs_all, NupRomFsAllVerification, RomFsByteBudget, RomFsVerifyProgress,
    ROMFS_ALL_DEFAULT_MAX_LOGICAL_BYTES, ROMFS_ALL_DEFAULT_MAX_STORED_BYTES,
    ROMFS_ALL_MAX_BLOCKS_PER_RECORD, ROMFS_ALL_MAX_DEPTH, ROMFS_ALL_MAX_FILES,
    ROMFS_ALL_MAX_PATH_BYTES, ROMFS_ALL_MAX_RECORD_LOGICAL_BYTES,
    ROMFS_ALL_MAX_RECORD_STORED_BYTES, ROMFS_ALL_MAX_WINDOW_BYTES,
};
pub use romfs_assets::{
    verify_nup_romfs_assets, NupRomFsAssetsVerification, ROMFS_ASSETS_MAX_AGGREGATE_LOGICAL_BYTES,
    ROMFS_ASSETS_MAX_AGGREGATE_STORED_BYTES, ROMFS_ASSETS_MAX_BLOCKS, ROMFS_ASSETS_MAX_COUNT,
    ROMFS_ASSETS_MAX_LOGICAL_BYTES, ROMFS_ASSETS_MAX_PATH_BYTES, ROMFS_ASSETS_MAX_STORED_BYTES,
    ROMFS_ASSETS_MAX_TOTAL_PATH_BYTES, ROMFS_ASSETS_MAX_WINDOW_BYTES, ROMFS_ASSET_MAX_BLOCKS,
    ROMFS_ASSET_MAX_WINDOW_BYTES,
};

const HEADER_BYTES: usize = 0x80;
const TOC_HEADER_BYTES: usize = 0x30;
const TITLE_BYTES: usize = 0x40;
const TITLE_PATCH_ID_OFFSET: u64 = 0x800;
const DIRECTORY_BYTES: u64 = 24;
const FILE_BYTES: u64 = 80;
const CHILD_BYTES: u64 = 4;
const MAX_TITLE_COUNT: u32 = 4096;
const MAX_TOC_BYTES: u64 = 64 * 1024 * 1024;
const NSO_HEADER_BYTES: usize = 96;
pub(super) const NPDM_META_HEADER_BYTES: usize = 0x80;
const NSO_BUILD_ID_OFFSET: usize = 0x40;
// ProjectReLink's pinned make_game.py ROMFS_TABLE, selected in nx2/nup.py
// through resource_names(path, title) at 16cba0845075868d211c63674156fa37401d852e.
const ROMFS_TABLE_NAME: &[u8] = b"ResourceSizeTable.Product.111.Nin_Ounce_NVN2.rsizetable.zs";

/// One exact supported application/update match in the checked NUP table.
///
/// `program_id` is always the canonical application ID. The NUP may identify
/// its title row by that ID or by the exact patch title ID associated with it.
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

/// Bounded census of the selected ExeFS module set. Bodies and NPDM contents
/// are intentionally not retained or interpreted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NupExeFsModuleCensus {
    pub identity: NupMainIdentity,
    pub module_count: u32,
    pub compressed_module_count: u32,
    pub npdm_present: bool,
}

/// Bounded whole-body integrity summary for selected ExeFS NSO records.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NupExeFsVerification {
    pub identity: NupMainIdentity,
    pub module_count: u32,
    pub compressed_module_count: u32,
    pub stored_bytes: u64,
    pub logical_bytes: u64,
    pub npdm_present: bool,
    pub npdm_validated: bool,
}

/// Full integrity and public META/ACI0 structure check for selected `main.npdm`.
/// This is a focused verifier; it does not authenticate ACID signatures.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NupNpdmVerification {
    pub identity: NupMainIdentity,
    pub logical_size: u64,
    pub stored_size: u64,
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

/// Full integrity and decoded-content verification result for the selected
/// RomFS resource-size table record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NupResourceTableContentsVerification {
    pub update: NupUpdate,
    pub logical_size: u64,
    pub stored_size: u64,
    pub sha256: [u8; 32],
    pub inner_logical_size: u64,
    pub contents: ResourceTableContentsSummary,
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
/// Maximum direct ExeFS entries inspected by the module census.
pub const EXEFS_MODULE_MAX_COUNT: usize = 256;
/// Maximum stored input admitted to all compressed prefix reads.
pub const EXEFS_PREFIX_MAX_STORED_BYTES: u64 = 64 * 1024 * 1024;
/// Per-module stored bytes admitted by complete ExeFS verification.
pub const EXEFS_VERIFY_MAX_STORED_BYTES: u64 = MAIN_VERIFY_MAX_STORED_BYTES;
/// Per-module logical bytes admitted by complete ExeFS verification.
pub const EXEFS_VERIFY_MAX_LOGICAL_BYTES: u64 = MAIN_VERIFY_MAX_LOGICAL_BYTES;
/// Aggregate stored bytes admitted by complete ExeFS verification.
pub const EXEFS_VERIFY_MAX_AGGREGATE_STORED_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Aggregate logical bytes admitted by complete ExeFS verification.
pub const EXEFS_VERIFY_MAX_AGGREGATE_LOGICAL_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Aggregate Zstandard block work admitted by complete ExeFS verification.
pub const EXEFS_VERIFY_MAX_BLOCKS: usize = 131_072;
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
    CompressedPrefix(io::Error),
    CompressedPrefixLimit(&'static str),
    MainVerificationLimit(&'static str),
    ShortCompressedPrefix,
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
    ResourceTableInvalidHeader(&'static str),
    UnsupportedResourceTableVersion { version: u32 },
    ResourceTableContentLimit(&'static str),
    ResourceTableInvalidEntry(&'static str),
    ResourceTableInvalidPath,
    ResourceTableDuplicateEntry,
    MissingRequiredResourceAsset,
    MissingResourceTable,
    DuplicateResourceTable,
    InvalidNsoMagic([u8; 4]),
    InvalidExeFsModuleMagic([u8; 4]),
    UnsupportedBuildId([u8; 4]),
    ExeFsModuleLimit,
    ExeFsInvalidName,
    ExeFsDuplicateName,
    ExeFsUnsafeRecord,
    ExeFsPrefixLimit,
    RomFsAssetLimit(&'static str),
    RomFsAssetInvalidPath,
    RomFsAssetDuplicateRequest,
    RomFsAssetPathCollision,
    RomFsAssetMissing,
    RomFsAssetAmbiguous,
    RomFsAssetUnsafeRecord,
    RomFsAssetSizeMismatch,
    RomFsAssetDigestMismatch,
    RomFsAssetFrame(io::Error),
    RomFsAllLimit(&'static str),
    RomFsAllInvalidPath,
    RomFsAllPathCollision,
    RomFsAllUnsafeRecord,
    RomFsAllSizeMismatch,
    RomFsAllDigestMismatch,
    RomFsAllFrame(io::Error),
    Cancelled,
    MissingNpdm,
    DuplicateNpdm,
    NpdmLimit(&'static str),
    NpdmDigestMismatch,
    NpdmInvalid(&'static str),
    SourceNotRegular,
    SourceChanged,
}

impl NupMetadataError {
    /// Maps any NUP metadata/verification error to a plain user-facing refusal reason.
    pub fn refusal_reason(&self) -> oot_contracts::setup_progress::CopyRefusalReason {
        use oot_contracts::setup_progress::CopyRefusalReason;
        match self {
            Self::SourceNotRegular | Self::SourceChanged => CopyRefusalReason::FileChanged,
            Self::Invalid("expected a NUP v1 header") => CopyRefusalReason::WrongGame,
            Self::MissingUpdate | Self::DuplicateUpdate => CopyRefusalReason::WrongUpdate,
            Self::UnsupportedResourceTableVersion { .. }
            | Self::InvalidNsoMagic(_)
            | Self::InvalidExeFsModuleMagic(_)
            | Self::UnsupportedBuildId(_) => CopyRefusalReason::WrongBuild,
            Self::MissingMain
            | Self::MissingRequiredResourceAsset
            | Self::MissingResourceTable
            | Self::RomFsAssetMissing
            | Self::Cancelled
            | Self::MissingNpdm => CopyRefusalReason::Incomplete,
            Self::Io(_)
            | Self::Invalid(_)
            | Self::TocTooLarge
            | Self::DigestMismatch
            | Self::DuplicateMain
            | Self::UnsupportedCodec { .. }
            | Self::UnsupportedResourceTableCodec { .. }
            | Self::CompressedMain(_)
            | Self::CompressedPrefix(_)
            | Self::CompressedPrefixLimit(_)
            | Self::MainVerificationLimit(_)
            | Self::ShortCompressedPrefix
            | Self::ShortCompressedMainHeader
            | Self::MainDigestMismatch
            | Self::MainTrailingData
            | Self::MainLogicalSizeMismatch
            | Self::ZstdChecksumMismatch
            | Self::ResourceTableLimit(_)
            | Self::ResourceTableSizeMismatch
            | Self::ResourceTableDigestMismatch
            | Self::ResourceTableOuterTrailingData
            | Self::ResourceTableInnerTrailingData
            | Self::ResourceTableFrame(_)
            | Self::ResourceTableInvalidHeader(_)
            | Self::ResourceTableContentLimit(_)
            | Self::ResourceTableInvalidEntry(_)
            | Self::ResourceTableInvalidPath
            | Self::ResourceTableDuplicateEntry
            | Self::DuplicateResourceTable
            | Self::ExeFsModuleLimit
            | Self::ExeFsInvalidName
            | Self::ExeFsDuplicateName
            | Self::ExeFsUnsafeRecord
            | Self::ExeFsPrefixLimit
            | Self::RomFsAssetLimit(_)
            | Self::RomFsAssetInvalidPath
            | Self::RomFsAssetDuplicateRequest
            | Self::RomFsAssetPathCollision
            | Self::RomFsAssetAmbiguous
            | Self::RomFsAssetUnsafeRecord
            | Self::RomFsAssetSizeMismatch
            | Self::RomFsAssetDigestMismatch
            | Self::RomFsAssetFrame(_)
            | Self::RomFsAllLimit(_)
            | Self::RomFsAllInvalidPath
            | Self::RomFsAllPathCollision
            | Self::RomFsAllUnsafeRecord
            | Self::RomFsAllSizeMismatch
            | Self::RomFsAllDigestMismatch
            | Self::RomFsAllFrame(_)
            | Self::DuplicateNpdm
            | Self::NpdmLimit(_)
            | Self::NpdmDigestMismatch
            | Self::NpdmInvalid(_) => CopyRefusalReason::Damaged,
        }
    }
}

impl From<&NupMetadataError> for oot_contracts::setup_progress::CopyRefusalReason {
    // Delegate error classification to `NupMetadataError::refusal_reason`.
    fn from(error: &NupMetadataError) -> Self {
        error.refusal_reason()
    }
}

impl fmt::Display for NupMetadataError {
    // Format a human-readable diagnostic explaining why NUP inspection or verification failed.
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
            Self::CompressedPrefix(error) => write!(f, "cannot read compressed ExeFS prefix: {error}"),
            Self::CompressedPrefixLimit(limit) => write!(f, "compressed ExeFS prefix exceeds the {limit} limit"),
            Self::MainVerificationLimit(limit) => write!(f, "ExeFS main verification exceeds the {limit} limit"),
            Self::ShortCompressedPrefix => f.write_str("compressed ExeFS module has fewer than the required decoded prefix bytes"),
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
            Self::ResourceTableInvalidHeader(reason) => write!(f, "invalid RomFS resource table header: {reason}"),
            Self::UnsupportedResourceTableVersion { version } => {
                write!(f, "unsupported RomFS resource table version {version}")
            }
            Self::ResourceTableContentLimit(limit) => {
                write!(f, "RomFS resource table contents exceed the {limit} limit")
            }
            Self::ResourceTableInvalidEntry(reason) => write!(f, "invalid RomFS resource table entry: {reason}"),
            Self::ResourceTableInvalidPath => f.write_str("RomFS resource table contains an unsafe entry path"),
            Self::ResourceTableDuplicateEntry => f.write_str("RomFS resource table contains duplicate entries"),
            Self::MissingRequiredResourceAsset => f.write_str("RomFS resource table is missing a required asset"),
            Self::MissingResourceTable => f.write_str("selected RomFS has no required resource size table"),
            Self::DuplicateResourceTable => f.write_str("selected RomFS has ambiguous required resource size table metadata"),
            Self::InvalidNsoMagic(found) => write!(
                f,
                "selected ExeFS main has invalid NSO magic {:02x}{:02x}{:02x}{:02x}",
                found[0], found[1], found[2], found[3]
            ),
            Self::InvalidExeFsModuleMagic(found) => write!(
                f,
                "selected ExeFS module has invalid NSO magic {:02x}{:02x}{:02x}{:02x}",
                found[0], found[1], found[2], found[3]
            ),
            Self::UnsupportedBuildId(found) => write!(
                f,
                "unsupported NSO build ID prefix {:02x}{:02x}{:02x}{:02x}; expected {:02x}{:02x}{:02x}{:02x}",
                found[0], found[1], found[2], found[3], SUPPORTED_BUILD_ID[0], SUPPORTED_BUILD_ID[1],
                SUPPORTED_BUILD_ID[2], SUPPORTED_BUILD_ID[3]
            ),
            Self::ExeFsModuleLimit => write!(f, "selected ExeFS has too many direct entries"),
            Self::ExeFsInvalidName => write!(f, "selected ExeFS has an unsafe entry name"),
            Self::ExeFsDuplicateName => write!(f, "selected ExeFS has duplicate entry names"),
            Self::ExeFsUnsafeRecord => write!(f, "selected ExeFS has an invalid module record"),
            Self::ExeFsPrefixLimit => write!(f, "selected ExeFS prefix work exceeds the limit"),
            Self::RomFsAssetLimit(limit) => write!(f, "requested RomFS assets exceed the {limit} limit"),
            Self::RomFsAssetInvalidPath => f.write_str("requested RomFS asset path is not a portable relative path"),
            Self::RomFsAssetDuplicateRequest => f.write_str("requested RomFS asset paths contain a duplicate"),
            Self::RomFsAssetPathCollision => f.write_str("requested RomFS asset paths collide on a portable filesystem"),
            Self::RomFsAssetMissing => f.write_str("requested RomFS asset is missing from the selected title"),
            Self::RomFsAssetAmbiguous => f.write_str("requested RomFS asset path is ambiguous in the selected title"),
            Self::RomFsAssetUnsafeRecord => f.write_str("requested RomFS asset record has invalid metadata or extent"),
            Self::RomFsAssetSizeMismatch => f.write_str("requested RomFS asset size does not match its NUP record"),
            Self::RomFsAssetDigestMismatch => f.write_str("requested RomFS asset SHA-256 does not match its NUP record"),
            Self::RomFsAssetFrame(error) => write!(f, "cannot verify requested RomFS asset frame: {error}"),
            Self::RomFsAllLimit(limit) => write!(f, "selected RomFS exceeds the {limit} limit"),
            Self::RomFsAllInvalidPath => f.write_str("selected RomFS contains an unsafe or non-portable path"),
            Self::RomFsAllPathCollision => f.write_str("selected RomFS contains paths that collide on a portable filesystem"),
            Self::RomFsAllUnsafeRecord => f.write_str("selected RomFS contains an invalid or overlapping file record"),
            Self::RomFsAllSizeMismatch => f.write_str("selected RomFS file size does not match its NUP record"),
            Self::RomFsAllDigestMismatch => f.write_str("selected RomFS file SHA-256 does not match its NUP record"),
            Self::RomFsAllFrame(error) => write!(f, "cannot verify selected RomFS file frame: {error}"),
            Self::Cancelled => f.write_str("verification cancelled"),
            Self::MissingNpdm => f.write_str("selected ExeFS has no direct main.npdm file"),
            Self::DuplicateNpdm => f.write_str("selected ExeFS has ambiguous main.npdm metadata"),
            Self::NpdmLimit(limit) => write!(f, "selected ExeFS main.npdm exceeds the {limit} limit"),
            Self::NpdmDigestMismatch => f.write_str("selected ExeFS main.npdm SHA-256 does not match its NUP file record"),
            Self::NpdmInvalid(reason) => write!(f, "invalid selected ExeFS main.npdm: {reason}"),
            Self::SourceNotRegular => f.write_str("copy source is not a regular file (links and special files are refused)"),
            Self::SourceChanged => f.write_str("copy source changed while it was being verified"),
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
    let (update, record, digest, inner_logical_size) =
        verify_selected_resource_table_with(reader, |source| {
            compressed::verify_resource_table_inner(source)
        })?;
    Ok(NupResourceTableVerification {
        update,
        logical_size: record.logical_size,
        stored_size: record.stored_size,
        sha256: digest,
        inner_logical_size,
    })
}

/// Verifies the selected RomFS table record, its nested `.zs` payload, and
/// its decompressed `RESTBL` contents, bounds, path safety, uniqueness, and
/// required-asset presence.
pub fn verify_nup_resource_table_contents<R: Read + Seek>(
    reader: &mut R,
    required_assets: &[&str],
) -> Result<NupResourceTableContentsVerification, NupMetadataError> {
    let required = resource_table::prepare_required_assets(required_assets)?;
    let (update, record, digest, contents) =
        verify_selected_resource_table_with(reader, |source| {
            compressed::verify_resource_table_inner_contents(source, required)
        })?;
    Ok(NupResourceTableContentsVerification {
        update,
        logical_size: record.logical_size,
        stored_size: record.stored_size,
        sha256: digest,
        inner_logical_size: contents.decoded_bytes,
        contents,
    })
}

// Read and verify the TOC snapshot once, select the supported update, and run
// `verify_inner` against the resolved `RESTBL` record.
fn verify_selected_resource_table_with<R: Read + Seek, T>(
    reader: &mut R,
    verify_inner: impl FnOnce(&mut dyn Read) -> Result<(u64, [u8; 32], T), NupMetadataError>,
) -> Result<(NupUpdate, ResourceTableRecord, [u8; 32], T), NupMetadataError> {
    let snapshot = read_checked_toc_snapshot(reader)?;
    let update = selected_update(&snapshot.toc, &snapshot.layout)?;
    let (record, digest, inner) =
        verify_resource_table_in_snapshot(reader, &snapshot, update, verify_inner)?;
    Ok((update, record, digest, inner))
}

/// Verifies the selected RomFS table against an already checked TOC snapshot.
fn verify_resource_table_in_snapshot<R: Read + Seek, T>(
    reader: &mut R,
    snapshot: &CheckedTocSnapshot,
    update: NupUpdate,
    verify_inner: impl FnOnce(&mut dyn Read) -> Result<(u64, [u8; 32], T), NupMetadataError>,
) -> Result<(ResourceTableRecord, [u8; 32], T), NupMetadataError> {
    // Enforce 64 MiB stored/logical caps before seeking to the `RESTBL` extent.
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
    // Stream either a raw inner `.zs` frame or an outer NUP-compressed frame
    // wrapping the inner `.zs` frame, then confirm full extent consumption and digest.
    reader.seek(SeekFrom::Start(record.offset))?;
    let mut extent = reader.take(record.stored_size);
    let (logical_size, digest, inner_result) = if record.codec == 0 {
        verify_inner(&mut extent)?
    } else {
        let mut outer = compressed::TableFrame::new(
            &mut extent,
            "outer",
            record.logical_size,
            Some(record.logical_size),
        )
        .map_err(NupMetadataError::ResourceTableFrame)?;
        verify_inner(&mut outer)?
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
    Ok((record, digest, inner_result))
}

impl std::error::Error for NupMetadataError {
    // Expose underlying I/O or codec errors when wrapped by metadata failure variants.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error)
            | Self::CompressedMain(error)
            | Self::CompressedPrefix(error)
            | Self::ResourceTableFrame(error)
            | Self::RomFsAssetFrame(error)
            | Self::RomFsAllFrame(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for NupMetadataError {
    // Wrap standard I/O errors in `NupMetadataError::Io`.
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Checks the fixed NUP header, TOC table spans and digest in a bounded pass.
///
/// The reader must point to one stable package. This function starts at offset
/// zero, seeks to determine physical length and reads only the header and TOC.
pub fn inspect_nup_update<R: Read + Seek>(reader: &mut R) -> Result<NupUpdate, NupMetadataError> {
    // 1. Validate the fixed NUP v1 header and stream the TOC header + title rows
    // through SHA-256 without buffering the full TOC in memory.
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
        let title_id = u64_at(&title, 0);
        let version = u32_at(&title, 0x14);
        if version == SUPPORTED_VERSION {
            if let Some(program_id) = canonical_supported_program_id(title_id) {
                duplicate |= found
                    .replace(parse_update_title(&title, title_index, program_id))
                    .is_some();
            }
        }
    }

    // 2. Hash the remaining TOC tables so the full TOC digest can be checked
    // against `header[0x18..0x38]` before trusting the selected update row.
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

/// Inspect the selected ExeFS module census and bounded NSO prefixes.
///
/// The TOC is checked once and the same reachable ExeFS selection used by the
/// main verifier is reused. Only direct regular records are considered; module
/// bodies, and optional `main.npdm` contents, are not read.
pub fn inspect_nup_exefs_modules<R: Read + Seek>(
    reader: &mut R,
) -> Result<NupExeFsModuleCensus, NupMetadataError> {
    // 1. Validate the TOC snapshot and collect direct ExeFS file records,
    // rejecting subdirectories, invalid names, and case-colliding duplicates.
    let snapshot = read_checked_toc_snapshot(reader)?;
    let update = selected_update(&snapshot.toc, &snapshot.layout)?;
    let tree = validate_reachable_tree(&snapshot.toc, &snapshot.layout, update)?;
    if !tree.reached[update.exefs_directory as usize] {
        return Err(NupMetadataError::Invalid(
            "selected ExeFS is not reachable from the title root",
        ));
    }
    let (first, end) = directory_child_range(
        &snapshot.toc,
        tree.dirs_start,
        u64::from(update.exefs_directory),
        tree.child_count,
        tree.names.len(),
    )?;
    let entry_total =
        usize::try_from(end - first).map_err(|_| NupMetadataError::ExeFsModuleLimit)?;
    if entry_total > EXEFS_MODULE_MAX_COUNT {
        return Err(NupMetadataError::ExeFsModuleLimit);
    }
    let mut names = Vec::new();
    let mut entries = Vec::new();
    let mut main = None;
    let mut npdm_present = false;
    for child_index in first..end {
        let child_at = usize::try_from(tree.children_start + child_index * CHILD_BYTES)
            .map_err(|_| NupMetadataError::Invalid("child offset does not fit address space"))?;
        let child = u64::from(u32_at(&snapshot.toc, child_at));
        if child < snapshot.layout.directory_count {
            return Err(NupMetadataError::ExeFsInvalidName);
        }
        if child >= snapshot.layout.directory_count + snapshot.layout.file_count {
            return Err(NupMetadataError::Invalid(
                "child index is outside directory and file tables",
            ));
        }
        let file_index = child - snapshot.layout.directory_count;
        let file_at = usize::try_from(tree.files_start + file_index * FILE_BYTES)
            .map_err(|_| NupMetadataError::Invalid("file offset does not fit address space"))?;
        let file = &snapshot.toc[file_at..file_at + FILE_BYTES as usize];
        let name_offset = u32_at(file, 0);
        let name_len = u32_at(file, 4);
        check_name_range(name_offset, name_len, tree.names.len())?;
        let name = &tree.names[name_offset as usize..(name_offset + name_len) as usize];
        validate_exefs_name(name)?;
        let folded: Vec<u8> = name.iter().map(u8::to_ascii_lowercase).collect();
        if names.iter().any(|known| known == &folded) {
            return Err(NupMetadataError::ExeFsDuplicateName);
        }
        names.push(folded);
        let record = MainRecord {
            logical_size: u64_at(file, 8),
            offset: u64_at(file, 16),
            stored_size: u64_at(file, 24),
            codec: file[64],
            flags: file[65],
            reserved: file[66..80].try_into().expect("fixed NUP reserved field"),
            sha256: file[32..64].try_into().expect("fixed NUP digest field"),
        };
        validate_module_extent(&record, snapshot.blob_offset, snapshot.physical_size)?;
        if name == b"main.npdm" {
            npdm_present = true;
        }
        entries.push((name.to_owned(), record));
    }
    // 2. Read only bounded leading prefixes (`96` bytes for `main`, `4` bytes for
    // other NSO modules) under the 64 MiB / 4,096-block prefix budget.
    let module_count = entries
        .iter()
        .filter(|(name, _)| name != b"main.npdm")
        .count();
    let mut compressed_count = 0u32;
    let mut stored_prefix_work = 0u64;
    let mut aggregate_blocks = 0usize;
    for (name, record) in entries {
        if name == b"main.npdm" {
            continue;
        }
        let prefix_len = if name == b"main" { NSO_HEADER_BYTES } else { 4 };
        if record.logical_size < prefix_len as u64 {
            return Err(NupMetadataError::ExeFsUnsafeRecord);
        }
        account_prefix_work(&mut stored_prefix_work, &record, prefix_len)?;
        if name == b"main" {
            let mut header = [0; NSO_HEADER_BYTES];
            reader.seek(SeekFrom::Start(record.offset))?;
            if record.codec == 0 {
                reader.take(record.stored_size).read_exact(&mut header)?;
            } else {
                let blocks = compressed::read_prefix(
                    &mut *reader,
                    record.stored_size,
                    record.logical_size,
                    &mut header,
                    4096usize.saturating_sub(aggregate_blocks),
                )?;
                aggregate_blocks = aggregate_blocks
                    .checked_add(blocks)
                    .filter(|&count| count <= 4096)
                    .ok_or(NupMetadataError::ExeFsPrefixLimit)?;
                compressed_count += 1;
            }
            main = Some(verify_nso_identity(update, header)?);
        } else {
            let mut magic = [0; 4];
            reader.seek(SeekFrom::Start(record.offset))?;
            if record.codec == 0 {
                reader.take(record.stored_size).read_exact(&mut magic)?;
            } else {
                let blocks = compressed::read_prefix(
                    &mut *reader,
                    record.stored_size,
                    record.logical_size,
                    &mut magic,
                    4096usize.saturating_sub(aggregate_blocks),
                )?;
                aggregate_blocks = aggregate_blocks
                    .checked_add(blocks)
                    .filter(|&count| count <= 4096)
                    .ok_or(NupMetadataError::ExeFsPrefixLimit)?;
                compressed_count += 1;
            }
            if &magic != b"NSO0" {
                return Err(NupMetadataError::InvalidExeFsModuleMagic(magic));
            }
        }
    }
    let identity = main.ok_or(NupMetadataError::MissingMain)?;
    Ok(NupExeFsModuleCensus {
        identity,
        module_count: module_count as u32,
        compressed_module_count: compressed_count,
        npdm_present,
    })
}

/// Streams every selected direct NSO body under per-record and aggregate work limits.
/// Byte budgets are checked from the TOC before any payload read. Zstandard block
/// work is bounded as blocks are requested, before each next block header is read.
/// A present `main.npdm` is verified in the same pass: its bytes and Zstandard
/// blocks count against the aggregate budgets, and its META/ACI0 structure is
/// checked as `verify_nup_npdm` does. An ExeFS without `main.npdm` is accepted
/// with `npdm_present` and `npdm_validated` both false.
/// Existing `Main*` integrity errors also describe a failing selected non-main
/// module; their names remain for compatibility with the main-only verifier.
pub fn verify_nup_exefs<R: Read + Seek>(
    reader: &mut R,
) -> Result<NupExeFsVerification, NupMetadataError> {
    let snapshot = read_checked_toc_snapshot(reader)?;
    let update = selected_update(&snapshot.toc, &snapshot.layout)?;
    verify_exefs_in_snapshot(reader, &snapshot, update).map(|(verification, _)| verification)
}

/// Verified ExeFS file names and records, modules first, then `main.npdm`.
type ExeFsRecords = Vec<(Vec<u8>, MainRecord)>;

/// Verifies the selected ExeFS against an already checked TOC snapshot and
/// also returns each verified record (modules first, then `main.npdm`).
fn verify_exefs_in_snapshot<R: Read + Seek>(
    reader: &mut R,
    snapshot: &CheckedTocSnapshot,
    update: NupUpdate,
) -> Result<(NupExeFsVerification, ExeFsRecords), NupMetadataError> {
    // 1. Verify the reachable directory tree and scan all direct ExeFS files,
    // enforcing valid portable names, case uniqueness, and non-overlapping extents.
    let tree = validate_reachable_tree(&snapshot.toc, &snapshot.layout, update)?;
    if !tree.reached[update.exefs_directory as usize] {
        return Err(NupMetadataError::Invalid(
            "selected ExeFS is not reachable from the title root",
        ));
    }
    let (first, end) = directory_child_range(
        &snapshot.toc,
        tree.dirs_start,
        u64::from(update.exefs_directory),
        tree.child_count,
        tree.names.len(),
    )?;
    let count = usize::try_from(end - first).map_err(|_| NupMetadataError::ExeFsModuleLimit)?;
    if count > EXEFS_MODULE_MAX_COUNT {
        return Err(NupMetadataError::ExeFsModuleLimit);
    }
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut modules = Vec::new();
    let mut extents = Vec::new();
    let mut npdm: Option<MainRecord> = None;
    for child_index in first..end {
        let child_at = usize::try_from(tree.children_start + child_index * CHILD_BYTES)
            .map_err(|_| NupMetadataError::ExeFsInvalidName)?;
        let child = u64::from(u32_at(&snapshot.toc, child_at));
        if child < snapshot.layout.directory_count
            || child >= snapshot.layout.directory_count + snapshot.layout.file_count
        {
            return Err(NupMetadataError::ExeFsInvalidName);
        }
        let file_index = child - snapshot.layout.directory_count;
        let file_at = usize::try_from(tree.files_start + file_index * FILE_BYTES)
            .map_err(|_| NupMetadataError::ExeFsInvalidName)?;
        let file = &snapshot.toc[file_at..file_at + FILE_BYTES as usize];
        let no = u32_at(file, 0);
        let nl = u32_at(file, 4);
        check_name_range(no, nl, tree.names.len())?;
        let name = &tree.names[no as usize..(no + nl) as usize];
        validate_exefs_name(name)?;
        let folded: Vec<u8> = name.iter().map(u8::to_ascii_lowercase).collect();
        if names.iter().any(|known| known == &folded) {
            return Err(NupMetadataError::ExeFsDuplicateName);
        }
        names.push(folded);
        let record = MainRecord {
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
        };
        validate_module_extent(&record, snapshot.blob_offset, snapshot.physical_size)?;
        let extent_end = record
            .offset
            .checked_add(record.stored_size)
            .ok_or(NupMetadataError::ExeFsUnsafeRecord)?;
        extents.push((record.offset, extent_end));
        if name == b"main.npdm" {
            npdm = Some(record);
            continue;
        }
        if record.stored_size > EXEFS_VERIFY_MAX_STORED_BYTES
            || record.logical_size > EXEFS_VERIFY_MAX_LOGICAL_BYTES
        {
            return Err(NupMetadataError::MainVerificationLimit(
                "1 GiB per ExeFS module",
            ));
        }
        modules.push((name.to_vec(), record));
    }
    // 2. Enforce aggregate stored/decoded byte limits before streaming any payloads.
    extents.sort_unstable_by_key(|extent| extent.0);
    if extents.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return Err(NupMetadataError::ExeFsUnsafeRecord);
    }
    if let Some(record) = &npdm {
        npdm::check_record_limits(record)?;
    }
    let mut stored = 0u64;
    let mut logical = 0u64;
    for record in modules.iter().map(|(_, record)| record).chain(npdm.iter()) {
        stored = stored
            .checked_add(record.stored_size)
            .filter(|&v| v <= EXEFS_VERIFY_MAX_AGGREGATE_STORED_BYTES)
            .ok_or(NupMetadataError::MainVerificationLimit(
                "2 GiB aggregate stored input",
            ))?;
        logical = logical
            .checked_add(record.logical_size)
            .filter(|&v| v <= EXEFS_VERIFY_MAX_AGGREGATE_LOGICAL_BYTES)
            .ok_or(NupMetadataError::MainVerificationLimit(
                "2 GiB aggregate decoded output",
            ))?;
    }
    // 3. Reorder `main` first so its NSO identity is verified alongside all other
    // modules, charging Zstandard blocks against the shared 131,072-block budget.
    let main_position = modules
        .iter()
        .position(|(name, _)| name == b"main")
        .ok_or(NupMetadataError::MissingMain)?;
    modules.swap(0, main_position);
    let main = modules[0].1;
    validate_verification_limits(&main)?;
    validate_main_extent(&main, snapshot.blob_offset, snapshot.physical_size)?;
    let mut identity = None;
    let mut compressed_count = 0u32;
    let mut blocks = 0usize;
    for (name, record) in modules.iter().map(|(name, record)| (name, *record)) {
        reader.seek(SeekFrom::Start(record.offset))?;
        let result = if record.codec == 0 {
            stream_raw_main(reader, &record)?
        } else {
            let remaining = EXEFS_VERIFY_MAX_BLOCKS.checked_sub(blocks).ok_or(
                NupMetadataError::MainVerificationLimit("131,072 aggregate Zstandard blocks"),
            )?;
            let result = compressed::verify_main_with_block_limit(
                &mut *reader,
                record.stored_size,
                record.logical_size,
                remaining,
                "131,072 aggregate Zstandard blocks",
            )?;
            blocks = blocks
                .checked_add(result.blocks)
                .filter(|&v| v <= EXEFS_VERIFY_MAX_BLOCKS)
                .ok_or(NupMetadataError::MainVerificationLimit(
                    "131,072 aggregate Zstandard blocks",
                ))?;
            if result.blocks > remaining {
                return Err(NupMetadataError::MainVerificationLimit(
                    "131,072 aggregate Zstandard blocks",
                ));
            }
            compressed_count += 1;
            result
        };
        if result.logical_size != record.logical_size {
            return Err(NupMetadataError::MainLogicalSizeMismatch);
        }
        if result.sha256 != record.sha256 {
            return Err(NupMetadataError::MainDigestMismatch);
        }
        if name == b"main" {
            identity = Some(verify_nso_identity(update, result.header)?);
        } else if &result.header[..4] != b"NSO0" {
            return Err(NupMetadataError::InvalidExeFsModuleMagic(
                result.header[..4].try_into().expect("NSO magic"),
            ));
        }
    }
    // 4. Stream and validate `main.npdm` (if present) using remaining block budget.
    if let Some(record) = &npdm {
        let remaining = EXEFS_VERIFY_MAX_BLOCKS.checked_sub(blocks).ok_or(
            NupMetadataError::MainVerificationLimit("131,072 aggregate Zstandard blocks"),
        )?;
        npdm::verify_record(
            reader,
            record,
            update.program_id,
            remaining,
            "131,072 aggregate Zstandard blocks",
        )?;
    }
    let verification = NupExeFsVerification {
        identity: identity.ok_or(NupMetadataError::MissingMain)?,
        module_count: modules_count_excluding_npdm(count, npdm.is_some())?,
        compressed_module_count: compressed_count,
        stored_bytes: stored,
        logical_bytes: logical,
        npdm_present: npdm.is_some(),
        npdm_validated: npdm.is_some(),
    };
    let mut records = modules;
    if let Some(record) = npdm {
        records.push((b"main.npdm".to_vec(), record));
    }
    Ok((verification, records))
}

// Convert total ExeFS child count to `u32` after subtracting an optional `main.npdm`.
fn modules_count_excluding_npdm(count: usize, npdm: bool) -> Result<u32, NupMetadataError> {
    u32::try_from(count - usize::from(npdm)).map_err(|_| NupMetadataError::ExeFsModuleLimit)
}

/// Return true if `stem` (lowercased) matches a Windows reserved DOS device name.
pub(super) fn is_windows_reserved_stem(stem: &[u8]) -> bool {
    matches!(
        stem,
        b"con"
            | b"prn"
            | b"aux"
            | b"nul"
            | b"com1"
            | b"com2"
            | b"com3"
            | b"com4"
            | b"com5"
            | b"com6"
            | b"com7"
            | b"com8"
            | b"com9"
            | b"lpt1"
            | b"lpt2"
            | b"lpt3"
            | b"lpt4"
            | b"lpt5"
            | b"lpt6"
            | b"lpt7"
            | b"lpt8"
            | b"lpt9"
    )
}

// Reject empty, oversized, non-ASCII-portable, traversal, `.part`, Windows-reserved,
// or non-lowercase `main`/`main.npdm` direct ExeFS entry names.
fn validate_exefs_name(name: &[u8]) -> Result<(), NupMetadataError> {
    let folded = name.to_ascii_lowercase();
    let basename = folded.split(|&byte| byte == b'.').next().unwrap_or(&folded);
    let reserved = is_windows_reserved_stem(basename);
    if name.is_empty()
        || name.len() > 255
        || name == b"."
        || name == b".."
        || name.ends_with(b".")
        || folded.ends_with(b".part")
        || name.contains(&b'/')
        || name.contains(&b'\\')
        || reserved
        || ((folded == b"main" || folded == b"main.npdm") && name != folded)
        || !name.iter().all(
            |byte| matches!(byte, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'),
        )
    {
        return Err(NupMetadataError::ExeFsInvalidName);
    }
    Ok(())
}

// Verify codec, flags, reserved bytes, non-empty sizes, 16-byte offset alignment,
// and physical bounds for an ExeFS module record.
fn validate_module_extent(
    record: &MainRecord,
    blob_offset: u64,
    physical_size: u64,
) -> Result<(), NupMetadataError> {
    if record.codec > 1
        || record.flags != 0
        || record.reserved.iter().any(|&byte| byte != 0)
        || record.logical_size == 0
        || record.stored_size == 0
        || (record.codec == 0 && record.logical_size != record.stored_size)
        || record.offset < blob_offset
        || !record.offset.is_multiple_of(16)
        || record.offset > physical_size
        || record.stored_size > physical_size - record.offset
    {
        return Err(NupMetadataError::ExeFsUnsafeRecord);
    }
    Ok(())
}

// Charge a module's prefix read against the 64 MiB aggregate prefix budget.
fn account_prefix_work(
    stored_work: &mut u64,
    record: &MainRecord,
    prefix_len: usize,
) -> Result<(), NupMetadataError> {
    let input_work = if record.codec == 1 {
        record.stored_size.min(compressed::MAX_PREFIX_INPUT_BYTES)
    } else {
        prefix_len as u64
    };
    *stored_work = stored_work
        .checked_add(input_work)
        .filter(|&size| size <= EXEFS_PREFIX_MAX_STORED_BYTES)
        .ok_or(NupMetadataError::ExeFsPrefixLimit)?;
    Ok(())
}

#[cfg(test)]
mod exefs_module_tests {
    use super::{account_prefix_work, MainRecord, NupMetadataError};

    fn record(codec: u8, stored_size: u64) -> MainRecord {
        MainRecord {
            logical_size: 1,
            offset: 0,
            stored_size,
            codec,
            flags: 0,
            reserved: [0; 14],
            sha256: [0; 32],
        }
    }

    #[test]
    fn bounds_aggregate_raw_and_compressed_prefix_input_work() {
        let mut raw_work = 0;
        account_prefix_work(&mut raw_work, &record(0, 1), 4).unwrap();
        assert_eq!(raw_work, 4);

        let mut work = 0;
        for _ in 0..4 {
            account_prefix_work(
                &mut work,
                &record(1, super::EXEFS_PREFIX_MAX_STORED_BYTES),
                4,
            )
            .unwrap();
        }
        assert_eq!(work, super::EXEFS_PREFIX_MAX_STORED_BYTES);
        assert!(matches!(
            account_prefix_work(&mut work, &record(0, 1), 4),
            Err(NupMetadataError::ExeFsPrefixLimit)
        ));
    }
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

// Read and SHA-256 verify the TOC, select the supported update, and locate its direct `main` record.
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

pub(crate) struct CheckedTocSnapshot {
    pub toc: Vec<u8>,
    pub toc_sha256: [u8; 32],
    layout: TocLayout,
    pub physical_size: u64,
    blob_offset: u64,
}

/// Read the NUP v1 header, load the TOC (up to 64 MiB), verify its SHA-256
/// digest against the header, and validate the TOC table layout spans.
pub(crate) fn read_checked_toc_snapshot<R: Read + Seek>(
    reader: &mut R,
) -> Result<CheckedTocSnapshot, NupMetadataError> {
    let (package_header, physical_size, toc_offset, toc_size, blob_offset) =
        read_nup_header(reader)?;
    let toc_len = usize::try_from(toc_size)
        .map_err(|_| NupMetadataError::Invalid("TOC size does not fit memory address space"))?;
    let mut toc = vec![0; toc_len];
    reader.seek(SeekFrom::Start(toc_offset))?;
    reader.read_exact(&mut toc)?;
    let toc_sha256: [u8; 32] = Sha256::digest(&toc).into();
    if toc_sha256[..] != package_header[0x18..0x38] {
        return Err(NupMetadataError::DigestMismatch);
    }
    let toc_header: &[u8; TOC_HEADER_BYTES] = toc[..TOC_HEADER_BYTES]
        .try_into()
        .expect("fixed TOC header length");
    let layout = parse_toc_layout(toc_header, toc_size)?;
    Ok(CheckedTocSnapshot {
        toc,
        toc_sha256,
        layout,
        physical_size,
        blob_offset,
    })
}

// Verify `NSO0` magic and the supported 4-byte build ID prefix from `nso_header`.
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
    pub blocks: usize,
}

// Enforce the 1 GiB stored and decoded size limits for `main`.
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

// Stream an uncompressed `main` record through SHA-256 while capturing its NSO header prefix.
fn stream_raw_main<R: Read>(
    reader: &mut R,
    record: &MainRecord,
) -> Result<StreamedMain, NupMetadataError> {
    let never = AtomicBool::new(false);
    match stream_raw_to_writer(
        reader,
        &mut io::sink(),
        record.stored_size,
        record.logical_size,
        &never,
        |_, _| {},
    ) {
        Ok(streamed) => Ok(streamed),
        Err(compressed::StreamWriteError::Metadata(error)) => Err(error),
        Err(compressed::StreamWriteError::Write(error)) => Err(NupMetadataError::Io(error)),
        Err(compressed::StreamWriteError::Cancelled) => Err(NupMetadataError::Cancelled),
    }
}

/// Stream an uncompressed NUP record to `writer` while computing SHA-256,
/// capturing the leading `NSO_HEADER_BYTES`, invoking `observe` per chunk, and
/// checking `cancelled` between 64 KiB reads.
pub(crate) fn stream_raw_to_writer<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    stored_size: u64,
    logical_size: u64,
    cancelled: &AtomicBool,
    mut observe: impl FnMut(u64, &[u8]),
) -> Result<StreamedMain, compressed::StreamWriteError> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(compressed::StreamWriteError::Cancelled);
    }
    if stored_size != logical_size {
        return Err(compressed::StreamWriteError::Metadata(
            NupMetadataError::MainLogicalSizeMismatch,
        ));
    }
    let mut source = reader.take(stored_size);
    let mut hasher = Sha256::new();
    let mut header = [0; NSO_HEADER_BYTES];
    let mut buffer = [0; MAIN_VERIFY_BUFFER_BYTES];
    let mut read_total = 0u64;
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err(compressed::StreamWriteError::Cancelled);
        }
        // Request one byte beyond `remaining` to detect trailing data past `logical_size`.
        let remaining = logical_size.saturating_sub(read_total);
        let request = usize::try_from(remaining.saturating_add(1))
            .unwrap_or(usize::MAX)
            .min(buffer.len());
        let count = source
            .read(&mut buffer[..request])
            .map_err(|e| compressed::StreamWriteError::Metadata(NupMetadataError::Io(e)))?;
        if count == 0 {
            break;
        }
        let new_size = read_total + count as u64;
        if new_size > logical_size {
            return Err(compressed::StreamWriteError::Metadata(
                NupMetadataError::MainLogicalSizeMismatch,
            ));
        }
        copy_prefix(&mut header, read_total, &buffer[..count]);
        observe(read_total, &buffer[..count]);
        hasher.update(&buffer[..count]);
        writer
            .write_all(&buffer[..count])
            .map_err(compressed::StreamWriteError::Write)?;
        read_total = new_size;
        if cancelled.load(Ordering::Relaxed) {
            return Err(compressed::StreamWriteError::Cancelled);
        }
    }
    if read_total != logical_size {
        return Err(compressed::StreamWriteError::Metadata(
            NupMetadataError::MainLogicalSizeMismatch,
        ));
    }
    Ok(StreamedMain {
        header,
        logical_size: read_total,
        sha256: hasher.finalize().into(),
        blocks: 0,
    })
}

// Copy any slice overlapping `[0, NSO_HEADER_BYTES)` into `header`.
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

// Select the unique supported title/update row from the checked TOC and verify
// that its root, ExeFS, and RomFS directory indices are in range.
fn selected_update(toc: &[u8], layout: &TocLayout) -> Result<NupUpdate, NupMetadataError> {
    let title_count = usize::try_from(layout.title_count)
        .map_err(|_| NupMetadataError::Invalid("title count does not fit memory address space"))?;
    let mut found = None;
    for title_index in 0..title_count {
        let offset = TOC_HEADER_BYTES + title_index * TITLE_BYTES;
        let title = &toc[offset..offset + TITLE_BYTES];
        let title_id = u64_at(title, 0);
        let version = u32_at(title, 0x14);
        if version == SUPPORTED_VERSION {
            if let Some(program_id) = canonical_supported_program_id(title_id) {
                if found.is_some() {
                    return Err(NupMetadataError::DuplicateUpdate);
                }
                found = Some(parse_update_title(title, title_index as u32, program_id));
            }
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

// Validate the reachable directory tree and locate the unique direct `main`
// file record inside `update.exefs_directory`.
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

// Iteratively traverse the selected title's directory graph from `root_directory`
// to prove it is a cycle-free tree with disjoint child ranges and in-bounds indices.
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

// Resolve `System/Resource/<ROMFS_TABLE_NAME>` under the selected title's
// reachable RomFS directory, rejecting missing or ambiguous entries.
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

// Find the single direct child directory named `wanted` under `parent`, rejecting
// collisions with files or duplicate directories of the same name.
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

// Verify codec, flags, reserved bytes, non-empty sizes, 16-byte alignment, and
// physical bounds for the `RESTBL` file record.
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

// Ensure `[offset, offset + len)` lies within the TOC string table without overflow.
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

// Decode a directory row's name bounds and `[first_child, end)` slice in the child table.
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

// Map either the base program ID or its patch title ID (`+ 0x800`) to `SUPPORTED_PROGRAM_ID`.
fn canonical_supported_program_id(title_id: u64) -> Option<u64> {
    if title_id == SUPPORTED_PROGRAM_ID || title_id == SUPPORTED_PROGRAM_ID + TITLE_PATCH_ID_OFFSET
    {
        Some(SUPPORTED_PROGRAM_ID)
    } else {
        None
    }
}

// Decode a 64-byte TOC title entry into `NupUpdate`.
fn parse_update_title(title: &[u8], title_index: u32, program_id: u64) -> NupUpdate {
    NupUpdate {
        program_id,
        version: u32_at(title, 0x14),
        title_index,
        root_directory: u32_at(title, 0x08),
        exefs_directory: u32_at(title, 0x0c),
        romfs_directory: u32_at(title, 0x10),
    }
}

// Seek to the start and end of `reader`, read the 128-byte NUP v1 header, and
// validate magic, physical file size, 16-byte blob alignment, and the 64 MiB TOC cap.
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

// Verify codec, flags, reserved bytes, minimum 96-byte NSO logical size,
// 16-byte alignment, and container bounds for the `main` record.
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

// Parse the 48-byte `TOC\x01` header and verify that title, directory, file,
// child, and string-table spans fit consistently inside `toc_size` without overflow.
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

// Decode a little-endian `u32` from `bytes[offset..offset + 4]`.
fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(
        bytes[offset..offset + 4]
            .try_into()
            .expect("fixed metadata field"),
    )
}

// Decode a little-endian `u64` from `bytes[offset..offset + 8]`.
fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(
        bytes[offset..offset + 8]
            .try_into()
            .expect("fixed metadata field"),
    )
}
