//! Whole-RomFS streaming verification tests over authored NUP fixtures only.

use oot_copy::nup::{
    accept_nup, crc32_ieee, verify_nup_romfs_all, NupMetadataError, RomFsByteBudget,
    RomFsVerifyProgress, ROMFS_ALL_MAX_FILES,
};
use ruzstd::encoding::{compress_to_vec, CompressionLevel};
use sha2::{Digest, Sha256};
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};

const PROGRAM: u64 = 0x0400_4860_24de_c000;
const VERSION: u32 = 131_072;
const BUILD: [u8; 4] = [0xe0, 0xf3, 0xcc, 0xfa];
const HEADER: usize = 0x80;
const TOC_HEADER: usize = 0x30;
const TITLE: usize = 0x40;
const DIR: usize = 24;
const FILE: usize = 80;
const TABLE: &[u8] = b"ResourceSizeTable.Product.111.Nin_Ounce_NVN2.rsizetable.zs";

#[derive(Clone)]
struct DirSpec {
    name: Vec<u8>,
    children: Vec<u32>,
}

#[derive(Clone)]
struct FileSpec {
    name: Vec<u8>,
    logical: Vec<u8>,
    stored: Vec<u8>,
    codec: u8,
    /// Optional index of an earlier file whose extent this file shares.
    share_extent_of: Option<usize>,
    override_sha256: Option<[u8; 32]>,
}

struct BuiltNup {
    bytes: Vec<u8>,
    blob_offset: u64,
    extents: Vec<(u64, u64)>,
    file_table_offset: usize,
}

fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn seal(bytes: &mut [u8]) {
    let toc_len = u64::from_le_bytes(bytes[16..24].try_into().unwrap()) as usize;
    let digest = Sha256::digest(&bytes[HEADER..HEADER + toc_len]);
    bytes[0x18..0x38].copy_from_slice(&digest);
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
    let crc = [(crc32_ieee(b"authored/crc.bin"), 4096u32)];
    out.extend_from_slice(&(crc.len() as u32).to_le_bytes());
    out.extend_from_slice(&(names.len() as u32).to_le_bytes());
    for (c, s) in crc {
        out.extend_from_slice(&c.to_le_bytes());
        out.extend_from_slice(&s.to_le_bytes());
    }
    for &(name, size) in names {
        let mut slot = vec![0u8; 64];
        slot[..name.len()].copy_from_slice(name);
        out.extend_from_slice(&slot);
        out.extend_from_slice(&size.to_le_bytes());
    }
    out
}

fn build_nup(dirs: &[DirSpec], files: &[FileSpec], exefs_dir: u32, romfs_dir: u32) -> BuiltNup {
    let mut names = Vec::new();
    let mut dir_names = Vec::with_capacity(dirs.len());
    for d in dirs {
        dir_names.push((names.len(), d.name.len()));
        names.extend_from_slice(&d.name);
    }
    let mut file_names = Vec::with_capacity(files.len());
    for f in files {
        file_names.push((names.len(), f.name.len()));
        names.extend_from_slice(&f.name);
    }
    let children: Vec<u32> = dirs
        .iter()
        .flat_map(|d| d.children.iter().copied())
        .collect();
    let dirs_at = TOC_HEADER + TITLE;
    let files_at = dirs_at + dirs.len() * DIR;
    let children_at = files_at + files.len() * FILE;
    let names_at = children_at + children.len() * 4;
    let toc_size = names_at + names.len();
    let blob = (HEADER + toc_size).next_multiple_of(16);
    let mut bytes = vec![0; blob];
    let mut extents = Vec::with_capacity(files.len());

    for file in files {
        if let Some(target) = file.share_extent_of {
            extents.push(extents[target]);
            continue;
        }
        if file.logical.is_empty() && file.stored.is_empty() && file.codec == 0 {
            extents.push((0, 0));
            continue;
        }
        let at = bytes.len().next_multiple_of(16);
        bytes.resize(at, 0);
        extents.push((at as u64, file.stored.len() as u64));
        bytes.extend_from_slice(&file.stored);
    }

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
    put32(&mut bytes, title + 8, 0);
    put32(&mut bytes, title + 12, exefs_dir);
    put32(&mut bytes, title + 16, romfs_dir);
    put32(&mut bytes, title + 20, VERSION);

    let mut first = 0u32;
    for (index, ((offset, len), dir)) in dir_names.iter().zip(dirs).enumerate() {
        let at = toc + dirs_at + index * DIR;
        put32(&mut bytes, at, *offset as u32);
        put32(&mut bytes, at + 4, *len as u32);
        put32(&mut bytes, at + 8, first);
        put32(&mut bytes, at + 12, dir.children.len() as u32);
        first += dir.children.len() as u32;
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
        let digest = file
            .override_sha256
            .unwrap_or_else(|| Sha256::digest(&file.logical).into());
        bytes[at + 32..at + 64].copy_from_slice(&digest);
        bytes[at + 64] = file.codec;
    }
    seal(&mut bytes);
    BuiltNup {
        bytes,
        blob_offset: blob as u64,
        extents,
        file_table_offset: toc + files_at,
    }
}

