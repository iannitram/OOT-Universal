//! Cross-platform authored/fake-toolchain integration tests for macOS Apple Silicon (`arm64`)
//! toolchain preflight, Mach-O verification, game build orchestration, C10 keyed receipts, and
//! C11 generation retention/eviction.
//!
//! Note: These tests exercise the orchestration, contract, and verification invariants using
//! authored Mach-O headers and fake tools on Linux/macOS/Windows CI hosts; physical Apple Silicon
//! hardware build/Metal acceptance remains gated on `M16`.

#![cfg(any(unix, windows))]

use oot_build_probe::macos_relink_game::{
    build_macos_relink_game_with_progress, evict_macos_relink_game_generation,
    lookup_verified_macos_relink_game_generation, minimal_macho_arm64_bytes,
    prune_macos_relink_game_generations, read_macos_relink_game_key_receipt,
    validate_macos_macho_arm64, verify_keyed_macos_relink_game_generation,
    verify_macos_relink_game_generation, MacosGameBuildSpec, MacosGameGenerationLock,
    MacosGameRetentionError, MacosGameRetentionPolicy, MacosGameRetentionRequest, MacosMachoRole,
    MACOS_GAME_DYLIB_NAME, MACOS_GAME_EXECUTABLE_NAME, MACOS_IMAGE_BIN_NAME,
};
use oot_build_probe::macos_toolchain::{
    probe_macos_toolchain, MacosCppDependency, MacosTool, MacosToolchainProblem,
    MacosToolchainSpec, MacosToolchainStatus, MACOS_FFMPEG_LIBS,
};
use oot_build_probe::prepare_cpm::DEFAULT_CPM_PINS;
use oot_build_probe::{CompilerIdentity, TargetTriple, VerifyError};
use oot_contracts::UpscalerCapability;
use oot_copy::extract::extract_nup;
use oot_copy::nup::{accept_nup_stable, crc32_ieee, AcceptedCopy, FileSource};
use sha2::{Digest, Sha256};
use std::fs;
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
            "oot-macos-build-{prefix}-{}-{stamp}-{id}",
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
            bytes: format!("authored-data-{salt}").into_bytes(),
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

fn prepare_extracted_copy(root: &Path, salt: u8) -> (AcceptedCopy, PathBuf) {
    let nup = root.join(format!("authored-{salt}.nup"));
    fs::write(&nup, assemble_authored_nup(salt)).expect("write authored nup");
    let mut source = FileSource::open(&nup).expect("open authored nup");
    let accepted = accept_nup_stable(&mut source, &[REQUIRED]).expect("accept authored nup");
    let extracted = root.join(format!("extracted-{salt}"));
    extract_nup(
        &accepted,
        &mut source,
        &extracted,
        |_| {},
        &AtomicBool::new(false),
    )
    .expect("extract authored nup");
    (accepted, extracted)
}

#[cfg(unix)]
fn write_executable(dir: &Path, name: &str, script: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\nset -eu\n{script}\n")).expect("write tool script");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod tool script");
    path
}

#[cfg(windows)]
fn write_executable(dir: &Path, name: &str, script: &str) -> PathBuf {
    let path = dir.join(format!("{name}.cmd"));
    fs::write(&path, format!("@echo off\r\n{script}\r\n")).expect("write tool cmd");
    path
}

fn populate_rx_cpm(rx_cpm: &Path) {
    for pin in DEFAULT_CPM_PINS {
        let marker_path = rx_cpm.join(pin.subdir.as_ref()).join(pin.marker.as_ref());
        if let Some(parent) = marker_path.parent() {
            fs::create_dir_all(parent).expect("create cpm dir");
        }
        fs::write(&marker_path, b"// pinned header\n").expect("write cpm sentinel");
    }
}

fn populate_ffmpeg(ffmpeg_prefix: &Path) {
    fs::create_dir_all(ffmpeg_prefix.join("include/libavcodec")).expect("ffmpeg include");
    fs::create_dir_all(ffmpeg_prefix.join("lib")).expect("ffmpeg lib");
    for lib in MACOS_FFMPEG_LIBS {
        fs::write(
            ffmpeg_prefix.join("lib").join(format!("lib{lib}.a")),
            b"!<arch>\n",
        )
        .expect("write fake ffmpeg static lib");
    }
}

