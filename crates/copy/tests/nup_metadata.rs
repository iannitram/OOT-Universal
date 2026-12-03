use oot_copy::nup::{inspect_nup_update, NupMetadataError, NupUpdate};
use sha2::{Digest, Sha256};
use std::io::{self, Cursor, Read, Seek, SeekFrom};

const PROGRAM: u64 = 0x0400_4860_24de_c000;
const PATCH_PROGRAM: u64 = PROGRAM + 0x800;
const UPDATE: u32 = 131_072;
const HEADER: usize = 0x80;
const TOC_HEADER: usize = 0x30;
const TITLE: usize = 0x40;

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_u64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

fn fixture(titles: &[(u64, u32)]) -> Vec<u8> {
    let directory_start = HEADER + TOC_HEADER + TITLE * titles.len();
    let child_start = directory_start + 3 * 24;
    let names_start = child_start + 2 * 4;
    let names = b"exefsromfs";
    let toc_end = names_start + names.len();
    let blob_start = toc_end.next_multiple_of(16);
    let mut bytes = vec![0; blob_start];
    bytes.extend_from_slice(b"unread authored payload");
    bytes[..4].copy_from_slice(b"NUP\x01");
    let file_len = bytes.len() as u64;
    write_u64(&mut bytes, 0x08, HEADER as u64);
    write_u64(&mut bytes, 0x10, (toc_end - HEADER) as u64);
    write_u64(&mut bytes, 0x38, blob_start as u64);
    write_u64(&mut bytes, 0x40, file_len);
    bytes[HEADER..HEADER + 4].copy_from_slice(b"TOC\x01");
    write_u32(&mut bytes, HEADER + 0x04, titles.len() as u32);
    write_u64(&mut bytes, HEADER + 0x08, 3);
    write_u64(&mut bytes, HEADER + 0x18, (names_start - HEADER) as u64);
    write_u64(&mut bytes, HEADER + 0x20, names.len() as u64);
    for (index, &(program_id, version)) in titles.iter().enumerate() {
        let start = HEADER + TOC_HEADER + index * TITLE;
        write_u64(&mut bytes, start, program_id);
        write_u32(&mut bytes, start + 0x0c, 1);
        write_u32(&mut bytes, start + 0x10, 2);
        write_u32(&mut bytes, start + 0x14, version);
    }
    write_u32(&mut bytes, directory_start + 12, 2);
    for (index, name_offset) in [(1, 0), (2, 5)] {
        let start = directory_start + index * 24;
        write_u32(&mut bytes, start, name_offset);
        write_u32(&mut bytes, start + 4, 5);
        write_u32(&mut bytes, start + 8, 2);
    }
    write_u32(&mut bytes, child_start, 1);
    write_u32(&mut bytes, child_start + 4, 2);
    bytes[names_start..toc_end].copy_from_slice(names);
    seal(&mut bytes);
    bytes
}

fn seal(bytes: &mut [u8]) {
    let toc_len = u64::from_le_bytes(bytes[0x10..0x18].try_into().unwrap()) as usize;
    let hash = Sha256::digest(&bytes[HEADER..HEADER + toc_len]);
    bytes[0x18..0x38].copy_from_slice(&hash);
}

struct MetadataOnly {
    cursor: Cursor<Vec<u8>>,
    file_len: u64,
    last_readable: u64,
}

impl Read for MetadataOnly {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        assert!(self.cursor.position() + buffer.len() as u64 <= self.last_readable);
        self.cursor.read(buffer)
    }
}

impl Seek for MetadataOnly {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        if position == SeekFrom::End(0) {
            self.cursor.set_position(self.file_len);
            return Ok(self.file_len);
        }
        self.cursor.seek(position)
    }
}

#[test]
fn selects_exact_update_and_never_reads_past_toc() {
    let bytes = fixture(&[(PROGRAM, 0), (PROGRAM, UPDATE)]);
    let toc_size = u64::from_le_bytes(bytes[0x10..0x18].try_into().unwrap());
    let mut reader = MetadataOnly {
        file_len: bytes.len() as u64,
        cursor: Cursor::new(bytes),
        last_readable: HEADER as u64 + toc_size,
    };
    assert_eq!(
        inspect_nup_update(&mut reader).unwrap(),
        NupUpdate {
            program_id: PROGRAM,
            version: UPDATE,
            title_index: 1,
            root_directory: 0,
            exefs_directory: 1,
            romfs_directory: 2,
        }
    );
    assert_eq!(reader.cursor.position(), reader.last_readable);
}

#[test]
fn selects_exact_patch_title_and_returns_canonical_application_id() {
    let bytes = fixture(&[(PROGRAM, 0), (PATCH_PROGRAM, UPDATE)]);
    let toc_size = u64::from_le_bytes(bytes[0x10..0x18].try_into().unwrap());
    let mut reader = MetadataOnly {
        file_len: bytes.len() as u64,
        cursor: Cursor::new(bytes),
        last_readable: HEADER as u64 + toc_size,
    };
    assert_eq!(
        inspect_nup_update(&mut reader).unwrap(),
        NupUpdate {
            program_id: PROGRAM,
            version: UPDATE,
            title_index: 1,
            root_directory: 0,
            exefs_directory: 1,
            romfs_directory: 2,
        }
    );
    assert_eq!(reader.cursor.position(), reader.last_readable);
}

