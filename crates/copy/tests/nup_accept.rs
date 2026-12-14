//! Single-pass acceptance over authored NUP fixtures only.

use oot_copy::nup::{
    accept_nup, accept_nup_file, accept_nup_stable, crc32_ieee, AcceptedArea, NupMetadataError,
    ResourceTableContentsSummary, SourceFingerprint, StableSource,
};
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
const TABLE: &[u8] = b"ResourceSizeTable.Product.111.Nin_Ounce_NVN2.rsizetable.zs";
const REQUIRED: &str = "authored/payload.bin";

#[derive(Clone)]
struct Entry {
    name: Vec<u8>,
    logical: Vec<u8>,
    compressed: bool,
}

#[derive(Clone)]
struct Spec {
    exefs: Vec<Entry>,
    table: Entry,
}

struct Built {
    bytes: Vec<u8>,
    /// Stored extents of every file record, in table order.
    extents: Vec<(u64, u64)>,
    blob_offset: u64,
}

fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}
fn put64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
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

fn nso(build: [u8; 4]) -> Vec<u8> {
    let mut bytes = vec![0; 160];
    bytes[..4].copy_from_slice(b"NSO0");
    bytes[0x40..0x44].copy_from_slice(&build);
    bytes
}

fn restbl(names: &[(&[u8], u32)]) -> Vec<u8> {
    let mut out = b"RESTBL".to_vec();
    out.extend_from_slice(&1u32.to_le_bytes());
    out.extend_from_slice(&64u32.to_le_bytes());
    let crc = [(crc32_ieee(b"authored/crc-asset.bin"), 4096u32)];
    out.extend_from_slice(&(crc.len() as u32).to_le_bytes());
    out.extend_from_slice(&(names.len() as u32).to_le_bytes());
    for (crc, size) in crc {
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
    }
    for &(name, size) in names {
        let mut slot = vec![0u8; 64];
        slot[..name.len()].copy_from_slice(name);
        out.extend_from_slice(&slot);
        out.extend_from_slice(&size.to_le_bytes());
    }
    out
}

fn default_table() -> Vec<u8> {
    restbl(&[(b"authored/manifest.bin", 25), (REQUIRED.as_bytes(), 8)])
}

fn table_frame(table: &[u8]) -> Vec<u8> {
    compress_to_vec(table, CompressionLevel::Fastest)
}

fn valid_spec(npdm_compressed: bool, table_compressed: bool) -> Spec {
    Spec {
        exefs: vec![
            Entry {
                name: b"main".to_vec(),
                logical: nso(BUILD),
                compressed: false,
            },
            Entry {
                name: b"main.npdm".to_vec(),
                logical: npdm(),
                compressed: npdm_compressed,
            },
            Entry {
                name: b"sdk".to_vec(),
                logical: nso([1, 2, 3, 4]),
                compressed: false,
            },
        ],
        table: Entry {
            name: TABLE.to_vec(),
            logical: table_frame(&default_table()),
            compressed: table_compressed,
        },
    }
}

