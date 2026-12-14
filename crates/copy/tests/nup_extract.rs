//! Verified ExeFS and RomFS extraction tests over authored NUP fixtures only.

use oot_copy::extract::{
    extract_nup, extract_nup_file, read_extract_manifest, validate_relative_extract_path,
    verify_extracted_copy, ExtractError, ExtractProgress, EXTRACT_MANIFEST_NAME,
};
use oot_copy::nup::{
    accept_nup_stable, crc32_ieee, FileSource, NupMetadataError, SourceFingerprint, StableSource,
};
use ruzstd::encoding::{compress_to_vec, CompressionLevel};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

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
    fn new(label: &str) -> Self {
        let id = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "oot-copy-extract-{}-{}-{id}",
            std::process::id(),
            label
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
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
    share_extent_of: Option<usize>,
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

fn raw_file(name: &[u8], data: Vec<u8>) -> FileSpec {
    FileSpec {
        name: name.to_vec(),
        stored: data.clone(),
        logical: data,
        codec: 0,
        share_extent_of: None,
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
    }
}

struct SamplePackage {
    bytes: Vec<u8>,
    blob_offset: u64,
    main_bytes: Vec<u8>,
    npdm_bytes: Vec<u8>,
    sdk_bytes: Vec<u8>,
    table_bytes: Vec<u8>,
    sub_data_bytes: Vec<u8>,
    big_bytes: Vec<u8>,
    shared_bytes: Vec<u8>,
}

fn build_sample_package(extra_sdk_byte: u8) -> SamplePackage {
    let main_bytes = nso(BUILD, 0x11);
    let npdm_bytes = npdm();
    let sdk_bytes = nso([1, 2, 3, 4], extra_sdk_byte);

    let table_inner = restbl(&[(REQUIRED.as_bytes(), 128)]);
    let table_bytes = compress_to_vec(table_inner.as_slice(), CompressionLevel::Fastest);
    let sub_data_bytes = b"authored-sub-data-payload-0123456789".repeat(4);

    let mut big_bytes = Vec::with_capacity(220 * 1024);
    let mut rng = 0x1234_5678u32;
    for _ in 0..big_bytes.capacity() {
        rng ^= rng << 13;
        rng ^= rng >> 17;
        rng ^= rng << 5;
        big_bytes.push((rng >> 24) as u8);
    }
    let shared_bytes = b"shared-extent-authored-data".repeat(3);

    // Dirs:
    // 0: root -> [1 (exefs), 2 (romfs)]
    // 1: exefs -> files 0, 1, 2 (dir_count=7 -> 7, 8, 9)
    // 2: romfs -> [3 (System), 5 (Pack), file 5 (big.bin -> 12), file 6 (empty.bin -> 13)]
    // 3: System -> [4 (Resource)]
    // 4: Resource -> [file 3 (table -> 10)]
    // 5: Pack -> [6 (sub), file 7 (shared_a.bin -> 14), file 8 (shared_b.bin -> 15)]
    // 6: sub -> [file 4 (data.bin -> 11)]
    let dirs = vec![
        DirSpec {
            name: b"root".to_vec(),
            children: vec![1, 2],
        },
        DirSpec {
            name: b"exefs".to_vec(),
            children: vec![7, 8, 9],
        },
        DirSpec {
            name: b"romfs".to_vec(),
            children: vec![3, 5, 12, 13],
        },
        DirSpec {
            name: b"System".to_vec(),
            children: vec![4],
        },
        DirSpec {
            name: b"Resource".to_vec(),
            children: vec![10],
        },
        DirSpec {
            name: b"Pack".to_vec(),
            children: vec![6, 14, 15],
        },
        DirSpec {
            name: b"sub".to_vec(),
            children: vec![11],
        },
    ];

    let files = vec![
        zstd_file(b"main", main_bytes.clone()),
        zstd_file(b"main.npdm", npdm_bytes.clone()),
        raw_file(b"sdk", sdk_bytes.clone()),
        zstd_file(TABLE, table_bytes.clone()),
        raw_file(b"data.bin", sub_data_bytes.clone()),
        zstd_file(b"big.bin", big_bytes.clone()),
        raw_file(b"empty.bin", Vec::new()),
        raw_file(b"shared_a.bin", shared_bytes.clone()),
        FileSpec {
            name: b"shared_b.bin".to_vec(),
            logical: shared_bytes.clone(),
            stored: shared_bytes.clone(),
            codec: 0,
            share_extent_of: Some(7),
        },
    ];

    let (bytes, blob_offset) = assemble_nup(&dirs, &files);

    SamplePackage {
        bytes,
        blob_offset,
        main_bytes,
        npdm_bytes,
        sdk_bytes,
        table_bytes,
        sub_data_bytes,
        big_bytes,
        shared_bytes,
    }
}

fn assemble_nup(dirs: &[DirSpec], files: &[FileSpec]) -> (Vec<u8>, u64) {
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

    for f in files {
        if let Some(target) = f.share_extent_of {
            extents.push(extents[target]);
            continue;
        }
        if f.logical.is_empty() && f.stored.is_empty() && f.codec == 0 {
            extents.push((0, 0));
            continue;
        }
        let at = bytes.len().next_multiple_of(16);
        bytes.resize(at, 0);
        extents.push((at as u64, f.stored.len() as u64));
        bytes.extend_from_slice(&f.stored);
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
    put32(&mut bytes, title + 12, 1);
    put32(&mut bytes, title + 16, 2);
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
        bytes[at + 32..at + 64].copy_from_slice(&Sha256::digest(&file.logical));
        bytes[at + 64] = file.codec;
    }
    let digest = Sha256::digest(&bytes[HEADER..HEADER + toc_size]);
    bytes[0x18..0x38].copy_from_slice(&digest);

    (bytes, blob as u64)
}

fn find_part_files(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(meta) = fs::symlink_metadata(&path) {
                if meta.is_dir() && !meta.file_type().is_symlink() {
                    stack.push(path);
                } else if path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with(".part"))
                {
                    found.push(path);
                }
            }
        }
    }
    found
}

