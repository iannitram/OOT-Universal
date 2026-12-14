use oot_copy::nup::{verify_nup_exefs, NupMetadataError, EXEFS_VERIFY_MAX_AGGREGATE_LOGICAL_BYTES};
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
    logical: Vec<u8>,
    codec: u8,
}

fn nso(build: [u8; 4], tag: u8) -> Vec<u8> {
    let mut bytes = vec![tag; 160];
    bytes[..4].copy_from_slice(b"NSO0");
    bytes[0x40..0x44].copy_from_slice(&build);
    bytes
}

fn put32(b: &mut [u8], at: usize, n: u32) {
    b[at..at + 4].copy_from_slice(&n.to_le_bytes());
}
fn put64(b: &mut [u8], at: usize, n: u64) {
    b[at..at + 8].copy_from_slice(&n.to_le_bytes());
}
fn get64(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

fn fixture(entries: &[Entry<'_>]) -> (Vec<u8>, Vec<(u64, u64)>) {
    let dirs = 3usize;
    let children_count = entries.len() + 1;
    let dirs_at = TOC_HEADER + TITLE;
    let files_at = dirs_at + dirs * DIR;
    let children_at = files_at + entries.len() * FILE;
    let names_at = children_at + children_count * 4;
    let mut names = b"rootexefsromfs".to_vec();
    let mut name_at = Vec::new();
    for entry in entries {
        name_at.push(names.len());
        names.extend_from_slice(entry.name);
    }
    let toc_size = names_at + names.len();
    let blob = (HEADER + toc_size).next_multiple_of(16);
    let mut bytes = vec![0; blob];
    let mut payloads = Vec::new();
    let mut cursor = blob;
    for entry in entries {
        cursor = cursor.next_multiple_of(16);
        let stored = if entry.codec == 0 {
            entry.logical.clone()
        } else {
            compress_to_vec(Cursor::new(&entry.logical), CompressionLevel::Fastest)
        };
        payloads.push((cursor as u64, stored.len() as u64));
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
    put64(&mut bytes, toc + 8, dirs as u64);
    put64(&mut bytes, toc + 16, entries.len() as u64);
    put64(&mut bytes, toc + 24, names_at as u64);
    put64(&mut bytes, toc + 32, names.len() as u64);
    let title = toc + TOC_HEADER;
    put64(&mut bytes, title, PROGRAM);
    put32(&mut bytes, title + 12, 1);
    put32(&mut bytes, title + 16, 2);
    put32(&mut bytes, title + 20, VERSION);
    let dir = toc + dirs_at;
    for (idx, (off, len)) in [(0u32, 4u32), (4, 5), (9, 5)].iter().enumerate() {
        put32(&mut bytes, dir + idx * DIR, *off);
        put32(&mut bytes, dir + idx * DIR + 4, *len);
    }
    put32(&mut bytes, dir + 8, 0);
    put32(&mut bytes, dir + 12, 1);
    put32(&mut bytes, dir + DIR + 8, 1);
    put32(&mut bytes, dir + DIR + 12, entries.len() as u32);
    put32(&mut bytes, dir + 2 * DIR + 8, (entries.len() + 1) as u32);
    let ch = toc + children_at;
    put32(&mut bytes, ch, 1);
    for index in 0..entries.len() {
        put32(&mut bytes, ch + 4 + index * 4, (dirs + index) as u32);
    }
    bytes[toc + names_at..toc + names_at + names.len()].copy_from_slice(&names);
    for (index, (entry, (offset, stored_size))) in entries.iter().zip(&payloads).enumerate() {
        let at = toc + files_at + index * FILE;
        put32(&mut bytes, at, name_at[index] as u32);
        put32(&mut bytes, at + 4, entry.name.len() as u32);
        put64(&mut bytes, at + 8, entry.logical.len() as u64);
        put64(&mut bytes, at + 16, *offset);
        put64(&mut bytes, at + 24, *stored_size);
        bytes[at + 32..at + 64].copy_from_slice(&Sha256::digest(&entry.logical));
        bytes[at + 64] = entry.codec;
    }
    seal(&mut bytes);
    (bytes, payloads)
}

fn valid_npdm() -> Vec<u8> {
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

fn entries_with_npdm(npdm: Vec<u8>, codec: u8) -> Vec<Entry<'static>> {
    let mut entries = standard_entries(&[0, 0]);
    entries.push(Entry {
        name: b"main.npdm",
        logical: npdm,
        codec,
    });
    entries
}

fn seal(bytes: &mut [u8]) {
    let len = get64(bytes, 16) as usize;
    let digest = Sha256::digest(&bytes[HEADER..HEADER + len]);
    bytes[0x18..0x38].copy_from_slice(&digest);
}

fn standard_entries(codecs: &[u8]) -> Vec<Entry<'static>> {
    let mut entries = vec![Entry {
        name: b"main",
        logical: nso(BUILD, 1),
        codec: codecs[0],
    }];
    for (i, &codec) in codecs.iter().enumerate().skip(1) {
        let mut other_build = BUILD;
        other_build[0] ^= (i as u8).wrapping_add(1);
        entries.push(Entry {
            name: if i == codecs.len() - 1 {
                b"subsdk1"
            } else {
                b"subsdk0"
            },
            logical: nso(other_build, i as u8),
            codec,
        });
    }
    entries
}

fn many_block_frame(header: [u8; 96], block_count: usize) -> (Vec<u8>, Vec<u8>) {
    let mut logical = header.to_vec();
    let tail_blocks = block_count - 1;
    logical.resize(logical.len() + tail_blocks, 0);
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0, 0];
    frame.extend_from_slice(&[0, 3, 0]); // one raw, non-final block of 96 header bytes
    frame.extend_from_slice(&header);
    for index in 0..tail_blocks {
        frame.extend_from_slice(if index + 1 == tail_blocks {
            &[0x0b, 0, 0]
        } else {
            &[0x0a, 0, 0]
        });
        frame.push(0);
    }
    (logical, frame)
}

fn replace_with_frames(mut package: Vec<u8>, logical_and_frames: &[(&[u8], &[u8])]) -> Vec<u8> {
    let blob = get64(&package, 0x38) as usize;
    package.truncate(blob);
    let files = HEADER + TOC_HEADER + TITLE + 3 * DIR;
    for (index, (logical, frame)) in logical_and_frames.iter().enumerate() {
        while !package.len().is_multiple_of(16) {
            package.push(0);
        }
        let offset = package.len() as u64;
        package.extend_from_slice(frame);
        let at = files + index * FILE;
        put64(&mut package, at + 8, logical.len() as u64);
        put64(&mut package, at + 16, offset);
        put64(&mut package, at + 24, frame.len() as u64);
        package[at + 32..at + 64].copy_from_slice(&Sha256::digest(logical));
        package[at + 64] = 1;
    }
    let size = package.len() as u64;
    put64(&mut package, 0x40, size);
    seal(&mut package);
    package
}

struct GuardedReader {
    bytes: Vec<u8>,
    pos: u64,
    physical_size: u64,
    forbidden: Vec<(u64, u64)>,
    toc: (u64, u64),
    toc_reads: u64,
}
impl GuardedReader {
    fn new(bytes: Vec<u8>, forbidden: Vec<(u64, u64)>) -> Self {
        let size = bytes.len() as u64;
        let toc = (HEADER as u64, HEADER as u64 + get64(&bytes, 16));
        Self {
            bytes,
            pos: 0,
            physical_size: size,
            forbidden,
            toc,
            toc_reads: 0,
        }
    }
    fn virtual_size(mut self, size: u64) -> Self {
        self.physical_size = size;
        put64(&mut self.bytes, 0x40, size);
        self
    }
}
impl Read for GuardedReader {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let end = self.pos.saturating_add(out.len() as u64);
        if self.forbidden.iter().any(|&(a, b)| self.pos < b && end > a) {
            return Err(io::Error::other("guarded payload read"));
        }
        if self.pos < self.toc.1 && end > self.toc.0 {
            self.toc_reads += end.min(self.toc.1) - self.pos.max(self.toc.0);
        }
        if self.pos >= self.bytes.len() as u64 {
            return Ok(0);
        }
        let count = out.len().min(self.bytes.len() - self.pos as usize);
        out[..count].copy_from_slice(&self.bytes[self.pos as usize..self.pos as usize + count]);
        self.pos += count as u64;
        Ok(count)
    }
}
impl Seek for GuardedReader {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        let next = match from {
            SeekFrom::Start(v) => v as i128,
            SeekFrom::End(v) => self.physical_size as i128 + v as i128,
            SeekFrom::Current(v) => self.pos as i128 + v as i128,
        };
        if next < 0 || next > u64::MAX as i128 {
            return Err(io::Error::other("invalid seek"));
        }
        self.pos = next as u64;
        Ok(self.pos)
    }
}

