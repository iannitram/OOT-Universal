//! Bounded integrity and public structure checks for selected ExeFS `main.npdm`.

use super::{
    check_name_range, compressed, directory_child_range, read_checked_toc_snapshot,
    selected_update, u32_at, u64_at, validate_exefs_name, validate_main_extent,
    validate_module_extent, validate_reachable_tree, verify_nso_identity, MainRecord,
    NupMetadataError, NupNpdmVerification, CHILD_BYTES, EXEFS_MODULE_MAX_COUNT, FILE_BYTES,
    NPDM_META_HEADER_BYTES,
};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom};

/// Maximum decoded bytes accepted for selected `main.npdm` (64 MiB).
pub const NPDM_VERIFY_MAX_LOGICAL_BYTES: u64 = 64 * 1024 * 1024;
const NPDM_VERIFY_MAX_STORED_BYTES: u64 = 64 * 1024 * 1024;
const NPDM_VERIFY_MAX_BLOCKS: usize = 65_536;
const ACI0_HEADER_BYTES: u64 = 0x40;

/// Verify the selected `main` identity and one direct `main.npdm` record.
///
/// The NUP TOC is read and checked once. The selected title, its direct `main`
/// record and its direct `main.npdm` record all come from that one snapshot.
/// The first 96 bytes of `main` (a raw read or a bounded Zstandard decode) are
/// read to check the NSO magic and supported build ID. The complete `main.npdm`
/// raw or Zstandard record is then streamed through SHA-256 under stored,
/// logical, window and block limits. The META header and ACI0 fixed header are
/// checked using public format fields. No other ExeFS payload is read, and the
/// rest of `main` is not hashed. ACID signatures and authenticity are not checked.
pub fn verify_nup_npdm<R: Read + Seek>(
    reader: &mut R,
) -> Result<NupNpdmVerification, NupMetadataError> {
    // 1. Parse and validate the single TOC snapshot and ensure the selected ExeFS is reachable.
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
    let count = usize::try_from(end - first).map_err(|_| NupMetadataError::ExeFsModuleLimit)?;
    if count > EXEFS_MODULE_MAX_COUNT {
        return Err(NupMetadataError::ExeFsModuleLimit);
    }

    // 2. Scan ExeFS entries, enforcing case-insensitive uniqueness and non-overlapping extents.
    let mut names: Vec<Vec<u8>> = Vec::with_capacity(count);
    let mut selected: Option<MainRecord> = None;
    let mut main: Option<MainRecord> = None;
    let mut extents = Vec::with_capacity(count);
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
        let name_offset = u32_at(file, 0);
        let name_len = u32_at(file, 4);
        check_name_range(name_offset, name_len, tree.names.len())?;
        let name = &tree.names[name_offset as usize..(name_offset + name_len) as usize];
        validate_exefs_name(name)?;
        let folded = name.iter().map(u8::to_ascii_lowercase).collect::<Vec<_>>();
        if names.iter().any(|known| known == &folded) {
            if name == b"main.npdm" {
                return Err(NupMetadataError::DuplicateNpdm);
            }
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
                .expect("fixed NUP file digest field"),
        };
        validate_module_extent(&record, snapshot.blob_offset, snapshot.physical_size)?;
        let extent_end = record
            .offset
            .checked_add(record.stored_size)
            .ok_or(NupMetadataError::ExeFsUnsafeRecord)?;
        extents.push((record.offset, extent_end));
        if name == b"main" {
            main = Some(record);
        } else if name == b"main.npdm" && selected.replace(record).is_some() {
            return Err(NupMetadataError::DuplicateNpdm);
        }
    }
    // Reject any overlapping payload extents inside the ExeFS directory.
    extents.sort_unstable_by_key(|extent| extent.0);
    if extents.windows(2).any(|pair| pair[0].1 > pair[1].0) {
        return Err(NupMetadataError::ExeFsUnsafeRecord);
    }
    let main = main.ok_or(NupMetadataError::MissingMain)?;
    let record = selected.ok_or(NupMetadataError::MissingNpdm)?;
    check_record_limits(&record)?;

    // 3. Read only the NSO header prefix from `main` to confirm build identity.
    validate_main_extent(&main, snapshot.blob_offset, snapshot.physical_size)?;
    let mut nso_header = [0; super::NSO_HEADER_BYTES];
    reader.seek(SeekFrom::Start(main.offset))?;
    if main.codec == 0 {
        reader.read_exact(&mut nso_header)?;
    } else {
        compressed::read_header(
            &mut *reader,
            main.stored_size,
            main.logical_size,
            &mut nso_header,
        )?;
    }
    let identity = verify_nso_identity(update, nso_header)?;

    // 4. Stream and hash the full `main.npdm` record and verify its META/ACI0 headers.
    let (streamed, _) = verify_record(
        reader,
        &record,
        update.program_id,
        NPDM_VERIFY_MAX_BLOCKS,
        "65,536 NPDM Zstandard blocks",
    )?;
    Ok(NupNpdmVerification {
        identity,
        logical_size: streamed.logical_size,
        stored_size: record.stored_size,
        sha256: streamed.sha256,
    })
}