#[test]
fn extracts_exefs_and_romfs_in_make_game_layout_with_manifest() {
    let tmp = TempDir::new("happy");
    let nup_path = tmp.path().join("sample.nup");
    let out_dir = tmp.path().join("out");
    let pkg = build_sample_package(0x22);
    fs::write(&nup_path, &pkg.bytes).unwrap();

    // Use the exact same open/guarded FileSource across acceptance and extraction.
    let mut source = FileSource::open(&nup_path).unwrap();
    let accepted = accept_nup_stable(&mut source, &[REQUIRED]).unwrap();
    let mut events: Vec<ExtractProgress> = Vec::new();
    let cancel = AtomicBool::new(false);
    let report = extract_nup(
        &accepted,
        &mut source,
        &out_dir,
        |p| events.push(p),
        &cancel,
    )
    .unwrap();

    assert_eq!(report.exefs_files, 3);
    assert_eq!(report.romfs_files, 6);
    assert_eq!(report.extracted_files, 9);
    assert_eq!(report.skipped_existing_files, 0);
    assert_eq!(report.manifest_path, out_dir.join(EXTRACT_MANIFEST_NAME));
    assert!(find_part_files(&out_dir).is_empty());

    assert_eq!(
        fs::read(out_dir.join("exefs/main")).unwrap(),
        pkg.main_bytes
    );
    assert_eq!(
        fs::read(out_dir.join("exefs/main.npdm")).unwrap(),
        pkg.npdm_bytes
    );
    assert_eq!(fs::read(out_dir.join("exefs/sdk")).unwrap(), pkg.sdk_bytes);

    let table_rel = format!(
        "romfs/System/Resource/{}",
        std::str::from_utf8(TABLE).unwrap()
    );
    assert_eq!(fs::read(out_dir.join(table_rel)).unwrap(), pkg.table_bytes);
    assert_eq!(
        fs::read(out_dir.join("romfs/Pack/sub/data.bin")).unwrap(),
        pkg.sub_data_bytes
    );
    assert_eq!(
        fs::read(out_dir.join("romfs/big.bin")).unwrap(),
        pkg.big_bytes
    );
    assert_eq!(fs::read(out_dir.join("romfs/empty.bin")).unwrap(), b"");
    assert_eq!(
        fs::read(out_dir.join("romfs/Pack/shared_a.bin")).unwrap(),
        pkg.shared_bytes
    );
    assert_eq!(
        fs::read(out_dir.join("romfs/Pack/shared_b.bin")).unwrap(),
        pkg.shared_bytes
    );

    let manifest = read_extract_manifest(&out_dir).unwrap();
    assert_eq!(manifest.accepted_digest, accepted.accepted_digest());
    assert_eq!(manifest.toc_sha256, accepted.toc_sha256());
    assert_eq!(
        manifest.romfs_manifest_sha256,
        accepted.romfs().manifest_sha256
    );
    assert_eq!(manifest.exefs_files, 3);
    assert_eq!(manifest.romfs_files, 6);
    assert_eq!(events.last().unwrap().files_completed, 9);

    // Convenience path-based entrypoint works identically.
    let out_dir2 = tmp.path().join("out2");
    let report2 = extract_nup_file(&accepted, &nup_path, &out_dir2, |_| {}, &cancel).unwrap();
    assert_eq!(report2.extracted_files, 9);
}

