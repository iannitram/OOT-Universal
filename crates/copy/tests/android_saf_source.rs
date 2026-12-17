//! Cross-platform integration tests for Android SAF `OwnedFd` and slice-backed [`StableSource`]
//! NUP ingestion (`oot_copy::android_saf`).
//!
//! Note: These tests exercise [`SafFdSource`] (on Unix) and [`SafSliceSource`] (all hosts) with
//! authored NUP fixtures; physical Android `DocumentsProvider` / `ParcelFileDescriptor` testing
//! remains gated on `M15` and `M18`.

use oot_copy::android_saf::{
    validate_saf_metadata, SafDescriptorMetadata, SafSliceSource, SafSourceError,
    MAX_SAF_DISPLAY_NAME_BYTES, MAX_SAF_NUP_BYTES,
};
use oot_copy::extract::{extract_nup, verify_extracted_copy};
use oot_copy::nup::{accept_nup_stable, crc32_ieee};
use sha2::{Digest, Sha256};
use std::fs;
#[cfg(unix)]
use std::io::Read;
use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const PROGRAM: u64 = 0x0400_4860_24de_c000;
const VERSION: u32 = 131_072;
const BUILD: [u8; 4] = [0xe0, 0xf3, 0xcc, 0xfa];
const HEADER: usize = 0x80;
const TOC_HEADER: usize = 0x30;
const TITLE: usize = 0x40;
const DIR: usize = 24;
const FILE: usize = 80;
const TABLE: &[u8] = b"ResourceSizeTable.Product.111.Nin_Ounce_NVN2.rsizetable.zs";
const REQUIRED: &str = "Pack/sub/data.bin";