#[test]
fn verifies_raw_and_three_compressed_modules_with_one_toc_and_validates_npdm() {
    for codecs in [&[0, 0, 0][..], &[1, 1, 1][..]] {
        let mut entries = standard_entries(codecs);
        entries.push(Entry {
            name: b"main.npdm",
            logical: valid_npdm(),
            codec: codecs[0],
        });
        let (mut package, _) = fixture(&entries);
        let unrelated_start = package.len() as u64;
        package.extend_from_slice(&[0xCC; 37]);
        let package_size = package.len() as u64;
        put64(&mut package, 0x40, package_size);
        let mut reader = GuardedReader::new(package, vec![(unrelated_start, unrelated_start + 37)]);
        let result = verify_nup_exefs(&mut reader).unwrap();
        assert_eq!(result.module_count, 3);
        assert!(result.npdm_present);
        assert!(result.npdm_validated);
        assert_eq!(
            result.compressed_module_count,
            if codecs[0] == 1 { 3 } else { 0 }
        );
        assert_eq!(reader.toc_reads, get64(&reader.bytes, 16));
    }
}

#[test]
fn rejects_hash_magic_and_main_build_corruption() {
    let entries = standard_entries(&[0, 0]);
    let (mut p, extents) = fixture(&entries);
    p[extents[1].0 as usize + 159] ^= 1;
    assert!(matches!(
        verify_nup_exefs(&mut Cursor::new(p)),
        Err(NupMetadataError::MainDigestMismatch)
    ));

    let mut entries = standard_entries(&[0, 0]);
    entries[1].logical[..4].copy_from_slice(b"NOPE");
    let (p, _) = fixture(&entries);
    assert!(matches!(
        verify_nup_exefs(&mut Cursor::new(p)),
        Err(NupMetadataError::InvalidExeFsModuleMagic(_))
    ));

    let mut entries = standard_entries(&[0]);
    entries[0].logical[0x40..0x44].copy_from_slice(b"nope");
    let (p, _) = fixture(&entries);
    assert!(matches!(
        verify_nup_exefs(&mut Cursor::new(p)),
        Err(NupMetadataError::UnsupportedBuildId(_))
    ));
}