#[test]
fn resume_verifies_sha256_and_never_skips_same_size_corrupt_file() {
    let tmp = TempDir::new("resume");
    let nup_path = tmp.path().join("sample.nup");
    let out_dir = tmp.path().join("out");
    let pkg = build_sample_package(0x22);
    fs::write(&nup_path, &pkg.bytes).unwrap();

    let mut source = FileSource::open(&nup_path).unwrap();
    let accepted = accept_nup_stable(&mut source, &[REQUIRED]).unwrap();
    let cancel = AtomicBool::new(false);
    extract_nup(&accepted, &mut source, &out_dir, |_| {}, &cancel).unwrap();

    // Corrupt exefs/main while preserving its EXACT byte length!
    let mut bad_main = pkg.main_bytes.clone();
    bad_main[0x80] ^= 0xff;
    assert_eq!(bad_main.len(), pkg.main_bytes.len());
    fs::write(out_dir.join("exefs/main"), &bad_main).unwrap();

    // Truncate romfs/Pack/sub/data.bin and plant a stale .oot-extract-*.part file beside it.
    let sub_data_path = out_dir.join("romfs/Pack/sub/data.bin");
    fs::write(&sub_data_path, &pkg.sub_data_bytes[..10]).unwrap();
    fs::write(
        out_dir.join("romfs/Pack/sub/.oot-extract-999.part"),
        b"stale-part",
    )
    .unwrap();

    // Remove romfs/Pack/shared_b.bin completely.
    fs::remove_file(out_dir.join("romfs/Pack/shared_b.bin")).unwrap();

    let resumed = extract_nup(&accepted, &mut source, &out_dir, |_| {}, &cancel).unwrap();
    assert_eq!(resumed.skipped_existing_files, 6);
    assert_eq!(resumed.extracted_files, 3);
    assert!(find_part_files(&out_dir).is_empty());
    assert_eq!(
        fs::read(out_dir.join("exefs/main")).unwrap(),
        pkg.main_bytes
    );
    assert_eq!(fs::read(&sub_data_path).unwrap(), pkg.sub_data_bytes);
    assert_eq!(
        fs::read(out_dir.join("romfs/Pack/shared_b.bin")).unwrap(),
        pkg.shared_bytes
    );
}

