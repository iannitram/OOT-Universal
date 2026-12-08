use oot_copy::nup::{
    verify_nup_romfs_assets, NupMetadataError, ROMFS_ASSETS_MAX_COUNT,
    ROMFS_ASSETS_MAX_LOGICAL_BYTES,
};
use ruzstd::encoding::{compress_to_vec, CompressionLevel};
use sha2::{Digest, Sha256};
use std::io::{self, Cursor, Read, Seek, SeekFrom};

const PROGRAM: u64 = 0x0400_4860_24de_c000;
const VERSION: u32 = 131_072;
const HEADER: usize = 0x80;
const TOC_HEADER: usize = 0x30;
const TITLE: usize = 0x40;
const DIR: usize = 24;
const FILE: usize = 80;
const TITLE_COUNT: usize = 2;
const DIR_COUNT: usize = 10;
const FILE_COUNT: usize = 4;

struct FileEntry {
    name: &'static [u8],
    logical: Vec<u8>,
    stored: Vec<u8>,
    codec: u8,
}

struct Fixture {
    bytes: Vec<u8>,
    extents: Vec<(u64, u64)>,
    blob: u64,
    file_rows: Vec<usize>,
    dir_names: Vec<(usize, usize)>,
}

fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn get64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

fn file_table_start() -> usize {
    HEADER + TOC_HEADER + TITLE_COUNT * TITLE + DIR_COUNT * DIR
}

