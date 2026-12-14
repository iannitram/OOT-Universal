//! Bounded verification of decompressed RomFS resource-size tables (`RESTBL`).
//!
//! Layout follows Nintendo's public v1 `RESTBL` container referenced by
//! ProjectReLink's `tools/dump_repair.py` at `16cba0845075868d211c63674156fa37401d852e`:
//! a 22-byte little-endian header (`"RESTBL"`, version, string block size,
//! CRC entry count, name entry count), followed by 8-byte `(crc32, size)` entries
//! and `(string_block_size + 4)`-byte `(name, size)` entries.

use super::{is_windows_reserved_stem, u32_at, NupMetadataError, MAIN_VERIFY_BUFFER_BYTES};
use std::collections::HashSet;
use std::io::{self, BufReader, Read};

/// Supported `RESTBL` format version.
pub const RESOURCE_TABLE_FORMAT_VERSION: u32 = 1;
/// Fixed header size of a `RESTBL` resource-size table.
pub const RESOURCE_TABLE_HEADER_BYTES: usize = 22;
/// Maximum decoded `RESTBL` byte length admitted by content verification (64 MiB).
pub const RESOURCE_TABLE_CONTENT_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Maximum combined CRC and name entries admitted in one `RESTBL` table.
pub const RESOURCE_TABLE_MAX_ENTRIES: u32 = 524_288;
/// Maximum fixed name-slot byte width admitted in a `RESTBL` name table.
pub const RESOURCE_TABLE_MAX_PATH_BYTES: u32 = 512;
/// Maximum per-entry declared resource size admitted in a `RESTBL` table (1 GiB).
pub const RESOURCE_TABLE_MAX_ENTRY_BODY_BYTES: u32 = 1024 * 1024 * 1024;

const RESTBL_MAGIC: &[u8; 6] = b"RESTBL";
const CRC_ENTRY_BYTES: u64 = 8;

/// Verified header and entry census of a decoded `RESTBL` payload.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ResourceTableContentsSummary {
    pub version: u32,
    pub string_block_size: u32,
    pub crc_entry_count: u32,
    pub name_entry_count: u32,
    pub decoded_bytes: u64,
}

pub(super) struct RequiredAsset<'a> {
    path: &'a str,
    crc32: u32,
    found: bool,
}

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

/// Computes the IEEE 802.3 CRC-32 checksum used by `RESTBL` path-hash entries.
pub fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &byte in bytes {
        let index = ((crc ^ u32::from(byte)) & 0xff) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[index];
    }
    !crc
}

/// Validate required RomFS asset paths and precompute their IEEE CRC-32 hashes.
///
/// Rejects path counts above `RESOURCE_TABLE_MAX_ENTRIES` or invalid asset paths
/// before any table bytes are read.
pub(super) fn prepare_required_assets<'a>(
    required_assets: &[&'a str],
) -> Result<Vec<RequiredAsset<'a>>, NupMetadataError> {
    if required_assets.len() > RESOURCE_TABLE_MAX_ENTRIES as usize {
        return Err(NupMetadataError::ResourceTableContentLimit(
            "required asset count",
        ));
    }
    let mut prepared = Vec::with_capacity(required_assets.len());
    for &path in required_assets {
        validate_resource_path(path.as_bytes())?;
        prepared.push(RequiredAsset {
            path,
            crc32: crc32_ieee(path.as_bytes()),
            found: false,
        });
    }
    Ok(prepared)
}

/// Parses and validates a decompressed `RESTBL` byte stream under strict bounds.
///
/// Validates `required_assets` before reading from `reader`, checks the header
/// magic/version and computed table byte length before reading entries, rejects
/// out-of-bounds entry counts, path/body sizes, path traversal, duplicate
/// entries, truncated or trailing bytes, and missing required assets.
pub fn verify_resource_table_contents<R: Read>(
    reader: R,
    required_assets: &[&str],
) -> Result<ResourceTableContentsSummary, NupMetadataError> {
    let required = prepare_required_assets(required_assets)?;
    verify_stream(reader, None, required, NupMetadataError::Io)
}