#[test]
fn rejects_compressed_size_truncation_trailing_and_checksum_corruption() {
    let entries = standard_entries(&[1]);
    let (mut p, extents) = fixture(&entries);
    let (_offset, _size) = extents[0];
    let rec = HEADER + TOC_HEADER + TITLE + 3 * DIR;
    put64(&mut p, rec + 8, 161);
    seal(&mut p);
    assert!(matches!(
        verify_nup_exefs(&mut Cursor::new(p)),
        Err(NupMetadataError::MainLogicalSizeMismatch)
    ));

    let (mut p, extents) = fixture(&entries);
    let (offset, size) = extents[0];
    p.truncate((offset + size - 1) as usize);
    let package_size = p.len() as u64;
    put64(&mut p, 0x40, package_size);
    put64(&mut p, rec + 24, size - 1);
    seal(&mut p);
    assert!(verify_nup_exefs(&mut Cursor::new(p)).is_err());

    let (mut p, extents) = fixture(&entries);
    let (_offset, size) = extents[0];
    p.push(0x55);
    let package_size = p.len() as u64;
    put64(&mut p, 0x40, package_size);
    put64(&mut p, rec + 24, size + 1);
    seal(&mut p);
    assert!(matches!(
        verify_nup_exefs(&mut Cursor::new(p)),
        Err(NupMetadataError::MainTrailingData)
    ));

    let (mut p, extents) = fixture(&entries);
    let (offset, size) = extents[0];
    p[(offset + size - 1) as usize] ^= 0x80;
    assert!(matches!(
        verify_nup_exefs(&mut Cursor::new(p)),
        Err(NupMetadataError::ZstdChecksumMismatch)
    ));
}

