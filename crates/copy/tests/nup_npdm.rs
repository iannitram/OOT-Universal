use oot_copy::nup::{verify_nup_npdm, NupMetadataError, NPDM_VERIFY_MAX_LOGICAL_BYTES};
use ruzstd::encoding::{compress_to_vec, CompressionLevel};
use sha2::{Digest, Sha256};
use std::io::{self, Cursor, Read, Seek, SeekFrom};

const PROGRAM: u64 = 0x0400_4860_24de_c000;
const PATCH_TITLE: u64 = 0x0400_4860_24de_c800;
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
    fixture_with_title(entries, PROGRAM)
}

fn fixture_with_title(entries: &[Entry<'_>], title_id: u64) -> (Vec<u8>, Vec<(u64, u64)>) {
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
    put64(&mut bytes, title, title_id);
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

fn npdm_entries(npdm: Vec<u8>, compressed: bool) -> Vec<Entry<'static>> {
    let mut entries = valid_entries(compressed);
    entries[1].data = npdm;
    entries
}

fn verify(entries: &[Entry<'_>]) -> Result<oot_copy::nup::NupNpdmVerification, NupMetadataError> {
    let (package, _) = fixture(entries);
    verify_nup_npdm(&mut Cursor::new(package))
}

/// An NPDM with META at 0, ACI0 at `aci_at` (size 0x80) and ACID after it.
fn npdm_at(aci_at: usize, total: usize) -> Vec<u8> {
    let mut bytes = vec![0; total];
    bytes[..4].copy_from_slice(b"META");
    put32(&mut bytes, 0x70, aci_at as u32);
    put32(&mut bytes, 0x74, 0x80);
    put32(&mut bytes, 0x78, (aci_at + 0x80) as u32);
    put32(&mut bytes, 0x7c, 0x40);
    bytes[aci_at..aci_at + 4].copy_from_slice(b"ACI0");
    put64(&mut bytes, aci_at + 0x10, PROGRAM);
    bytes
}

#[test]
fn rejects_wrong_build_and_missing_main_from_the_same_snapshot() {
    let mut wrong = valid_entries(false);
    wrong[0].data[0x40] ^= 1;
    assert!(matches!(
        verify(&wrong),
        Err(NupMetadataError::UnsupportedBuildId(_))
    ));
    let mut bad_magic = valid_entries(false);
    bad_magic[0].data[0] = b'X';
    assert!(matches!(
        verify(&bad_magic),
        Err(NupMetadataError::InvalidNsoMagic(_))
    ));
    let mut missing = valid_entries(false);
    missing.remove(0);
    assert!(matches!(
        verify(&missing),
        Err(NupMetadataError::MissingMain)
    ));
}

struct TocCounter {
    inner: Cursor<Vec<u8>>,
    toc: (u64, u64),
    toc_bytes: u64,
}
impl Read for TocCounter {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let start = self.inner.position();
        let count = self.inner.read(out)?;
        let end = start + count as u64;
        let lo = start.max(self.toc.0);
        let hi = end.min(self.toc.1);
        if lo < hi {
            self.toc_bytes += hi - lo;
        }
        Ok(count)
    }
}
impl Seek for TocCounter {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

#[test]
fn identity_and_npdm_come_from_one_toc_read() {
    for compressed in [false, true] {
        let (package, _) = fixture(&valid_entries(compressed));
        let toc_size = get64(&package, 16);
        let mut reader = TocCounter {
            inner: Cursor::new(package),
            toc: (HEADER as u64, HEADER as u64 + toc_size),
            toc_bytes: 0,
        };
        verify_nup_npdm(&mut reader).unwrap();
        assert_eq!(
            reader.toc_bytes, toc_size,
            "the TOC must be read exactly once"
        );
    }
}

/// Serves package `before` until the whole TOC was read once, then `after`.
struct SwapAfterToc {
    before: Cursor<Vec<u8>>,
    after: Cursor<Vec<u8>>,
    toc_end: u64,
    swapped: bool,
}
impl Read for SwapAfterToc {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let active = if self.swapped {
            &mut self.after
        } else {
            &mut self.before
        };
        let count = active.read(out)?;
        if !self.swapped && active.position() >= self.toc_end {
            let position = active.position();
            self.swapped = true;
            self.after.set_position(position);
        }
        Ok(count)
    }
}
impl Seek for SwapAfterToc {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.before.seek(pos)?;
        self.after.seek(pos)
    }
}

#[test]
fn a_main_swapped_after_the_toc_read_is_rejected() {
    let (before, extents) = fixture(&valid_entries(false));
    let mut after = before.clone();
    after[extents[0].0 as usize + 0x40] ^= 1;
    let toc_end = HEADER as u64 + get64(&before, 16);
    let mut reader = SwapAfterToc {
        before: Cursor::new(before),
        after: Cursor::new(after),
        toc_end,
        swapped: false,
    };
    assert!(matches!(
        verify_nup_npdm(&mut reader),
        Err(NupMetadataError::UnsupportedBuildId(_))
    ));
}