fn fixture() -> Fixture {
    let world = b"authored world asset".to_vec();
    let mut voice = Vec::with_capacity(300_000);
    for i in 0..300_000usize {
        voice.push(((i.wrapping_mul(73) ^ (i >> 3) ^ 0xa5) & 0xff) as u8);
    }
    let unused = b"unrequested sibling".to_vec();
    let other_title = b"asset in another title root".to_vec();
    let files = vec![
        FileEntry {
            name: b"World.bin",
            stored: world.clone(),
            logical: world,
            codec: 0,
        },
        FileEntry {
            name: b"world.bin",
            stored: compress_to_vec(Cursor::new(&voice), CompressionLevel::Fastest),
            logical: voice,
            codec: 1,
        },
        FileEntry {
            name: b"unused.bin",
            stored: unused.clone(),
            logical: unused,
            codec: 0,
        },
        FileEntry {
            name: b"secret.bin",
            stored: other_title.clone(),
            logical: other_title,
            codec: 0,
        },
    ];

    let dirs: [(&[u8], Vec<u32>); DIR_COUNT] = [
        (b"root", vec![1, 2]),
        (b"exefs", vec![]),
        (b"romfs", vec![3, 4, 5]),
        (b"Pack", vec![10]),
        (b"Audio", vec![11]),
        (b"Other", vec![12]),
        (b"other-root", vec![7, 8]),
        (b"other-exefs", vec![]),
        (b"other-romfs", vec![9]),
        (b"AltPack", vec![13]),
    ];
    let children: Vec<u32> = dirs
        .iter()
        .flat_map(|(_, children)| children.iter().copied())
        .collect();

    let titles_start = TOC_HEADER;
    let dirs_start = titles_start + TITLE_COUNT * TITLE;
    let files_start = dirs_start + DIR_COUNT * DIR;
    let children_start = files_start + FILE_COUNT * FILE;
    let names_start = children_start + children.len() * 4;
    let mut all_names = Vec::new();
    let mut dir_name_fields = Vec::new();
    for (name, _) in &dirs {
        let start = all_names.len();
        all_names.extend_from_slice(name);
        dir_name_fields.push((start, name.len()));
    }
    let mut file_name_fields = Vec::new();
    for file in &files {
        let start = all_names.len();
        all_names.extend_from_slice(file.name);
        file_name_fields.push((start, file.name.len()));
    }
    let toc_size = names_start + all_names.len();
    let blob = (HEADER + toc_size).next_multiple_of(16);
    let mut bytes = vec![0; blob];
    let mut extents = Vec::new();
    for file in &files {
        while !bytes.len().is_multiple_of(16) {
            bytes.push(0);
        }
        let offset = bytes.len() as u64;
        bytes.extend_from_slice(&file.stored);
        extents.push((offset, file.stored.len() as u64));
    }
    let physical_size = bytes.len() as u64;

    bytes[..4].copy_from_slice(b"NUP\x01");
    put64(&mut bytes, 0x08, HEADER as u64);
    put64(&mut bytes, 0x10, toc_size as u64);
    put64(&mut bytes, 0x38, blob as u64);
    put64(&mut bytes, 0x40, physical_size);
    let toc = HEADER;
    bytes[toc..toc + 4].copy_from_slice(b"TOC\x01");
    put32(&mut bytes, toc + 4, TITLE_COUNT as u32);
    put64(&mut bytes, toc + 8, DIR_COUNT as u64);
    put64(&mut bytes, toc + 16, FILE_COUNT as u64);
    put64(&mut bytes, toc + 24, names_start as u64);
    put64(&mut bytes, toc + 32, all_names.len() as u64);

    let title = toc + titles_start;
    put64(&mut bytes, title, PROGRAM);
    put32(&mut bytes, title + 8, 0);
    put32(&mut bytes, title + 12, 1);
    put32(&mut bytes, title + 16, 2);
    put32(&mut bytes, title + 20, VERSION);
    let other_title = title + TITLE;
    put64(&mut bytes, other_title, 0x0100_0000_0000_0001);
    put32(&mut bytes, other_title + 8, 6);
    put32(&mut bytes, other_title + 12, 7);
    put32(&mut bytes, other_title + 16, 8);
    put32(&mut bytes, other_title + 20, 1);

    let mut first_child = 0u32;
    for (index, ((_, children), (name_offset, name_len))) in
        dirs.iter().zip(&dir_name_fields).enumerate()
    {
        let at = toc + dirs_start + index * DIR;
        put32(&mut bytes, at, *name_offset as u32);
        put32(&mut bytes, at + 4, *name_len as u32);
        put32(&mut bytes, at + 8, first_child);
        put32(&mut bytes, at + 12, children.len() as u32);
        first_child += children.len() as u32;
    }
    for (index, child) in children.iter().enumerate() {
        put32(&mut bytes, toc + children_start + index * 4, *child);
    }
    let mut file_rows = Vec::new();
    let mut name_rows = Vec::new();
    for (index, (file, (name_offset, name_len))) in files.iter().zip(&file_name_fields).enumerate()
    {
        let at = toc + files_start + index * FILE;
        file_rows.push(at);
        name_rows.push((*name_offset, *name_len));
        put32(&mut bytes, at, *name_offset as u32);
        put32(&mut bytes, at + 4, *name_len as u32);
        put64(&mut bytes, at + 8, file.logical.len() as u64);
        put64(&mut bytes, at + 16, extents[index].0);
        put64(&mut bytes, at + 24, extents[index].1);
        bytes[at + 32..at + 64].copy_from_slice(&Sha256::digest(&file.logical));
        bytes[at + 64] = file.codec;
    }
    bytes[toc + names_start..toc + toc_size].copy_from_slice(&all_names);
    seal(&mut bytes);
    Fixture {
        bytes,
        extents,
        blob: blob as u64,
        file_rows,
        dir_names: dir_name_fields,
    }
}

fn seal(bytes: &mut [u8]) {
    let toc_len = get64(bytes, 0x10) as usize;
    let digest = Sha256::digest(&bytes[HEADER..HEADER + toc_len]);
    bytes[0x18..0x38].copy_from_slice(&digest);
}

fn update_file_record(bytes: &mut [u8], index: usize, offset: usize, value: u64) {
    let row = file_table_start() + index * FILE;
    put64(bytes, row + offset, value);
    seal(bytes);
}

fn update_file_byte(bytes: &mut [u8], index: usize, offset: usize, value: u8) {
    let row = file_table_start() + index * FILE;
    bytes[row + offset] = value;
    seal(bytes);
}