#[test]
fn rejects_duplicate_unsafe_and_overlapping_npdm_metadata_before_payload() {
    let entries = standard_entries(&[0, 0]);
    let (mut p, extents) = fixture(&entries);
    let rec = HEADER + TOC_HEADER + TITLE + 3 * DIR;
    put32(&mut p, rec + FILE, 14);
    put32(&mut p, rec + FILE + 4, 4);
    seal(&mut p);
    let mut reader = GuardedReader::new(p, extents.clone());
    assert!(matches!(
        verify_nup_exefs(&mut reader),
        Err(NupMetadataError::ExeFsDuplicateName)
    ));
    assert_eq!(reader.toc_reads, get64(&reader.bytes, 16));

    let mut entries = standard_entries(&[0]);
    entries.push(Entry {
        name: b"main.npdm",
        logical: vec![3; 8],
        codec: 0,
    });
    let (mut p, extents) = fixture(&entries);
    let rec = HEADER + TOC_HEADER + TITLE + 3 * DIR;
    put64(&mut p, rec + FILE + 16, extents[0].0);
    seal(&mut p);
    let mut reader = GuardedReader::new(p, vec![(extents[0].0, extents[0].0 + extents[0].1)]);
    assert!(matches!(
        verify_nup_exefs(&mut reader),
        Err(NupMetadataError::ExeFsUnsafeRecord)
    ));
    assert_eq!(reader.toc_reads, get64(&reader.bytes, 16));
}

#[test]
fn refuses_aggregate_byte_budget_before_any_payload_read() {
    let entries = standard_entries(&[0, 0, 0]);
    let (mut p, extents) = fixture(&entries);
    let files = HEADER + TOC_HEADER + TITLE + 3 * DIR;
    let each = (EXEFS_VERIFY_MAX_AGGREGATE_LOGICAL_BYTES / 3 + 16).next_multiple_of(16);
    for i in 0..3 {
        let at = files + i * FILE;
        put64(&mut p, at + 8, each);
        put64(&mut p, at + 24, each);
        put64(&mut p, at + 16, extents[0].0 + i as u64 * each);
    }
    let virtual_size = extents[0].0 + each * 3;
    put64(&mut p, 0x40, virtual_size);
    seal(&mut p);
    let mut reader = GuardedReader::new(p, extents).virtual_size(virtual_size);
    let result = verify_nup_exefs(&mut reader);
    assert!(
        matches!(result, Err(NupMetadataError::MainVerificationLimit(_))),
        "{result:?}"
    );
    assert_eq!(reader.toc_reads, get64(&reader.bytes, 16));
}

#[test]
fn refuses_per_record_byte_budget_before_any_payload_read() {
    let entries = standard_entries(&[0]);
    let (mut package, extents) = fixture(&entries);
    let files = HEADER + TOC_HEADER + TITLE + 3 * DIR;
    let oversized = oot_copy::nup::EXEFS_VERIFY_MAX_LOGICAL_BYTES + 1;
    put64(&mut package, files + 8, oversized);
    put64(&mut package, files + 24, oversized);
    let virtual_size = extents[0].0 + oversized;
    put64(&mut package, 0x40, virtual_size);
    seal(&mut package);
    let mut reader = GuardedReader::new(package, extents).virtual_size(virtual_size);
    assert!(matches!(
        verify_nup_exefs(&mut reader),
        Err(NupMetadataError::MainVerificationLimit(_))
    ));
    assert_eq!(reader.toc_reads, get64(&reader.bytes, 16));
}

#[test]
fn enforces_aggregate_zstandard_block_budget_before_the_next_block_header() {
    let per_record_blocks = oot_copy::nup::EXEFS_VERIFY_MAX_BLOCKS / 3 + 1;
    let mut entries = standard_entries(&[0, 0, 0]);
    let mut logicals = Vec::new();
    let mut frames = Vec::new();
    for entry in &entries {
        let mut header = [0; 96];
        header[..4].copy_from_slice(b"NSO0");
        if entry.name == b"main" {
            header[0x40..0x44].copy_from_slice(&BUILD);
        } else {
            header[0x40..0x44].copy_from_slice(&[1, 2, 3, 4]);
        }
        let (logical, frame) = many_block_frame(header, per_record_blocks);
        logicals.push(logical);
        frames.push(frame);
    }
    for (entry, logical) in entries.iter_mut().zip(&logicals) {
        entry.logical = logical.clone();
    }
    let (base, _) = fixture(&entries);
    let pairs: Vec<_> = logicals
        .iter()
        .zip(&frames)
        .map(|(logical, frame)| (logical.as_slice(), frame.as_slice()))
        .collect();
    let package = replace_with_frames(base, &pairs);
    let files = HEADER + TOC_HEADER + TITLE + 3 * DIR;
    let third_frame = get64(&package, files + 2 * FILE + 16);
    let blocks_allowed = oot_copy::nup::EXEFS_VERIFY_MAX_BLOCKS - 2 * per_record_blocks;
    let next_block_header = third_frame + 6 + 3 + 96 + (blocks_allowed as u64 - 1) * 4;
    let mut reader = GuardedReader::new(package, vec![(next_block_header, next_block_header + 3)]);
    assert!(matches!(
        verify_nup_exefs(&mut reader),
        Err(NupMetadataError::MainVerificationLimit(
            "131,072 aggregate Zstandard blocks"
        ))
    ));
}

