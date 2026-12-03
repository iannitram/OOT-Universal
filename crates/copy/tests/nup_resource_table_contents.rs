use oot_copy::nup::{
    crc32_ieee, verify_nup_resource_table_contents, NupMetadataError, RESOURCE_TABLE_MAX_ENTRIES,
    RESOURCE_TABLE_MAX_ENTRY_BODY_BYTES, RESOURCE_TABLE_MAX_PATH_BYTES,
};
use ruzstd::encoding::{compress_to_vec, CompressionLevel};
use sha2::{Digest, Sha256};
use std::io::{self, Cursor, Read, Seek, SeekFrom};

const PROGRAM: u64 = 0x0400_4860_24de_c000;
const UPDATE: u32 = 131_072;
const HEADER: usize = 0x80;
const TOC_HEADER: usize = 0x30;
const TITLE: usize = 0x40;
const DIR: usize = 24;
const FILE: usize = 80;
const TABLE: &[u8] = b"ResourceSizeTable.Product.111.Nin_Ounce_NVN2.rsizetable.zs";

fn put_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn build_restbl(
    version: u32,
    string_block_size: u32,
    crc_entries: &[(u32, u32)],
    name_entries: &[(&[u8], u32)],
) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"RESTBL");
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

fn raw_zstd_single_segment(payload: &[u8], declared_size: Option<u64>) -> Vec<u8> {
    // Emit a single-segment standard Zstandard frame containing one final raw block.
    assert!(payload.len() <= 0x1f_ffff);
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd];
    match declared_size {
        Some(size) if size <= 255 => {
            frame.push(0x20);
            frame.push(size as u8);
        }
        Some(size) if size <= u32::MAX as u64 => {
            frame.push(0xa0);
            frame.extend_from_slice(&(size as u32).to_le_bytes());
        }
        Some(size) => {
            frame.push(0xe0);
            frame.extend_from_slice(&size.to_le_bytes());
        }
        None => {
            frame.push(0x00);
            frame.push(0x40); // 1 MiB window
        }
    }
    let block_header = ((payload.len() as u32) << 3) | 1; // last raw block
    frame.extend_from_slice(&block_header.to_le_bytes()[..3]);
    frame.extend_from_slice(payload);
    frame
}