fn replace_compressed_asset(fixture: &mut Fixture, index: usize, logical: &[u8], frame: &[u8]) {
    while !fixture.bytes.len().is_multiple_of(16) {
        fixture.bytes.push(0);
    }
    let start = fixture.bytes.len() as u64;
    fixture.bytes.extend_from_slice(frame);
    let row = fixture.file_rows[index];
    put64(&mut fixture.bytes, row + 8, logical.len() as u64);
    put64(&mut fixture.bytes, row + 16, start);
    put64(&mut fixture.bytes, row + 24, frame.len() as u64);
    fixture.bytes[row + 32..row + 64].copy_from_slice(&Sha256::digest(logical));
    fixture.bytes[row + 64] = 1;
    let physical_size = fixture.bytes.len() as u64;
    put64(&mut fixture.bytes, 0x40, physical_size);
    fixture.extents[index] = (start, frame.len() as u64);
    seal(&mut fixture.bytes);
}

fn replace_name(bytes: &mut [u8], field: (usize, usize), replacement: &[u8]) {
    assert!(replacement.len() <= field.1);
    let toc_names = get64(bytes, HEADER + 0x18) as usize;
    bytes[HEADER + toc_names + field.0..HEADER + toc_names + field.0 + field.1].fill(0);
    bytes[HEADER + toc_names + field.0..HEADER + toc_names + field.0 + replacement.len()]
        .copy_from_slice(replacement);
    seal(bytes);
}

fn raw_zstd(payload: &[u8], checksum: Option<[u8; 4]>) -> Vec<u8> {
    assert!(payload.len() <= 0x1f_ffff);
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd];
    match checksum {
        Some(_) if payload.len() <= 255 => {
            frame.push(0x24);
            frame.push(payload.len() as u8);
        }
        Some(_) => {
            frame.push(0xa4);
            frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        }
        None if payload.len() <= 255 => {
            frame.push(0x20);
            frame.push(payload.len() as u8);
        }
        None => {
            frame.push(0xa0);
            frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        }
    }
    let block_header = ((payload.len() as u32) << 3) | 1;
    frame.extend_from_slice(&block_header.to_le_bytes()[..3]);
    frame.extend_from_slice(payload);
    if let Some(checksum) = checksum {
        frame.extend_from_slice(&checksum);
    }
    frame
}

struct GuardedReader {
    cursor: Cursor<Vec<u8>>,
    blob: u64,
    allowed: Vec<(u64, u64)>,
    reads: Vec<(u64, u64)>,
    toc: (u64, u64),
    toc_read_bytes: u64,
    virtual_size: Option<u64>,
}

impl GuardedReader {
    fn new(fixture: Fixture, allowed_indexes: &[usize]) -> Self {
        let toc = (HEADER as u64, HEADER as u64 + get64(&fixture.bytes, 0x10));
        let allowed = allowed_indexes
            .iter()
            .map(|&index| {
                let (start, len) = fixture.extents[index];
                (start, start + len)
            })
            .collect();
        Self {
            cursor: Cursor::new(fixture.bytes),
            blob: fixture.blob,
            allowed,
            reads: Vec::new(),
            toc,
            toc_read_bytes: 0,
            virtual_size: None,
        }
    }

    fn with_virtual_size(fixture: Fixture, size: u64, allowed_indexes: &[usize]) -> Self {
        let mut reader = Self::new(fixture, allowed_indexes);
        reader.virtual_size = Some(size);
        reader
    }

    fn into_reads(self) -> (Vec<(u64, u64)>, u64) {
        (self.reads, self.toc_read_bytes)
    }
}

impl Read for GuardedReader {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let start = self.cursor.position();
        let requested_end = start.saturating_add(output.len() as u64);
        if requested_end > self.blob {
            let allowed = self
                .allowed
                .iter()
                .any(|&(a, b)| start >= a && requested_end <= b);
            if !allowed {
                return Err(io::Error::other("guarded unrelated payload read"));
            }
        }
        let count = self.cursor.read(output)? as u64;
        let end = start + count;
        if start >= self.blob && count > 0 {
            self.reads.push((start, end));
        }
        let overlap_start = start.max(self.toc.0);
        let overlap_end = end.min(self.toc.1);
        if overlap_start < overlap_end {
            self.toc_read_bytes += overlap_end - overlap_start;
        }
        Ok(count as usize)
    }
}