#[test]
fn rejects_unsafe_entry_name_without_payload_reads() {
    let entries = standard_entries(&[0]);
    let (mut package, extents) = fixture(&entries);
    let name_offset =
        HEADER + TOC_HEADER + TITLE + 3 * DIR + entries.len() * FILE + (entries.len() + 1) * 4;
    package[name_offset + 14..name_offset + 18].copy_from_slice(b"../x");
    seal(&mut package);
    let mut reader = GuardedReader::new(package, extents);
    assert!(matches!(
        verify_nup_exefs(&mut reader),
        Err(NupMetadataError::ExeFsInvalidName)
    ));
    assert_eq!(reader.toc_reads, get64(&reader.bytes, 16));
}

#[test]
fn an_exefs_without_npdm_is_accepted_but_not_validated() {
    let (package, _) = fixture(&standard_entries(&[0, 0]));
    let result = verify_nup_exefs(&mut Cursor::new(package)).unwrap();
    assert!(!result.npdm_present);
    assert!(!result.npdm_validated);
}

#[test]
fn rejects_npdm_corruption_and_bad_structure_in_the_exefs_pass() {
    for codec in [0, 1] {
        let (mut package, extents) = fixture(&entries_with_npdm(valid_npdm(), codec));
        let npdm = *extents.last().unwrap();
        // Raw: flip a payload byte. Compressed: flip the frame checksum.
        package[(npdm.0 + npdm.1 - 1) as usize] ^= 0x40;
        let result = verify_nup_exefs(&mut Cursor::new(package));
        assert!(result.is_err(), "codec {codec}: {result:?}");
        if codec == 0 {
            assert!(matches!(result, Err(NupMetadataError::NpdmDigestMismatch)));
        }
    }

    let mut bad_meta = valid_npdm();
    bad_meta[..4].copy_from_slice(b"NOPE");
    let (package, _) = fixture(&entries_with_npdm(bad_meta, 0));
    assert!(matches!(
        verify_nup_exefs(&mut Cursor::new(package)),
        Err(NupMetadataError::NpdmInvalid(_))
    ));

    let mut wrong_program = valid_npdm();
    put64(&mut wrong_program, 0x90, PROGRAM + 1);
    let (package, _) = fixture(&entries_with_npdm(wrong_program, 1));
    assert!(matches!(
        verify_nup_exefs(&mut Cursor::new(package)),
        Err(NupMetadataError::NpdmInvalid(_))
    ));

    let (package, _) = fixture(&entries_with_npdm(vec![0xA5; 32], 0));
    assert!(matches!(
        verify_nup_exefs(&mut Cursor::new(package)),
        Err(NupMetadataError::NpdmLimit(_))
    ));
}

#[test]
fn npdm_bytes_count_against_the_aggregate_budget_before_any_payload_read() {
    let (mut p, extents) = fixture(&entries_with_npdm(valid_npdm(), 0));
    let files = HEADER + TOC_HEADER + TITLE + 3 * DIR;
    let gib = 1024 * 1024 * 1024u64;
    let sizes = [gib, gib - 0x100, 0x200];
    let mut at_offset = extents[0].0;
    for (i, size) in sizes.iter().enumerate() {
        let at = files + i * FILE;
        put64(&mut p, at + 8, *size);
        put64(&mut p, at + 24, *size);
        put64(&mut p, at + 16, at_offset);
        at_offset += size;
    }
    put64(&mut p, 0x40, at_offset);
    seal(&mut p);
    let mut reader = GuardedReader::new(p, extents).virtual_size(at_offset);
    let result = verify_nup_exefs(&mut reader);
    assert!(
        matches!(result, Err(NupMetadataError::MainVerificationLimit(_))),
        "{result:?}"
    );
    assert_eq!(reader.toc_reads, get64(&reader.bytes, 16));
}
