use oot_copy::nup::{
    inspect_nup_resource_table, verify_nup_resource_table, NupMetadataError,
    RESOURCE_TABLE_VERIFY_MAX_LOGICAL_BYTES, RESOURCE_TABLE_VERIFY_MAX_STORED_BYTES,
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

#[derive(Clone, Copy)]
enum Shape {
    Correct,
    WrongVersion,
    Missing,
    Duplicate,
    UnreachableRomfs,
    Cycle,
    TableAsDirectory,
    FileAndDirectorySystem,
}

fn fixture(shape: Shape) -> (Vec<u8>, usize, usize) {
    let mut dirs: Vec<(&[u8], Vec<usize>)> = vec![
        (b"root", vec![1, 2]),
        (b"exefs", vec![5]),
        (b"romfs", vec![3]),
        (b"System", vec![4]),
        (b"Resource", vec![]),
    ];
    if matches!(shape, Shape::TableAsDirectory) {
        dirs[4].1.push(5);
        dirs.push((TABLE, vec![]));
    }
    if matches!(shape, Shape::FileAndDirectorySystem) {
        dirs[2].1.push(5);
    }
    let mut files: Vec<&[u8]> = match shape {
        Shape::Missing | Shape::UnreachableRomfs => vec![b"unrelated"],
        Shape::WrongVersion => vec![b"ResourceSizeTable.Product.110.Nin_Ounce_NVN2.rsizetable.zs"],
        Shape::Duplicate => vec![TABLE, TABLE],
        Shape::Correct | Shape::Cycle => vec![TABLE],
        Shape::TableAsDirectory => vec![b"unrelated"],
        Shape::FileAndDirectorySystem => vec![b"System"],
    };
    if matches!(shape, Shape::UnreachableRomfs) {
        dirs.push((b"unused", vec![]));
    }
    let dir_count = dirs.len();
    let file_count = files.len();
    let mut children = Vec::<u32>::new();
    let mut dir_ranges = Vec::new();
    for (index, (_, refs)) in dirs.iter().enumerate() {
        let first = children.len();
        children.extend(refs.iter().map(|&child| child as u32));
        if index == 1 {
            children[first] = (dir_count) as u32;
        }
        if index == 4 {
            for file_index in 0..file_count {
                children.push((dir_count + file_index) as u32);
            }
        }
        dir_ranges.push((first, children.len() - first));
    }
    if matches!(shape, Shape::Cycle) {
        let first = children.len();
        children.push(3); // Resource -> System closes a cycle.
        dir_ranges[4] = (first, 1);
    }
    if matches!(shape, Shape::UnreachableRomfs) {
        children[1] = 5;
    }
    let child_count = children.len();
    let title_start = TOC_HEADER;
    let dirs_start = TOC_HEADER + TITLE;
    let files_start = dirs_start + dir_count * DIR;
    let children_start = files_start + file_count * FILE;
    let names_start = children_start + child_count * 4;
    let mut all_names = Vec::<u8>::new();
    let mut dir_name_fields = Vec::new();
    for (name, _) in &dirs {
        let offset = all_names.len();
        all_names.extend_from_slice(name);
        dir_name_fields.push((offset, name.len()));
    }
    let mut file_name_fields = Vec::new();
    for name in &mut files {
        let offset = all_names.len();
        all_names.extend_from_slice(name);
        file_name_fields.push((offset, name.len()));
    }
    let toc_size = names_start + all_names.len();
    let blob_offset = (HEADER + toc_size).next_multiple_of(16);
    let payload = b"authored-table-payload";
    let mut bytes = vec![0; blob_offset];
    bytes.extend_from_slice(payload);
    let physical_size = bytes.len() as u64;
    bytes[..4].copy_from_slice(b"NUP\x01");
    put_u64(&mut bytes, 0x08, HEADER as u64);
    put_u64(&mut bytes, 0x10, toc_size as u64);
    put_u64(&mut bytes, 0x38, blob_offset as u64);
    put_u64(&mut bytes, 0x40, physical_size);
    let toc = HEADER;
    bytes[toc..toc + 4].copy_from_slice(b"TOC\x01");
    put_u32(&mut bytes, toc + 4, 1);
    put_u64(&mut bytes, toc + 8, dir_count as u64);
    put_u64(&mut bytes, toc + 16, file_count as u64);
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
    let table_file_row = if matches!(shape, Shape::Duplicate) {
        1
    } else {
        0
    };
    for (index, (offset, len)) in file_name_fields.iter().enumerate() {
        let at = toc + files_start + index * FILE;
        put_u32(&mut bytes, at, *offset as u32);
        put_u32(&mut bytes, at + 4, *len as u32);
        put_u64(&mut bytes, at + 8, payload.len() as u64);
        put_u64(&mut bytes, at + 16, blob_offset as u64);
        put_u64(&mut bytes, at + 24, payload.len() as u64);
        bytes[at + 64] = 0;
    }
    for (index, child) in children.into_iter().enumerate() {
        put_u32(&mut bytes, toc + children_start + index * 4, child);
    }
    bytes[toc + names_start..toc + toc_size].copy_from_slice(&all_names);
    seal(&mut bytes);
    (
        bytes,
        toc + files_start + table_file_row * FILE,
        blob_offset,
    )
}

fn seal(bytes: &mut [u8]) {
    let toc_size = u64::from_le_bytes(bytes[0x10..0x18].try_into().unwrap()) as usize;
    let digest = Sha256::digest(&bytes[HEADER..HEADER + toc_size]);
    bytes[0x18..0x38].copy_from_slice(&digest);
}

#[test]
fn verifies_required_versioned_table_metadata_without_reading_payload() {
    let (package, _, payload) = fixture(Shape::Correct);
    let toc_start = HEADER as u64;
    let toc_end = toc_start + u64::from_le_bytes(package[0x10..0x18].try_into().unwrap());
    let mut reader = AuditedReader::new(package, payload as u64);
    let table = inspect_nup_resource_table(&mut reader).unwrap();
    assert_eq!(table.update.program_id, PROGRAM);
    assert_eq!(table.update.version, UPDATE);
    assert!(table.logical_size > 0);
    assert!(table.stored_size > 0);
    assert_eq!(table.codec, 0);
    assert_eq!(reader.toc_reads, vec![(toc_start, toc_end)]);
    assert!(reader.payload_reads.is_empty());
}

#[test]
fn rejects_missing_wrong_version_duplicate_unreachable_and_cyclic_tables() {
    for (shape, expected) in [
        (Shape::Missing, "missing"),
        (Shape::WrongVersion, "missing"),
        (Shape::Duplicate, "duplicate"),
        (Shape::UnreachableRomfs, "unreachable"),
        (Shape::Cycle, "cycle"),
        (Shape::TableAsDirectory, "duplicate"),
        (Shape::FileAndDirectorySystem, "ambiguous"),
    ] {
        let (package, _, payload) = fixture(shape);
        let mut reader = AuditedReader::new(package, payload as u64);
        let error = inspect_nup_resource_table(&mut reader).unwrap_err();
        match expected {
            "missing" => assert!(matches!(error, NupMetadataError::MissingResourceTable)),
            "duplicate" => assert!(matches!(error, NupMetadataError::DuplicateResourceTable)),
            "ambiguous" => assert!(matches!(
                error,
                NupMetadataError::Invalid("selected RomFS path is ambiguous")
            )),
            "unreachable" => assert!(
                matches!(
                    error,
                    NupMetadataError::Invalid(
                        "selected RomFS is not reachable from the title root"
                    )
                ),
                "{error:?}"
            ),
            "cycle" => assert!(matches!(
                error,
                NupMetadataError::Invalid("directory cycle in selected title")
            )),
            _ => unreachable!(),
        }
        assert!(reader.payload_reads.is_empty());
    }
}

#[test]
fn rejects_shared_exefs_and_romfs_directory_before_payload_read() {
    let (mut aliased, _, payload) = fixture(Shape::Correct);
    let title = HEADER + TOC_HEADER;
    let romfs = u32::from_le_bytes(aliased[title + 16..title + 20].try_into().unwrap());
    put_u32(&mut aliased, title + 12, romfs);
    seal(&mut aliased);
    let mut reader = AuditedReader::new(aliased, payload as u64);
    assert!(matches!(
        inspect_nup_resource_table(&mut reader),
        Err(NupMetadataError::Invalid(
            "selected ExeFS and RomFS refer to the same directory"
        ))
    ));
    assert!(reader.payload_reads.is_empty());
}

#[test]
fn rejects_bad_table_extent_codec_and_record_flags_before_payload_read() {
    for (field_offset, value) in [(8, 0), (16, 0), (16, 0x81), (24, 0), (24, u64::MAX)] {
        let (mut bad_extent, row, payload) = fixture(Shape::Correct);
        put_u64(&mut bad_extent, row + field_offset, value);
        seal(&mut bad_extent);
        let mut reader = AuditedReader::new(bad_extent, payload as u64);
        assert!(matches!(
            inspect_nup_resource_table(&mut reader),
            Err(NupMetadataError::Invalid(
                "resource table extent has invalid sizes, alignment or physical bounds"
            ))
        ));
        assert!(reader.payload_reads.is_empty());
    }

    for (offset, value) in [(64, 2), (65, 1), (66, 1)] {
        let (mut invalid, row, payload) = fixture(Shape::Correct);
        invalid[row + offset] = value;
        seal(&mut invalid);
        let mut reader = AuditedReader::new(invalid, payload as u64);
        let result = inspect_nup_resource_table(&mut reader);
        if offset == 64 {
            assert!(matches!(
                result,
                Err(NupMetadataError::UnsupportedResourceTableCodec { codec: 2 })
            ));
        } else {
            assert!(matches!(
                result,
                Err(NupMetadataError::Invalid(
                    "resource table record has unsupported flags or reserved bytes"
                ))
            ));
        }
        assert!(reader.payload_reads.is_empty());
    }
}

const TINY_FRAME: [u8; 12] = [
    0x28, 0xb5, 0x2f, 0xfd, 0x20, 3, 0x19, 0, 0, b'a', b'b', b'c',
];

fn record(stored: &[u8], logical: &[u8], codec: u8) -> (Vec<u8>, usize, usize) {
    let (mut bytes, row, start) = fixture(Shape::Correct);
    bytes.truncate(start);
    bytes.extend_from_slice(stored);
    bytes.extend_from_slice(b"unrelated bytes outside the selected extent");
    let end = bytes.len() as u64;
    put_u64(&mut bytes, 0x40, end);
    put_u64(&mut bytes, row + 8, logical.len() as u64);
    put_u64(&mut bytes, row + 24, stored.len() as u64);
    bytes[row + 32..row + 64].copy_from_slice(&Sha256::digest(logical));
    bytes[row + 64] = codec;
    seal(&mut bytes);
    (bytes, row, start)
}

fn guarded_record(stored: &[u8], logical: &[u8], codec: u8) -> AuditedReader {
    let (bytes, _, start) = record(stored, logical, codec);
    AuditedReader::with_extent(bytes, start, stored.len())
}

fn assert_frame_error(reader: &mut AuditedReader, diagnostic: &str) {
    let error = verify_nup_resource_table(reader).unwrap_err();
    assert!(matches!(error, NupMetadataError::ResourceTableFrame(_)));
    assert!(error.to_string().contains(diagnostic), "{error}");
}

#[test]
fn verifies_raw_and_outer_zstandard_records_with_exact_payload_reads() {
    let decoded = b"authored resource table bytes only".repeat(6_000);
    let checksummed = compress_to_vec(decoded.as_slice(), CompressionLevel::Fastest);
    let empty = [0x28, 0xb5, 0x2f, 0xfd, 0x20, 0, 1, 0, 0];
    for (logical, decoded_len) in [
        (&TINY_FRAME[..], 3),
        (&checksummed, decoded.len()),
        (&empty, 0),
    ] {
        for (codec, stored) in [
            (0, logical.to_vec()),
            (1, compress_to_vec(logical, CompressionLevel::Fastest)),
        ] {
            let mut reader = guarded_record(&stored, logical, codec);
            let result = verify_nup_resource_table(&mut reader).unwrap();
            assert_eq!(result.update.program_id, PROGRAM);
            assert_eq!(result.logical_size, logical.len() as u64);
            assert_eq!(result.stored_size, stored.len() as u64);
            assert_eq!(result.inner_logical_size, decoded_len as u64);
            assert_eq!(result.sha256, <[u8; 32]>::from(Sha256::digest(logical)));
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
fn rejects_bad_record_digest_and_outer_logical_length() {
    let (mut bytes, row, start) = record(&TINY_FRAME, &TINY_FRAME, 0);
    bytes[row + 32] ^= 1;
    seal(&mut bytes);
    let mut reader = AuditedReader::with_extent(bytes, start, TINY_FRAME.len());
    assert!(matches!(
        verify_nup_resource_table(&mut reader),
        Err(NupMetadataError::ResourceTableDigestMismatch)
    ));

    let stored = compress_to_vec(TINY_FRAME.as_slice(), CompressionLevel::Fastest);
    let (mut bytes, row, start) = record(&stored, &TINY_FRAME, 1);
    for wrong_size in [TINY_FRAME.len() - 1, TINY_FRAME.len() + 1] {
        put_u64(&mut bytes, row + 8, wrong_size as u64);
        seal(&mut bytes);
        let mut reader = AuditedReader::with_extent(bytes.clone(), start, stored.len());
        assert_frame_error(&mut reader, "outer Zstandard frame");
    }
}

#[test]
fn rejects_bad_checksums_at_both_layers() {
    let mut invalid_inner =
        compress_to_vec(b"authored inner".as_slice(), CompressionLevel::Fastest);
    *invalid_inner.last_mut().unwrap() ^= 1;
    assert_frame_error(
        &mut guarded_record(&invalid_inner, &invalid_inner, 0),
        "inner Zstandard frame: Zstandard checksum mismatch",
    );
    let mut invalid_outer = compress_to_vec(TINY_FRAME.as_slice(), CompressionLevel::Fastest);
    *invalid_outer.last_mut().unwrap() ^= 1;
    assert_frame_error(
        &mut guarded_record(&invalid_outer, &TINY_FRAME, 1),
        "outer Zstandard frame: Zstandard checksum mismatch",
    );
}

#[test]
fn rejects_invalid_inner_header_and_declared_sizes() {
    for (offset, value) in [(0, 0), (4, 0x28), (5, 0), (5, 2), (5, 4)] {
        let mut invalid_inner = TINY_FRAME;
        invalid_inner[offset] = value;
        assert_frame_error(
            &mut guarded_record(&invalid_inner, &invalid_inner, 0),
            "inner Zstandard frame",
        );
    }
}

#[test]
fn rejects_nonzero_reserved_sequence_mode_bits_in_inner_frame() {
    // Python zstandard 0.25.0 authored a valid checksummed frame for
    // `b"ABCD" * 128`. The modes byte follows the one-sequence count at 0x0f.
    let valid = [
        0x28, 0xb5, 0x2f, 0xfd, 0x64, 0x00, 0x01, 0x5d, 0x00, 0x00, 0x20, 0x41, 0x42, 0x43, 0x44,
        0x01, 0x00, 0xf9, 0xab, 0x8e, 0x08, 0x94, 0x4e, 0xfe, 0xa4,
    ];
    let mut reader = guarded_record(&valid, &valid, 0);
    let verified = verify_nup_resource_table(&mut reader).unwrap();
    assert_eq!(verified.inner_logical_size, 512);

    for reserved_bits in 1..=3 {
        let mut malformed = valid;
        malformed[16] = reserved_bits;
        assert_frame_error(
            &mut guarded_record(&malformed, &malformed, 0),
            "ReservedModeBits",
        );
    }
}

#[test]
fn rejects_compressed_block_larger_than_the_frame_window() {
    // A single-segment frame declares three bytes but stores a five-byte
    // compressed block containing three literals and no sequences.
    let frame = [
        0x28, 0xb5, 0x2f, 0xfd, 0x20, 3, 0x2d, 0, 0, 0x18, b'a', b'b', b'c', 0,
    ];
    assert_frame_error(
        &mut guarded_record(&frame, &frame, 0),
        "block size exceeds the frame limit",
    );
}

fn rle_literals_only_frame(window_descriptor: u8, literal_bytes: usize) -> Vec<u8> {
    let block_size = 5;
    let block_header = ((block_size as u32) * 8) | 5; // last compressed block
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0, window_descriptor];
    frame.extend_from_slice(&block_header.to_le_bytes()[..3]);
    // RLE literals, 20-bit regenerated size, one repeated byte, zero sequences.
    frame.extend_from_slice(&[
        0x0d | (((literal_bytes & 0x0f) as u8) << 4),
        (literal_bytes >> 4) as u8,
        (literal_bytes >> 12) as u8,
    ]);
    frame.push(b'x');
    frame.push(0); // zero sequences
    frame
}

#[test]
fn rejects_literals_only_block_decoding_past_window_and_accepts_control() {
    // A 1 KiB window cannot contain a 1,536-byte decoded block, even though
    // the stored compressed block is small.
    let oversized = rle_literals_only_frame(0, 1_536);
    assert_frame_error(
        &mut guarded_record(&oversized, &oversized, 0),
        "DecompressedSizeTooLarge { max: 1024, at_least: 1536 }",
    );
    assert_frame_error(
        &mut guarded_record(&oversized, &oversized, 1),
        "DecompressedSizeTooLarge { max: 1024, at_least: 1536 }",
    );

    // The same block is valid with a 2 KiB window.
    let valid = rle_literals_only_frame(8, 1_536);
    let result = verify_nup_resource_table(&mut guarded_record(&valid, &valid, 0)).unwrap();
    assert_eq!(result.inner_logical_size, 1_536);
    let outer = compress_to_vec(valid.as_slice(), CompressionLevel::Fastest);
    let outer_result = verify_nup_resource_table(&mut guarded_record(&outer, &valid, 1)).unwrap();
    assert_eq!(outer_result.inner_logical_size, 1_536);
}

#[test]
fn rejects_truncation_and_trailing_data_without_reading_neighbor_bytes() {
    let stored = compress_to_vec(TINY_FRAME.as_slice(), CompressionLevel::Fastest);
    for cut in [1, 5, stored.len() - 1] {
        assert_frame_error(
            &mut guarded_record(&stored[..cut], &TINY_FRAME, 1),
            "outer Zstandard frame",
        );
    }
    for cut in [1, 5, TINY_FRAME.len() - 1] {
        let inner = &TINY_FRAME[..cut];
        assert_frame_error(
            &mut guarded_record(inner, inner, 0),
            "inner Zstandard frame",
        );
    }
    for suffix in [&[0][..], &TINY_FRAME[..]] {
        let inner = [&TINY_FRAME[..], suffix].concat();
        assert!(matches!(
            verify_nup_resource_table(&mut guarded_record(&inner, &inner, 0)),
            Err(NupMetadataError::ResourceTableInnerTrailingData)
        ));
        let outer = [&stored[..], suffix].concat();
        assert!(matches!(
            verify_nup_resource_table(&mut guarded_record(&outer, &TINY_FRAME, 1)),
            Err(NupMetadataError::ResourceTableOuterTrailingData)
        ));
    }
}

#[test]
fn rejects_record_limits_before_payload_and_frame_window_and_block_limits() {
    for (field, value, limit) in [
        (
            8,
            RESOURCE_TABLE_VERIFY_MAX_LOGICAL_BYTES + 1,
            "64 MiB logical record",
        ),
        (
            24,
            RESOURCE_TABLE_VERIFY_MAX_STORED_BYTES + 1,
            "64 MiB stored record",
        ),
    ] {
        let (mut bytes, row, start) = record(&[0], &TINY_FRAME, 1);
        put_u64(&mut bytes, row + field, value);
        put_u64(&mut bytes, 0x40, start as u64 + value);
        seal(&mut bytes);
        let mut reader = AuditedReader::new(bytes, start as u64);
        reader.reported_end = Some(start as u64 + value);
        assert!(matches!(
            verify_nup_resource_table(&mut reader),
            Err(NupMetadataError::ResourceTableLimit(found)) if found == limit
        ));
        assert!(reader.payload_reads.is_empty());
    }
    let mut large_window = vec![0x28, 0xb5, 0x2f, 0xfd, 0, 0x88];
    large_window.extend_from_slice(&TINY_FRAME[6..]);
    assert_frame_error(
        &mut guarded_record(&large_window, &large_window, 0),
        "window",
    );
    let mut large_output = vec![0x28, 0xb5, 0x2f, 0xfd, 0x80, 0];
    large_output.extend_from_slice(&(1024_u32 * 1024 * 1024 + 1).to_le_bytes());
    large_output.extend_from_slice(&[1, 0, 0]);
    assert_frame_error(
        &mut guarded_record(&large_output, &large_output, 0),
        "declared content size exceeds the limit",
    );
    let mut many_blocks = vec![0x28, 0xb5, 0x2f, 0xfd, 0, 0];
    many_blocks.resize(many_blocks.len() + 3 * 65_536, 0);
    many_blocks.extend_from_slice(&[1, 0, 0]);
    assert_frame_error(
        &mut guarded_record(&many_blocks, &many_blocks, 0),
        "65,536 Zstandard block limit",
    );
}

struct AuditedReader {
    cursor: Cursor<Vec<u8>>,
    payload_start: u64,
    payload_end: u64,
    reported_end: Option<u64>,
    toc_reads: Vec<(u64, u64)>,
    payload_reads: Vec<(u64, u64)>,
}

impl AuditedReader {
    fn new(bytes: Vec<u8>, payload_start: u64) -> Self {
        Self {
            cursor: Cursor::new(bytes),
            payload_start,
            payload_end: payload_start,
            reported_end: None,
            toc_reads: Vec::new(),
            payload_reads: Vec::new(),
        }
    }
}

impl AuditedReader {
    fn with_extent(bytes: Vec<u8>, start: usize, size: usize) -> Self {
        let mut reader = Self::new(bytes, start as u64);
        reader.payload_end = (start + size) as u64;
        reader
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
        if start < self.payload_start && end > HEADER as u64 {
            self.toc_reads
                .push((start.max(HEADER as u64), end.min(self.payload_start)));
        }
        if start >= self.payload_start && count > 0 {
            self.payload_reads.push((start, end));
        }
        Ok(count as usize)
    }
}

impl Seek for AuditedReader {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        if let (SeekFrom::End(0), Some(end)) = (position, self.reported_end) {
            self.cursor.set_position(end);
            return Ok(end);
        }
        self.cursor.seek(position)
    }
}