impl Seek for GuardedReader {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        if let (Some(size), SeekFrom::End(0)) = (self.virtual_size, position) {
            return Ok(size);
        }
        self.cursor.seek(position)
    }
}

fn many_block_frame(block_count: usize) -> (Vec<u8>, Vec<u8>) {
    let logical = vec![0x5a; block_count];
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x40];
    for (index, byte) in logical.iter().enumerate() {
        let last = u32::from(index + 1 == block_count);
        let header = (1u32 << 3) | last;
        frame.extend_from_slice(&header.to_le_bytes()[..3]);
        frame.push(*byte);
    }
    (logical, frame)
}

fn good_paths() -> [&'static str; 2] {
    ["Pack/World.bin", "Audio/world.bin"]
}

#[test]
fn verifies_nested_raw_and_compressed_assets_from_one_checked_toc() {
    let fixture = fixture();
    let toc_size = get64(&fixture.bytes, 0x10);
    let expected_stored = fixture.extents[0].1 + fixture.extents[1].1;
    let mut reader = GuardedReader::new(fixture, &[0, 1]);
    let result = verify_nup_romfs_assets(&mut reader, &good_paths()).unwrap();
    assert_eq!(result.asset_count, 2);
    assert_eq!(result.compressed_asset_count, 1);
    assert_eq!(result.stored_bytes, expected_stored);
    assert_eq!(result.logical_bytes, 20 + 300_000);
    let (reads, toc_read_bytes) = reader.into_reads();
    assert_eq!(toc_read_bytes, toc_size);
    assert!(!reads.is_empty());
}

#[test]
fn reads_complete_selected_compressed_record_and_rejects_late_corruption() {
    let mut fixture = fixture();
    let (start, len) = fixture.extents[1];
    let corrupt_at = (start + len - 2) as usize;
    fixture.bytes[corrupt_at] ^= 0x40;
    let mut reader = GuardedReader::new(fixture, &[1]);
    let error = verify_nup_romfs_assets(&mut reader, &["Audio/world.bin"]).unwrap_err();
    assert!(matches!(
        error,
        NupMetadataError::RomFsAssetFrame(_) | NupMetadataError::RomFsAssetDigestMismatch
    ));
    assert!(reader.reads.iter().any(|&(_, end)| end > start + 96));
}

#[test]
fn enforces_aggregate_blocks_and_window_before_unbounded_decode_work() {
    let mut package = fixture();
    let (first_logical, first_frame) = many_block_frame(32_769);
    replace_compressed_asset(&mut package, 0, &first_logical, &first_frame);
    let (second_logical, second_frame) = many_block_frame(32_769);
    replace_compressed_asset(&mut package, 1, &second_logical, &second_frame);
    let first_start = package.extents[0].0;
    let second_start = package.extents[1].0;
    let mut reader = GuardedReader::new(package, &[0, 1]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["Pack/World.bin", "Audio/world.bin"]),
        Err(NupMetadataError::RomFsAssetLimit(
            "65,536 aggregate Zstandard blocks"
        ))
    ));
    assert!(reader
        .reads
        .iter()
        .any(|&(start, end)| start <= first_start && end > first_start));
    assert!(reader
        .reads
        .iter()
        .any(|&(start, end)| start <= second_start && end > second_start));

    let mut oversized_window = fixture();
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0x00, 0x88];
    frame.extend_from_slice(&[0x09, 0x00, 0x00, 0x5a]);
    replace_compressed_asset(&mut oversized_window, 1, b"z", &frame);
    let start = oversized_window.extents[1].0;
    let mut reader = GuardedReader::new(oversized_window, &[1]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["Audio/world.bin"]),
        Err(NupMetadataError::RomFsAssetLimit("64 MiB decoder window"))
    ));
    assert!(reader.reads.iter().all(|&(_, end)| end <= start + 6));
}