#[test]
fn rejects_missing_and_ambiguous_identity() {
    for titles in [
        [(PROGRAM, UPDATE - 1)],
        [(PROGRAM + 1, UPDATE)],
        [(PATCH_PROGRAM - 1, UPDATE)],
        [(PATCH_PROGRAM + 1, UPDATE)],
        [(PROGRAM + 0x1000, UPDATE)],
        [(PROGRAM + 0x1800, UPDATE)],
        [(PATCH_PROGRAM, UPDATE - 1)],
    ] {
        assert!(matches!(
            inspect_nup_update(&mut Cursor::new(fixture(&titles))),
            Err(NupMetadataError::MissingUpdate)
        ));
    }
    for titles in [
        [(PROGRAM, UPDATE), (PROGRAM, UPDATE)],
        [(PATCH_PROGRAM, UPDATE), (PATCH_PROGRAM, UPDATE)],
        [(PROGRAM, UPDATE), (PATCH_PROGRAM, UPDATE)],
        [(PATCH_PROGRAM, UPDATE), (PROGRAM, UPDATE)],
    ] {
        assert!(matches!(
            inspect_nup_update(&mut Cursor::new(fixture(&titles))),
            Err(NupMetadataError::DuplicateUpdate)
        ));
    }
}

#[test]
fn checks_all_selected_directory_references() {
    for (field, value) in [(0x08, 3), (0x0c, u32::MAX), (0x10, 3)] {
        let mut bytes = fixture(&[(PROGRAM, UPDATE)]);
        write_u32(&mut bytes, HEADER + TOC_HEADER + field, value);
        seal(&mut bytes);
        assert!(matches!(
            inspect_nup_update(&mut Cursor::new(bytes)),
            Err(NupMetadataError::Invalid(
                "supported update is missing a valid root, ExeFS or RomFS directory"
            ))
        ));
    }
}

#[test]
fn rejects_truncation_bad_magic_and_file_bounds() {
    let bytes = fixture(&[(PROGRAM, UPDATE)]);
    assert!(matches!(
        inspect_nup_update(&mut Cursor::new(&bytes[..HEADER - 1])),
        Err(NupMetadataError::Io(error)) if error.kind() == io::ErrorKind::UnexpectedEof
    ));
    assert!(matches!(
        inspect_nup_update(&mut Cursor::new(&bytes[..bytes.len() - 1])),
        Err(NupMetadataError::Invalid(
            "inconsistent file, TOC or payload bounds"
        ))
    ));
    for (offset, value) in [(0x08, 0), (0x10, u64::MAX), (0x38, 1), (0x40, 1)] {
        let mut invalid = bytes.clone();
        write_u64(&mut invalid, offset, value);
        assert!(matches!(
            inspect_nup_update(&mut Cursor::new(invalid)),
            Err(NupMetadataError::Invalid(
                "inconsistent file, TOC or payload bounds"
            ))
        ));
    }
    let mut bad_magic = bytes;
    bad_magic[3] = 2;
    assert!(matches!(
        inspect_nup_update(&mut Cursor::new(bad_magic)),
        Err(NupMetadataError::Invalid("expected a NUP v1 header"))
    ));
}

#[test]
fn rejects_bad_counts_and_table_spans() {
    for (offset, value) in [
        (0x08, u64::MAX),
        (0x10, u64::MAX),
        (0x18, 1),
        (0x20, u64::MAX),
    ] {
        let mut invalid = fixture(&[(PROGRAM, UPDATE)]);
        write_u64(&mut invalid, HEADER + offset, value);
        seal(&mut invalid);
        assert!(matches!(
            inspect_nup_update(&mut Cursor::new(invalid)),
            Err(NupMetadataError::Invalid(
                "TOC table counts overflow" | "TOC table spans are inconsistent"
            ))
        ));
    }
    for count in [0, 4097] {
        let mut invalid = fixture(&[(PROGRAM, UPDATE)]);
        write_u32(&mut invalid, HEADER + 0x04, count);
        seal(&mut invalid);
        assert!(matches!(
            inspect_nup_update(&mut Cursor::new(invalid)),
            Err(NupMetadataError::Invalid(
                "title count is outside preflight limits"
            ))
        ));
    }
}

#[test]
fn rejects_oversized_toc_before_reading_it() {
    let mut bytes = fixture(&[(PROGRAM, UPDATE)]);
    let oversized = 64 * 1024 * 1024 + 16;
    let blob_offset = HEADER as u64 + oversized;
    write_u64(&mut bytes, 0x10, oversized);
    write_u64(&mut bytes, 0x38, blob_offset);
    write_u64(&mut bytes, 0x40, blob_offset);
    let mut reader = MetadataOnly {
        cursor: Cursor::new(bytes),
        file_len: blob_offset,
        last_readable: HEADER as u64,
    };
    assert!(matches!(
        inspect_nup_update(&mut reader),
        Err(NupMetadataError::TocTooLarge)
    ));
}

#[test]
fn verifies_digest_over_the_complete_toc() {
    let mut bytes = fixture(&[(PROGRAM, UPDATE)]);
    let toc_size = u64::from_le_bytes(bytes[0x10..0x18].try_into().unwrap()) as usize;
    bytes[HEADER + toc_size - 1] ^= 1;
    assert!(matches!(
        inspect_nup_update(&mut Cursor::new(bytes)),
        Err(NupMetadataError::DigestMismatch)
    ));
}