#[cfg(unix)]
#[test]
fn refuses_planted_symlinks_in_root_exefs_romfs_and_targets() {
    use oot_copy::nup::accept_nup_file;
    use std::os::unix::fs::symlink;

    let tmp = TempDir::new("symlinks");
    let nup_path = tmp.path().join("sample.nup");
    let pkg = build_sample_package(0x22);
    fs::write(&nup_path, &pkg.bytes).unwrap();
    let accepted = accept_nup_file(&nup_path, &[REQUIRED]).unwrap();
    let cancel = AtomicBool::new(false);

    // 1. Symlink at <root>, including trailing `/` and `/.`
    let decoy_dir = tmp.path().join("decoy_dir");
    fs::create_dir_all(&decoy_dir).unwrap();
    let link_root = tmp.path().join("link_root");
    symlink(&decoy_dir, &link_root).unwrap();
    for variant in [
        link_root.clone(),
        PathBuf::from(format!("{}/", link_root.display())),
        PathBuf::from(format!("{}/.", link_root.display())),
    ] {
        assert!(
            matches!(
                extract_nup_file(&accepted, &nup_path, &variant, |_| {}, &cancel),
                Err(ExtractError::SymlinkRefused(_))
            ),
            "expected symlink refusal for {}",
            variant.display()
        );
    }

    // 2. Symlink at <root>/exefs
    let out_exefs = tmp.path().join("out_exefs");
    fs::create_dir_all(&out_exefs).unwrap();
    symlink(&decoy_dir, out_exefs.join("exefs")).unwrap();
    assert!(matches!(
        extract_nup_file(&accepted, &nup_path, &out_exefs, |_| {}, &cancel),
        Err(ExtractError::SymlinkRefused(_))
    ));

    // 3. Symlink at <root>/romfs
    let out_romfs = tmp.path().join("out_romfs");
    fs::create_dir_all(&out_romfs).unwrap();
    symlink(&decoy_dir, out_romfs.join("romfs")).unwrap();
    assert!(matches!(
        extract_nup_file(&accepted, &nup_path, &out_romfs, |_| {}, &cancel),
        Err(ExtractError::SymlinkRefused(_))
    ));

    // 4. Symlink at <root>/romfs/Pack
    let out_sub = tmp.path().join("out_sub");
    fs::create_dir_all(out_sub.join("romfs")).unwrap();
    symlink(&decoy_dir, out_sub.join("romfs/Pack")).unwrap();
    assert!(matches!(
        extract_nup_file(&accepted, &nup_path, &out_sub, |_| {}, &cancel),
        Err(ExtractError::SymlinkRefused(_))
    ));

    // 5. Symlink at target file <root>/exefs/main
    let decoy_file = tmp.path().join("decoy_file");
    fs::write(&decoy_file, b"decoy").unwrap();
    let out_target = tmp.path().join("out_target");
    fs::create_dir_all(out_target.join("exefs")).unwrap();
    symlink(&decoy_file, out_target.join("exefs/main")).unwrap();
    assert!(matches!(
        extract_nup_file(&accepted, &nup_path, &out_target, |_| {}, &cancel),
        Err(ExtractError::SymlinkRefused(_))
    ));

    // 6. Symlink at <root>/exefs/.oot-extract-0.part
    let out_part = tmp.path().join("out_part");
    fs::create_dir_all(out_part.join("exefs")).unwrap();
    symlink(&decoy_file, out_part.join("exefs/.oot-extract-0.part")).unwrap();
    assert!(matches!(
        extract_nup_file(&accepted, &nup_path, &out_part, |_| {}, &cancel),
        Err(ExtractError::SymlinkRefused(_))
    ));

    // 7. Symlink at <root>/extract.manifest
    let out_manifest = tmp.path().join("out_manifest");
    fs::create_dir_all(&out_manifest).unwrap();
    symlink(&decoy_file, out_manifest.join(EXTRACT_MANIFEST_NAME)).unwrap();
    assert!(matches!(
        extract_nup_file(&accepted, &nup_path, &out_manifest, |_| {}, &cancel),
        Err(ExtractError::SymlinkRefused(_))
    ));
}

#[test]
fn cancellation_cleans_up_part_files_and_defers_manifest() {
    let tmp = TempDir::new("cancel");
    let out_dir = tmp.path().join("out");
    let pkg = build_sample_package(0x22);

    struct CancelMidBig<'a> {
        cursor: Cursor<Vec<u8>>,
        blob_offset: u64,
        payload_bytes_read: u64,
        cancel: &'a AtomicBool,
        armed: bool,
    }
    impl Read for CancelMidBig<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let start = self.cursor.position();
            let count = self.cursor.read(buf)?;
            if self.armed && start >= self.blob_offset {
                self.payload_bytes_read += count as u64;
                if self.payload_bytes_read >= 80 * 1024 {
                    self.cancel.store(true, Ordering::Relaxed);
                }
            }
            Ok(count)
        }
    }
    impl Seek for CancelMidBig<'_> {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.cursor.seek(pos)
        }
    }
    impl StableSource for CancelMidBig<'_> {
        fn fingerprint(&mut self) -> io::Result<SourceFingerprint> {
            Ok(SourceFingerprint {
                len: self.cursor.get_ref().len() as u64,
                modified: Some(std::time::UNIX_EPOCH),
                identity: Some((1, 7)),
            })
        }
    }

    let cancel = AtomicBool::new(false);
    let mut source = CancelMidBig {
        cursor: Cursor::new(pkg.bytes.clone()),
        blob_offset: pkg.blob_offset,
        payload_bytes_read: 0,
        cancel: &cancel,
        armed: false,
    };
    let accepted = accept_nup_stable(&mut source, &[REQUIRED]).unwrap();
    source.armed = true;
    source.payload_bytes_read = 0;

    let err = extract_nup(&accepted, &mut source, &out_dir, |_| {}, &cancel).unwrap_err();
    assert!(matches!(err, ExtractError::Cancelled));
    assert!(
        find_part_files(&out_dir).is_empty(),
        "cancelled extraction left .part files behind"
    );
    assert!(!out_dir.join(EXTRACT_MANIFEST_NAME).exists());

    // Resuming with cancel cleared completes cleanly.
    source.armed = false;
    cancel.store(false, Ordering::Relaxed);
    let report = extract_nup(&accepted, &mut source, &out_dir, |_| {}, &cancel).unwrap();
    assert_eq!(report.exefs_files + report.romfs_files, 9);
    assert!(out_dir.join(EXTRACT_MANIFEST_NAME).exists());
    assert_eq!(
        fs::read(out_dir.join("romfs/big.bin")).unwrap(),
        pkg.big_bytes
    );
}