#[test]
fn rejects_record_hash_size_checksum_trailing_and_truncated_frames() {
    let mut hash = fixture();
    hash.bytes[hash.file_rows[0] + 32] ^= 1;
    seal(&mut hash.bytes);
    let mut reader = GuardedReader::new(hash, &[0]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["Pack/World.bin"]),
        Err(NupMetadataError::RomFsAssetDigestMismatch)
    ));

    let mut size = fixture();
    update_file_record(&mut size.bytes, 1, 8, 300_001);
    let mut reader = GuardedReader::new(size, &[1]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["Audio/world.bin"]),
        Err(NupMetadataError::RomFsAssetFrame(_))
    ));

    let payload = b"asset frame with deliberately bad checksum";
    let mut checksum = fixture();
    let frame = raw_zstd(payload, Some([0, 0, 0, 0]));
    replace_compressed_asset(&mut checksum, 1, payload, &frame);
    let mut reader = GuardedReader::new(checksum, &[1]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["Audio/world.bin"]),
        Err(NupMetadataError::RomFsAssetFrame(_))
    ));

    let mut trailing = fixture();
    let (start, len) = trailing.extents[1];
    put64(&mut trailing.bytes, trailing.file_rows[1] + 24, len + 1);
    seal(&mut trailing.bytes);
    trailing.extents[1].1 += 1;
    let mut reader = GuardedReader::new(trailing, &[1]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["Audio/world.bin"]),
        Err(NupMetadataError::RomFsAssetFrame(_))
    ));
    assert!(reader.reads.iter().any(|&(_, end)| end > start));

    let mut truncated = fixture();
    let (_, len) = truncated.extents[1];
    put64(&mut truncated.bytes, truncated.file_rows[1] + 24, len - 1);
    seal(&mut truncated.bytes);
    truncated.extents[1].1 -= 1;
    let mut reader = GuardedReader::new(truncated, &[1]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["Audio/world.bin"]),
        Err(NupMetadataError::RomFsAssetFrame(_))
    ));
}

#[test]
fn rejects_unsafe_path_duplicates_collisions_missing_and_other_title_paths() {
    let invalid = [
        "",
        "/Pack/World.bin",
        "Pack//World.bin",
        "Pack/../x",
        "Pack\\x",
        "CON/file",
    ];
    for path in invalid {
        let mut reader = GuardedReader::new(fixture(), &[]);
        assert!(
            matches!(
                verify_nup_romfs_assets(&mut reader, &[path]),
                Err(NupMetadataError::RomFsAssetInvalidPath)
                    | Err(NupMetadataError::RomFsAssetLimit(_))
            ),
            "{path}"
        );
        assert!(reader.reads.is_empty());
    }

    let mut reader = GuardedReader::new(fixture(), &[]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["Pack/World.bin", "Pack/World.bin"]),
        Err(NupMetadataError::RomFsAssetDuplicateRequest)
    ));
    assert!(reader.reads.is_empty());

    for paths in [
        vec!["Pack/World.bin", "pack/other.bin"],
        vec!["Pack", "Pack/World.bin"],
    ] {
        let mut reader = GuardedReader::new(fixture(), &[]);
        assert!(matches!(
            verify_nup_romfs_assets(&mut reader, &paths),
            Err(NupMetadataError::RomFsAssetPathCollision)
        ));
        assert!(reader.reads.is_empty());
    }

    let mut reader = GuardedReader::new(fixture(), &[]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["AltPack/secret.bin"]),
        Err(NupMetadataError::RomFsAssetMissing)
    ));
    assert!(reader.reads.is_empty());
}

#[test]
fn rejects_case_colliding_and_ambiguous_selected_tree_names() {
    let mut collision = fixture();
    let audio_field = collision.dir_names[4];
    replace_name(&mut collision.bytes, audio_field, b"pAck");
    let dirs_start = HEADER + TOC_HEADER + TITLE_COUNT * TITLE;
    put32(&mut collision.bytes, dirs_start + 4 * DIR + 4, 4);
    seal(&mut collision.bytes);
    let mut reader = GuardedReader::new(collision, &[]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["Pack/World.bin"]),
        Err(NupMetadataError::RomFsAssetPathCollision)
    ));

    let mut duplicate = fixture();
    let other_field = duplicate.dir_names[5];
    replace_name(&mut duplicate.bytes, other_field, b"Pack");
    let dirs_start = HEADER + TOC_HEADER + TITLE_COUNT * TITLE;
    put32(&mut duplicate.bytes, dirs_start + 5 * DIR + 4, 4);
    seal(&mut duplicate.bytes);
    let mut reader = GuardedReader::new(duplicate, &[]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["Pack/World.bin"]),
        Err(NupMetadataError::RomFsAssetPathCollision)
    ));
}