/// After the first TOC read the package is replaced by one whose TOC is
/// validly sealed but records a different digest for main.npdm. Only a second
/// TOC read could see that, so the result must come from the first TOC alone.
#[test]
fn a_second_sealed_toc_is_never_consulted() {
    let (before, _) = fixture(&valid_entries(false));
    let mut after = before.clone();
    let files_at = TOC_HEADER + TITLE + 3 * DIR;
    let npdm_digest = HEADER + files_at + FILE + 32;
    after[npdm_digest] ^= 1;
    seal(&mut after);
    assert_ne!(before[0x18..0x38], after[0x18..0x38]);
    let toc_end = HEADER as u64 + get64(&before, 16);
    let mut reader = SwapAfterToc {
        before: Cursor::new(before),
        after: Cursor::new(after),
        toc_end,
        swapped: false,
    };
    verify_nup_npdm(&mut reader).expect("identity and NPDM must pair from the first TOC");
}

#[test]
fn rejects_aci0_child_ranges_that_overlap_the_fixed_header() {
    for pair_at in [0x20, 0x28, 0x30] {
        let mut bytes = npdm();
        put32(&mut bytes, 0x74, 0x80);
        put32(&mut bytes, 0x78, 0x100);
        put32(&mut bytes, 0x80 + pair_at, 0x10);
        put32(&mut bytes, 0x80 + pair_at + 4, 4);
        assert!(
            matches!(
                verify(&npdm_entries(bytes, false)),
                Err(NupMetadataError::NpdmInvalid(_))
            ),
            "pair at {pair_at:#x}"
        );
    }
    let mut bytes = npdm();
    put32(&mut bytes, 0x74, 0x80);
    put32(&mut bytes, 0x78, 0x100);
    put32(&mut bytes, 0x80 + 0x20, 0x40);
    put32(&mut bytes, 0x80 + 0x24, 0x40);
    verify(&npdm_entries(bytes, false)).unwrap();
}

#[test]
fn rejects_bad_meta_magic_aci0_magic_program_id_and_section_overlap() {
    let mut meta = npdm();
    meta[0] = b'X';
    let mut aci_magic = npdm();
    aci_magic[0x80] = b'X';
    let mut program = npdm();
    put64(&mut program, 0x90, PROGRAM + 1);
    let mut overlap = npdm();
    put32(&mut overlap, 0x78, 0xa0);
    let mut inside_meta = npdm();
    put32(&mut inside_meta, 0x70, 0x40);
    for (label, bytes) in [
        ("meta magic", meta),
        ("aci0 magic", aci_magic),
        ("program id", program),
        ("aci0/acid overlap", overlap),
        ("aci0 inside meta", inside_meta),
    ] {
        for compressed in [false, true] {
            assert!(
                matches!(
                    verify(&npdm_entries(bytes.clone(), compressed)),
                    Err(NupMetadataError::NpdmInvalid(_))
                ),
                "{label} compressed={compressed}"
            );
        }
    }
}

#[test]
fn reads_an_aci0_header_split_across_decoder_chunks() {
    // The raw and decoded read buffers are 64 KiB; straddle that boundary.
    for compressed in [false, true] {
        let aci_at = 0x1_0000 - 0x20;
        let entries = npdm_entries(npdm_at(aci_at, 0x1_0200), compressed);
        let verified = verify(&entries).unwrap();
        assert_eq!(verified.logical_size, 0x1_0200);

        let mut broken = npdm_at(aci_at, 0x1_0200);
        put64(&mut broken, aci_at + 0x10, PROGRAM + 1);
        assert!(matches!(
            verify(&npdm_entries(broken, compressed)),
            Err(NupMetadataError::NpdmInvalid(_))
        ));
    }
}

#[test]
fn does_not_read_unrelated_payloads_when_npdm_is_compressed() {
    let (package, extents) = fixture(&valid_entries(true));
    let (offset, size) = extents[2];
    let mut reader = NoSiblingReads {
        inner: Cursor::new(package),
        blocked: (offset, offset + size),
    };
    verify_nup_npdm(&mut reader).unwrap();
}

#[test]
fn rejects_corrupt_and_trailing_zstd_npdm_records() {
    let (mut package, extents) = fixture(&valid_entries(true));
    let (offset, size) = extents[1];
    let middle = offset as usize + size as usize / 2;
    package[middle] ^= 0xff;
    assert!(verify_nup_npdm(&mut Cursor::new(package)).is_err());

    // Stored size larger than the frame leaves trailing bytes after it.
    let (mut package, _) = fixture(&valid_entries(true));
    let file_row = HEADER + TOC_HEADER + TITLE + 3 * DIR + FILE;
    let stored = get64(&package, file_row + 24);
    put64(&mut package, file_row + 24, stored + 16);
    seal(&mut package);
    assert!(verify_nup_npdm(&mut Cursor::new(package)).is_err());
}

#[test]
fn rejects_case_folded_npdm_aliases_with_pinned_errors() {
    let mut alias = valid_entries(false);
    alias[1].name = b"MAIN.NPDM";
    assert!(matches!(
        verify(&alias),
        Err(NupMetadataError::ExeFsInvalidName)
    ));
    let mut folded_duplicate = valid_entries(false);
    folded_duplicate.push(Entry {
        name: b"MAIN.NPDM",
        data: npdm(),
        compressed: false,
    });
    assert!(matches!(
        verify(&folded_duplicate),
        Err(NupMetadataError::ExeFsInvalidName)
    ));
}

#[test]
fn accepts_the_patch_form_title_id_against_the_canonical_program_id() {
    let (package, _) = fixture_with_title(&valid_entries(false), PATCH_TITLE);
    let verified = verify_nup_npdm(&mut Cursor::new(package)).unwrap();
    assert_eq!(verified.identity.update.program_id, PROGRAM);
}