fn package_with_record(stored: &[u8], logical: &[u8], codec: u8) -> (Vec<u8>, usize, usize) {
    let dirs: &[(&[u8], &[usize])] = &[
        (b"root", &[1, 2]),
        (b"exefs", &[5]),
        (b"romfs", &[3]),
        (b"System", &[4]),
        (b"Resource", &[6]),
    ];
    let files: &[&[u8]] = &[b"main", TABLE];
    let mut children = Vec::<u32>::new();
    let mut dir_ranges = Vec::new();
    for &(_, refs) in dirs {
        let first = children.len();
        children.extend(refs.iter().map(|&child| child as u32));
        dir_ranges.push((first, children.len() - first));
    }

    let title_start = TOC_HEADER;
    let dirs_start = TOC_HEADER + TITLE;
    let files_start = dirs_start + dirs.len() * DIR;
    let children_start = files_start + files.len() * FILE;
    let names_start = children_start + children.len() * 4;

    let mut all_names = Vec::new();
    let mut dir_name_fields = Vec::new();
    for &(name, _) in dirs {
        let offset = all_names.len();
        all_names.extend_from_slice(name);
        dir_name_fields.push((offset, name.len()));
    }
    let mut file_name_fields = Vec::new();
    for &name in files {
        let offset = all_names.len();
        all_names.extend_from_slice(name);
        file_name_fields.push((offset, name.len()));
    }

    let toc_size = names_start + all_names.len();
    let blob_offset = (HEADER + toc_size).next_multiple_of(16);
    let mut bytes = vec![0; blob_offset];
    bytes.extend_from_slice(stored);
    bytes.extend_from_slice(b"adjacent-data-outside-extent");
    let physical_size = bytes.len() as u64;

    bytes[..4].copy_from_slice(b"NUP\x01");
    put_u64(&mut bytes, 0x08, HEADER as u64);
    put_u64(&mut bytes, 0x10, toc_size as u64);
    put_u64(&mut bytes, 0x38, blob_offset as u64);
    put_u64(&mut bytes, 0x40, physical_size);

    let toc = HEADER;
    bytes[toc..toc + 4].copy_from_slice(b"TOC\x01");
    put_u32(&mut bytes, toc + 4, 1);
    put_u64(&mut bytes, toc + 8, dirs.len() as u64);
    put_u64(&mut bytes, toc + 16, files.len() as u64);
    put_u64(&mut bytes, toc + 24, names_start as u64);
    put_u64(&mut bytes, toc + 32, all_names.len() as u64);

    put_u64(&mut bytes, toc + title_start, PROGRAM);
    put_u32(&mut bytes, toc + title_start + 8, 0);
    put_u32(&mut bytes, toc + title_start + 12, 1);
    put_u32(&mut bytes, toc + title_start + 16, 2);
    put_u32(&mut bytes, toc + title_start + 20, UPDATE);

    for (index, ((offset, len), (first, count))) in
        dir_name_fields.iter().zip(dir_ranges).enumerate()
    {
        let at = toc + dirs_start + index * DIR;
        put_u32(&mut bytes, at, *offset as u32);
        put_u32(&mut bytes, at + 4, *len as u32);
        put_u32(&mut bytes, at + 8, first as u32);
        put_u32(&mut bytes, at + 12, count as u32);
    }

    let table_row = toc + files_start + FILE;
    for (index, (offset, len)) in file_name_fields.iter().enumerate() {
        let at = toc + files_start + index * FILE;
        put_u32(&mut bytes, at, *offset as u32);
        put_u32(&mut bytes, at + 4, *len as u32);
        put_u64(&mut bytes, at + 8, logical.len() as u64);
        put_u64(&mut bytes, at + 16, blob_offset as u64);
        put_u64(&mut bytes, at + 24, stored.len() as u64);
        bytes[at + 32..at + 64].copy_from_slice(&Sha256::digest(logical));
        bytes[at + 64] = codec;
    }

    for (index, child) in children.into_iter().enumerate() {
        put_u32(&mut bytes, toc + children_start + index * 4, child);
    }
    bytes[toc + names_start..toc + toc_size].copy_from_slice(&all_names);
    seal(&mut bytes);
    (bytes, table_row, blob_offset)
}

fn seal(bytes: &mut [u8]) {
    let toc_size = u64::from_le_bytes(bytes[0x10..0x18].try_into().unwrap()) as usize;
    let digest = Sha256::digest(&bytes[HEADER..HEADER + toc_size]);
    bytes[0x18..0x38].copy_from_slice(&digest);
}

fn guarded_inner(inner_frame: &[u8], codec: u8) -> AuditedReader {
    let stored = if codec == 0 {
        inner_frame.to_vec()
    } else {
        compress_to_vec(inner_frame, CompressionLevel::Fastest)
    };
    let (bytes, _, start) = package_with_record(&stored, inner_frame, codec);
    AuditedReader::with_extent(bytes, start, stored.len())
}

struct AuditedReader {
    cursor: Cursor<Vec<u8>>,
    payload_start: u64,
    payload_end: u64,
    payload_reads: Vec<(u64, u64)>,
}

impl AuditedReader {
    fn with_extent(bytes: Vec<u8>, start: usize, size: usize) -> Self {
        Self {
            cursor: Cursor::new(bytes),
            payload_start: start as u64,
            payload_end: (start + size) as u64,
            payload_reads: Vec::new(),
        }
    }
}