fn build(spec: &Spec) -> Built {
    let files: Vec<&Entry> = spec.exefs.iter().chain([&spec.table]).collect();
    let dirs: [(&[u8], Vec<u32>); 5] = [
        (b"root", vec![1, 2]),
        (b"exefs", (5..5 + spec.exefs.len() as u32).collect()),
        (b"romfs", vec![3]),
        (b"System", vec![4]),
        (b"Resource", vec![5 + spec.exefs.len() as u32]),
    ];
    let mut names = Vec::new();
    let mut dir_names = Vec::new();
    for (name, _) in &dirs {
        dir_names.push((names.len(), name.len()));
        names.extend_from_slice(name);
    }
    let mut file_names = Vec::new();
    for file in &files {
        file_names.push((names.len(), file.name.len()));
        names.extend_from_slice(&file.name);
    }
    let children: Vec<u32> = dirs.iter().flat_map(|(_, c)| c.clone()).collect();
    let dirs_at = TOC_HEADER + TITLE;
    let files_at = dirs_at + dirs.len() * DIR;
    let children_at = files_at + files.len() * FILE;
    let names_at = children_at + children.len() * 4;
    let toc_size = names_at + names.len();
    let blob = (HEADER + toc_size).next_multiple_of(16);
    let mut bytes = vec![0; blob];
    let mut extents = Vec::new();
    for file in &files {
        let stored = if file.compressed {
            compress_to_vec(file.logical.as_slice(), CompressionLevel::Fastest)
        } else {
            file.logical.clone()
        };
        let at = bytes.len().next_multiple_of(16);
        bytes.resize(at, 0);
        extents.push((at as u64, stored.len() as u64));
        bytes.extend_from_slice(&stored);
    }
    bytes.extend_from_slice(b"adjacent-bytes-nobody-should-read");
    bytes[..4].copy_from_slice(b"NUP\x01");
    put64(&mut bytes, 8, HEADER as u64);
    put64(&mut bytes, 16, toc_size as u64);
    put64(&mut bytes, 0x38, blob as u64);
    let total = bytes.len() as u64;
    put64(&mut bytes, 0x40, total);
    let toc = HEADER;
    bytes[toc..toc + 4].copy_from_slice(b"TOC\x01");
    put32(&mut bytes, toc + 4, 1);
    put64(&mut bytes, toc + 8, dirs.len() as u64);
    put64(&mut bytes, toc + 16, files.len() as u64);
    put64(&mut bytes, toc + 24, names_at as u64);
    put64(&mut bytes, toc + 32, names.len() as u64);
    let title = toc + TOC_HEADER;
    put64(&mut bytes, title, PROGRAM);
    put32(&mut bytes, title + 12, 1);
    put32(&mut bytes, title + 16, 2);
    put32(&mut bytes, title + 20, VERSION);
    let mut first = 0;
    for (index, ((offset, len), (_, kids))) in dir_names.iter().zip(&dirs).enumerate() {
        let at = toc + dirs_at + index * DIR;
        put32(&mut bytes, at, *offset as u32);
        put32(&mut bytes, at + 4, *len as u32);
        put32(&mut bytes, at + 8, first);
        put32(&mut bytes, at + 12, kids.len() as u32);
        first += kids.len() as u32;
    }
    for (index, child) in children.iter().enumerate() {
        put32(&mut bytes, toc + children_at + index * 4, *child);
    }
    bytes[toc + names_at..toc + names_at + names.len()].copy_from_slice(&names);
    for (index, ((file, (offset, len)), (name_at, name_len))) in
        files.iter().zip(&extents).zip(&file_names).enumerate()
    {
        let at = toc + files_at + index * FILE;
        put32(&mut bytes, at, *name_at as u32);
        put32(&mut bytes, at + 4, *name_len as u32);
        put64(&mut bytes, at + 8, file.logical.len() as u64);
        put64(&mut bytes, at + 16, *offset);
        put64(&mut bytes, at + 24, *len);
        bytes[at + 32..at + 64].copy_from_slice(&Sha256::digest(&file.logical));
        bytes[at + 64] = u8::from(file.compressed);
    }
    seal(&mut bytes);
    Built {
        bytes,
        extents,
        blob_offset: blob as u64,
    }
}

fn seal(bytes: &mut [u8]) {
    let size = u64::from_le_bytes(bytes[16..24].try_into().unwrap()) as usize;
    let digest = Sha256::digest(&bytes[HEADER..HEADER + size]);
    bytes[0x18..0x38].copy_from_slice(&digest);
}

fn accept(bytes: Vec<u8>) -> Result<oot_copy::nup::AcceptedCopy, NupMetadataError> {
    accept_nup(&mut Cursor::new(bytes), &[REQUIRED])
}

/// Counts reads below the payload area and records every payload read.
struct Audited {
    cursor: Cursor<Vec<u8>>,
    blob_offset: u64,
    metadata_bytes: u64,
    payload_reads: Vec<(u64, u64)>,
}

impl Read for Audited {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let start = self.cursor.position();
        let count = self.cursor.read(buffer)? as u64;
        if start < self.blob_offset {
            assert!(start + count <= self.blob_offset, "read straddles payload");
            self.metadata_bytes += count;
        } else if count > 0 {
            self.payload_reads.push((start, start + count));
        }
        Ok(count as usize)
    }
}

impl Seek for Audited {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.cursor.seek(position)
    }
}