#[test]
fn rejects_requested_file_rows_linked_from_multiple_selected_tree_parents() {
    let mut aliased = fixture();
    let children_start = file_table_start() + FILE_COUNT * FILE;
    // The selected RomFS's Other directory now references Pack/World.bin's
    // same file-table row as a second parent alias.
    put32(&mut aliased.bytes, children_start + 7 * 4, DIR_COUNT as u32);
    seal(&mut aliased.bytes);

    let mut reader = GuardedReader::new(aliased, &[]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["Pack/World.bin"]),
        Err(NupMetadataError::RomFsAssetAmbiguous)
    ));
    assert!(reader.reads.is_empty());
}

#[test]
fn refuses_count_and_record_budgets_before_selected_payload_reads() {
    let too_many: Vec<String> = (0..=ROMFS_ASSETS_MAX_COUNT)
        .map(|index| format!("Asset{index}.bin"))
        .collect();
    let paths: Vec<&str> = too_many.iter().map(String::as_str).collect();
    let mut reader = GuardedReader::new(fixture(), &[]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &paths),
        Err(NupMetadataError::RomFsAssetLimit(_))
    ));
    assert!(reader.reads.is_empty());

    let long_paths: Vec<String> = (0..33)
        .map(|index| {
            let left = format!("A{index:02}{}", "x".repeat(252));
            let right = format!("B{index:02}{}", "y".repeat(252));
            format!("{left}/{right}")
        })
        .collect();
    let paths: Vec<&str> = long_paths.iter().map(String::as_str).collect();
    let mut reader = GuardedReader::new(fixture(), &[]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &paths),
        Err(NupMetadataError::RomFsAssetLimit("16 KiB total path bytes"))
    ));
    assert!(reader.reads.is_empty());

    let mut over_limit = fixture();
    update_file_byte(&mut over_limit.bytes, 0, 64, 1);
    update_file_record(
        &mut over_limit.bytes,
        0,
        8,
        ROMFS_ASSETS_MAX_LOGICAL_BYTES + 1,
    );
    let mut reader = GuardedReader::new(over_limit, &[]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["Pack/World.bin"]),
        Err(NupMetadataError::RomFsAssetLimit(_))
    ));
    assert!(reader.reads.is_empty());

    let mut stored_limit = fixture();
    let stored_size = ROMFS_ASSETS_MAX_LOGICAL_BYTES + 1;
    let virtual_size = stored_limit.blob + stored_size;
    update_file_byte(&mut stored_limit.bytes, 0, 64, 1);
    update_file_record(&mut stored_limit.bytes, 0, 8, 1);
    update_file_record(&mut stored_limit.bytes, 0, 16, stored_limit.blob);
    update_file_record(&mut stored_limit.bytes, 0, 24, stored_size);
    put64(&mut stored_limit.bytes, 0x40, virtual_size);
    seal(&mut stored_limit.bytes);
    let mut reader = GuardedReader::with_virtual_size(stored_limit, virtual_size, &[]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["Pack/World.bin"]),
        Err(NupMetadataError::RomFsAssetLimit(
            "1 GiB per-record stored bytes"
        ))
    ));
    assert!(reader.reads.is_empty());

    let mut aggregate = fixture();
    for index in 0..3 {
        update_file_byte(&mut aggregate.bytes, index, 64, 1);
        update_file_record(
            &mut aggregate.bytes,
            index,
            8,
            ROMFS_ASSETS_MAX_LOGICAL_BYTES,
        );
    }
    let mut reader = GuardedReader::new(aggregate, &[]);
    assert!(matches!(
        verify_nup_romfs_assets(
            &mut reader,
            &["Pack/World.bin", "Audio/world.bin", "Other/unused.bin"]
        ),
        Err(NupMetadataError::RomFsAssetLimit(_))
    ));
    assert!(reader.reads.is_empty());

    let mut aggregate_stored = fixture();
    let virtual_size = aggregate_stored.blob + 3 * ROMFS_ASSETS_MAX_LOGICAL_BYTES;
    for index in 0..3 {
        let row = aggregate_stored.file_rows[index];
        put64(
            &mut aggregate_stored.bytes,
            row + 16,
            aggregate_stored.blob + index as u64 * ROMFS_ASSETS_MAX_LOGICAL_BYTES,
        );
        put64(
            &mut aggregate_stored.bytes,
            row + 24,
            ROMFS_ASSETS_MAX_LOGICAL_BYTES,
        );
        aggregate_stored.bytes[row + 64] = 1;
    }
    put64(&mut aggregate_stored.bytes, 0x40, virtual_size);
    seal(&mut aggregate_stored.bytes);
    let mut reader = GuardedReader::with_virtual_size(aggregate_stored, virtual_size, &[]);
    assert!(matches!(
        verify_nup_romfs_assets(
            &mut reader,
            &["Pack/World.bin", "Audio/world.bin", "Other/unused.bin"]
        ),
        Err(NupMetadataError::RomFsAssetLimit(
            "2 GiB aggregate stored bytes"
        ))
    ));
    assert!(reader.reads.is_empty());
}