impl Read for AuditedReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let start = self.cursor.position();
        let limit = if start < self.payload_start {
            self.payload_start
        } else {
            self.payload_end
        };
        assert!(
            start + buffer.len() as u64 <= limit,
            "read outside permitted extent"
        );
        let count = self.cursor.read(buffer)? as u64;
        let end = start + count;
        if start >= self.payload_start && count > 0 {
            self.payload_reads.push((start, end));
        }
        Ok(count as usize)
    }
}

impl Seek for AuditedReader {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.cursor.seek(position)
    }
}

#[test]
fn verifies_raw_and_outer_zstd_restbl_contents_and_required_assets() {
    let crc_entries: Vec<(u32, u32)> = (0..9_000u32)
        .map(|i| {
            if i == 8_000 {
                (crc32_ieee(b"authored/crc-asset.bin"), 4096)
            } else {
                (i.wrapping_mul(0x9e37_79b1) ^ 3, 512 + i)
            }
        })
        .collect();
    let table = build_restbl(
        1,
        64,
        &crc_entries,
        &[(b"authored/manifest.bin", 25), (b"authored/payload.bin", 8)],
    );
    let inner_compressed = compress_to_vec(table.as_slice(), CompressionLevel::Fastest);
    let inner_raw_declared = raw_zstd_single_segment(&table, Some(table.len() as u64));

    for inner in [inner_compressed, inner_raw_declared] {
        for codec in [0u8, 1u8] {
            let mut reader = guarded_inner(&inner, codec);
            let verified = verify_nup_resource_table_contents(
                &mut reader,
                &[
                    "authored/crc-asset.bin",
                    "authored/manifest.bin",
                    "authored/payload.bin",
                ],
            )
            .unwrap();
            assert_eq!(verified.update.program_id, PROGRAM);
            assert_eq!(verified.update.version, UPDATE);
            assert_eq!(verified.contents.version, 1);
            assert_eq!(verified.contents.string_block_size, 64);
            assert_eq!(verified.contents.crc_entry_count, 9_000);
            assert_eq!(verified.contents.name_entry_count, 2);
            assert_eq!(verified.contents.decoded_bytes, table.len() as u64);
            assert_eq!(verified.inner_logical_size, table.len() as u64);
            assert_eq!(
                reader.payload_reads.first().unwrap().0,
                reader.payload_start
            );
            assert_eq!(reader.payload_reads.last().unwrap().1, reader.payload_end);
            assert!(reader
                .payload_reads
                .windows(2)
                .all(|pair| pair[0].1 == pair[1].0));
        }
    }
}

#[test]
fn verifies_empty_restbl_when_no_required_assets_are_supplied() {
    let empty = build_restbl(1, 160, &[], &[]);
    let inner = compress_to_vec(empty.as_slice(), CompressionLevel::Fastest);
    let mut reader = guarded_inner(&inner, 1);
    let verified = verify_nup_resource_table_contents(&mut reader, &[]).unwrap();
    assert_eq!(verified.contents.crc_entry_count, 0);
    assert_eq!(verified.contents.name_entry_count, 0);
    assert_eq!(verified.contents.decoded_bytes, 22);
}

#[test]
fn rejects_missing_and_invalid_required_assets() {
    let table = build_restbl(
        1,
        32,
        &[(crc32_ieee(b"authored/present.bin"), 64)],
        &[(b"authored/named.bin", 128)],
    );
    let inner = compress_to_vec(table.as_slice(), CompressionLevel::Fastest);

    let mut reader = guarded_inner(&inner, 0);
    assert!(matches!(
        verify_nup_resource_table_contents(
            &mut reader,
            &["authored/present.bin", "authored/missing.bin"],
        ),
        Err(NupMetadataError::MissingRequiredResourceAsset)
    ));

    // Unsafe required asset path must be rejected before any payload read.
    let mut no_read = guarded_inner(&inner, 0);
    assert!(matches!(
        verify_nup_resource_table_contents(&mut no_read, &["../escape.bin"]),
        Err(NupMetadataError::ResourceTableInvalidPath)
    ));
    assert!(no_read.payload_reads.is_empty());
}