#[test]
fn accepts_a_complete_copy_and_describes_every_verified_record() {
    for (npdm_compressed, table_compressed) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let spec = valid_spec(npdm_compressed, table_compressed);
        let built = build(&spec);
        let toc_size = u64::from_le_bytes(built.bytes[16..24].try_into().unwrap()) as usize;
        let toc_sha: [u8; 32] = Sha256::digest(&built.bytes[HEADER..HEADER + toc_size]).into();
        let accepted = accept(built.bytes.clone()).unwrap();

        assert_eq!(accepted.toc_sha256(), toc_sha);
        assert_eq!(accepted.package_size(), built.bytes.len() as u64);
        assert_eq!(accepted.update().program_id, PROGRAM);
        assert_eq!(accepted.update().version, VERSION);
        assert_eq!(accepted.identity().build_id, BUILD);
        assert_eq!(
            accepted.resource_table(),
            ResourceTableContentsSummary {
                version: 1,
                string_block_size: 64,
                crc_entry_count: 1,
                name_entry_count: 2,
                decoded_bytes: default_table().len() as u64,
            }
        );

        let listed: Vec<(AcceptedArea, &str)> = accepted
            .records()
            .iter()
            .map(|r| (r.area, r.name.as_str()))
            .collect();
        assert_eq!(
            listed,
            [
                (AcceptedArea::ExeFs, "main"),
                (AcceptedArea::ExeFs, "main.npdm"),
                (AcceptedArea::ExeFs, "sdk"),
                (AcceptedArea::RomFs, std::str::from_utf8(TABLE).unwrap()),
            ]
        );
        for record in accepted.records() {
            let (index, entry) = spec
                .exefs
                .iter()
                .chain([&spec.table])
                .enumerate()
                .find(|(_, e)| e.name == record.name.as_bytes())
                .unwrap();
            assert_eq!(record.logical_size, entry.logical.len() as u64);
            assert_eq!(record.sha256[..], Sha256::digest(&entry.logical)[..]);
            assert_eq!(record.stored_size, built.extents[index].1);
        }

        // Deterministic for the same bytes.
        assert_eq!(
            accept(built.bytes).unwrap().accepted_digest(),
            accepted.accepted_digest()
        );
    }
}

#[test]
fn accepted_digest_changes_with_any_accepted_byte() {
    let base = accept(build(&valid_spec(false, false)).bytes).unwrap();
    let mut sibling = valid_spec(false, false);
    sibling.exefs[2].logical[0x80] = 9;
    let changed_sibling = accept(build(&sibling).bytes).unwrap();
    let mut table = valid_spec(false, false);
    table.table.logical = table_frame(&restbl(&[
        (b"authored/other.bin", 1),
        (REQUIRED.as_bytes(), 8),
    ]));
    let changed_table = accept(build(&table).bytes).unwrap();
    let compressed = accept(build(&valid_spec(true, false)).bytes).unwrap();

    let digests = [
        base.accepted_digest(),
        changed_sibling.accepted_digest(),
        changed_table.accepted_digest(),
        compressed.accepted_digest(),
    ];
    for (i, a) in digests.iter().enumerate() {
        for b in &digests[i + 1..] {
            assert_ne!(a, b);
        }
    }
}

#[test]
fn reads_the_toc_once_and_only_record_extents() {
    let built = build(&valid_spec(true, true));
    let toc_size = u64::from_le_bytes(built.bytes[16..24].try_into().unwrap());
    let mut reader = Audited {
        cursor: Cursor::new(built.bytes.clone()),
        blob_offset: built.blob_offset,
        metadata_bytes: 0,
        payload_reads: Vec::new(),
    };
    accept_nup(&mut reader, &[REQUIRED]).unwrap();
    // The header once plus the TOC once: no verifier took its own snapshot.
    assert_eq!(reader.metadata_bytes, HEADER as u64 + toc_size);
    for (start, end) in reader.payload_reads {
        assert!(
            built
                .extents
                .iter()
                .any(|&(offset, len)| start >= offset && end <= offset + len),
            "read {start}..{end} outside every record extent"
        );
    }
}

#[test]
fn refuses_a_copy_without_main_npdm() {
    let mut spec = valid_spec(false, false);
    spec.exefs.remove(1);
    assert!(matches!(
        accept(build(&spec).bytes),
        Err(NupMetadataError::MissingNpdm)
    ));
}

#[test]
fn refuses_corrupt_npdm_main_and_module_bytes() {
    let built = build(&valid_spec(false, false));
    for index in [0usize, 2] {
        let mut bytes = built.bytes.clone();
        bytes[built.extents[index].0 as usize + 0x44] ^= 1;
        assert!(matches!(
            accept(bytes),
            Err(NupMetadataError::MainDigestMismatch)
        ));
    }
    let mut bytes = built.bytes.clone();
    bytes[built.extents[1].0 as usize + 0x30] ^= 1;
    assert!(matches!(
        accept(bytes),
        Err(NupMetadataError::NpdmDigestMismatch)
    ));
}

