use oot_copy::nup::{verify_nup_npdm, NupMetadataError, NPDM_VERIFY_MAX_LOGICAL_BYTES};
use ruzstd::encoding::{compress_to_vec, CompressionLevel};
use sha2::{Digest, Sha256};
use std::io::{self, Cursor, Read, Seek, SeekFrom};

const PROGRAM: u64 = 0x0400_4860_24de_c000;
const VERSION: u32 = 131_072;
const BUILD: [u8; 4] = [0xe0, 0xf3, 0xcc, 0xfa];
const HEADER: usize = 0x80;
const TOC_HEADER: usize = 0x30;
const TITLE: usize = 0x40;
const DIR: usize = 24;
const FILE: usize = 80;

struct Entry<'a> {
    name: &'a [u8],
    data: Vec<u8>,
    compressed: bool,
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

fn npdm() -> Vec<u8> {
    let mut bytes = vec![0; 0x200];
    bytes[..4].copy_from_slice(b"META");
    put32(&mut bytes, 0x70, 0x80);
    put32(&mut bytes, 0x74, 0x40);
    put32(&mut bytes, 0x78, 0xc0);
    put32(&mut bytes, 0x7c, 0x80);
    bytes[0x80..0x84].copy_from_slice(b"ACI0");
    put64(&mut bytes, 0x90, PROGRAM);
    bytes
}

fn fixture(entries: &[Entry<'_>]) -> (Vec<u8>, Vec<(u64, u64)>) {
    let dirs_at = TOC_HEADER + TITLE;
    let files_at = dirs_at + 3 * DIR;
    let children_at = files_at + entries.len() * FILE;
    let names_at = children_at + (entries.len() + 2) * 4;
    let mut names = b"rootexefsromfs".to_vec();
    let name_offsets = entries
        .iter()
        .map(|entry| {
            let offset = names.len();
            names.extend_from_slice(entry.name);
            offset
        })
        .collect::<Vec<_>>();
    let toc_size = names_at + names.len();
    let blob = (HEADER + toc_size).next_multiple_of(16);
    let mut bytes = vec![0; blob];
    let mut extents = Vec::new();
    let mut cursor = blob;
    for entry in entries {
        cursor = cursor.next_multiple_of(16);
        let stored = if entry.compressed {
            compress_to_vec(Cursor::new(&entry.data), CompressionLevel::Fastest)
        } else {
            entry.data.clone()
        };
        extents.push((cursor as u64, stored.len() as u64));
        bytes.resize(cursor, 0);
        bytes.extend_from_slice(&stored);
        cursor += stored.len();
    }
    bytes[..4].copy_from_slice(b"NUP\x01");
    put64(&mut bytes, 8, HEADER as u64);
    put64(&mut bytes, 16, toc_size as u64);
    put64(&mut bytes, 0x38, blob as u64);
    let package_size = bytes.len() as u64;
    put64(&mut bytes, 0x40, package_size);
    let toc = HEADER;
    bytes[toc..toc + 4].copy_from_slice(b"TOC\x01");
    put32(&mut bytes, toc + 4, 1);
    put64(&mut bytes, toc + 8, 3);
    put64(&mut bytes, toc + 16, entries.len() as u64);
    put64(&mut bytes, toc + 24, names_at as u64);
    put64(&mut bytes, toc + 32, names.len() as u64);
    let title = toc + TOC_HEADER;
    put64(&mut bytes, title, PROGRAM);
    put32(&mut bytes, title + 12, 1);
    put32(&mut bytes, title + 16, 2);
    put32(&mut bytes, title + 20, VERSION);
    let dirs = toc + dirs_at;
    for (index, (offset, len)) in [(0, 4), (4, 5), (9, 5)].iter().enumerate() {
        put32(&mut bytes, dirs + index * DIR, *offset);
        put32(&mut bytes, dirs + index * DIR + 4, *len);
    }
    put32(&mut bytes, dirs + 8, 0);
    put32(&mut bytes, dirs + 12, 2);
    put32(&mut bytes, dirs + DIR + 8, 2);
    put32(&mut bytes, dirs + DIR + 12, entries.len() as u32);
    put32(&mut bytes, dirs + 2 * DIR + 8, (entries.len() + 2) as u32);
    let children = toc + children_at;
    put32(&mut bytes, children, 1);
    put32(&mut bytes, children + 4, 2);
    for index in 0..entries.len() {
        put32(&mut bytes, children + 8 + index * 4, (3 + index) as u32);
    }
    bytes[toc + names_at..toc + names_at + names.len()].copy_from_slice(&names);
    for (index, (entry, (offset, stored_size))) in entries.iter().zip(&extents).enumerate() {
        let at = toc + files_at + index * FILE;
        put32(&mut bytes, at, name_offsets[index] as u32);
        put32(&mut bytes, at + 4, entry.name.len() as u32);
        put64(&mut bytes, at + 8, entry.data.len() as u64);
        put64(&mut bytes, at + 16, *offset);
        put64(&mut bytes, at + 24, *stored_size);
        bytes[at + 32..at + 64].copy_from_slice(&Sha256::digest(&entry.data));
        bytes[at + 64] = u8::from(entry.compressed);
    }
    seal(&mut bytes);
    (bytes, extents)
}

fn seal(bytes: &mut [u8]) {
    let toc_size = get64(bytes, 16) as usize;
    let digest = Sha256::digest(&bytes[HEADER..HEADER + toc_size]);
    bytes[0x18..0x38].copy_from_slice(&digest);
}

fn valid_entries(npdm_compressed: bool) -> Vec<Entry<'static>> {
    let mut main = vec![0; 160];
    main[..4].copy_from_slice(b"NSO0");
    main[0x40..0x44].copy_from_slice(&BUILD);
    vec![
        Entry {
            name: b"main",
            data: main,
            compressed: false,
        },
        Entry {
            name: b"main.npdm",
            data: npdm(),
            compressed: npdm_compressed,
        },
        Entry {
            name: b"sibling",
            data: vec![0x5a; 64],
            compressed: false,
        },
    ]
}