#[test]
fn refuses_bad_flags_codec_zero_sizes_and_out_of_bounds_before_payload_reads() {
    let cases: &[(usize, usize, u8)] = &[
        (0, 65, 1), // flags
        (0, 64, 2), // codec
    ];
    for &(index, field, value) in cases {
        let mut package = fixture();
        update_file_byte(&mut package.bytes, index, field, value);
        let mut reader = GuardedReader::new(package, &[]);
        assert!(matches!(
            verify_nup_romfs_assets(&mut reader, &["Pack/World.bin"]),
            Err(NupMetadataError::RomFsAssetUnsafeRecord)
        ));
        assert!(reader.reads.is_empty());
    }

    for (offset, value) in [(8usize, 0u64), (24usize, 0u64), (16usize, u64::MAX)] {
        let mut package = fixture();
        update_file_record(&mut package.bytes, 0, offset, value);
        let mut reader = GuardedReader::new(package, &[]);
        assert!(matches!(
            verify_nup_romfs_assets(&mut reader, &["Pack/World.bin"]),
            Err(NupMetadataError::RomFsAssetUnsafeRecord)
        ));
        assert!(reader.reads.is_empty());
    }
}

#[test]
fn rejects_selected_update_metadata_failures_before_payload_reads() {
    let mut bad_digest = fixture();
    bad_digest.bytes[0x18] ^= 1;
    let mut reader = GuardedReader::new(bad_digest, &[]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["Pack/World.bin"]),
        Err(NupMetadataError::DigestMismatch)
    ));
    assert!(reader.reads.is_empty());

    let mut unreachable = fixture();
    put32(&mut unreachable.bytes, HEADER + TOC_HEADER + 16, 6);
    seal(&mut unreachable.bytes);
    let mut reader = GuardedReader::new(unreachable, &[]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["Pack/World.bin"]),
        Err(NupMetadataError::Invalid(_))
    ));
    assert!(reader.reads.is_empty());

    let mut duplicate_update = fixture();
    let second_title = HEADER + TOC_HEADER + TITLE;
    put64(&mut duplicate_update.bytes, second_title, PROGRAM);
    put32(&mut duplicate_update.bytes, second_title + 20, VERSION);
    seal(&mut duplicate_update.bytes);
    let mut reader = GuardedReader::new(duplicate_update, &[]);
    assert!(matches!(
        verify_nup_romfs_assets(&mut reader, &["Pack/World.bin"]),
        Err(NupMetadataError::DuplicateUpdate)
    ));
    assert!(reader.reads.is_empty());
}