#[test]
fn refuses_corrupt_or_unsuitable_restbl() {
    let built = build(&valid_spec(false, false));
    let mut bytes = built.bytes.clone();
    let (offset, len) = built.extents[3];
    bytes[(offset + len / 2) as usize] ^= 0x55;
    assert!(accept(bytes).is_err());

    let missing = accept_nup(&mut Cursor::new(built.bytes), &["authored/not-there.bin"]);
    assert!(missing.is_err());
}

#[test]
fn refuses_an_unsupported_main_build_id() {
    let mut spec = valid_spec(false, false);
    spec.exefs[0].logical = nso([0xde, 0xad, 0xbe, 0xef]);
    assert!(accept(build(&spec).bytes).is_err());
}

#[test]
fn refuses_a_tampered_toc() {
    let mut bytes = build(&valid_spec(false, false)).bytes;
    bytes[HEADER + TOC_HEADER + 0x30] ^= 1;
    assert!(matches!(
        accept(bytes),
        Err(NupMetadataError::DigestMismatch)
    ));
}

#[test]
fn records_the_checked_required_assets_in_the_token() {
    let bytes = build(&valid_spec(false, false)).bytes;
    let with_asset = accept_nup(&mut Cursor::new(bytes.clone()), &[REQUIRED]).unwrap();
    assert_eq!(with_asset.required_assets(), [REQUIRED]);

    let none = accept_nup(&mut Cursor::new(bytes.clone()), &[]).unwrap();
    assert!(none.required_assets().is_empty());
    // Skipping the asset gate must be visible in the digest.
    assert_ne!(none.accepted_digest(), with_asset.accepted_digest());

    // Order and duplicates do not change the recorded set.
    let again = accept_nup(&mut Cursor::new(bytes), &[REQUIRED, REQUIRED]).unwrap();
    assert_eq!(again.required_assets(), [REQUIRED]);
    assert_eq!(again.accepted_digest(), with_asset.accepted_digest());
}

// ---- Stable-source guard ------------------------------------------------

/// A reader whose backing bytes change once a chosen number of reads is done,
/// like a file being rewritten while it is verified.
struct Mutating {
    cursor: Cursor<Vec<u8>>,
    reads: usize,
    /// Mutate after this many `read` calls.
    after_reads: usize,
    mutation: Mutation,
    fingerprint_calls: usize,
    mutated: bool,
}

#[derive(Clone, Copy)]
enum Mutation {
    /// Flip a byte inside the TOC without touching length or time.
    TocByte,
    /// Report a different length.
    Length,
    /// Report a different modification time.
    Time,
    /// Report a different file identity.
    Identity,
    /// Flip a TOC byte and report a new modification time, as a rewrite does.
    TocByteAndTime,
    /// Truncate the bytes below the header, as an in-place rewrite does.
    Truncate,
    /// Change nothing.
    None,
}

impl Mutating {
    fn new(bytes: Vec<u8>, after_reads: usize, mutation: Mutation) -> Self {
        Self {
            cursor: Cursor::new(bytes),
            reads: 0,
            after_reads,
            mutation,
            fingerprint_calls: 0,
            mutated: false,
        }
    }
}

impl Read for Mutating {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.reads += 1;
        if self.reads > self.after_reads && !self.mutated {
            self.mutated = true;
            if let Mutation::Truncate = self.mutation {
                self.cursor.get_mut().truncate(0x10);
            }
            if let Mutation::TocByte | Mutation::TocByteAndTime = self.mutation {
                // Last byte of the names block: inside the TOC, outside any
                // file payload, so only the TOC digest can notice.
                let end = HEADER
                    + u64::from_le_bytes(self.cursor.get_ref()[16..24].try_into().unwrap())
                        as usize;
                self.cursor.get_mut()[end - 1] ^= 0xff;
            }
        }
        self.cursor.read(buffer)
    }
}

impl Seek for Mutating {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.cursor.seek(position)
    }
}

impl StableSource for Mutating {
    fn fingerprint(&mut self) -> io::Result<SourceFingerprint> {
        self.fingerprint_calls += 1;
        let mut print = SourceFingerprint {
            len: self.cursor.get_ref().len() as u64,
            modified: Some(std::time::UNIX_EPOCH),
            identity: Some((1, 2)),
        };
        if self.mutated {
            match self.mutation {
                Mutation::Length => print.len += 1,
                Mutation::Time | Mutation::TocByteAndTime => {
                    print.modified = Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
                }
                Mutation::Identity => print.identity = Some((1, 3)),
                Mutation::TocByte | Mutation::Truncate | Mutation::None => {}
            }
        }
        Ok(print)
    }
}