#[test]
fn detects_source_mismatch_and_source_change_during_extraction() {
    let tmp = TempDir::new("changed");
    let out_dir = tmp.path().join("out");
    let pkg_a = build_sample_package(0x22);
    let pkg_b = build_sample_package(0x33);

    struct InMemSource {
        cursor: Cursor<Vec<u8>>,
        len_override: Option<u64>,
        mutate_after_reads: usize,
        reads: usize,
    }
    impl Read for InMemSource {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.reads += 1;
            if self.reads > self.mutate_after_reads {
                self.len_override = Some(self.cursor.get_ref().len() as u64 + 1);
            }
            self.cursor.read(buf)
        }
    }
    impl Seek for InMemSource {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.cursor.seek(pos)
        }
    }
    impl StableSource for InMemSource {
        fn fingerprint(&mut self) -> io::Result<SourceFingerprint> {
            Ok(SourceFingerprint {
                len: self
                    .len_override
                    .unwrap_or(self.cursor.get_ref().len() as u64),
                modified: Some(std::time::UNIX_EPOCH),
                identity: Some((1, 8)),
            })
        }
    }

    let mut source_a = InMemSource {
        cursor: Cursor::new(pkg_a.bytes.clone()),
        len_override: None,
        mutate_after_reads: usize::MAX,
        reads: 0,
    };
    let accepted_a = accept_nup_stable(&mut source_a, &[REQUIRED]).unwrap();

    // Passing a different NUP source fails with SourceMismatch before creating output dirs.
    let mut source_b = InMemSource {
        cursor: Cursor::new(pkg_b.bytes),
        len_override: None,
        mutate_after_reads: usize::MAX,
        reads: 0,
    };
    let err = extract_nup(
        &accepted_a,
        &mut source_b,
        &out_dir,
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(matches!(err, ExtractError::SourceMismatch));
    assert!(!out_dir.exists());

    // Source changing mid-extraction fails with SourceChanged and writes no manifest.
    let mut mutating = InMemSource {
        cursor: Cursor::new(pkg_a.bytes),
        len_override: None,
        mutate_after_reads: 4,
        reads: 0,
    };
    let err = extract_nup(
        &accepted_a,
        &mut mutating,
        &out_dir,
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ExtractError::Nup(NupMetadataError::SourceChanged)
    ));
    assert!(find_part_files(&out_dir).is_empty());
    assert!(!out_dir.join(EXTRACT_MANIFEST_NAME).exists());
}

#[test]
fn payload_corruption_during_extraction_cleans_up_part_and_leaves_no_manifest() {
    let tmp = TempDir::new("corrupt_cleanup");
    let out_dir = tmp.path().join("out");
    let pkg = build_sample_package(0x22);

    struct InMemSource {
        cursor: Cursor<Vec<u8>>,
    }
    impl Read for InMemSource {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.cursor.read(buf)
        }
    }
    impl Seek for InMemSource {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.cursor.seek(pos)
        }
    }
    impl StableSource for InMemSource {
        fn fingerprint(&mut self) -> io::Result<SourceFingerprint> {
            Ok(SourceFingerprint {
                len: self.cursor.get_ref().len() as u64,
                modified: Some(std::time::UNIX_EPOCH),
                identity: Some((1, 9)),
            })
        }
    }

    let mut source = InMemSource {
        cursor: Cursor::new(pkg.bytes),
    };
    let accepted = accept_nup_stable(&mut source, &[REQUIRED]).unwrap();
    // Simulate silent payload corruption after acceptance without changing TOC/fingerprint.
    let end = source.cursor.get_ref().len();
    source.cursor.get_mut()[end - 5] ^= 0x55;
    let err = extract_nup(
        &accepted,
        &mut source,
        &out_dir,
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(matches!(
        err,
        ExtractError::DigestMismatch { .. } | ExtractError::Nup(_)
    ));
    assert!(find_part_files(&out_dir).is_empty());
    assert!(!out_dir.join(EXTRACT_MANIFEST_NAME).exists());
}