/// Stream and validate a decompressed `RESTBL` table from `reader`.
///
/// Checks the 22-byte header, optionally verifies total byte length against
/// `declared_frame_size`, validates all CRC and name entries, rejects trailing
/// bytes, and ensures every entry in `required` was matched.
pub(super) fn verify_stream<R: Read>(
    mut reader: R,
    declared_frame_size: Option<u64>,
    mut required: Vec<RequiredAsset<'_>>,
    map_io_err: fn(io::Error) -> NupMetadataError,
) -> Result<ResourceTableContentsSummary, NupMetadataError> {
    let mut header = [0u8; RESOURCE_TABLE_HEADER_BYTES];
    read_exact_or_eof(
        &mut reader,
        &mut header,
        map_io_err,
        NupMetadataError::ResourceTableInvalidHeader("truncated RESTBL header"),
    )?;
    let parsed = parse_header(&header, declared_frame_size)?;

    let mut buffered = BufReader::with_capacity(MAIN_VERIFY_BUFFER_BYTES, reader);
    verify_crc_entries(
        &mut buffered,
        parsed.crc_entry_count,
        &mut required,
        map_io_err,
    )?;
    verify_name_entries(
        &mut buffered,
        parsed.name_entry_count,
        parsed.string_block_size as usize,
        &mut required,
        map_io_err,
    )?;

    let mut trailing = [0u8; 1];
    match buffered.read(&mut trailing) {
        Ok(0) => {}
        Ok(_) => {
            return Err(NupMetadataError::ResourceTableInvalidEntry(
                "trailing bytes after RESTBL table",
            ));
        }
        Err(error) => return Err(map_io_err(error)),
    }

    if required.iter().any(|asset| !asset.found) {
        return Err(NupMetadataError::MissingRequiredResourceAsset);
    }

    Ok(ResourceTableContentsSummary {
        version: parsed.version,
        string_block_size: parsed.string_block_size,
        crc_entry_count: parsed.crc_entry_count,
        name_entry_count: parsed.name_entry_count,
        decoded_bytes: parsed.expected_bytes,
    })
}

struct ParsedHeader {
    version: u32,
    string_block_size: u32,
    crc_entry_count: u32,
    name_entry_count: u32,
    expected_bytes: u64,
}

// Parse and bounds-check the 22-byte `RESTBL` header before reading table entries.
fn parse_header(
    header: &[u8; RESOURCE_TABLE_HEADER_BYTES],
    declared_frame_size: Option<u64>,
) -> Result<ParsedHeader, NupMetadataError> {
    if &header[..6] != RESTBL_MAGIC {
        return Err(NupMetadataError::ResourceTableInvalidHeader(
            "expected RESTBL magic",
        ));
    }
    let version = u32_at(header, 6);
    if version != RESOURCE_TABLE_FORMAT_VERSION {
        return Err(NupMetadataError::UnsupportedResourceTableVersion { version });
    }
    let string_block_size = u32_at(header, 10);
    let crc_entry_count = u32_at(header, 14);
    let name_entry_count = u32_at(header, 18);

    if string_block_size > RESOURCE_TABLE_MAX_PATH_BYTES {
        return Err(NupMetadataError::ResourceTableContentLimit(
            "RESTBL string block size",
        ));
    }
    if name_entry_count > 0 && string_block_size < 2 {
        return Err(NupMetadataError::ResourceTableInvalidHeader(
            "RESTBL name entries require a string block of at least 2 bytes",
        ));
    }

    // Ensure entry counts, string-slot stride, and total table size stay within
    // strict memory/DoS limits without overflowing 64-bit arithmetic.
    let total_entries = crc_entry_count
        .checked_add(name_entry_count)
        .filter(|&count| count <= RESOURCE_TABLE_MAX_ENTRIES)
        .ok_or(NupMetadataError::ResourceTableContentLimit(
            "RESTBL entry count",
        ))?;
    let _ = total_entries;

    let crc_bytes = u64::from(crc_entry_count) * CRC_ENTRY_BYTES;
    let name_stride = u64::from(string_block_size) + 4;
    let name_bytes = u64::from(name_entry_count).checked_mul(name_stride).ok_or(
        NupMetadataError::ResourceTableContentLimit("RESTBL byte length"),
    )?;
    let expected_bytes = (RESOURCE_TABLE_HEADER_BYTES as u64)
        .checked_add(crc_bytes)
        .and_then(|bytes| bytes.checked_add(name_bytes))
        .filter(|&bytes| bytes <= RESOURCE_TABLE_CONTENT_MAX_BYTES)
        .ok_or(NupMetadataError::ResourceTableContentLimit(
            "64 MiB decompressed RESTBL table",
        ))?;

    if declared_frame_size.is_some_and(|declared| declared != expected_bytes) {
        return Err(NupMetadataError::ResourceTableInvalidEntry(
            "RESTBL byte length disagrees with inner frame declared content size",
        ));
    }

    Ok(ParsedHeader {
        version,
        string_block_size,
        crc_entry_count,
        name_entry_count,
        expected_bytes,
    })
}