struct AuditedReader {
    cursor: Cursor<Vec<u8>>,
    blob_offset: u64,
    payload_reads: Vec<(u64, u64)>,
}

impl AuditedReader {
    fn new(bytes: Vec<u8>, blob_offset: u64) -> Self {
        Self {
            cursor: Cursor::new(bytes),
            blob_offset,
            payload_reads: Vec::new(),
        }
    }
}

impl Read for AuditedReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let start = self.cursor.position();
        let count = self.cursor.read(buf)?;
        if count > 0 && start >= self.blob_offset {
            self.payload_reads.push((start, start + count as u64));
        }
        Ok(count)
    }
}

impl Seek for AuditedReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.cursor.seek(pos)
    }
}

fn raw_file(name: &[u8], data: Vec<u8>) -> FileSpec {
    FileSpec {
        name: name.to_vec(),
        stored: data.clone(),
        logical: data,
        codec: 0,
        share_extent_of: None,
        override_sha256: None,
    }
}

fn zstd_file(name: &[u8], data: Vec<u8>) -> FileSpec {
    let stored = compress_to_vec(data.as_slice(), CompressionLevel::Fastest);
    FileSpec {
        name: name.to_vec(),
        stored,
        logical: data,
        codec: 1,
        share_extent_of: None,
        override_sha256: None,
    }
}

#[test]
fn verifies_many_small_authored_records_with_dedup_and_progress() {
    // 1,200 small authored RomFS records: raw, compressed, empty, and shared-extent duplicates.
    let dir_count = 4u32; // root=0, exefs=1, romfs=2, pack=3
    let mut files = Vec::new();
    let mut pack_children = Vec::new();

    for i in 0..1_200usize {
        let child_node = dir_count + files.len() as u32;
        pack_children.push(child_node);
        let name = format!("item_{i:04}.bin").into_bytes();
        if i == 0 {
            files.push(raw_file(&name, Vec::new()));
        } else if i % 10 == 0 {
            // Share extent of file index 1 (deduplicated extent).
            let mut dup = files[1].clone();
            dup.name = name;
            dup.share_extent_of = Some(1);
            files.push(dup);
        } else if i % 3 == 0 {
            let payload = format!("compressed authored payload #{i:04} ").repeat(4);
            files.push(zstd_file(&name, payload.into_bytes()));
        } else {
            let payload = format!("raw authored payload #{i:04}");
            files.push(raw_file(&name, payload.into_bytes()));
        }
    }

    let dirs = vec![
        DirSpec {
            name: b"root".to_vec(),
            children: vec![1, 2],
        },
        DirSpec {
            name: b"exefs".to_vec(),
            children: vec![],
        },
        DirSpec {
            name: b"romfs".to_vec(),
            children: vec![3],
        },
        DirSpec {
            name: b"Pack".to_vec(),
            children: pack_children,
        },
    ];
    let built = build_nup(&dirs, &files, 1, 2);

    let mut progress_events: Vec<RomFsVerifyProgress> = Vec::new();
    let cancel = AtomicBool::new(false);
    let mut reader = AuditedReader::new(built.bytes.clone(), built.blob_offset);
    let summary = verify_nup_romfs_all(
        &mut reader,
        RomFsByteBudget::default(),
        |p| progress_events.push(p),
        &cancel,
    )
    .unwrap();

    assert_eq!(summary.file_count, 1_200);
    // 1 empty file (no payload extent) + 119 shared duplicates of file 1 -> 1080 unique extents.
    assert_eq!(summary.unique_extent_count, 1_080);
    assert_eq!(summary.compressed_file_count, 360);
    let expected_logical: u64 = files.iter().map(|f| f.logical.len() as u64).sum();
    assert_eq!(summary.logical_bytes, expected_logical);
    let last = progress_events.last().unwrap();
    assert_eq!(last.files_verified, 1_200);
    assert_eq!(last.unique_extents_verified, 1_080);
    assert_eq!(last.logical_bytes_verified, expected_logical);

    // Confirm file 1's extent was read only once despite 120 file references.
    let (ext1_start, ext1_len) = built.extents[1];
    let ext1_reads: usize = reader
        .payload_reads
        .iter()
        .filter(|&&(s, e)| s >= ext1_start && e <= ext1_start + ext1_len)
        .count();
    assert_eq!(ext1_reads, 1);

    // Deterministic manifest digest.
    let again = verify_nup_romfs_all(
        &mut Cursor::new(&built.bytes),
        RomFsByteBudget::default(),
        |_| {},
        &cancel,
    )
    .unwrap();
    assert_eq!(summary.manifest_sha256, again.manifest_sha256);
}