fn stable(bytes: Vec<u8>, after_reads: usize, mutation: Mutation) -> Result<(), NupMetadataError> {
    accept_nup_stable(
        &mut Mutating::new(bytes, after_reads, mutation),
        &[REQUIRED],
    )
    .map(|_| ())
}

#[test]
fn an_unchanged_source_gives_the_same_token_as_plain_acceptance() {
    let bytes = build(&valid_spec(false, false)).bytes;
    let mut source = Mutating::new(bytes.clone(), usize::MAX, Mutation::None);
    let token = accept_nup_stable(&mut source, &[REQUIRED]).unwrap();
    assert_eq!(token, accept(bytes).unwrap());
    assert!(source.fingerprint_calls >= 2, "before and after");
}

#[test]
fn a_toc_changed_after_the_first_pass_is_source_changed() {
    let bytes = build(&valid_spec(false, false)).bytes;
    // Count the reads one clean pass makes, then mutate right after them.
    let mut probe = Mutating::new(bytes.clone(), usize::MAX, Mutation::None);
    accept_nup_stable(&mut probe, &[REQUIRED]).unwrap();
    let first_pass = accept_reads(&bytes);
    assert!(probe.reads > first_pass);
    assert!(matches!(
        stable(bytes, first_pass, Mutation::TocByte),
        Err(NupMetadataError::SourceChanged)
    ));
}

fn accept_reads(bytes: &[u8]) -> usize {
    let mut counter = Mutating::new(bytes.to_vec(), usize::MAX, Mutation::None);
    accept_nup(&mut counter, &[REQUIRED]).unwrap();
    counter.reads
}

#[test]
fn a_file_truncated_after_the_first_pass_is_source_changed_not_io() {
    let bytes = build(&valid_spec(false, false)).bytes;
    let first_pass = accept_reads(&bytes);
    assert!(matches!(
        stable(bytes, first_pass, Mutation::Truncate),
        Err(NupMetadataError::SourceChanged)
    ));
}

#[test]
fn a_changed_length_time_or_identity_is_source_changed() {
    let bytes = build(&valid_spec(false, false)).bytes;
    for mutation in [Mutation::Length, Mutation::Time, Mutation::Identity] {
        assert!(matches!(
            stable(bytes.clone(), 3, mutation),
            Err(NupMetadataError::SourceChanged)
        ));
    }
}

#[test]
fn a_rewrite_during_the_first_pass_is_source_changed_not_corrupt() {
    let bytes = build(&valid_spec(false, false)).bytes;
    // The bytes break a content check and the fingerprint moved: the change
    // is the cause, not a corrupt copy.
    assert!(matches!(
        stable(bytes, 1, Mutation::TocByteAndTime),
        Err(NupMetadataError::SourceChanged)
    ));
}

#[test]
fn a_real_failure_is_not_hidden_as_source_changed() {
    let mut bytes = build(&valid_spec(false, false)).bytes;
    bytes[0x18] ^= 1; // the stored TOC digest
    assert!(matches!(
        stable(bytes, usize::MAX, Mutation::None),
        Err(NupMetadataError::DigestMismatch)
    ));
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("oot-copy-stable-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_regular_file_is_accepted_like_the_same_bytes_in_memory() {
    let dir = scratch("regular");
    let bytes = build(&valid_spec(true, true)).bytes;
    let path = dir.join("copy.nup");
    std::fs::write(&path, &bytes).unwrap();
    let from_file = accept_nup_file(&path, &[REQUIRED]).unwrap();
    assert_eq!(from_file, accept(bytes).unwrap());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_directory_or_missing_path_is_refused() {
    let dir = scratch("dir");
    assert!(matches!(
        accept_nup_file(&dir, &[REQUIRED]),
        Err(NupMetadataError::SourceNotRegular)
    ));
    assert!(matches!(
        accept_nup_file(&dir.join("absent.nup"), &[REQUIRED]),
        Err(NupMetadataError::Io(_))
    ));
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn a_symlink_to_a_valid_copy_is_refused() {
    let dir = scratch("link");
    let real = dir.join("real.nup");
    std::fs::write(&real, build(&valid_spec(false, false)).bytes).unwrap();
    let link = dir.join("link.nup");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert!(accept_nup_file(&real, &[REQUIRED]).is_ok());
    assert!(matches!(
        accept_nup_file(&link, &[REQUIRED]),
        Err(NupMetadataError::SourceNotRegular)
    ));
    std::fs::remove_dir_all(dir).unwrap();
}