#[test]
fn failed_or_cancelled_reextraction_removes_stale_manifest() {
    let tmp = TempDir::new("stale_manifest");
    let nup_path = tmp.path().join("sample.nup");
    let out_dir = tmp.path().join("out");
    let pkg = build_sample_package(0x22);
    fs::write(&nup_path, &pkg.bytes).unwrap();

    let mut source = FileSource::open(&nup_path).unwrap();
    let accepted = accept_nup_stable(&mut source, &[REQUIRED]).unwrap();
    let cancel = AtomicBool::new(false);
    extract_nup(&accepted, &mut source, &out_dir, |_| {}, &cancel).unwrap();
    assert!(out_dir.join(EXTRACT_MANIFEST_NAME).exists());

    // Remove a file so re-extraction has work to do, then cancel via progress callback.
    fs::remove_file(out_dir.join("romfs/big.bin")).unwrap();
    let err = extract_nup(
        &accepted,
        &mut source,
        &out_dir,
        |p| {
            if p.files_completed >= 2 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
        &cancel,
    )
    .unwrap_err();
    assert!(matches!(err, ExtractError::Cancelled));
    assert!(
        !out_dir.join(EXTRACT_MANIFEST_NAME).exists(),
        "stale extract.manifest must be removed before mutating exefs/romfs"
    );
    assert!(find_part_files(&out_dir).is_empty());
}

#[cfg(unix)]
#[test]
fn extracts_max_255_byte_filename_cleanly() {
    let tmp = TempDir::new("max_name");
    let nup_path = tmp.path().join("longname.nup");
    let out_dir = tmp.path().join("out");
    let long_name = "a".repeat(251) + ".bin";
    assert_eq!(long_name.len(), 255);

    let table_inner = restbl(&[(b"a", 16)]);
    let table_bytes = compress_to_vec(table_inner.as_slice(), CompressionLevel::Fastest);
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
            children: vec![3, 8],
        },
        DirSpec {
            name: b"System".to_vec(),
            children: vec![4],
        },
        DirSpec {
            name: b"Resource".to_vec(),
            children: vec![7],
        },
    ];
    let payload = b"long-filename-payload-ok".to_vec();
    let files = vec![
        raw_file(b"main", nso(BUILD, 0x11)),
        raw_file(b"main.npdm", npdm()),
        raw_file(TABLE, table_bytes),
        zstd_file(long_name.as_bytes(), payload.clone()),
    ];
    let (bytes, _) = assemble_nup(&dirs, &files);
    fs::write(&nup_path, &bytes).unwrap();

    let mut source = FileSource::open(&nup_path).unwrap();
    let accepted = accept_nup_stable(&mut source, &[]).unwrap();
    let report = extract_nup(
        &accepted,
        &mut source,
        &out_dir,
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(report.romfs_files, 2);
    assert_eq!(
        fs::read(out_dir.join("romfs").join(&long_name)).unwrap(),
        payload
    );
    assert!(find_part_files(&out_dir).is_empty());
}

#[cfg(unix)]
#[test]
fn extracts_256_segment_romfs_path_at_depth_boundary() {
    let tmp = TempDir::new("depth256");
    let nup_path = tmp.path().join("depth256.nup");
    let out_dir = tmp.path().join("out");

    let table_inner = restbl(&[(b"a", 2)]);
    let table_bytes = compress_to_vec(table_inner.as_slice(), CompressionLevel::Fastest);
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
            children: vec![3, 5],
        },
        DirSpec {
            name: b"System".to_vec(),
            children: vec![4],
        },
        DirSpec {
            name: b"Resource".to_vec(),
            children: vec![],
        },
    ];
    // 255 directory segments under romfs/ -> leaf file is 256 segments total.
    let chain_dirs = 255usize;
    let total_dirs = dirs.len() + chain_dirs;
    for d in 0..chain_dirs {
        let next = if d + 1 < chain_dirs {
            (dirs.len() + 1) as u32
        } else {
            (total_dirs + 3) as u32
        };
        dirs.push(DirSpec {
            name: b"a".to_vec(),
            children: vec![next],
        });
    }
    dirs[1].children = vec![total_dirs as u32, (total_dirs + 1) as u32];
    dirs[4].children = vec![(total_dirs + 2) as u32];

    let files = vec![
        raw_file(b"main", nso(BUILD, 0x11)),
        raw_file(b"main.npdm", npdm()),
        raw_file(TABLE, table_bytes),
        raw_file(b"f", b"deep-256-ok".to_vec()),
    ];
    let (bytes, _) = assemble_nup(&dirs, &files);
    fs::write(&nup_path, &bytes).unwrap();

    let mut source = FileSource::open(&nup_path).unwrap();
    let accepted = accept_nup_stable(&mut source, &[]).unwrap();
    let report = extract_nup(
        &accepted,
        &mut source,
        &out_dir,
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(report.romfs_files, 2);

    let mut leaf = out_dir.join("romfs");
    for _ in 0..chain_dirs {
        leaf.push("a");
    }
    leaf.push("f");
    assert_eq!(fs::read(&leaf).unwrap(), b"deep-256-ok");
}