#[test]
fn enforces_file_count_cap_before_payload_reads() {
    // 200,001 empty file records in TOC -> exceeds ROMFS_ALL_MAX_FILES (200,000).
    let total = ROMFS_ALL_MAX_FILES + 1;
    let dir_count = 3u32;
    let mut files = Vec::with_capacity(total);
    let mut romfs_children = Vec::with_capacity(total);
    for i in 0..total {
        romfs_children.push(dir_count + i as u32);
        files.push(raw_file(format!("f{i}").as_bytes(), Vec::new()));
    }
    let dirs = vec![
        DirSpec {
            name: b"root".to_vec(),
            children: vec![1, 2],
        },
        DirSpec {
            name: b"exefs".to_vec(),
            children: vec![],
        },
        DirSpec {
            name: b"romfs".to_vec(),
            children: romfs_children,
        },
    ];
    let built = build_nup(&dirs, &files, 1, 2);
    let mut reader = AuditedReader::new(built.bytes, built.blob_offset);
    let err = verify_nup_romfs_all(
        &mut reader,
        RomFsByteBudget::default(),
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(matches!(err, NupMetadataError::RomFsAllLimit(_)));
    assert!(reader.payload_reads.is_empty());
}

#[test]
fn enforces_caller_byte_budget_overlap_and_dedup_mismatch_before_reads() {
    let dir_count = 3u32;
    let files = vec![
        raw_file(b"a.bin", vec![1u8; 64]),
        raw_file(b"b.bin", vec![2u8; 64]),
    ];
    let dirs = vec![
        DirSpec {
            name: b"root".to_vec(),
            children: vec![1, 2],
        },
        DirSpec {
            name: b"exefs".to_vec(),
            children: vec![],
        },
        DirSpec {
            name: b"romfs".to_vec(),
            children: vec![dir_count, dir_count + 1],
        },
    ];
    let built = build_nup(&dirs, &files, 1, 2);

    // Budget smaller than logical or stored bytes -> rejected before payload reads.
    let mut reader = AuditedReader::new(built.bytes.clone(), built.blob_offset);
    let err = verify_nup_romfs_all(
        &mut reader,
        RomFsByteBudget {
            max_stored_bytes: 127,
            max_logical_bytes: 1024,
        },
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(matches!(err, NupMetadataError::RomFsAllLimit(_)));
    assert!(reader.payload_reads.is_empty());

    let mut reader = AuditedReader::new(built.bytes.clone(), built.blob_offset);
    let err = verify_nup_romfs_all(
        &mut reader,
        RomFsByteBudget {
            max_stored_bytes: 1024,
            max_logical_bytes: 127,
        },
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(matches!(err, NupMetadataError::RomFsAllLimit(_)));
    assert!(reader.payload_reads.is_empty());

    // Overlapping extent -> rejected before payload reads.
    let mut overlapped = built.bytes.clone();
    let row1 = built.file_table_offset + FILE;
    put64(&mut overlapped, row1 + 16, built.extents[0].0 + 16);
    seal(&mut overlapped);
    let mut reader = AuditedReader::new(overlapped, built.blob_offset);
    let err = verify_nup_romfs_all(
        &mut reader,
        RomFsByteBudget::default(),
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(matches!(err, NupMetadataError::RomFsAllUnsafeRecord));
    assert!(reader.payload_reads.is_empty());

    // Duplicate extent with conflicting digest -> rejected before payload reads.
    let mut conflict_files = files;
    conflict_files[1] = raw_file(b"b.bin", vec![9u8; 64]);
    conflict_files[1].share_extent_of = Some(0);
    let conflict = build_nup(&dirs, &conflict_files, 1, 2);
    let mut reader = AuditedReader::new(conflict.bytes, conflict.blob_offset);
    let err = verify_nup_romfs_all(
        &mut reader,
        RomFsByteBudget::default(),
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(matches!(err, NupMetadataError::RomFsAllUnsafeRecord));
    assert!(reader.payload_reads.is_empty());
}

#[test]
fn cancels_between_records_and_between_64k_chunks() {
    // Part A: cancel between records via progress callback.
    let dir_count = 3u32;
    let mut files = Vec::new();
    let mut children = Vec::new();
    for i in 0..8 {
        children.push(dir_count + i as u32);
        files.push(raw_file(
            format!("r{i}.bin").as_bytes(),
            vec![i as u8 + 1; 256],
        ));
    }
    let dirs = vec![
        DirSpec {
            name: b"root".to_vec(),
            children: vec![1, 2],
        },
        DirSpec {
            name: b"exefs".to_vec(),
            children: vec![],
        },
        DirSpec {
            name: b"romfs".to_vec(),
            children,
        },
    ];
    let built = build_nup(&dirs, &files, 1, 2);
    let cancel = AtomicBool::new(false);
    let mut seen = 0usize;
    let err = verify_nup_romfs_all(
        &mut Cursor::new(&built.bytes),
        RomFsByteBudget::default(),
        |p| {
            seen = p.unique_extents_verified;
            if seen >= 3 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
        &cancel,
    )
    .unwrap_err();
    assert!(matches!(err, NupMetadataError::Cancelled));
    assert_eq!(seen, 3);

    // Part B: cancel mid-record between 64 KiB chunks (both raw and Zstd).
    let mut big_payload = Vec::with_capacity(320 * 1024);
    let mut rng = 0x9e37_79b9u32;
    for _ in 0..big_payload.capacity() {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        big_payload.push((rng >> 24) as u8);
    }
    for compressed in [false, true] {
        let entry = if compressed {
            zstd_file(b"big.bin", big_payload.clone())
        } else {
            raw_file(b"big.bin", big_payload.clone())
        };
        let dirs = vec![
            DirSpec {
                name: b"root".to_vec(),
                children: vec![1, 2],
            },
            DirSpec {
                name: b"exefs".to_vec(),
                children: vec![],
            },
            DirSpec {
                name: b"romfs".to_vec(),
                children: vec![3],
            },
        ];
        let built = build_nup(&dirs, &[entry], 1, 2);
        let cancel = AtomicBool::new(false);

        struct CancelAfterPayloadReads<'a> {
            cursor: Cursor<Vec<u8>>,
            blob_offset: u64,
            payload_bytes_read: u64,
            cancel: &'a AtomicBool,
        }
        impl Read for CancelAfterPayloadReads<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let start = self.cursor.position();
                let count = self.cursor.read(buf)?;
                if start >= self.blob_offset {
                    self.payload_bytes_read += count as u64;
                    if self.payload_bytes_read >= 64 * 1024 {
                        self.cancel.store(true, Ordering::Relaxed);
                    }
                }
                Ok(count)
            }
        }
        impl Seek for CancelAfterPayloadReads<'_> {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                self.cursor.seek(pos)
            }
        }

        let mut reader = CancelAfterPayloadReads {
            cursor: Cursor::new(built.bytes),
            blob_offset: built.blob_offset,
            payload_bytes_read: 0,
            cancel: &cancel,
        };
        let err = verify_nup_romfs_all(&mut reader, RomFsByteBudget::default(), |_| {}, &cancel)
            .unwrap_err();
        assert!(matches!(err, NupMetadataError::Cancelled));
    }
}

#[test]
fn detects_deep_nesting_and_late_compressed_payload_corruption() {
    // 80-level deep directory chain (would blow naive recursion if very deep, and tests iterative walk).
    let depth = 80usize;
    let mut dirs = vec![
        DirSpec {
            name: b"root".to_vec(),
            children: vec![1, 2],
        },
        DirSpec {
            name: b"exefs".to_vec(),
            children: vec![],
        },
    ];
    for d in 0..depth {
        let dir_idx = dirs.len();
        let name = if d == 0 {
            b"romfs".to_vec()
        } else {
            format!("d{d}").into_bytes()
        };
        let next = if d + 1 < depth {
            vec![(dir_idx + 1) as u32]
        } else {
            vec![(2 + depth) as u32]
        };
        dirs.push(DirSpec {
            name,
            children: next,
        });
    }

    let mut deep_payload = Vec::with_capacity(260 * 1024);
    let mut rng = 0xdead_beefu32;
    for _ in 0..deep_payload.capacity() {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        deep_payload.push((rng >> 24) as u8);
    }
    let files = vec![zstd_file(b"deep.bin", deep_payload)];
    let built = build_nup(&dirs, &files, 1, 2);

    let ok = verify_nup_romfs_all(
        &mut Cursor::new(&built.bytes),
        RomFsByteBudget::default(),
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(ok.file_count, 1);

    // Corrupt a byte near the end of the deep leaf's stored Zstd frame.
    let mut corrupt = built.bytes.clone();
    let (offset, len) = built.extents[0];
    corrupt[(offset + len - 10) as usize] ^= 0x40;
    let err = verify_nup_romfs_all(
        &mut Cursor::new(&corrupt),
        RomFsByteBudget::default(),
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        NupMetadataError::RomFsAllDigestMismatch
            | NupMetadataError::ZstdChecksumMismatch
            | NupMetadataError::RomFsAllFrame(_)
    ));
}

#[test]
fn rejects_unsafe_paths_and_case_collisions() {
    let base_dirs = |child_files: Vec<u32>| {
        vec![
            DirSpec {
                name: b"root".to_vec(),
                children: vec![1, 2],
            },
            DirSpec {
                name: b"exefs".to_vec(),
                children: vec![],
            },
            DirSpec {
                name: b"romfs".to_vec(),
                children: child_files,
            },
        ]
    };
    for bad in [
        b"..".as_slice(),
        b"a/b",
        b"a\\b",
        b"bad.part",
        b"CON",
        b"nul.txt",
        b"end.",
        b"end ",
    ] {
        let built = build_nup(&base_dirs(vec![3]), &[raw_file(bad, b"x".to_vec())], 1, 2);
        let err = verify_nup_romfs_all(
            &mut Cursor::new(&built.bytes),
            RomFsByteBudget::default(),
            |_| {},
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert!(
            matches!(err, NupMetadataError::RomFsAllInvalidPath),
            "expected InvalidPath for {bad:?}, got {err:?}"
        );
    }

    let colliding = build_nup(
        &base_dirs(vec![3, 4]),
        &[
            raw_file(b"Asset.bin", b"1".to_vec()),
            raw_file(b"asset.bin", b"2".to_vec()),
        ],
        1,
        2,
    );
    let err = verify_nup_romfs_all(
        &mut Cursor::new(&colliding.bytes),
        RomFsByteBudget::default(),
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(matches!(err, NupMetadataError::RomFsAllPathCollision));

    // Non-ASCII Unicode case folding collision ("CAFÉ.bin" vs "café.bin").
    let non_ascii_colliding = build_nup(
        &base_dirs(vec![3, 4]),
        &[
            raw_file("CAFÉ.bin".as_bytes(), b"1".to_vec()),
            raw_file("café.bin".as_bytes(), b"2".to_vec()),
        ],
        1,
        2,
    );
    let err = verify_nup_romfs_all(
        &mut Cursor::new(&non_ascii_colliding.bytes),
        RomFsByteBudget::default(),
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(matches!(err, NupMetadataError::RomFsAllPathCollision));
}

#[test]
fn depth_limit_accepts_256_segments_and_rejects_257() {
    let build_chain = |dir_segments: usize| {
        let mut dirs = vec![
            DirSpec {
                name: b"root".to_vec(),
                children: vec![1, 2],
            },
            DirSpec {
                name: b"exefs".to_vec(),
                children: vec![],
            },
            DirSpec {
                name: b"romfs".to_vec(),
                children: vec![3],
            },
        ];
        // dir_segments directories under romfs -> leaf file has dir_segments + 1 segments.
        let total_dirs = 3 + dir_segments;
        for d in 0..dir_segments {
            let child = if d + 1 < dir_segments {
                (4 + d) as u32
            } else {
                total_dirs as u32
            };
            dirs.push(DirSpec {
                name: b"a".to_vec(),
                children: vec![child],
            });
        }
        build_nup(&dirs, &[raw_file(b"f", b"ok".to_vec())], 1, 2)
    };

    // 255 directory segments + 1 file segment = 256 segments total -> accepted.
    let ok_256 = build_chain(255);
    let verified = verify_nup_romfs_all(
        &mut Cursor::new(&ok_256.bytes),
        RomFsByteBudget::default(),
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(verified.file_count, 1);

    // 256 directory segments + 1 file segment = 257 segments total -> rejected.
    let too_deep_257 = build_chain(256);
    let err = verify_nup_romfs_all(
        &mut Cursor::new(&too_deep_257.bytes),
        RomFsByteBudget::default(),
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(matches!(err, NupMetadataError::RomFsAllLimit(_)));
}

#[test]
fn accept_nup_integrates_whole_romfs_and_rejects_corrupt_romfs_sibling() {
    let table_bytes = restbl(&[(b"authored/asset.bin", 12)]);
    let table_zs = compress_to_vec(table_bytes.as_slice(), CompressionLevel::Fastest);
    let dirs = vec![
        DirSpec {
            name: b"root".to_vec(),
            children: vec![1, 2],
        },
        DirSpec {
            name: b"exefs".to_vec(),
            children: vec![5, 6],
        },
        DirSpec {
            name: b"romfs".to_vec(),
            children: vec![3, 7],
        },
        DirSpec {
            name: b"System".to_vec(),
            children: vec![4],
        },
        DirSpec {
            name: b"Resource".to_vec(),
            children: vec![8],
        },
    ];
    let files = vec![
        raw_file(b"main", nso(BUILD)),
        raw_file(b"main.npdm", npdm()),
        zstd_file(b"extra.bin", b"romfs-extra-payload".to_vec()),
        raw_file(TABLE, table_zs),
    ];
    let built = build_nup(&dirs, &files, 1, 2);

    let accepted = accept_nup(&mut Cursor::new(&built.bytes), &["authored/asset.bin"]).unwrap();
    assert_eq!(accepted.romfs().file_count, 2);
    assert_eq!(accepted.romfs_records().len(), 2);
    assert_eq!(accepted.romfs_records()[1].name, "extra.bin");

    // Corrupting the extra RomFS sibling causes accept_nup to reject the NUP.
    let mut corrupt = built.bytes.clone();
    let (off, len) = built.extents[2];
    corrupt[(off + len / 2) as usize] ^= 1;
    let err = accept_nup(&mut Cursor::new(&corrupt), &["authored/asset.bin"]).unwrap_err();
    assert!(matches!(
        err,
        NupMetadataError::RomFsAllDigestMismatch
            | NupMetadataError::ZstdChecksumMismatch
            | NupMetadataError::RomFsAllFrame(_)
    ));
}
