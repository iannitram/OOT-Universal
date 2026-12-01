use oot_copy::nup::{inspect_nup_resource_table, NupMetadataError};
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

struct AuditedReader {
    cursor: Cursor<Vec<u8>>,
    payload_start: u64,
    toc_reads: Vec<(u64, u64)>,
    payload_reads: Vec<(u64, u64)>,
}

impl AuditedReader {
    fn new(bytes: Vec<u8>, payload_start: u64) -> Self {
        Self {
            cursor: Cursor::new(bytes),
            payload_start,
            toc_reads: Vec::new(),
            payload_reads: Vec::new(),
        }
    }
}

impl Read for AuditedReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let start = self.cursor.position();
        assert!(
            start < self.payload_start || buffer.is_empty(),
            "payload was read during metadata inspection"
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
        self.cursor.seek(position)
    }
}