/// Per-record NPDM size limits, checked from the TOC before any payload read.
pub(super) fn check_record_limits(record: &MainRecord) -> Result<(), NupMetadataError> {
    if record.logical_size < NPDM_META_HEADER_BYTES as u64
        || record.logical_size > NPDM_VERIFY_MAX_LOGICAL_BYTES
    {
        return Err(NupMetadataError::NpdmLimit(
            "64 MiB and a 0x80-byte META header",
        ));
    }
    if record.stored_size > NPDM_VERIFY_MAX_STORED_BYTES {
        return Err(NupMetadataError::NpdmLimit("64 MiB stored input"));
    }
    Ok(())
}

/// Streams one `main.npdm` record (raw or Zstandard) through SHA-256 and checks
/// its size, digest and public META/ACI0 structure. Returns the streamed result
/// and the Zstandard blocks consumed, so a caller can charge them to a larger
/// budget. `block_limit` is the most blocks this record may use.
pub(super) fn verify_record<R: Read + Seek>(
    reader: &mut R,
    record: &MainRecord,
    program_id: u64,
    block_limit: usize,
    block_limit_description: &'static str,
) -> Result<(super::StreamedMain, usize), NupMetadataError> {
    reader.seek(SeekFrom::Start(record.offset))?;
    let mut capture = NpdmCapture::default();
    let streamed = if record.codec == 0 {
        stream_raw(reader, record, &mut capture)?
    } else {
        compressed::verify_main_with_observer(
            reader,
            record.stored_size,
            record.logical_size,
            block_limit,
            block_limit_description,
            |offset, bytes| capture.observe(offset, bytes),
        )?
    };
    if streamed.logical_size != record.logical_size {
        return Err(NupMetadataError::NpdmInvalid(
            "logical size does not match its record",
        ));
    }
    if streamed.sha256 != record.sha256 {
        return Err(NupMetadataError::NpdmDigestMismatch);
    }
    verify_meta(
        capture.meta,
        capture.aci0_header,
        record.logical_size,
        program_id,
    )?;
    let blocks = streamed.blocks;
    Ok((streamed, blocks))
}

// Stream an uncompressed `main.npdm` record, enforcing exact stored/logical
// length bounds while capturing META/ACI0 headers and computing SHA-256.
fn stream_raw<R: Read>(
    reader: &mut R,
    record: &MainRecord,
    capture: &mut NpdmCapture,
) -> Result<super::StreamedMain, NupMetadataError> {
    let mut source = reader.take(record.stored_size);
    let mut hasher = Sha256::new();
    let mut header = [0; super::NSO_HEADER_BYTES];
    let mut buffer = [0; super::MAIN_VERIFY_BUFFER_BYTES];
    let mut logical_size = 0u64;
    loop {
        // Request one byte past the remaining expected size to catch trailing data.
        let remaining = record.logical_size.saturating_sub(logical_size);
        let request = usize::try_from(remaining.saturating_add(1))
            .unwrap_or(usize::MAX)
            .min(buffer.len());
        let count = source.read(&mut buffer[..request])?;
        if count == 0 {
            break;
        }
        let next = logical_size + count as u64;
        if next > record.logical_size {
            return Err(NupMetadataError::NpdmInvalid(
                "decoded bytes exceed the recorded size",
            ));
        }
        super::copy_prefix(&mut header, logical_size, &buffer[..count]);
        capture.observe(logical_size, &buffer[..count]);
        hasher.update(&buffer[..count]);
        logical_size = next;
    }
    if logical_size != record.logical_size {
        return Err(NupMetadataError::NpdmInvalid(
            "decoded size does not match its record",
        ));
    }
    Ok(super::StreamedMain {
        header,
        logical_size,
        sha256: hasher.finalize().into(),
        blocks: 0,
    })
}

struct NpdmCapture {
    meta: [u8; NPDM_META_HEADER_BYTES],
    meta_bytes: usize,
    aci0_offset: Option<usize>,
    aci0_header: [u8; ACI0_HEADER_BYTES as usize],
}