static NEXT_TMP: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        #[cfg(unix)]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        #[cfg(not(unix))]
        let base = std::env::temp_dir();
        let dir = base.join(format!(
            "oot-android-saf-{prefix}-{}-{stamp}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn raw_zstd_frame(payload: &[u8]) -> Vec<u8> {
    assert!(payload.len() <= 255);
    let mut out = Vec::with_capacity(9 + payload.len());
    out.extend_from_slice(&0xFD2F_B528_u32.to_le_bytes());
    out.push(0x20);
    out.push(payload.len() as u8);
    let block_hdr = ((payload.len() as u32) << 3) | 1;
    out.extend_from_slice(&block_hdr.to_le_bytes()[..3]);
    out.extend_from_slice(payload);
    out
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

fn nso(build: [u8; 4], extra: u8) -> Vec<u8> {
    let mut bytes = vec![extra; 256];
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

fn assemble_authored_nup(salt: u8) -> Vec<u8> {
    struct DirSpec {
        name: &'static [u8],
        children: Vec<u32>,
    }
    struct FileSpec {
        name: &'static [u8],
        bytes: Vec<u8>,
    }
    let table_inner = restbl(&[(REQUIRED.as_bytes(), 128)]);
    let table_bytes = raw_zstd_frame(&table_inner);
    let dirs = [
        DirSpec {
            name: b"root",
            children: vec![1, 2],
        },
        DirSpec {
            name: b"exefs",
            children: vec![7, 8, 9],
        },
        DirSpec {
            name: b"romfs",
            children: vec![3, 5],
        },
        DirSpec {
            name: b"System",
            children: vec![4],
        },
        DirSpec {
            name: b"Resource",
            children: vec![10],
        },
        DirSpec {
            name: b"Pack",
            children: vec![6],
        },
        DirSpec {
            name: b"sub",
            children: vec![11],
        },
    ];
    let files = [
        FileSpec {
            name: b"main",
            bytes: nso(BUILD, 0x11),
        },
        FileSpec {
            name: b"main.npdm",
            bytes: npdm(),
        },
        FileSpec {
            name: b"sdk",
            bytes: nso([1, 2, 3, 4], salt),
        },
        FileSpec {
            name: TABLE,
            bytes: table_bytes,
        },
        FileSpec {
            name: b"data.bin",
            bytes: format!("saf-authored-data-{salt}").into_bytes(),
        },
    ];

    let mut names = Vec::new();
    let mut dir_names = Vec::with_capacity(dirs.len());
    for d in &dirs {
        dir_names.push((names.len(), d.name.len()));
        names.extend_from_slice(d.name);
    }
    let mut file_names = Vec::with_capacity(files.len());
    for f in &files {
        file_names.push((names.len(), f.name.len()));
        names.extend_from_slice(f.name);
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
    for f in &files {
        let at = bytes.len().next_multiple_of(16);
        bytes.resize(at, 0);
        extents.push((at as u64, f.bytes.len() as u64));
        bytes.extend_from_slice(&f.bytes);
    }

    bytes[..4].copy_from_slice(b"NUP\x01");
    put64(&mut bytes, 8, HEADER as u64);
    put64(&mut bytes, 16, toc_size as u64);
    put64(&mut bytes, 0x38, blob as u64);
    let total_len = bytes.len() as u64;
    put64(&mut bytes, 0x40, total_len);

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
    put32(&mut bytes, title + 12, 1);
    put32(&mut bytes, title + 16, 2);
    put32(&mut bytes, title + 20, VERSION);

    let mut first = 0u32;
    for (i, d) in dirs.iter().enumerate() {
        let off = toc + dirs_at + i * DIR;
        let (no, nl) = dir_names[i];
        put32(&mut bytes, off, no as u32);
        put32(&mut bytes, off + 4, nl as u32);
        put32(&mut bytes, off + 8, first);
        put32(&mut bytes, off + 12, d.children.len() as u32);
        first += d.children.len() as u32;
    }
    for (i, &c) in children.iter().enumerate() {
        put32(&mut bytes, toc + children_at + i * 4, c);
    }
    bytes[toc + names_at..toc + names_at + names.len()].copy_from_slice(&names);
    for (i, f) in files.iter().enumerate() {
        let off = toc + files_at + i * FILE;
        let (no, nl) = file_names[i];
        let (offset, size) = extents[i];
        let digest: [u8; 32] = Sha256::digest(&f.bytes).into();
        put32(&mut bytes, off, no as u32);
        put32(&mut bytes, off + 4, nl as u32);
        put64(&mut bytes, off + 8, size);
        put64(&mut bytes, off + 16, offset);
        put64(&mut bytes, off + 24, size);
        bytes[off + 32..off + 64].copy_from_slice(&digest);
        bytes[off + 64] = 0;
    }

    let toc_digest: [u8; 32] = Sha256::digest(&bytes[HEADER..HEADER + toc_size]).into();
    bytes[0x18..0x38].copy_from_slice(&toc_digest);
    bytes
}

#[test]
fn validate_saf_metadata_rejects_empty_oversize_non_seekable_and_unsafe_names() {
    assert_eq!(
        validate_saf_metadata(&SafDescriptorMetadata::new("", 1024, true)),
        Err(SafSourceError::EmptyDisplayName)
    );
    assert_eq!(
        validate_saf_metadata(&SafDescriptorMetadata::new("   ", 1024, true)),
        Err(SafSourceError::EmptyDisplayName)
    );
    assert_eq!(
        validate_saf_metadata(&SafDescriptorMetadata::new(
            "a".repeat(MAX_SAF_DISPLAY_NAME_BYTES + 1),
            1024,
            true
        )),
        Err(SafSourceError::DisplayNameTooLong {
            len_bytes: MAX_SAF_DISPLAY_NAME_BYTES + 1,
            max_bytes: MAX_SAF_DISPLAY_NAME_BYTES,
        })
    );
    assert!(matches!(
        validate_saf_metadata(&SafDescriptorMetadata::new("bad\0name.nup", 1024, true)),
        Err(SafSourceError::InvalidDisplayName(_))
    ));
    assert!(matches!(
        validate_saf_metadata(&SafDescriptorMetadata::new("bad\nname.nup", 1024, true)),
        Err(SafSourceError::InvalidDisplayName(_))
    ));
    assert!(matches!(
        validate_saf_metadata(&SafDescriptorMetadata::new("../evil.nup", 1024, true)),
        Err(SafSourceError::InvalidDisplayName(_))
    ));
    assert!(matches!(
        validate_saf_metadata(&SafDescriptorMetadata::new("dir/file.nup", 1024, true)),
        Err(SafSourceError::InvalidDisplayName(_))
    ));
    assert!(matches!(
        validate_saf_metadata(&SafDescriptorMetadata::new("..", 1024, true)),
        Err(SafSourceError::InvalidDisplayName(_))
    ));
    assert_eq!(
        validate_saf_metadata(&SafDescriptorMetadata::new("game.nup", 0, true)),
        Err(SafSourceError::EmptyDocument)
    );
    assert_eq!(
        validate_saf_metadata(&SafDescriptorMetadata::new(
            "game.nup",
            MAX_SAF_NUP_BYTES + 1,
            true
        )),
        Err(SafSourceError::DocumentTooLarge {
            declared_size: MAX_SAF_NUP_BYTES + 1,
            max_bytes: MAX_SAF_NUP_BYTES,
        })
    );
    assert_eq!(
        validate_saf_metadata(&SafDescriptorMetadata::new("game.nup", 1024, false)),
        Err(SafSourceError::NotSeekable)
    );

    assert!(validate_saf_metadata(&SafDescriptorMetadata::new("game.nup", 1024, true)).is_ok());
}

#[test]
fn saf_slice_source_accepts_and_extracts_authored_nup_and_enforces_size() {
    let bytes = assemble_authored_nup(0x42);
    let wrong_meta = SafDescriptorMetadata::new("game.nup", bytes.len() as u64 + 1, true);
    assert_eq!(
        SafSliceSource::new(bytes.clone(), wrong_meta),
        Err(SafSourceError::SizeMismatch {
            declared_size: bytes.len() as u64 + 1,
            actual_size: bytes.len() as u64,
        })
    );

    let meta = SafDescriptorMetadata::new("game.nup", bytes.len() as u64, true);
    let mut source = SafSliceSource::new(bytes.clone(), meta).expect("valid SafSliceSource");
    assert_eq!(source.len(), bytes.len() as u64);
    assert!(!source.is_empty());

    // Bounded read_at does not alter cursor and clamps at EOF.
    let mut hdr = [0u8; 4];
    assert_eq!(source.read_at(0, &mut hdr).expect("read_at"), 4);
    assert_eq!(&hdr, b"NUP\x01");
    assert_eq!(
        source.read_at(source.len(), &mut hdr).expect("eof read_at"),
        0
    );

    // Seeking before start fails cleanly.
    assert!(source.seek(SeekFrom::Current(-1)).is_err());

    let accepted = accept_nup_stable(&mut source, &[REQUIRED]).expect("accept via SafSliceSource");
    let tmp = TempDir::new("slice-extract");
    let extracted = tmp.path().join("extracted");
    extract_nup(
        &accepted,
        &mut source,
        &extracted,
        |_| {},
        &AtomicBool::new(false),
    )
    .expect("extract via SafSliceSource");
    verify_extracted_copy(&extracted, &accepted, &AtomicBool::new(false))
        .expect("verify extracted copy");
    assert_eq!(
        fs::read(extracted.join("romfs/Pack/sub/data.bin")).expect("read data.bin"),
        format!("saf-authored-data-{}", 0x42).into_bytes()
    );
}

#[cfg(unix)]
#[test]
fn saf_fd_source_accepts_and_extracts_authored_nup_directly_from_owned_fd() {
    use oot_copy::android_saf::SafFdSource;
    use std::os::fd::OwnedFd;

    let tmp = TempDir::new("fd-extract");
    let nup_path = tmp.path().join("picked.nup");
    let bytes = assemble_authored_nup(0x77);
    fs::write(&nup_path, &bytes).expect("write authored nup");

    // Wrong declared_size is rejected before any NUP parsing.
    let file_wrong = fs::File::open(&nup_path).expect("open nup");
    let fd_wrong = OwnedFd::from(file_wrong);
    let err = SafFdSource::from_owned_fd(
        fd_wrong,
        SafDescriptorMetadata::new("picked.nup", bytes.len() as u64 - 1, true),
    )
    .unwrap_err();
    assert_eq!(
        err,
        SafSourceError::SizeMismatch {
            declared_size: bytes.len() as u64 - 1,
            actual_size: bytes.len() as u64,
        }
    );

    // Valid OwnedFd streams directly into accept_nup_stable and extract_nup.
    let file = fs::File::open(&nup_path).expect("open nup");
    let fd = OwnedFd::from(file);
    let meta = SafDescriptorMetadata::new("picked.nup", bytes.len() as u64, true);
    let mut source = SafFdSource::from_owned_fd(fd, meta).expect("wrap OwnedFd");
    assert_eq!(source.len(), bytes.len() as u64);
    assert_eq!(source.metadata().display_name, "picked.nup");

    let mut magic = [0u8; 4];
    assert_eq!(source.read_at(0, &mut magic).expect("read_at"), 4);
    assert_eq!(&magic, b"NUP\x01");
    assert_eq!(source.stream_position().expect("cursor unchanged"), 0);

    let mut first = [0u8; 4];
    source.read_exact(&mut first).expect("read_exact");
    assert_eq!(&first, b"NUP\x01");
    assert_eq!(source.seek(SeekFrom::Start(0)).expect("rewind"), 0);

    let accepted = accept_nup_stable(&mut source, &[REQUIRED]).expect("accept via SafFdSource");
    let extracted = tmp.path().join("extracted");
    extract_nup(
        &accepted,
        &mut source,
        &extracted,
        |_| {},
        &AtomicBool::new(false),
    )
    .expect("extract via SafFdSource");
    verify_extracted_copy(&extracted, &accepted, &AtomicBool::new(false))
        .expect("verify extracted copy");
    assert_eq!(
        fs::read(extracted.join("romfs/Pack/sub/data.bin")).expect("read data.bin"),
        format!("saf-authored-data-{}", 0x77).into_bytes()
    );
}