#[test]
fn rejects_invalid_header_version_truncation_and_size_disagreements() {
    let mut bad_magic = build_restbl(1, 16, &[], &[]);
    bad_magic[0] = b'Z';
    let inner = compress_to_vec(bad_magic.as_slice(), CompressionLevel::Fastest);
    assert!(matches!(
        verify_nup_resource_table_contents(&mut guarded_inner(&inner, 1), &[]),
        Err(NupMetadataError::ResourceTableInvalidHeader(_))
    ));

    let bad_version = build_restbl(2, 16, &[], &[]);
    let inner = compress_to_vec(bad_version.as_slice(), CompressionLevel::Fastest);
    assert!(matches!(
        verify_nup_resource_table_contents(&mut guarded_inner(&inner, 0), &[]),
        Err(NupMetadataError::UnsupportedResourceTableVersion { version: 2 })
    ));

    let valid = build_restbl(1, 16, &[(1, 32)], &[(b"a/b", 64)]);
    for cut in [0, 10, 21, 26, valid.len() - 1] {
        let inner = compress_to_vec(&valid[..cut], CompressionLevel::Fastest);
        let result = verify_nup_resource_table_contents(&mut guarded_inner(&inner, 0), &[]);
        assert!(
            matches!(
                result,
                Err(NupMetadataError::ResourceTableInvalidHeader(_))
                    | Err(NupMetadataError::ResourceTableInvalidEntry(_))
            ),
            "cut {cut}: {result:?}"
        );
    }

    let mut trailing = valid.clone();
    trailing.extend_from_slice(&[0xaa, 0xbb]);
    let inner = compress_to_vec(trailing.as_slice(), CompressionLevel::Fastest);
    assert!(matches!(
        verify_nup_resource_table_contents(&mut guarded_inner(&inner, 1), &[]),
        Err(NupMetadataError::ResourceTableInvalidEntry(
            "trailing bytes after RESTBL table"
        ))
    ));

    // Inner Zstandard frame declares fewer bytes than RESTBL header expects.
    let declared_mismatch = raw_zstd_single_segment(&valid, Some(valid.len() as u64 + 1));
    assert!(matches!(
        verify_nup_resource_table_contents(&mut guarded_inner(&declared_mismatch, 0), &[]),
        Err(NupMetadataError::ResourceTableInvalidEntry(_))
    ));
}