impl Default for NpdmCapture {
    // Initialize empty capture buffers for the META and ACI0 fixed headers.
    fn default() -> Self {
        Self {
            meta: [0; NPDM_META_HEADER_BYTES],
            meta_bytes: 0,
            aci0_offset: None,
            aci0_header: [0; ACI0_HEADER_BYTES as usize],
        }
    }
}

impl NpdmCapture {
    // Capture overlapping slices of the leading META header and the ACI0 header
    // whose 32-bit offset is read from `meta[0x70..0x74]` once the full META header has been seen.
    fn observe(&mut self, offset: u64, bytes: &[u8]) {
        let Ok(start) = usize::try_from(offset) else {
            return;
        };
        let end = start.saturating_add(bytes.len());
        if start < self.meta.len() {
            let count = bytes.len().min(self.meta.len() - start);
            self.meta[start..start + count].copy_from_slice(&bytes[..count]);
            self.meta_bytes = self.meta_bytes.max(start + count);
            if self.meta_bytes == self.meta.len() && self.aci0_offset.is_none() {
                self.aci0_offset = Some(u32_at(&self.meta, 0x70) as usize);
            }
        }
        if let Some(section_start) = self.aci0_offset {
            let section_end = section_start.saturating_add(self.aci0_header.len());
            let overlap_start = start.max(section_start);
            let overlap_end = end.min(section_end);
            if overlap_start < overlap_end {
                let source_start = overlap_start - start;
                let destination_start = overlap_start - section_start;
                let count = overlap_end - overlap_start;
                self.aci0_header[destination_start..destination_start + count]
                    .copy_from_slice(&bytes[source_start..source_start + count]);
            }
        }
    }
}

// Validate public NPDM `META` and `ACI0` header invariants: magics, non-empty
// non-overlapping `ACI0`/`ACID` ranges within `logical_size`, matching `program_id`,
// and in-bounds `ACI0` access-control descriptor sub-ranges.
fn verify_meta(
    meta: [u8; NPDM_META_HEADER_BYTES],
    aci0: [u8; ACI0_HEADER_BYTES as usize],
    logical_size: u64,
    program_id: u64,
) -> Result<(), NupMetadataError> {
    if &meta[..4] != b"META" {
        return Err(NupMetadataError::NpdmInvalid("META magic is missing"));
    }
    let aci_offset = u64::from(u32_at(&meta, 0x70));
    let aci_size = u64::from(u32_at(&meta, 0x74));
    let acid_offset = u64::from(u32_at(&meta, 0x78));
    let acid_size = u64::from(u32_at(&meta, 0x7c));
    let aci_end = checked_section(aci_offset, aci_size, logical_size)?;
    let acid_end = checked_section(acid_offset, acid_size, logical_size)?;
    if aci_size < ACI0_HEADER_BYTES || aci_offset < NPDM_META_HEADER_BYTES as u64 {
        return Err(NupMetadataError::NpdmInvalid(
            "ACI0 section is too small or overlaps META",
        ));
    }
    if acid_offset < NPDM_META_HEADER_BYTES as u64 {
        return Err(NupMetadataError::NpdmInvalid("ACID section overlaps META"));
    }
    if aci_offset < acid_end && acid_offset < aci_end {
        return Err(NupMetadataError::NpdmInvalid(
            "ACI0 and ACID sections overlap",
        ));
    }
    if &aci0[..4] != b"ACI0" || u64_at(&aci0, 0x10) != program_id {
        return Err(NupMetadataError::NpdmInvalid(
            "ACI0 magic or program ID is invalid",
        ));
    }
    for pair_at in [0x20, 0x28, 0x30] {
        let offset = u64::from(u32_at(&aci0, pair_at));
        let size = u64::from(u32_at(&aci0, pair_at + 4));
        if size != 0
            && (offset < ACI0_HEADER_BYTES
                || offset.checked_add(size).is_none_or(|end| end > aci_size))
        {
            return Err(NupMetadataError::NpdmInvalid(
                "ACI0 access-control range overlaps the ACI0 header or exceeds its section",
            ));
        }
    }
    Ok(())
}

// Validate that `[start, start + size)` is non-empty, does not overflow, and
// fits within `file_size`, returning the exclusive end offset.
fn checked_section(start: u64, size: u64, file_size: u64) -> Result<u64, NupMetadataError> {
    let end = start
        .checked_add(size)
        .ok_or(NupMetadataError::NpdmInvalid("section range overflows"))?;
    if size == 0 || end > file_size {
        return Err(NupMetadataError::NpdmInvalid(
            "section range is empty or outside the record",
        ));
    }
    Ok(end)
}