#[test]
fn verifies_supported_identity_npdm_integrity_and_compressed_records() {
    for compressed in [false, true] {
        let (package, _) = fixture(&valid_entries(compressed));
        let verified = verify_nup_npdm(&mut Cursor::new(package)).unwrap();
        assert_eq!(verified.identity.build_id, BUILD);
        assert_eq!(verified.identity.update.program_id, PROGRAM);
        assert_eq!(verified.logical_size, 0x200);
    }
}

#[test]
fn rejects_npdm_byte_corruption_and_invalid_meta_ranges() {
    let (mut package, extents) = fixture(&valid_entries(false));
    let (offset, _) = extents[1];
    package[offset as usize + 0x30] ^= 1;
    assert!(matches!(
        verify_nup_npdm(&mut Cursor::new(package)),
        Err(NupMetadataError::NpdmDigestMismatch)
    ));

    let (mut package, extents) = fixture(&valid_entries(false));
    let (offset, _) = extents[1];
    put32(&mut package, offset as usize + 0x74, u32::MAX);
    let digest = Sha256::digest(&package[offset as usize..offset as usize + 0x200]);
    let file_row = HEADER + TOC_HEADER + TITLE + 3 * DIR + FILE;
    package[file_row + 32..file_row + 64].copy_from_slice(&digest);
    seal(&mut package);
    assert!(matches!(
        verify_nup_npdm(&mut Cursor::new(package)),
        Err(NupMetadataError::NpdmInvalid(_))
    ));
}

#[test]
fn rejects_ambiguous_npdm_and_npdm_over_budget() {
    let mut without_npdm = valid_entries(false);
    without_npdm.remove(1);
    let (package, _) = fixture(&without_npdm);
    assert!(matches!(
        verify_nup_npdm(&mut Cursor::new(package)),
        Err(NupMetadataError::MissingNpdm)
    ));

    let mut entries = valid_entries(false);
    entries.push(Entry {
        name: b"main.npdm",
        data: npdm(),
        compressed: false,
    });
    let (package, _) = fixture(&entries);
    assert!(matches!(
        verify_nup_npdm(&mut Cursor::new(package)),
        Err(NupMetadataError::DuplicateNpdm)
    ));

    let (mut package, _) = fixture(&valid_entries(false));
    let file_row = HEADER + TOC_HEADER + TITLE + 3 * DIR + FILE;
    put64(
        &mut package,
        file_row + 8,
        NPDM_VERIFY_MAX_LOGICAL_BYTES + 1,
    );
    package[file_row + 64] = 1;
    seal(&mut package);
    assert!(matches!(
        verify_nup_npdm(&mut Cursor::new(package)),
        Err(NupMetadataError::NpdmLimit(_))
    ));
}

struct NoSiblingReads {
    inner: Cursor<Vec<u8>>,
    blocked: (u64, u64),
}
impl Read for NoSiblingReads {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let start = self.inner.position();
        let end = start.saturating_add(out.len() as u64);
        if start < self.blocked.1 && end > self.blocked.0 {
            return Err(io::Error::other("unrelated payload read"));
        }
        self.inner.read(out)
    }
}
impl Seek for NoSiblingReads {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

#[test]
fn does_not_read_unrelated_selected_exefs_payloads() {
    let (package, extents) = fixture(&valid_entries(false));
    let (offset, size) = extents[2];
    let mut reader = NoSiblingReads {
        inner: Cursor::new(package),
        blocked: (offset, offset + size),
    };
    verify_nup_npdm(&mut reader).unwrap();
}