#[test]
fn rejects_bounds_traversal_and_duplicate_entries_through_nup() {
    let mut excess_entries = build_restbl(1, 0, &[], &[]);
    excess_entries[14..18].copy_from_slice(&(RESOURCE_TABLE_MAX_ENTRIES + 1).to_le_bytes());
    let inner = compress_to_vec(excess_entries.as_slice(), CompressionLevel::Fastest);
    assert!(matches!(
        verify_nup_resource_table_contents(&mut guarded_inner(&inner, 0), &[]),
        Err(NupMetadataError::ResourceTableContentLimit(
            "RESTBL entry count"
        ))
    ));

    let excess_path = build_restbl(1, RESOURCE_TABLE_MAX_PATH_BYTES + 1, &[], &[]);
    let inner = compress_to_vec(excess_path.as_slice(), CompressionLevel::Fastest);
    assert!(matches!(
        verify_nup_resource_table_contents(&mut guarded_inner(&inner, 0), &[]),
        Err(NupMetadataError::ResourceTableContentLimit(
            "RESTBL string block size"
        ))
    ));

    let zero_body = build_restbl(1, 0, &[(0x42, 0)], &[]);
    let inner = compress_to_vec(zero_body.as_slice(), CompressionLevel::Fastest);
    assert!(matches!(
        verify_nup_resource_table_contents(&mut guarded_inner(&inner, 0), &[]),
        Err(NupMetadataError::ResourceTableInvalidEntry(
            "RESTBL entry has zero body size"
        ))
    ));

    let huge_body = build_restbl(
        1,
        16,
        &[],
        &[(b"Tex/Big.bntx", RESOURCE_TABLE_MAX_ENTRY_BODY_BYTES + 1)],
    );
    let inner = compress_to_vec(huge_body.as_slice(), CompressionLevel::Fastest);
    assert!(matches!(
        verify_nup_resource_table_contents(&mut guarded_inner(&inner, 1), &[]),
        Err(NupMetadataError::ResourceTableContentLimit(
            "1 GiB RESTBL entry body size"
        ))
    ));

    for traversal in [
        &b"../secret.bin"[..],
        b"Tex/../secret.bin",
        b"/leading/slash.bin",
        b"Tex\\backslash.bin",
        b"Tex/AUX.bntx",
        b"Tex/temp.part",
    ] {
        let bad = build_restbl(1, 32, &[], &[(traversal, 64)]);
        let inner = compress_to_vec(bad.as_slice(), CompressionLevel::Fastest);
        assert!(
            matches!(
                verify_nup_resource_table_contents(&mut guarded_inner(&inner, 0), &[]),
                Err(NupMetadataError::ResourceTableInvalidPath)
            ),
            "expected invalid path for {traversal:?}"
        );
    }

    let dup_crc = build_restbl(1, 0, &[(0x1234_5678, 16), (0x1234_5678, 32)], &[]);
    let inner = compress_to_vec(dup_crc.as_slice(), CompressionLevel::Fastest);
    assert!(matches!(
        verify_nup_resource_table_contents(&mut guarded_inner(&inner, 1), &[]),
        Err(NupMetadataError::ResourceTableDuplicateEntry)
    ));

    let dup_name = build_restbl(1, 32, &[], &[(b"Tex/A.bntx", 16), (b"tex/a.bntx", 32)]);
    let inner = compress_to_vec(dup_name.as_slice(), CompressionLevel::Fastest);
    assert!(matches!(
        verify_nup_resource_table_contents(&mut guarded_inner(&inner, 0), &[]),
        Err(NupMetadataError::ResourceTableDuplicateEntry)
    ));
}

#[test]
fn still_enforces_nup_record_sha256_checksum_and_trailing_data() {
    let table = build_restbl(1, 16, &[(crc32_ieee(b"a/b"), 16)], &[]);
    let inner = compress_to_vec(table.as_slice(), CompressionLevel::Fastest);

    // Tampered NUP SHA-256.
    let (mut bytes, row, start) = package_with_record(&inner, &inner, 0);
    bytes[row + 32] ^= 1;
    seal(&mut bytes);
    let mut reader = AuditedReader::with_extent(bytes, start, inner.len());
    assert!(matches!(
        verify_nup_resource_table_contents(&mut reader, &["a/b"]),
        Err(NupMetadataError::ResourceTableDigestMismatch)
    ));

    // Tampered inner Zstandard checksum (at EOF after valid RESTBL bytes).
    let mut bad_inner_checksum = inner.clone();
    *bad_inner_checksum.last_mut().unwrap() ^= 1;
    let error =
        verify_nup_resource_table_contents(&mut guarded_inner(&bad_inner_checksum, 0), &["a/b"])
            .unwrap_err();
    assert!(matches!(error, NupMetadataError::ResourceTableFrame(_)));
    assert!(error.to_string().contains("checksum mismatch"), "{error}");

    // Trailing data after inner Zstandard frame.
    let mut inner_trailing = inner;
    inner_trailing.push(0);
    assert!(matches!(
        verify_nup_resource_table_contents(&mut guarded_inner(&inner_trailing, 1), &["a/b"]),
        Err(NupMetadataError::ResourceTableInnerTrailingData)
    ));
}