// Stream `count` 8-byte `(crc32, size)` entries, rejecting duplicates and out-of-bounds sizes.
fn verify_crc_entries(
    reader: &mut impl Read,
    count: u32,
    required: &mut [RequiredAsset<'_>],
    map_io_err: fn(io::Error) -> NupMetadataError,
) -> Result<(), NupMetadataError> {
    let mut seen = HashSet::with_capacity((count as usize).min(65_536));
    let mut entry = [0u8; 8];
    for _ in 0..count {
        read_exact_or_eof(
            reader,
            &mut entry,
            map_io_err,
            NupMetadataError::ResourceTableInvalidEntry("truncated RESTBL CRC entry"),
        )?;
        let crc32 = u32_at(&entry, 0);
        let size = u32_at(&entry, 4);
        validate_entry_body_size(size)?;
        if !seen.insert(crc32) {
            return Err(NupMetadataError::ResourceTableDuplicateEntry);
        }
        for asset in required.iter_mut() {
            if asset.crc32 == crc32 {
                asset.found = true;
            }
        }
    }
    Ok(())
}

// Stream `count` fixed-stride `(name, size)` entries, validating NUL-padded UTF-8
// portable paths, case-insensitive uniqueness, and body-size limits.
fn verify_name_entries(
    reader: &mut impl Read,
    count: u32,
    string_block_size: usize,
    required: &mut [RequiredAsset<'_>],
    map_io_err: fn(io::Error) -> NupMetadataError,
) -> Result<(), NupMetadataError> {
    if count == 0 {
        return Ok(());
    }
    let mut seen = HashSet::with_capacity((count as usize).min(65_536));
    let mut entry = vec![0u8; string_block_size + 4];
    for _ in 0..count {
        read_exact_or_eof(
            reader,
            &mut entry,
            map_io_err,
            NupMetadataError::ResourceTableInvalidEntry("truncated RESTBL name entry"),
        )?;
        let slot = &entry[..string_block_size];
        let size = u32_at(&entry, string_block_size);
        validate_entry_body_size(size)?;

        // Require an explicit NUL terminator followed strictly by zero padding bytes.
        let nul_pos = slot.iter().position(|&byte| byte == 0).ok_or(
            NupMetadataError::ResourceTableInvalidEntry("unterminated RESTBL path entry"),
        )?;
        if slot[nul_pos + 1..].iter().any(|&byte| byte != 0) {
            return Err(NupMetadataError::ResourceTableInvalidEntry(
                "non-zero padding after RESTBL path terminator",
            ));
        }

        let path_bytes = &slot[..nul_pos];
        let path = validate_resource_path(path_bytes)?;
        let folded = path.to_ascii_lowercase();
        if !seen.insert(folded) {
            return Err(NupMetadataError::ResourceTableDuplicateEntry);
        }
        for asset in required.iter_mut() {
            if asset.path == path {
                asset.found = true;
            }
        }
    }
    Ok(())
}

// Reject zero or >1 GiB declared resource body sizes in a `RESTBL` entry.
fn validate_entry_body_size(size: u32) -> Result<(), NupMetadataError> {
    if size == 0 {
        return Err(NupMetadataError::ResourceTableInvalidEntry(
            "RESTBL entry has zero body size",
        ));
    }
    if size > RESOURCE_TABLE_MAX_ENTRY_BODY_BYTES {
        return Err(NupMetadataError::ResourceTableContentLimit(
            "1 GiB RESTBL entry body size",
        ));
    }
    Ok(())
}

// Validate a relative `RESTBL` resource path against length, UTF-8, control
// characters, Windows-unsafe characters/reserved stems, `.part` suffixes, and traversal.
fn validate_resource_path(bytes: &[u8]) -> Result<&str, NupMetadataError> {
    if bytes.is_empty() || bytes.len() > RESOURCE_TABLE_MAX_PATH_BYTES as usize {
        return Err(NupMetadataError::ResourceTableInvalidPath);
    }
    let path =
        std::str::from_utf8(bytes).map_err(|_| NupMetadataError::ResourceTableInvalidPath)?;
    if path.bytes().any(|byte| {
        byte < 0x20
            || byte == 0x7f
            || matches!(byte, b'\\' | b':' | b'<' | b'>' | b'"' | b'|' | b'?' | b'*')
    }) || path.starts_with('/')
        || path.ends_with('/')
    {
        return Err(NupMetadataError::ResourceTableInvalidPath);
    }
    for segment in path.split('/') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.ends_with('.')
            || segment.ends_with(' ')
        {
            return Err(NupMetadataError::ResourceTableInvalidPath);
        }
        let folded = segment.to_ascii_lowercase();
        if folded.ends_with(".part") {
            return Err(NupMetadataError::ResourceTableInvalidPath);
        }
        let stem = folded.split('.').next().unwrap_or(&folded);
        if is_windows_reserved_stem(stem.as_bytes()) || matches!(stem, "conin$" | "conout$") {
            return Err(NupMetadataError::ResourceTableInvalidPath);
        }
    }
    Ok(path)
}

// Read `buf.len()` bytes from `reader`, mapping `UnexpectedEof` to `eof_err`.
fn read_exact_or_eof(
    reader: &mut impl Read,
    buf: &mut [u8],
    map_io_err: fn(io::Error) -> NupMetadataError,
    eof_err: NupMetadataError,
) -> Result<(), NupMetadataError> {
    match reader.read_exact(buf) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Err(eof_err),
        Err(error) => Err(map_io_err(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn build_restbl(
        version: u32,
        string_block_size: u32,
        crc_entries: &[(u32, u32)],
        name_entries: &[(&[u8], u32)],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(RESTBL_MAGIC);
        out.extend_from_slice(&version.to_le_bytes());
        out.extend_from_slice(&string_block_size.to_le_bytes());
        out.extend_from_slice(&(crc_entries.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_entries.len() as u32).to_le_bytes());
        for &(crc, size) in crc_entries {
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
        }
        for &(name, size) in name_entries {
            let mut slot = vec![0u8; string_block_size as usize];
            let copy_len = name.len().min(slot.len());
            slot[..copy_len].copy_from_slice(&name[..copy_len]);
            out.extend_from_slice(&slot);
            out.extend_from_slice(&size.to_le_bytes());
        }
        out
    }

    #[test]
    fn crc32_ieee_matches_standard_vectors() {
        assert_eq!(crc32_ieee(b""), 0x0000_0000);
        assert_eq!(crc32_ieee(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32_ieee(b"authored/manifest.bin"), 0xe6c8_7766);
    }

    #[test]
    fn verifies_empty_and_populated_restbl_with_required_assets() {
        let empty = build_restbl(1, 160, &[], &[]);
        let summary = verify_resource_table_contents(Cursor::new(&empty), &[]).unwrap();
        assert_eq!(
            summary,
            ResourceTableContentsSummary {
                version: 1,
                string_block_size: 160,
                crc_entry_count: 0,
                name_entry_count: 0,
                decoded_bytes: 22,
            }
        );

        let table = build_restbl(
            1,
            64,
            &[(crc32_ieee(b"authored/manifest.bin"), 256)],
            &[(b"authored/payload.bin", 128)],
        );
        let summary = verify_resource_table_contents(
            Cursor::new(&table),
            &["authored/manifest.bin", "authored/payload.bin"],
        )
        .unwrap();
        assert_eq!(summary.crc_entry_count, 1);
        assert_eq!(summary.name_entry_count, 1);
        assert_eq!(summary.decoded_bytes, 22 + 8 + 68);
    }

    #[test]
    fn rejects_invalid_header_magic_version_truncation_and_trailing_bytes() {
        let mut bad_magic = build_restbl(1, 160, &[], &[]);
        bad_magic[0] = b'X';
        assert!(matches!(
            verify_resource_table_contents(Cursor::new(&bad_magic), &[]),
            Err(NupMetadataError::ResourceTableInvalidHeader(_))
        ));

        for bad_version in [0, 2, u32::MAX] {
            let bad = build_restbl(bad_version, 160, &[], &[]);
            assert!(matches!(
                verify_resource_table_contents(Cursor::new(&bad), &[]),
                Err(NupMetadataError::UnsupportedResourceTableVersion { version }) if version == bad_version
            ));
        }

        let valid = build_restbl(1, 16, &[(1, 16)], &[(b"a/b", 32)]);
        for cut in [0, 5, 21, 25, valid.len() - 1] {
            let result = verify_resource_table_contents(Cursor::new(&valid[..cut]), &[]);
            assert!(
                matches!(
                    result,
                    Err(NupMetadataError::ResourceTableInvalidHeader(_))
                        | Err(NupMetadataError::ResourceTableInvalidEntry(_))
                ),
                "cut {cut}: {result:?}"
            );
        }

        let mut trailing = valid;
        trailing.push(0);
        assert!(matches!(
            verify_resource_table_contents(Cursor::new(&trailing), &[]),
            Err(NupMetadataError::ResourceTableInvalidEntry(
                "trailing bytes after RESTBL table"
            ))
        ));
    }

    #[test]
    fn rejects_bounded_count_path_and_body_size_violations_before_reading_body() {
        // Excess entry count (header-only slice proves body is not read).
        let header_too_many = build_restbl(1, 0, &[], &[]);
        let mut h = header_too_many;
        h[14..18].copy_from_slice(&(RESOURCE_TABLE_MAX_ENTRIES + 1).to_le_bytes());
        assert!(matches!(
            verify_resource_table_contents(Cursor::new(&h), &[]),
            Err(NupMetadataError::ResourceTableContentLimit(
                "RESTBL entry count"
            ))
        ));

        // String block size above limit.
        let mut bad_block = build_restbl(1, RESOURCE_TABLE_MAX_PATH_BYTES + 1, &[], &[]);
        bad_block[10..14].copy_from_slice(&(RESOURCE_TABLE_MAX_PATH_BYTES + 1).to_le_bytes());
        assert!(matches!(
            verify_resource_table_contents(Cursor::new(&bad_block), &[]),
            Err(NupMetadataError::ResourceTableContentLimit(
                "RESTBL string block size"
            ))
        ));

        // Name entries with string_block_size < 2.
        let mut tiny_block = build_restbl(1, 1, &[], &[]);
        tiny_block[18..22].copy_from_slice(&1u32.to_le_bytes());
        assert!(matches!(
            verify_resource_table_contents(Cursor::new(&tiny_block), &[]),
            Err(NupMetadataError::ResourceTableInvalidHeader(_))
        ));

        // Combined table byte size > 64 MiB (e.g. 200k entries * 516 bytes > 64 MiB).
        let mut huge_table = build_restbl(1, RESOURCE_TABLE_MAX_PATH_BYTES, &[], &[]);
        huge_table[18..22].copy_from_slice(&200_000u32.to_le_bytes());
        assert!(matches!(
            verify_resource_table_contents(Cursor::new(&huge_table), &[]),
            Err(NupMetadataError::ResourceTableContentLimit(
                "64 MiB decompressed RESTBL table"
            ))
        ));

        // Zero and oversized entry body sizes.
        let zero_crc = build_restbl(1, 0, &[(0x1234, 0)], &[]);
        assert!(matches!(
            verify_resource_table_contents(Cursor::new(&zero_crc), &[]),
            Err(NupMetadataError::ResourceTableInvalidEntry(
                "RESTBL entry has zero body size"
            ))
        ));
        let oversized_name = build_restbl(
            1,
            16,
            &[],
            &[(b"Tex/Big.bntx", RESOURCE_TABLE_MAX_ENTRY_BODY_BYTES + 1)],
        );
        assert!(matches!(
            verify_resource_table_contents(Cursor::new(&oversized_name), &[]),
            Err(NupMetadataError::ResourceTableContentLimit(
                "1 GiB RESTBL entry body size"
            ))
        ));
    }

    #[test]
    fn rejects_path_traversal_malformed_slots_and_duplicate_entries() {
        for bad_path in [
            &b""[..],
            b"/",
            b"/etc/passwd",
            b"Tex/",
            b"Tex//File.bntx",
            b".",
            b"..",
            b"Tex/../File.bntx",
            b"Tex/./File.bntx",
            b"Tex\\File.bntx",
            b"C:File.bntx",
            b"Tex/File.bntx.",
            b"Tex/File.bntx ",
            b"Tex/File.part",
            b"Tex/CON.bntx",
            b"Tex/nul",
            b"Tex/LPT1.bin",
            b"Tex/bad\x01name",
            b"Tex/bad:stream",
            &[0xff, 0xfe],
        ] {
            let table = build_restbl(1, 32, &[], &[(bad_path, 64)]);
            assert!(
                matches!(
                    verify_resource_table_contents(Cursor::new(&table), &[]),
                    Err(NupMetadataError::ResourceTableInvalidPath)
                ),
                "expected invalid path for {bad_path:?}"
            );
        }

        // Missing NUL terminator (entire slot filled with non-NUL bytes).
        let unterminated = build_restbl(1, 8, &[], &[(b"12345678", 64)]);
        assert!(matches!(
            verify_resource_table_contents(Cursor::new(&unterminated), &[]),
            Err(NupMetadataError::ResourceTableInvalidEntry(
                "unterminated RESTBL path entry"
            ))
        ));

        // Non-zero byte in padding after first NUL.
        let mut dirty_padding = build_restbl(1, 16, &[], &[(b"a/b", 64)]);
        dirty_padding[22 + 10] = b'z';
        assert!(matches!(
            verify_resource_table_contents(Cursor::new(&dirty_padding), &[]),
            Err(NupMetadataError::ResourceTableInvalidEntry(
                "non-zero padding after RESTBL path terminator"
            ))
        ));

        // Duplicate CRC entry.
        let dup_crc = build_restbl(1, 0, &[(0xdead_beef, 16), (0xdead_beef, 32)], &[]);
        assert!(matches!(
            verify_resource_table_contents(Cursor::new(&dup_crc), &[]),
            Err(NupMetadataError::ResourceTableDuplicateEntry)
        ));

        // Exact and case-colliding duplicate name entries.
        let dup_name = build_restbl(1, 32, &[], &[(b"Tex/Foo.bntx", 16), (b"Tex/Foo.bntx", 32)]);
        assert!(matches!(
            verify_resource_table_contents(Cursor::new(&dup_name), &[]),
            Err(NupMetadataError::ResourceTableDuplicateEntry)
        ));
        let case_dup = build_restbl(1, 32, &[], &[(b"Tex/Foo.bntx", 16), (b"tex/foo.bntx", 32)]);
        assert!(matches!(
            verify_resource_table_contents(Cursor::new(&case_dup), &[]),
            Err(NupMetadataError::ResourceTableDuplicateEntry)
        ));
    }

    #[test]
    fn rejects_missing_or_invalid_required_assets_before_reading_stream() {
        struct FailingReader;
        impl Read for FailingReader {
            fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
                panic!("stream should not be read when required_assets are invalid");
            }
        }
        assert!(matches!(
            verify_resource_table_contents(FailingReader, &["../escape.bin"]),
            Err(NupMetadataError::ResourceTableInvalidPath)
        ));

        let table = build_restbl(1, 32, &[(crc32_ieee(b"a/one.bin"), 16)], &[]);
        assert!(matches!(
            verify_resource_table_contents(Cursor::new(&table), &["a/one.bin", "a/missing.bin"]),
            Err(NupMetadataError::MissingRequiredResourceAsset)
        ));

        let too_many = vec!["a/one.bin"; RESOURCE_TABLE_MAX_ENTRIES as usize + 1];
        assert!(matches!(
            verify_resource_table_contents(FailingReader, &too_many),
            Err(NupMetadataError::ResourceTableContentLimit(
                "required asset count"
            ))
        ));
    }

    #[test]
    fn verifies_multi_chunk_streaming_table_above_buffer_size() {
        let crc_entries: Vec<(u32, u32)> = (0..9_000u32)
            .map(|i| (i.wrapping_mul(0x9e37_79b1) ^ 1, 1024 + i))
            .collect();
        let mut crc_with_required = crc_entries;
        crc_with_required[8_500] = (crc32_ieee(b"authored/streamed.bin"), 4096);
        let table = build_restbl(1, 32, &crc_with_required, &[(b"authored/named.bin", 2048)]);
        assert!(table.len() > MAIN_VERIFY_BUFFER_BYTES);
        let summary = verify_resource_table_contents(
            Cursor::new(&table),
            &["authored/streamed.bin", "authored/named.bin"],
        )
        .unwrap();
        assert_eq!(summary.crc_entry_count, 9_000);
        assert_eq!(summary.name_entry_count, 1);
        assert_eq!(summary.decoded_bytes, table.len() as u64);
    }
}