#[test]
fn path_validator_rejects_traversal_and_nul() {
    assert!(validate_relative_extract_path("../secret", false).is_err());
    assert!(validate_relative_extract_path("/abs/path", false).is_err());
    assert!(validate_relative_extract_path("bad\0name", false).is_err());
    assert!(validate_relative_extract_path("exefs/nested", true).is_err());
}

#[test]
fn verify_extracted_copy_accepts_valid_and_refuses_tampering_drift_and_wrong_copy() {
    let temp = TempDir::new("verify-copy");
    let pkg = build_sample_package(0x22);
    let nup_path = temp.path().join("sample.nup");
    fs::write(&nup_path, &pkg.bytes).unwrap();
    let out_dir = temp.path().join("extracted");

    let mut source = FileSource::open(&nup_path).unwrap();
    let accepted = accept_nup_stable(&mut source, &[REQUIRED]).unwrap();
    extract_nup(
        &accepted,
        &mut source,
        &out_dir,
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();

    let manifest =
        verify_extracted_copy(&out_dir, &accepted, &AtomicBool::new(false)).expect("valid copy");
    assert_eq!(manifest.accepted_digest, accepted.accepted_digest());

    // Wrong AcceptedCopy (different sdk byte -> different accepted_digest).
    let other_pkg = build_sample_package(0x99);
    let other_nup = temp.path().join("other.nup");
    fs::write(&other_nup, &other_pkg.bytes).unwrap();
    let mut other_src = FileSource::open(&other_nup).unwrap();
    let other_accepted = accept_nup_stable(&mut other_src, &[REQUIRED]).unwrap();
    assert!(matches!(
        verify_extracted_copy(&out_dir, &other_accepted, &AtomicBool::new(false)),
        Err(ExtractError::DigestMismatch { .. })
    ));

    // Tampered manifest accepted_digest.
    let manifest_path = out_dir.join(EXTRACT_MANIFEST_NAME);
    let orig_manifest = fs::read_to_string(&manifest_path).unwrap();
    let bad_manifest = orig_manifest.replace(
        &format!(
            "accepted_digest={}",
            manifest
                .encode()
                .lines()
                .find(|l| l.starts_with("accepted_digest="))
                .unwrap()
                .strip_prefix("accepted_digest=")
                .unwrap()
        ),
        &format!("accepted_digest={}", "0".repeat(64)),
    );
    fs::write(&manifest_path, bad_manifest).unwrap();
    assert!(matches!(
        verify_extracted_copy(&out_dir, &accepted, &AtomicBool::new(false)),
        Err(ExtractError::DigestMismatch { .. })
    ));
    fs::write(&manifest_path, &orig_manifest).unwrap();

    // Tampered ExeFS file (same size -> DigestMismatch, different size -> SizeMismatch).
    let sdk_path = out_dir.join("exefs/sdk");
    let orig_sdk = fs::read(&sdk_path).unwrap();
    let mut flipped_sdk = orig_sdk.clone();
    flipped_sdk[16] ^= 0xff;
    fs::write(&sdk_path, &flipped_sdk).unwrap();
    assert!(matches!(
        verify_extracted_copy(&out_dir, &accepted, &AtomicBool::new(false)),
        Err(ExtractError::DigestMismatch { .. })
    ));
    let mut longer_sdk = orig_sdk.clone();
    longer_sdk.push(0);
    fs::write(&sdk_path, &longer_sdk).unwrap();
    assert!(matches!(
        verify_extracted_copy(&out_dir, &accepted, &AtomicBool::new(false)),
        Err(ExtractError::SizeMismatch { .. })
    ));
    fs::write(&sdk_path, &orig_sdk).unwrap();

    // Tampered RomFS file.
    let data_path = out_dir.join("romfs/Pack/sub/data.bin");
    let orig_data = fs::read(&data_path).unwrap();
    let mut flipped_data = orig_data.clone();
    flipped_data[0] ^= 0xff;
    fs::write(&data_path, &flipped_data).unwrap();
    assert!(matches!(
        verify_extracted_copy(&out_dir, &accepted, &AtomicBool::new(false)),
        Err(ExtractError::DigestMismatch { .. })
    ));
    fs::write(&data_path, &orig_data).unwrap();

    // Extra drift file in root, exefs, romfs, and extra empty dir in romfs.
    let root_drift = out_dir.join("stray.txt");
    fs::write(&root_drift, b"drift").unwrap();
    assert!(matches!(
        verify_extracted_copy(&out_dir, &accepted, &AtomicBool::new(false)),
        Err(ExtractError::UnsafePath(_))
    ));
    fs::remove_file(&root_drift).unwrap();

    let exefs_drift = out_dir.join("exefs/extra");
    fs::write(&exefs_drift, b"drift").unwrap();
    assert!(matches!(
        verify_extracted_copy(&out_dir, &accepted, &AtomicBool::new(false)),
        Err(ExtractError::UnsafePath(_))
    ));
    fs::remove_file(&exefs_drift).unwrap();

    let romfs_drift = out_dir.join("romfs/Pack/drift.bin");
    fs::write(&romfs_drift, b"drift").unwrap();
    assert!(matches!(
        verify_extracted_copy(&out_dir, &accepted, &AtomicBool::new(false)),
        Err(ExtractError::UnsafePath(_))
    ));
    fs::remove_file(&romfs_drift).unwrap();

    let romfs_dir_drift = out_dir.join("romfs/Pack/extra_dir");
    fs::create_dir(&romfs_dir_drift).unwrap();
    assert!(matches!(
        verify_extracted_copy(&out_dir, &accepted, &AtomicBool::new(false)),
        Err(ExtractError::UnsafePath(_))
    ));
    fs::remove_dir(&romfs_dir_drift).unwrap();

    // Cancellation stops immediately.
    assert!(matches!(
        verify_extracted_copy(&out_dir, &accepted, &AtomicBool::new(true)),
        Err(ExtractError::Cancelled)
    ));
}

#[cfg(unix)]
#[test]
fn verify_extracted_copy_refuses_symlinks_everywhere() {
    use std::os::unix::fs::symlink;
    let temp = TempDir::new("verify-symlinks");
    let pkg = build_sample_package(0x22);
    let nup_path = temp.path().join("sample.nup");
    fs::write(&nup_path, &pkg.bytes).unwrap();
    let out_dir = temp.path().join("extracted");

    let mut source = FileSource::open(&nup_path).unwrap();
    let accepted = accept_nup_stable(&mut source, &[REQUIRED]).unwrap();
    extract_nup(
        &accepted,
        &mut source,
        &out_dir,
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();

    // Symlink in romfs/.
    let link_in_romfs = out_dir.join("romfs/link");
    symlink("/etc/passwd", &link_in_romfs).unwrap();
    assert!(matches!(
        verify_extracted_copy(&out_dir, &accepted, &AtomicBool::new(false)),
        Err(ExtractError::SymlinkRefused(_))
    ));
    fs::remove_file(&link_in_romfs).unwrap();

    // Symlinked exefs file.
    let sdk_path = out_dir.join("exefs/sdk");
    let real_sdk = temp.path().join("real-sdk");
    fs::copy(&sdk_path, &real_sdk).unwrap();
    fs::remove_file(&sdk_path).unwrap();
    symlink(&real_sdk, &sdk_path).unwrap();
    assert!(matches!(
        verify_extracted_copy(&out_dir, &accepted, &AtomicBool::new(false)),
        Err(ExtractError::SymlinkRefused(_))
    ));
    fs::remove_file(&sdk_path).unwrap();
    fs::copy(&real_sdk, &sdk_path).unwrap();

    // Symlinked dest_root itself.
    let link_root = temp.path().join("linked-extracted");
    symlink(&out_dir, &link_root).unwrap();
    assert!(matches!(
        verify_extracted_copy(&link_root, &accepted, &AtomicBool::new(false)),
        Err(ExtractError::SymlinkRefused(_))
    ));
}