fn populate_fake_macos_tools(bin_dir: &Path, target_triple: &str, include_metal: bool) {
    fs::create_dir_all(bin_dir).expect("create bin dir");

    #[cfg(unix)]
    {
        write_executable(
            bin_dir,
            "clang",
            &format!(
                "case \"${{1:-}}\" in\n\
                 --version) echo 'Apple clang version 16.0.0 (clang-1600.0.26.4)'; echo 'Target: {target_triple}';;\n\
                 -dumpmachine) echo '{target_triple}';;\n\
                 -dM) printf '#define __APPLE__ 1\\n#define __aarch64__ 1\\n#define __ARM_FEATURE_ATOMICS 1\\n';;\n\
                 *) echo 'Apple clang version 16.0.0';;\n\
                 esac"
            ),
        );
        write_executable(
            bin_dir,
            "clang++",
            &format!(
                "echo 'Apple clang version 16.0.0 (clang-1600.0.26.4)'\n\
                 echo 'Target: {target_triple}'"
            ),
        );
        write_executable(bin_dir, "cmake", "echo 'cmake version 3.30.2'");
        write_executable(bin_dir, "ninja", "echo '1.12.1'");
        write_executable(bin_dir, "xcrun", "echo 'xcrun version 70'");
        write_executable(
            bin_dir,
            "python3",
            "printf 'python 3 12\nok capstone\nok lz4\nok numpy\nok zstandard\n'",
        );
        write_executable(
            bin_dir,
            "df",
            "printf 'Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/disk3s1 100000000 10000000 90000000 10%% /\n'",
        );
        if include_metal {
            write_executable(bin_dir, "metal", "echo 'Apple metal version 32023.335'");
            write_executable(
                bin_dir,
                "metallib",
                "echo 'Apple metallib version 32023.335'",
            );
        }
    }

    #[cfg(windows)]
    {
        write_executable(
            bin_dir,
            "clang",
            &format!(
                "if \"%~1\"==\"--version\" goto do_ver\r\n\
                 if \"%~1\"==\"-dumpmachine\" goto do_dump\r\n\
                 if \"%~1\"==\"-dM\" goto do_dm\r\n\
                 echo Apple clang version 16.0.0\r\n\
                 exit /b 0\r\n\
                 :do_ver\r\n\
                 echo Apple clang version 16.0.0 (clang-1600.0.26.4)\r\n\
                 echo Target: {target_triple}\r\n\
                 exit /b 0\r\n\
                 :do_dump\r\n\
                 echo {target_triple}\r\n\
                 exit /b 0\r\n\
                 :do_dm\r\n\
                 echo #define __APPLE__ 1\r\n\
                 echo #define __aarch64__ 1\r\n\
                 echo #define __ARM_FEATURE_ATOMICS 1\r\n\
                 exit /b 0"
            ),
        );
        write_executable(
            bin_dir,
            "clang++",
            &format!(
                "echo Apple clang version 16.0.0 (clang-1600.0.26.4)\r\n\
                 echo Target: {target_triple}\r\n\
                 exit /b 0"
            ),
        );
        write_executable(bin_dir, "cmake", "echo cmake version 3.30.2\r\nexit /b 0");
        write_executable(bin_dir, "ninja", "echo 1.12.1\r\nexit /b 0");
        write_executable(bin_dir, "xcrun", "echo xcrun version 70\r\nexit /b 0");
        write_executable(
            bin_dir,
            "python3",
            "echo python 3 12\r\n             echo ok capstone\r\n             echo ok lz4\r\n             echo ok numpy\r\n             echo ok zstandard\r\n             exit /b 0",
        );
        write_executable(
            bin_dir,
            "df",
            "echo Filesystem 1024-blocks Used Available Capacity Mounted on\r\necho /dev/disk3s1 100000000 10000000 90000000 10%% /\r\nexit /b 0",
        );
        if include_metal {
            write_executable(
                bin_dir,
                "metal",
                "echo Apple metal version 32023.335\r\nexit /b 0",
            );
            write_executable(
                bin_dir,
                "metallib",
                "echo Apple metallib version 32023.335\r\nexit /b 0",
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Mach-O arm64 verification tests
// ---------------------------------------------------------------------------

#[test]
fn validate_macos_macho_arm64_accepts_valid_executable_and_dylib() {
    let tmp = TempDir::new("macho-ok");
    let exe_path = tmp.path().join(MACOS_GAME_EXECUTABLE_NAME);
    let dylib_path = tmp.path().join(MACOS_GAME_DYLIB_NAME);
    fs::write(
        &exe_path,
        minimal_macho_arm64_bytes(MacosMachoRole::Executable),
    )
    .expect("write exe");
    fs::write(
        &dylib_path,
        minimal_macho_arm64_bytes(MacosMachoRole::Dylib),
    )
    .expect("write dylib");

    validate_macos_macho_arm64(&exe_path, MacosMachoRole::Executable)
        .expect("valid arm64 MH_EXECUTE must pass");
    validate_macos_macho_arm64(&dylib_path, MacosMachoRole::Dylib)
        .expect("valid arm64 MH_DYLIB must pass");
}

#[test]
fn validate_macos_macho_arm64_rejects_role_mismatch_x86_64_fat_and_truncated() {
    let tmp = TempDir::new("macho-bad");

    let exe = tmp.path().join("exe");
    fs::write(&exe, minimal_macho_arm64_bytes(MacosMachoRole::Executable)).unwrap();
    assert!(matches!(
        validate_macos_macho_arm64(&exe, MacosMachoRole::Dylib),
        Err(VerifyError::InvalidMacosMachO(_))
    ));

    let dylib = tmp.path().join("dylib");
    fs::write(&dylib, minimal_macho_arm64_bytes(MacosMachoRole::Dylib)).unwrap();
    assert!(matches!(
        validate_macos_macho_arm64(&dylib, MacosMachoRole::Executable),
        Err(VerifyError::InvalidMacosMachO(_))
    ));

    // x86_64 Mach-O (CPU_TYPE_X86_64 = 0x0100_0007)
    let mut x86 = minimal_macho_arm64_bytes(MacosMachoRole::Executable);
    x86[4..8].copy_from_slice(&0x0100_0007_u32.to_le_bytes());
    let x86_path = tmp.path().join("x86_64_bin");
    fs::write(&x86_path, &x86).unwrap();
    let err = validate_macos_macho_arm64(&x86_path, MacosMachoRole::Executable).unwrap_err();
    assert!(matches!(err, VerifyError::InvalidMacosMachO(_)));
    let msg = err.to_string();
    assert!(
        !msg.contains(&tmp.path().to_string_lossy().into_owned()),
        "M10: Mach-O error must not leak host path: {msg}"
    );

    // Fat/universal Mach-O (0xCAFEBABE and 0xBEBAFECA)
    for (name, magic) in [
        ("fat_be", 0xCAFE_BABE_u32.to_be_bytes()),
        ("fat_le", 0xBEBA_FECA_u32.to_le_bytes()),
    ] {
        let mut fat = vec![0u8; 64];
        fat[0..4].copy_from_slice(&magic);
        let p = tmp.path().join(name);
        fs::write(&p, &fat).unwrap();
        assert!(matches!(
            validate_macos_macho_arm64(&p, MacosMachoRole::Executable),
            Err(VerifyError::InvalidMacosMachO(_))
        ));
    }

    // Truncated & non-Mach-O
    let trunc = tmp.path().join("trunc");
    fs::write(&trunc, [0xCF, 0xFA, 0xED, 0xFE]).unwrap();
    assert!(matches!(
        validate_macos_macho_arm64(&trunc, MacosMachoRole::Executable),
        Err(VerifyError::InvalidMacosMachO(_))
    ));

    let elf = tmp.path().join("elf");
    fs::write(&elf, b"\x7fELF00000000000000000000000000000000").unwrap();
    assert!(matches!(
        validate_macos_macho_arm64(&elf, MacosMachoRole::Executable),
        Err(VerifyError::InvalidMacosMachO(_))
    ));
}

#[cfg(unix)]
#[test]
fn validate_macos_macho_arm64_rejects_symlinks() {
    let tmp = TempDir::new("macho-symlink");
    let real = tmp.path().join("real");
    let link = tmp.path().join("link");
    fs::write(&real, minimal_macho_arm64_bytes(MacosMachoRole::Executable)).unwrap();
    std::os::unix::fs::symlink(&real, &link).unwrap();

    let err = validate_macos_macho_arm64(&link, MacosMachoRole::Executable).unwrap_err();
    assert!(matches!(err, VerifyError::Io(_)));
}

// ---------------------------------------------------------------------------
// macOS toolchain preflight tests
// ---------------------------------------------------------------------------

#[test]
fn probe_macos_toolchain_succeeds_with_fake_arm64_tools_and_metal() {
    let tmp = TempDir::new("probe-ok");
    let bin = tmp.path().join("bin");
    let rx_cpm = tmp.path().join("rx-cpm");
    let ffmpeg = tmp.path().join("ffmpeg");
    let sdk = tmp.path().join("MacOSX.sdk");
    let work = tmp.path().join("work");
    fs::create_dir_all(&sdk).unwrap();
    fs::write(sdk.join("SDKSettings.plist"), b"<plist/>").unwrap();
    fs::create_dir_all(&work).unwrap();
    populate_rx_cpm(&rx_cpm);
    populate_ffmpeg(&ffmpeg);
    populate_fake_macos_tools(&bin, "arm64-apple-darwin24.0.0", true);

    let mut spec = MacosToolchainSpec::new(vec![bin], rx_cpm, ffmpeg, work)
        .with_macos_sdk(sdk)
        .with_require_metal_tools(true);
    spec.required_free_bytes = 0;

    let probe = probe_macos_toolchain(&spec).expect("probe must succeed");
    assert_eq!(probe.status, MacosToolchainStatus::ReadyWithMetal);
    assert!(probe.has_metal_tools);
    assert_eq!(probe.target.as_str(), "arm64-apple-darwin24.0.0");
    assert!(probe.compiler.as_str().contains("Apple clang"));
}

#[test]
fn probe_macos_toolchain_rejects_x86_64_rosetta_and_post_m1_macros() {
    let tmp = TempDir::new("probe-bad-arch");
    let bin = tmp.path().join("bin");
    let rx_cpm = tmp.path().join("rx-cpm");
    let ffmpeg = tmp.path().join("ffmpeg");
    let work = tmp.path().join("work");
    fs::create_dir_all(&work).unwrap();
    populate_rx_cpm(&rx_cpm);
    populate_ffmpeg(&ffmpeg);
    populate_fake_macos_tools(&bin, "x86_64-apple-darwin24.0.0", false);

    let bad_macros = tmp.path().join("bad_macros.txt");
    fs::write(
        &bad_macros,
        "#define __APPLE__ 1\n#define __aarch64__ 1\n#define __ARM_FEATURE_ATOMICS 1\n#define __ARM_FEATURE_SME 1\n",
    )
    .unwrap();

    let mut spec =
        MacosToolchainSpec::new(vec![bin], rx_cpm, ffmpeg, work).with_m1_macro_override(bad_macros);
    spec.required_free_bytes = 0;

    let err = probe_macos_toolchain(&spec).unwrap_err();
    assert!(err
        .problems()
        .iter()
        .any(|p| matches!(p, MacosToolchainProblem::UnsupportedMacosTarget(_))));
    assert!(err
        .problems()
        .iter()
        .any(|p| matches!(p, MacosToolchainProblem::AppleSiliconFloorFailed { .. })));

    let rendered = err.to_string();
    assert!(
        !rendered.contains(&tmp.path().to_string_lossy().into_owned()),
        "M10: toolchain error must not leak host path: {rendered}"
    );
}

#[test]
fn probe_macos_toolchain_reports_missing_cpm_ffmpeg_sdk_and_metal() {
    let tmp = TempDir::new("probe-missing");
    let bin = tmp.path().join("bin");
    let rx_cpm = tmp.path().join("rx-cpm-empty");
    let ffmpeg = tmp.path().join("ffmpeg-missing");
    let sdk = tmp.path().join("MacOSX-missing.sdk");
    let work = tmp.path().join("work");
    fs::create_dir_all(&rx_cpm).unwrap();
    fs::create_dir_all(&work).unwrap();
    populate_fake_macos_tools(&bin, "arm64-apple-darwin24.0.0", false);

    let mut spec = MacosToolchainSpec::new(vec![bin], rx_cpm, ffmpeg, work)
        .with_macos_sdk(sdk)
        .with_require_metal_tools(true);
    spec.required_free_bytes = 0;

    let err = probe_macos_toolchain(&spec).unwrap_err();
    assert!(err
        .problems()
        .iter()
        .any(|p| matches!(p, MacosToolchainProblem::ToolMissing(MacosTool::Metal))));
    assert!(err
        .problems()
        .iter()
        .any(|p| matches!(p, MacosToolchainProblem::ToolMissing(MacosTool::Metallib))));
    assert!(err.problems().iter().any(|p| matches!(
        p,
        MacosToolchainProblem::CppDependencyMissing(MacosCppDependency::VulkanHeaders)
    )));
    assert!(err
        .problems()
        .iter()
        .any(|p| matches!(p, MacosToolchainProblem::FfmpegPrefixInvalid)));
    assert!(err
        .problems()
        .iter()
        .any(|p| matches!(p, MacosToolchainProblem::MacosSdkInvalid)));
}

// ---------------------------------------------------------------------------
// End-to-end fake-toolchain build + C10 keyed receipt + C11 eviction/retention
// ---------------------------------------------------------------------------

fn write_fake_python_builder(bin_dir: &Path, env_log: &Path) -> PathBuf {
    let exe_hex: String = minimal_macho_arm64_bytes(MacosMachoRole::Executable)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let dylib_hex: String = minimal_macho_arm64_bytes(MacosMachoRole::Dylib)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();

    #[cfg(unix)]
    {
        let script = format!(
            "out_dir=''\n\
             while [ $# -gt 0 ]; do\n\
               if [ \"$1\" = '--out' ]; then shift; out_dir=\"$1\"; fi\n\
               shift || true\n\
             done\n\
             printf 'RX_TARGET=%s\\nRELINK_VK_PREBUILT_OFF=%s\\nRELINK_NO_UPDATE_CHECK=%s\\nRELINK_NGX_SDK=%s\\nDYLD_INSERT_LIBRARIES=%s\\nOOT_METAL_CACHE_KEY=%s\\nOOT_METALFX_BUILD=%s\\n' \\\n\
               \"${{RX_TARGET:-}}\" \"${{RELINK_VK_PREBUILT_OFF:-}}\" \"${{RELINK_NO_UPDATE_CHECK:-}}\" \\\n\
               \"${{RELINK_NGX_SDK:-<unset>}}\" \"${{DYLD_INSERT_LIBRARIES:-<unset>}}\" \\\n\
               \"${{OOT_METAL_CACHE_KEY:-}}\" \"${{OOT_METALFX_BUILD:-}}\" > '{}'\n\
             echo '[RELINK_PROGRESS] stage=cmake_configure pct=10'\n\
             echo '[1/2] Building CXX object relink.o'\n\
             echo '[2/2] Linking CXX executable relink-game'\n\
             /usr/bin/python3 -c \"import os, pathlib, sys; d = pathlib.Path(sys.argv[1]); d.mkdir(parents=True, exist_ok=True); (d / '{MACOS_GAME_EXECUTABLE_NAME}').write_bytes(bytes.fromhex('{}')); (d / '{MACOS_GAME_DYLIB_NAME}').write_bytes(bytes.fromhex('{}')); (d / '{MACOS_IMAGE_BIN_NAME}').write_bytes(b'relink-macos-image'); os.chmod(d / '{MACOS_GAME_EXECUTABLE_NAME}', 0o755); os.chmod(d / '{MACOS_GAME_DYLIB_NAME}', 0o755)\" \"$out_dir\"\n",
            env_log.display(),
            exe_hex,
            dylib_hex,
        );
        write_executable(bin_dir, "fake-python", &script)
    }

    #[cfg(windows)]
    {
        let script = format!(
            "(\r\n\
               echo RX_TARGET=%RX_TARGET%\r\n\
               echo RELINK_VK_PREBUILT_OFF=%RELINK_VK_PREBUILT_OFF%\r\n\
               echo RELINK_NO_UPDATE_CHECK=%RELINK_NO_UPDATE_CHECK%\r\n\
               echo RELINK_NGX_SDK=%RELINK_NGX_SDK%\r\n\
               echo DYLD_INSERT_LIBRARIES=%DYLD_INSERT_LIBRARIES%\r\n\
               echo OOT_METAL_CACHE_KEY=%OOT_METAL_CACHE_KEY%\r\n\
               echo OOT_METALFX_BUILD=%OOT_METALFX_BUILD%\r\n\
             ) > \"{}\"\r\n\
             echo [RELINK_PROGRESS] stage=cmake_configure pct=10\r\n\
             echo [1/2] Building CXX object relink.o\r\n\
             echo [2/2] Linking CXX executable relink-game\r\n\
             set \"OUT_DIR=\"\r\n\
             :parse_args\r\n\
             if \"%~1\"==\"\" goto done_args\r\n\
             if \"%~1\"==\"--out\" (\r\n\
               set \"OUT_DIR=%~2\"\r\n\
               shift\r\n\
             )\r\n\
             shift\r\n\
             goto parse_args\r\n\
             :done_args\r\n\
             mkdir \"%OUT_DIR%\" 2>nul\r\n\
             \"%SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -NoProfile -Command \"$out=$env:OUT_DIR; $b=[byte[]]::new(64); $hex='{exe_hex}'; for($i=0;$i -lt 64;$i++){{$b[$i]=[Convert]::ToByte($hex.Substring($i*2,2),16)}}; [IO.File]::WriteAllBytes((Join-Path $out '{MACOS_GAME_EXECUTABLE_NAME}'),$b); $d=[byte[]]::new(64); $dhex='{dylib_hex}'; for($i=0;$i -lt 64;$i++){{$d[$i]=[Convert]::ToByte($dhex.Substring($i*2,2),16)}}; [IO.File]::WriteAllBytes((Join-Path $out '{MACOS_GAME_DYLIB_NAME}'),$d); [IO.File]::WriteAllText((Join-Path $out '{MACOS_IMAGE_BIN_NAME}'),'relink-macos-image')\"\r\n\
             exit /b 0",
            env_log.display(),
        );
        write_executable(bin_dir, "fake-python", &script)
    }
}

#[test]
fn build_macos_relink_game_end_to_end_keyed_receipt_eviction_and_pruning() {
    let tmp = TempDir::new("e2e");
    let (accepted_a, extracted_a) = prepare_extracted_copy(tmp.path(), 1);
    let (accepted_b, extracted_b) = prepare_extracted_copy(tmp.path(), 2);

    let source = tmp.path().join("relink-src");
    fs::create_dir_all(source.join("nx2")).unwrap();
    fs::write(source.join("nx2/build.py"), "# fake build.py\n").unwrap();
    fs::write(source.join("nx2/make_game.py"), "# fake make_game.py\n").unwrap();

    let rx_cpm = tmp.path().join("rx-cpm");
    populate_rx_cpm(&rx_cpm);
    let ffmpeg = tmp.path().join("ffmpeg");
    populate_ffmpeg(&ffmpeg);
    let sdk = tmp.path().join("MacOSX.sdk");
    fs::create_dir_all(&sdk).unwrap();
    fs::write(sdk.join("SDKSettings.plist"), b"<plist/>").unwrap();

    let bin = tmp.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let env_log = tmp.path().join("worker-env.txt");
    let fake_python = write_fake_python_builder(&bin, &env_log);
    let output_root = tmp.path().join("output");
    fs::create_dir_all(&output_root).unwrap();

    let metal_key = "a".repeat(64);
    let patch_digest = "b".repeat(64);
    let compiler = CompilerIdentity::new("Apple clang version 16.0.0").unwrap();
    let target = TargetTriple::new("arm64-apple-darwin24.0.0").unwrap();

    let spec_a = MacosGameBuildSpec::new(
        source.clone(),
        extracted_a,
        rx_cpm.clone(),
        fake_python.clone(),
        vec![bin.clone()],
        patch_digest.clone(),
        compiler.clone(),
        target.clone(),
    )
    .with_ffmpeg_prefix(ffmpeg.clone())
    .with_macos_sdk(sdk.clone())
    .with_upscaling(Some(UpscalerCapability::MetalFxSpatial))
    .with_metal_cache_key(metal_key.clone())
    .with_metal_compile_flags(vec!["-std=metal3.1".to_owned()]);

    let mut progress_events: Vec<String> = Vec::new();
    let report_a = build_macos_relink_game_with_progress(
        &spec_a,
        &accepted_a,
        &output_root,
        &mut |line| progress_events.push(line.to_owned()),
        || false,
    )
    .expect("fake-toolchain macOS build A must succeed");

    // Verify R28 / R11 / U07 / U13 worker environment invariants.
    let env_dump = fs::read_to_string(&env_log).expect("read worker env log");
    assert!(env_dump.contains("RX_TARGET=macos"), "env:\n{env_dump}");
    assert!(
        env_dump.contains("RELINK_VK_PREBUILT_OFF=1"),
        "env:\n{env_dump}"
    );
    assert!(
        env_dump.contains("RELINK_NO_UPDATE_CHECK=1"),
        "env:\n{env_dump}"
    );
    assert!(
        env_dump.contains(&format!("OOT_METAL_CACHE_KEY={metal_key}")),
        "env:\n{env_dump}"
    );
    assert!(env_dump.contains("OOT_METALFX_BUILD=1"), "env:\n{env_dump}");
    #[cfg(unix)]
    {
        assert!(
            env_dump.contains("RELINK_NGX_SDK=<unset>"),
            "env:\n{env_dump}"
        );
        assert!(
            env_dump.contains("DYLD_INSERT_LIBRARIES=<unset>"),
            "env:\n{env_dump}"
        );
    }

    // Verify live C2 progress forwarding occurred.
    assert!(
        !progress_events.is_empty(),
        "expected forwarded C2 RelinkProgressEvent lines"
    );

    // Verify C10 generation verification & keyed lookup.
    let verified =
        verify_macos_relink_game_generation(&report_a.generation).expect("verify generation A");
    assert_eq!(
        verified.relink_exe.size,
        minimal_macho_arm64_bytes(MacosMachoRole::Executable).len() as u64
    );
    assert_eq!(
        verified.relink_dylib.size,
        minimal_macho_arm64_bytes(MacosMachoRole::Dylib).len() as u64
    );

    let keyed = verify_keyed_macos_relink_game_generation(
        &report_a.generation,
        report_a.cache_key,
        accepted_a.accepted_digest(),
    )
    .expect("verify keyed generation A");
    assert_eq!(keyed.receipt.cache_key, report_a.cache_key);

    let receipt = read_macos_relink_game_key_receipt(&report_a.generation).expect("read receipt");
    assert_eq!(receipt.cache_key, report_a.cache_key);

    let found = lookup_verified_macos_relink_game_generation(
        &output_root,
        report_a.cache_key,
        accepted_a.accepted_digest(),
    )
    .expect("lookup succeeds");
    assert_eq!(found, Some(report_a.generation.clone()));

    // Build a second generation B and test C11 retention + lock protection + eviction.
    let spec_b = MacosGameBuildSpec::new(
        source,
        extracted_b,
        rx_cpm,
        fake_python,
        vec![bin],
        patch_digest,
        compiler,
        target,
    )
    .with_ffmpeg_prefix(ffmpeg)
    .with_macos_sdk(sdk);

    let report_b = build_macos_relink_game_with_progress(
        &spec_b,
        &accepted_b,
        &output_root,
        &mut |_| {},
        || false,
    )
    .expect("fake-toolchain macOS build B must succeed");
    assert_ne!(report_a.generation, report_b.generation);

    // Lock generation A and confirm eviction refuses while locked.
    let lock_a = MacosGameGenerationLock::acquire(&report_a.generation).expect("acquire lock A");
    let err = evict_macos_relink_game_generation(
        &output_root,
        &report_a.generation,
        Some(&report_b.generation),
    )
    .unwrap_err();
    assert!(matches!(err, MacosGameRetentionError::GenerationInUse));
    drop(lock_a);

    // Pruning with keep_rollbacks = 0 removes A while protecting active B.
    let policy = MacosGameRetentionPolicy {
        keep_rollbacks: 0,
        max_bytes: 1024 * 1024 * 1024,
    };
    let prune = prune_macos_relink_game_generations(&MacosGameRetentionRequest {
        output_root: &output_root,
        active: Some(&report_b.generation),
        rollback_order: &[],
        in_use: &[],
        policy: &policy,
    })
    .expect("prune generations");
    assert_eq!(prune.kept, vec![report_b.generation.clone()]);
    assert_eq!(prune.removed, vec![report_a.generation.clone()]);
    assert!(!report_a.generation.exists());
    assert!(report_b.generation.exists());

    // Active generation cannot be evicted directly.
    let active_err = evict_macos_relink_game_generation(
        &output_root,
        &report_b.generation,
        Some(&report_b.generation),
    )
    .unwrap_err();
    assert!(matches!(
        active_err,
        MacosGameRetentionError::ActiveGenerationProtected
    ));

    // Evicting B once no longer active succeeds.
    let freed = evict_macos_relink_game_generation(&output_root, &report_b.generation, None)
        .expect("evict B");
    assert!(freed > 0);
    assert!(!report_b.generation.exists());
}
