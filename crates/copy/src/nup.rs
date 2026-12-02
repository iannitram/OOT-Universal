//! Read-only NUP v1 title and update preflight.
//!
//! The fixed metadata layout and range checks follow ProjectReLink's
//! nx2/nup.py at 16cba0845075868d211c63674156fa37401d852e (GPL-3.0-or-later).

use crate::{SUPPORTED_PROGRAM_ID, SUPPORTED_VERSION};
use sha2::{Digest, Sha256};
use std::fmt;
use std::io::{self, BufReader, Read, Seek, SeekFrom};

const HEADER_BYTES: usize = 0x80;
const TOC_HEADER_BYTES: usize = 0x30;
const TITLE_BYTES: usize = 0x40;
const DIRECTORY_BYTES: u64 = 24;
const FILE_BYTES: u64 = 80;
const CHILD_BYTES: u64 = 4;
const MAX_TITLE_COUNT: u32 = 4096;
const MAX_TOC_BYTES: u64 = 64 * 1024 * 1024;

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

#[derive(Debug)]
pub enum NupMetadataError {
    Io(io::Error),
    Invalid(&'static str),
    TocTooLarge,
    DigestMismatch,
    MissingUpdate,
    DuplicateUpdate,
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
        }
    }
}

impl std::error::Error for NupMetadataError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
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
                .replace(NupUpdate {
                    program_id,
                    version,
                    title_index,
                    root_directory: u32_at(&title, 0x08),
                    exefs_directory: u32_at(&title, 0x0c),
                    romfs_directory: u32_at(&title, 0x10),
                })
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

struct TocLayout {
    title_count: u32,
    directory_count: u64,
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
