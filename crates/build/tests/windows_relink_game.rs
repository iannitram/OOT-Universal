// SPDX-License-Identifier: GPL-3.0-only
#![cfg(any(unix, windows))]
//! Cross-OS integration tests for Windows PE32+ verification, standalone renderer
//! (`relink_vk.dll`) and game (`relink-game.exe`, `relink_vk.dll`, `image.bin`) build
//! orchestration, live `[RELINK_PROGRESS]` / `@@stage` progress streaming, C10 keyed
//! receipt binding, and C11 generation retention, advisory locking, and eviction.
//!
//! Uses authored NUP fixtures, authored minimal PE32+ x64 headers, canonicalized temp dirs,
//! and real Python 3 fake donor scripts (`nx2/build.py` and `nx2/make_game.py`) — zero game
//! bytes, keys, or prebuilt binaries.

use oot_build_probe::{
    build_windows_relink_game, build_windows_relink_game_with_progress,
    build_windows_relink_renderer, default_windows_compile_jobs,
    evict_windows_relink_game_generation, is_allowed_windows_sidecar,
    is_tolerated_windows_runtime_file, lookup_verified_windows_relink_game_generation,
    minimal_pe32_plus_x64_bytes, prune_windows_relink_game_generations,
    publish_keyed_windows_relink_game_generation, publish_windows_relink_game_generation,
    read_windows_relink_game_key_receipt, validate_windows_pe,
    verify_keyed_windows_relink_game_generation, verify_windows_relink_game_generation,
    verify_windows_relink_renderer_generation, BuildError, CompilerIdentity, TargetTriple,
    VerifyError, WindowsGameBuildSpec, WindowsGameGenerationLock, WindowsGameRetentionError,
    WindowsGameRetentionPolicy, WindowsGameRetentionRequest, WindowsPeRole,
    WindowsRendererBuildSpec, WINDOWS_IMAGE_BIN_NAME, WINDOWS_RELINK_EXE_NAME,
    WINDOWS_RELINK_GAME_ARTIFACT_ID, WINDOWS_RELINK_RENDERER_ARTIFACT_ID,
    WINDOWS_RELINK_VK_DLL_NAME,
};
use oot_copy::extract::extract_nup;
use oot_copy::nup::{accept_nup_stable, crc32_ieee, AcceptedCopy, FileSource};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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

fn strip_verbatim(path: &Path) -> PathBuf {
    if let Some(s) = path.to_str() {
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path.to_path_buf()
}

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let id = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let raw = std::env::temp_dir().join(format!(
            "oot-win-game-{}-{}-{id}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&raw).unwrap();
        let canon = fs::canonicalize(&raw).unwrap();
        Self(strip_verbatim(&canon))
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

/// Resolves a working host Python 3 binary, executing a version probe so Windows
/// `WindowsApps\python.exe` Microsoft Store `AppExecLink` stubs (`exit 9009`) are skipped,
/// and canonicalizing the executable so Unix `/usr/bin/python3` symlinks resolve to the
/// underlying regular interpreter binary.
fn host_python() -> PathBuf {
    let path_var = std::env::var_os("PATH").expect("PATH must be set in test environment");
    #[cfg(windows)]
    let names = ["python.exe", "python3.exe", "python", "python3"];
    #[cfg(not(windows))]
    let names = ["python3", "python"];

    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let candidate = dir.join(name);
            if !candidate.is_file() {
                continue;
            }
            let ok = Command::new(&candidate)
                .args([
                    "-c",
                    "import sys; raise SystemExit(0 if sys.version_info[0] == 3 else 1)",
                ])
                .output()
                .is_ok_and(|out| out.status.success());
            if ok {
                if let Ok(canon) = fs::canonicalize(&candidate) {
                    return strip_verbatim(&canon);
                }
            }
        }
    }
    panic!("no working Python 3 interpreter found on PATH");
}

fn try_symlink_file(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).unwrap();
        true
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => true,
            Err(err) if err.raw_os_error() == Some(1314) => false,
            Err(err) => panic!("symlink_file failed: {err}"),
        }
    }
}

fn try_symlink_dir(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).unwrap();
        true
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_dir(target, link) {
            Ok(()) => true,
            Err(err) if err.raw_os_error() == Some(1314) => false,
            Err(err) => panic!("symlink_dir failed: {err}"),
        }
    }
}

// ---------------------------------------------------------------------------
// Authored minimal NUP builder (zero game bytes)
// ---------------------------------------------------------------------------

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
    let digest = Sha256::digest(&bytes[HEADER..HEADER + toc_size]);
    bytes[0x18..0x38].copy_from_slice(&digest);
    bytes
}

fn accept_and_extract(root: &Path, label: &str, salt: u8) -> (AcceptedCopy, PathBuf) {
    let nup_path = root.join(format!("{label}.nup"));
    fs::write(&nup_path, assemble_authored_nup(salt)).unwrap();
    let mut source = FileSource::open(&nup_path).unwrap();
    let accepted = accept_nup_stable(&mut source, &[REQUIRED]).unwrap();
    let extracted = root.join(format!("extracted-{label}"));
    extract_nup(
        &accepted,
        &mut source,
        &extracted,
        |_| {},
        &AtomicBool::new(false),
    )
    .unwrap();
    (accepted, extracted)
}

fn pe_bytes_with_salt(is_dll: bool, salt: u8) -> Vec<u8> {
    let mut bytes = minimal_pe32_plus_x64_bytes(is_dll);
    let last = bytes.len() - 1;
    bytes[last] = salt;
    bytes
}

fn entries(dir: &Path) -> BTreeSet<String> {
    fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

struct Fixture {
    temp: TempDir,
    python: PathBuf,
    tool_dir: PathBuf,
    mingw_dir: PathBuf,
    ffmpeg_dir: PathBuf,
    source: PathBuf,
    extracted: PathBuf,
    cpm: PathBuf,
    out: PathBuf,
    accepted: AcceptedCopy,
    pe_exe_template: PathBuf,
    pe_dll_template: PathBuf,
}

fn fixture() -> Fixture {
    let temp = TempDir::new();
    let root = temp.path();
    let python = host_python();
    let tool_dir = root.join("tools");
    fs::create_dir(&tool_dir).unwrap();
    let mingw_dir = root.join("mingw");
    fs::create_dir(&mingw_dir).unwrap();
    let ffmpeg_dir = root.join("ffmpeg");
    fs::create_dir(&ffmpeg_dir).unwrap();

    let source = root.join("src");
    fs::create_dir_all(source.join("nx2")).unwrap();
    fs::write(source.join("nx2/build.py"), "# stand-in\n").unwrap();
    fs::write(source.join("nx2/make_game.py"), "# stand-in\n").unwrap();

    let cpm = root.join("cpm");
    fs::create_dir(&cpm).unwrap();
    let out = root.join("out");
    fs::create_dir(&out).unwrap();
    let (accepted, extracted) = accept_and_extract(root, "main", 0x33);

    let pe_exe_template = root.join("authored-exe.bin");
    fs::write(&pe_exe_template, pe_bytes_with_salt(false, 0x11)).unwrap();
    let pe_dll_template = root.join("authored-dll.bin");
    fs::write(&pe_dll_template, pe_bytes_with_salt(true, 0x22)).unwrap();

    Fixture {
        temp,
        python,
        tool_dir,
        mingw_dir,
        ffmpeg_dir,
        source,
        extracted,
        cpm,
        out,
        accepted,
        pe_exe_template,
        pe_dll_template,
    }
}

impl Fixture {
    fn renderer_spec(&self) -> WindowsRendererBuildSpec {
        let mut spec = WindowsRendererBuildSpec::new(
            self.source.clone(),
            self.cpm.clone(),
            self.python.clone(),
            vec![self.tool_dir.clone()],
        )
        .with_mingw_root(self.mingw_dir.clone());
        spec.jobs = 3;
        spec.deadline = Duration::from_secs(20);
        spec
    }

    fn game_spec(&self) -> WindowsGameBuildSpec {
        let mut spec = WindowsGameBuildSpec::new(
            self.source.clone(),
            self.extracted.clone(),
            self.cpm.clone(),
            self.python.clone(),
            vec![self.tool_dir.clone()],
            "c".repeat(64),
            CompilerIdentity::new("clang version 22.1.8").unwrap(),
            TargetTriple::new("x86_64-w64-mingw32").unwrap(),
        )
        .with_mingw_root(self.mingw_dir.clone())
        .with_ffmpeg_prefix(self.ffmpeg_dir.clone());
        spec.jobs = 4;
        spec.deadline = Duration::from_secs(20);
        spec
    }

    fn stage_authored_game(&self, dir_name: &str, salt: u8, image_size: usize) -> PathBuf {
        let staged = self.temp.path().join(dir_name);
        fs::create_dir_all(&staged).unwrap();
        fs::write(
            staged.join(WINDOWS_RELINK_EXE_NAME),
            pe_bytes_with_salt(false, salt),
        )
        .unwrap();
        fs::write(
            staged.join(WINDOWS_RELINK_VK_DLL_NAME),
            pe_bytes_with_salt(true, salt.wrapping_add(1)),
        )
        .unwrap();
        let mut img = vec![b'I'; image_size.max(1)];
        img[0] = salt;
        fs::write(staged.join(WINDOWS_IMAGE_BIN_NAME), img).unwrap();
        staged
    }
}

// ---------------------------------------------------------------------------
// 1. PE32+ x86_64 Verifier Tests
// ---------------------------------------------------------------------------

#[test]
fn pe32_plus_verifier_enforces_exe_vs_dll_roles_and_rejects_malformed_headers() {
    let tmp = TempDir::new();
    let exe_path = tmp.path().join("valid.exe");
    let dll_path = tmp.path().join("valid.dll");
    fs::write(&exe_path, minimal_pe32_plus_x64_bytes(false)).unwrap();
    fs::write(&dll_path, minimal_pe32_plus_x64_bytes(true)).unwrap();

    assert!(validate_windows_pe(&exe_path, WindowsPeRole::Executable).is_ok());
    assert!(matches!(
        validate_windows_pe(&exe_path, WindowsPeRole::Dll),
        Err(VerifyError::InvalidWindowsPe(_))
    ));
    assert!(validate_windows_pe(&dll_path, WindowsPeRole::Dll).is_ok());
    assert!(matches!(
        validate_windows_pe(&dll_path, WindowsPeRole::Executable),
        Err(VerifyError::InvalidWindowsPe(_))
    ));

    // Reject ELF magic.
    let elf_path = tmp.path().join("linux.elf");
    fs::write(&elf_path, [b"\x7fELF".as_slice(), &[0_u8; 512]].concat()).unwrap();
    assert!(matches!(
        validate_windows_pe(&elf_path, WindowsPeRole::Executable),
        Err(VerifyError::InvalidWindowsPe(_))
    ));

    // Reject 32-bit x86 COFF machine (`0x014c`).
    let mut x86_bytes = minimal_pe32_plus_x64_bytes(false);
    x86_bytes[0x44..0x46].copy_from_slice(&0x014C_u16.to_le_bytes());
    let x86_path = tmp.path().join("x86.exe");
    fs::write(&x86_path, x86_bytes).unwrap();
    assert!(matches!(
        validate_windows_pe(&x86_path, WindowsPeRole::Executable),
        Err(VerifyError::InvalidWindowsPe(_))
    ));

    // Reject 32-bit PE32 optional header magic (`0x010b`).
    let mut pe32_bytes = minimal_pe32_plus_x64_bytes(false);
    pe32_bytes[0x58..0x5A].copy_from_slice(&0x010B_u16.to_le_bytes());
    let pe32_path = tmp.path().join("pe32.exe");
    fs::write(&pe32_path, pe32_bytes).unwrap();
    assert!(matches!(
        validate_windows_pe(&pe32_path, WindowsPeRole::Executable),
        Err(VerifyError::InvalidWindowsPe(_))
    ));

    // Reject truncated section raw data.
    let mut trunc_bytes = minimal_pe32_plus_x64_bytes(false);
    trunc_bytes.truncate(0x300);
    let trunc_path = tmp.path().join("trunc.exe");
    fs::write(&trunc_path, trunc_bytes).unwrap();
    assert!(matches!(
        validate_windows_pe(&trunc_path, WindowsPeRole::Executable),
        Err(VerifyError::InvalidWindowsPe(_))
    ));

    // Reject symlinked PE binary.
    let sym_path = tmp.path().join("linked.exe");
    if try_symlink_file(&exe_path, &sym_path) {
        assert!(validate_windows_pe(&sym_path, WindowsPeRole::Executable).is_err());
    }
}

// ---------------------------------------------------------------------------
// 2. Windows Standalone Renderer Build & Verifier Tests
// ---------------------------------------------------------------------------

#[test]
fn build_windows_relink_renderer_publishes_verified_pe_dll_with_scrubbed_env() {
    let fx = fixture();
    let args_out = fx.temp.path().join("renderer-args.txt");
    let env_out = fx.temp.path().join("renderer-env.txt");
    let script = format!(
        "import os, pathlib, shutil, sys\n\
         pathlib.Path(r'''{args}''').write_text('\\n'.join(sys.argv[1:] + [os.getcwd()]), encoding='utf-8')\n\
         pathlib.Path(r'''{env}''').write_text('\\n'.join(f'{{k}}={{v}}' for k, v in sorted(os.environ.items())), encoding='utf-8')\n\
         dest = pathlib.Path(os.environ['OOT_WORK']) / 'sa' / 'build'\n\
         dest.mkdir(parents=True, exist_ok=True)\n\
         shutil.copyfile(r'''{dll}''', dest / 'relink_vk.dll')\n",
        args = args_out.display(),
        env = env_out.display(),
        dll = fx.pe_dll_template.display(),
    );
    fs::write(fx.source.join("nx2/build.py"), script).unwrap();

    let generation = build_windows_relink_renderer(&fx.renderer_spec(), &fx.out, || false).unwrap();
    assert_eq!(
        entries(&generation),
        BTreeSet::from(["artifact.manifest".to_owned(), "relink_vk.dll".to_owned()])
    );
    let record = verify_windows_relink_renderer_generation(&generation).unwrap();
    assert_eq!(record.artifact_id, WINDOWS_RELINK_RENDERER_ARTIFACT_ID);
    assert_eq!(record.size, 1024);
    assert_eq!(entries(&fx.out).len(), 1);

    let recorded_args = fs::read_to_string(&args_out).unwrap();
    let arg_lines: Vec<&str> = recorded_args.lines().collect();
    assert_eq!(&arg_lines[..3], ["--standalone", "--jobs", "3"]);
    assert_eq!(Path::new(arg_lines[3]), fx.source);

    let recorded_env: BTreeMap<String, String> = fs::read_to_string(&env_out)
        .unwrap()
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    assert_eq!(
        recorded_env.get("RX_TARGET").map(String::as_str),
        Some("windows")
    );
    assert_eq!(
        recorded_env.get("RX_RELEASE").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        recorded_env.get("RX_VK_ONLY").map(String::as_str),
        Some("1")
    );
    assert_eq!(
        recorded_env
            .get("RELINK_VK_PREBUILT_OFF")
            .map(String::as_str),
        Some("1")
    );
    assert_eq!(
        recorded_env.get("RX_CPM").map(Path::new),
        Some(fx.cpm.as_path())
    );
    assert_eq!(
        recorded_env.get("RELINK_MINGW").map(Path::new),
        Some(fx.mingw_dir.as_path())
    );
    assert!(!recorded_env.contains_key("RELINK_NGX_SDK"));

    // Reject an `.exe` written where `relink_vk.dll` is expected.
    let bad_script = format!(
        "import os, pathlib, shutil\n\
         dest = pathlib.Path(os.environ['OOT_WORK']) / 'sa' / 'build'\n\
         dest.mkdir(parents=True, exist_ok=True)\n\
         shutil.copyfile(r'''{}''', dest / 'relink_vk.dll')\n",
        fx.pe_exe_template.display()
    );
    fs::write(fx.source.join("nx2/build.py"), bad_script).unwrap();
    let err = build_windows_relink_renderer(&fx.renderer_spec(), &fx.out, || false).unwrap_err();
    assert!(matches!(
        err,
        BuildError::SharedLibraryVerification(VerifyError::InvalidWindowsPe(_))
    ));
    assert_eq!(
        entries(&fx.out).len(),
        1,
        "failed build leaves prior generation only"
    );
}

// ---------------------------------------------------------------------------
// 3. Windows Game Build, Live Progress, Sidecars & C10 Keyed Receipt Tests
// ---------------------------------------------------------------------------

#[test]
fn build_windows_relink_game_streams_progress_verifies_sidecars_and_binds_c10_receipt() {
    let fx = fixture();
    let args_out = fx.temp.path().join("game-args.txt");
    let env_out = fx.temp.path().join("game-env.txt");
    let script = format!(
        "import os, pathlib, shutil, sys\n\
         print('[RELINK_PROGRESS] stage=lift pct=25', flush=True)\n\
         print('@@stage compile Compiling Windows units', flush=True)\n\
         print('progress 0.750 Linking relink-game.exe', flush=True)\n\
         pathlib.Path(r'''{args}''').write_text('\\n'.join(sys.argv[1:]), encoding='utf-8')\n\
         pathlib.Path(r'''{env}''').write_text('\\n'.join(f'{{k}}={{v}}' for k, v in sorted(os.environ.items())), encoding='utf-8')\n\
         out_idx = sys.argv.index('--out')\n\
         out_dir = pathlib.Path(sys.argv[out_idx + 1])\n\
         shutil.copyfile(r'''{exe}''', out_dir / 'relink-game.exe')\n\
         shutil.copyfile(r'''{dll}''', out_dir / 'relink_vk.dll')\n\
         (out_dir / 'image.bin').write_bytes(b'authored-windows-image-payload')\n\
         shutil.copyfile(r'''{dll}''', out_dir / 'SDL2.dll')\n\
         (out_dir / 'language.txt').write_text('en\\n', encoding='utf-8')\n\
         (out_dir / 'relink_shaders.bin').write_bytes(b'shaders')\n\
         (out_dir / 'romfs' / 'Pack').mkdir(parents=True, exist_ok=True)\n\
         (out_dir / 'romfs' / 'Pack' / 'asset.bin').write_bytes(b'asset')\n\
         (out_dir / 'cache').mkdir(parents=True, exist_ok=True)\n",
        args = args_out.display(),
        env = env_out.display(),
        exe = fx.pe_exe_template.display(),
        dll = fx.pe_dll_template.display(),
    );
    fs::write(fx.source.join("nx2/make_game.py"), script).unwrap();

    let spec = fx.game_spec();
    let expected_key = spec.cache_key(&fx.accepted).unwrap();
    let mut streamed_lines = Vec::new();
    let generation = build_windows_relink_game_with_progress(
        &spec,
        &fx.accepted,
        &fx.out,
        &mut |line| streamed_lines.push(line.to_owned()),
        || false,
    )
    .expect("Windows game build should succeed");

    assert!(streamed_lines
        .iter()
        .any(|l| l == "[RELINK_PROGRESS] stage=lift pct=25"));
    assert!(streamed_lines
        .iter()
        .any(|l| l == "@@stage compile Compiling Windows units"));
    assert!(streamed_lines
        .iter()
        .any(|l| l == "progress 0.750 Linking relink-game.exe"));

    assert_eq!(
        entries(&generation),
        BTreeSet::from([
            "SDL2.dll".to_owned(),
            "artifact.key".to_owned(),
            "artifact.manifest".to_owned(),
            "cache".to_owned(),
            "image.bin".to_owned(),
            "language.txt".to_owned(),
            "relink-game.exe".to_owned(),
            "relink_shaders.bin".to_owned(),
            "relink_vk.dll".to_owned(),
            "romfs".to_owned(),
        ])
    );

    let record = verify_windows_relink_game_generation(&generation).unwrap();
    assert_eq!(record.artifact_id, WINDOWS_RELINK_GAME_ARTIFACT_ID);
    assert_eq!(record.relink_exe.size, 1024);
    assert_eq!(record.relink_vk_dll.size, 1024);
    assert_eq!(
        record
            .sidecars
            .iter()
            .map(|(n, _)| n.as_str())
            .collect::<Vec<_>>(),
        vec!["SDL2.dll", "language.txt", "relink_shaders.bin"]
    );

    let keyed = verify_keyed_windows_relink_game_generation(
        &generation,
        expected_key,
        fx.accepted.accepted_digest(),
    )
    .unwrap();
    assert_eq!(keyed.artifact, record);
    assert_eq!(
        read_windows_relink_game_key_receipt(&generation).unwrap(),
        keyed.receipt
    );
    assert_eq!(
        lookup_verified_windows_relink_game_generation(
            &fx.out,
            expected_key,
            fx.accepted.accepted_digest()
        )
        .unwrap(),
        Some(generation.clone())
    );

    // Check CLI arguments and scrubbed R28 environment.
    let arg_lines: Vec<String> = fs::read_to_string(&args_out)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(arg_lines[0], "--exefs");
    assert!(!arg_lines[1].starts_with(r"\\?\"));
    assert_eq!(arg_lines[2], "--romfs");
    assert_eq!(arg_lines[4], "--out");
    assert_eq!(arg_lines[6], "--work");
    assert_eq!(&arg_lines[8..], ["--jobs", "4", "--progress-lines"]);

    let env_map: BTreeMap<String, String> = fs::read_to_string(&env_out)
        .unwrap()
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    assert_eq!(
        env_map.get("RX_TARGET").map(String::as_str),
        Some("windows")
    );
    assert_eq!(env_map.get("RX_RELEASE").map(String::as_str), Some("1"));
    assert_eq!(
        env_map.get("RELINK_VK_PREBUILT_OFF").map(String::as_str),
        Some("1")
    );
    assert!(!env_map.contains_key("RELINK_NGX_SDK"));
    assert!(!env_map.contains_key("RX_VK_ONLY"));
    assert!(env_map.contains_key("TEMP") && env_map.contains_key("TMP"));
    assert!(env_map.contains_key("LOCALAPPDATA") && env_map.contains_key("USERPROFILE"));

    // Tampering with a verified sidecar file (`SDL2.dll`) after publication fails closed.
    let mut sdl_bytes = fs::read(generation.join("SDL2.dll")).unwrap();
    let last = sdl_bytes.len() - 1;
    sdl_bytes[last] ^= 0xFF;
    fs::write(generation.join("SDL2.dll"), sdl_bytes).unwrap();
    assert!(matches!(
        verify_windows_relink_game_generation(&generation),
        Err(VerifyError::DigestMismatch)
    ));
}

#[test]
fn parent_ngx_sdk_subprocess_entry() {
    if std::env::var_os("OOT_WIN_RELINK_NGX_CHILD").is_none() {
        return;
    }
    let fx = fixture();
    let env_out = fx.temp.path().join("ngx-env.txt");
    let script = format!(
        "import os, pathlib, shutil, sys\n\
         pathlib.Path(r'''{env}''').write_text('\\n'.join(f'{{k}}={{v}}' for k, v in sorted(os.environ.items())), encoding='utf-8')\n\
         out_dir = pathlib.Path(sys.argv[sys.argv.index('--out') + 1])\n\
         shutil.copyfile(r'''{exe}''', out_dir / 'relink-game.exe')\n\
         shutil.copyfile(r'''{dll}''', out_dir / 'relink_vk.dll')\n\
         (out_dir / 'image.bin').write_bytes(b'img')\n",
        env = env_out.display(),
        exe = fx.pe_exe_template.display(),
        dll = fx.pe_dll_template.display(),
    );
    fs::write(fx.source.join("nx2/make_game.py"), script).unwrap();
    let generation =
        build_windows_relink_game(&fx.game_spec(), &fx.accepted, &fx.out, || false).unwrap();
    assert!(generation.is_dir());
    let env_text = fs::read_to_string(&env_out).unwrap();
    assert!(!env_text.lines().any(|l| l.starts_with("RELINK_NGX_SDK=")));
    assert!(env_text.lines().any(|l| l == "RELINK_VK_PREBUILT_OFF=1"));
}

#[test]
fn parent_ngx_sdk_is_scrubbed_and_extracted_copy_tampering_or_unlisted_files_fail_closed() {
    let exe = std::env::current_exe().unwrap();
    let sub = Command::new(exe)
        .args(["--exact", "parent_ngx_sdk_subprocess_entry", "--nocapture"])
        .env("OOT_WIN_RELINK_NGX_CHILD", "1")
        .env("RELINK_NGX_SDK", "C:\\forbidden\\ngx")
        .output()
        .unwrap();
    assert!(
        sub.status.success(),
        "subprocess failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&sub.stdout),
        String::from_utf8_lossy(&sub.stderr)
    );

    // Unlisted output file (e.g. `nvngx_dlss.dll`) is rejected.
    let fx = fixture();
    let unlisted_script = format!(
        "import pathlib, shutil, sys\n\
         out_dir = pathlib.Path(sys.argv[sys.argv.index('--out') + 1])\n\
         shutil.copyfile(r'''{exe}''', out_dir / 'relink-game.exe')\n\
         shutil.copyfile(r'''{dll}''', out_dir / 'relink_vk.dll')\n\
         (out_dir / 'image.bin').write_bytes(b'img')\n\
         shutil.copyfile(r'''{dll}''', out_dir / 'nvngx_dlss.dll')\n",
        exe = fx.pe_exe_template.display(),
        dll = fx.pe_dll_template.display(),
    );
    fs::write(fx.source.join("nx2/make_game.py"), unlisted_script).unwrap();
    let err =
        build_windows_relink_game(&fx.game_spec(), &fx.accepted, &fx.out, || false).unwrap_err();
    assert!(matches!(
        err,
        BuildError::GameVerification(VerifyError::UnexpectedGameEntries)
    ));
    assert!(entries(&fx.out).is_empty());

    // Tampered extracted copy fails `verify_extracted_copy_cancellable` before worker runs.
    let marker = fx.temp.path().join("worker-ran");
    fs::write(
        fx.source.join("nx2/make_game.py"),
        format!(
            "import pathlib\npathlib.Path(r'''{}''').write_text('ran')\n",
            marker.display()
        ),
    )
    .unwrap();
    fs::write(fx.extracted.join("romfs").join(REQUIRED), b"tampered").unwrap();
    let err =
        build_windows_relink_game(&fx.game_spec(), &fx.accepted, &fx.out, || false).unwrap_err();
    assert!(matches!(err, BuildError::ExtractedCopyVerification(_)));
    assert!(
        !marker.exists(),
        "worker must not launch after tampered extracted copy"
    );
}

#[test]
fn publish_unkeyed_and_keyed_deduplicates_identical_generations() {
    let fx = fixture();
    let s1 = fx.stage_authored_game("stage-1", 0x41, 128);
    let g1 = publish_windows_relink_game_generation(&fx.out, &s1).unwrap();
    assert!(verify_windows_relink_game_generation(&g1).is_ok());
    assert!(matches!(
        read_windows_relink_game_key_receipt(&g1),
        Err(VerifyError::KeyReceiptMissing)
    ));

    let s2 = fx.stage_authored_game("stage-2", 0x41, 128);
    let g2 = publish_windows_relink_game_generation(&fx.out, &s2).unwrap();
    assert_eq!(g1, g2);
    assert!(
        s2.exists(),
        "deduplicated stage is left untouched for caller cleanup"
    );

    let key = fx.game_spec().cache_key(&fx.accepted).unwrap();
    let s3 = fx.stage_authored_game("stage-3", 0x52, 256);
    let gk = publish_keyed_windows_relink_game_generation(
        &fx.out,
        &s3,
        fx.accepted.accepted_digest(),
        key,
    )
    .unwrap();
    assert!(
        verify_keyed_windows_relink_game_generation(&gk, key, fx.accepted.accepted_digest())
            .is_ok()
    );
}

// ---------------------------------------------------------------------------
// 4. C11 Windows Retention, Advisory Locking & Eviction Tests
// ---------------------------------------------------------------------------

#[test]
fn c11_retention_locking_budget_and_concurrent_eviction_are_race_and_handle_safe() {
    let fx = fixture();
    let key = fx.game_spec().cache_key(&fx.accepted).unwrap();
    let publish_n = |idx: u8, image_bytes: usize| -> PathBuf {
        let staged = fx.stage_authored_game(&format!("stage-ret-{idx}"), idx, image_bytes);
        publish_keyed_windows_relink_game_generation(
            &fx.out,
            &staged,
            fx.accepted.accepted_digest(),
            key,
        )
        .unwrap()
    };

    let g1 = publish_n(1, 32_768);
    let g2 = publish_n(2, 32_768);
    let g3 = publish_n(3, 32_768);
    let g4 = publish_n(4, 32_768);
    let stale = fx.out.join("staging-crash-leftover");
    fs::create_dir(&stale).unwrap();
    fs::write(stale.join("tmp.bin"), b"leftover").unwrap();

    // Keep active `g4` + 1 rollback `g3`, evict `g2` & `g1`, clean `staging-*`.
    let policy = WindowsGameRetentionPolicy {
        keep_rollbacks: 1,
        max_bytes: u64::MAX,
    };
    let report = prune_windows_relink_game_generations(&WindowsGameRetentionRequest {
        output_root: &fx.out,
        active: Some(&g4),
        rollback_order: &[g3.clone(), g2.clone(), g1.clone()],
        in_use: &[],
        policy: &policy,
    })
    .unwrap();
    assert_eq!(report.kept, vec![g4.clone(), g3.clone()]);
    assert_eq!(
        report.removed.iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([&g2, &g1])
    );
    assert_eq!(report.removed_staging, vec![stale.clone()]);
    assert!(!stale.exists() && !g1.exists() && !g2.exists());

    // Direct eviction refuses `active` and `WindowsGameGenerationLock`-held generation.
    assert!(matches!(
        evict_windows_relink_game_generation(&fx.out, &g4, Some(&g4)),
        Err(WindowsGameRetentionError::ActiveGenerationProtected)
    ));
    let lock = WindowsGameGenerationLock::acquire(&g3).unwrap();
    assert_eq!(lock.generation(), g3.as_path());
    assert!(matches!(
        evict_windows_relink_game_generation(&fx.out, &g3, Some(&g4)),
        Err(WindowsGameRetentionError::GenerationInUse)
    ));

    // Releasing the lock closes the handle cleanly so eviction removes both dir and `.lock`.
    let lock_file = lock.lock_path().to_path_buf();
    lock.release();
    let freed = evict_windows_relink_game_generation(&fx.out, &g3, Some(&g4)).unwrap();
    assert!(freed >= 32_768);
    assert!(!g3.exists());
    assert!(!lock_file.exists());

    // Symlink inside `output_root` is refused with path-free Display.
    let outside = fx.temp.path().join("outside-keep");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("sentinel.txt"), b"safe").unwrap();
    let sym_gen = fx.out.join("generation-symlink");
    if try_symlink_dir(&outside, &sym_gen) {
        let err = evict_windows_relink_game_generation(&fx.out, &sym_gen, Some(&g4)).unwrap_err();
        assert!(matches!(err, WindowsGameRetentionError::SymlinkRefused));
        assert!(!err.to_string().contains(fx.temp.path().to_str().unwrap()));
        #[cfg(windows)]
        fs::remove_dir(&sym_gen).unwrap();
        #[cfg(not(windows))]
        fs::remove_file(&sym_gen).unwrap();
    }
    assert_eq!(fs::read(outside.join("sentinel.txt")).unwrap(), b"safe");

    // Multi-threaded lock vs eviction race check across 8 rounds.
    for round in 0..8_u8 {
        let g = publish_n(20 + round, 1024);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let b1 = barrier.clone();
        let g_lock = g.clone();
        let t1 = std::thread::spawn(move || {
            b1.wait();
            WindowsGameGenerationLock::acquire(&g_lock)
        });
        let b2 = barrier.clone();
        let out_dir = fx.out.clone();
        let g_evict = g.clone();
        let t2 = std::thread::spawn(move || {
            b2.wait();
            evict_windows_relink_game_generation(&out_dir, &g_evict, None)
        });
        match (t1.join().unwrap(), t2.join().unwrap()) {
            (Ok(held), Err(WindowsGameRetentionError::GenerationInUse)) => {
                assert!(held.generation().is_dir());
                held.release();
                evict_windows_relink_game_generation(&fx.out, &g, None).unwrap();
            }
            (Err(_), Ok(_)) => {
                assert!(!g.exists());
            }
            (Ok(_), Ok(_)) => panic!("lock and eviction must never both succeed"),
            (l, e) => panic!("unexpected race result: lock={l:?}, evict={e:?}"),
        }
    }
}

#[test]
fn cancellation_timeout_and_disk_budget_pruning_preserve_last_good_generations() {
    let fx = fixture();
    let prior_stage = fx.stage_authored_game("stage-prior", 0x77, 16_384);
    let key = fx.game_spec().cache_key(&fx.accepted).unwrap();
    let prior = publish_keyed_windows_relink_game_generation(
        &fx.out,
        &prior_stage,
        fx.accepted.accepted_digest(),
        key,
    )
    .unwrap();
    let before = entries(&fx.out);

    // Pre-start cancellation on game build.
    assert!(matches!(
        build_windows_relink_game(&fx.game_spec(), &fx.accepted, &fx.out, || true),
        Err(BuildError::Cancelled)
    ));
    assert_eq!(entries(&fx.out), before);

    // Mid-run cancellation and deadline timeout on game build.
    let started_marker = fx.temp.path().join("game-started.txt");
    fs::write(
        fx.source.join("nx2/make_game.py"),
        format!(
            "import pathlib, time\npathlib.Path(r'''{}''').write_text('1')\ntime.sleep(30)\n",
            started_marker.display()
        ),
    )
    .unwrap();
    let err = build_windows_relink_game(&fx.game_spec(), &fx.accepted, &fx.out, || {
        started_marker.exists()
    })
    .unwrap_err();
    assert!(matches!(err, BuildError::Cancelled), "{err:?}");
    assert_eq!(entries(&fx.out), before);

    let mut short_spec = fx.game_spec();
    short_spec.deadline = Duration::from_millis(200);
    let err = build_windows_relink_game(&short_spec, &fx.accepted, &fx.out, || false).unwrap_err();
    assert!(
        matches!(err, BuildError::SharedLibraryWorkerTimeout),
        "{err:?}"
    );
    assert_eq!(entries(&fx.out), before);
    assert!(verify_windows_relink_game_generation(&prior).is_ok());

    // Disk budget (`max_bytes`) smaller than `active` keeps `active`, evicts rollbacks, and flags `over_budget`.
    let rollback_stage = fx.stage_authored_game("stage-rb", 0x78, 16_384);
    let rollback = publish_keyed_windows_relink_game_generation(
        &fx.out,
        &rollback_stage,
        fx.accepted.accepted_digest(),
        key,
    )
    .unwrap();
    let tiny_policy = WindowsGameRetentionPolicy {
        keep_rollbacks: 3,
        max_bytes: 32,
    };
    let report = prune_windows_relink_game_generations(&WindowsGameRetentionRequest {
        output_root: &fx.out,
        active: Some(&prior),
        rollback_order: std::slice::from_ref(&rollback),
        in_use: &[],
        policy: &tiny_policy,
    })
    .unwrap();
    assert_eq!(report.kept, vec![prior.clone()]);
    assert_eq!(report.removed, vec![rollback.clone()]);
    assert!(report.over_budget);
    assert!(prior.is_dir() && !rollback.exists());
}

// ---------------------------------------------------------------------------
// 5. Real make_game.py Output Layout, Overlays & Scratch CPM FFmpeg Tests
// ---------------------------------------------------------------------------

#[test]
fn new_windows_sidecars_dynamic_ffmpeg_dlls_and_tolerated_dirs_are_verified() {
    assert!((1..=64).contains(&default_windows_compile_jobs()));
    assert!(is_allowed_windows_sidecar("amd_fidelityfx_vk.dll"));
    assert!(is_allowed_windows_sidecar("LICENSE-FidelityFX.txt"));
    assert!(is_allowed_windows_sidecar("wgpu_native.dll"));
    assert!(is_allowed_windows_sidecar("teleport_places.bin"));
    assert!(is_allowed_windows_sidecar("relink_exefs_mods.txt"));
    assert!(is_allowed_windows_sidecar("avcodec-62.dll"));
    assert!(is_allowed_windows_sidecar("avutil-60.dll"));
    assert!(is_allowed_windows_sidecar("swresample-5.dll"));
    assert!(is_allowed_windows_sidecar("swscale-9.dll"));
    assert!(!is_allowed_windows_sidecar("avcodec-.dll"));
    assert!(!is_allowed_windows_sidecar("nvngx_dlss.dll"));

    let fx = fixture();
    let default_spec = WindowsGameBuildSpec::new(
        fx.source.clone(),
        fx.extracted.clone(),
        fx.cpm.clone(),
        fx.python.clone(),
        vec![fx.tool_dir.clone()],
        "c".repeat(64),
        CompilerIdentity::new("clang version 22.1.8").unwrap(),
        TargetTriple::new("x86_64-w64-mingw32").unwrap(),
    );
    assert_eq!(default_spec.deadline, Duration::from_secs(7200));
    assert_eq!(default_spec.jobs, default_windows_compile_jobs());

    let script = format!(
        "import pathlib, shutil, sys\n\
         out_dir = pathlib.Path(sys.argv[sys.argv.index('--out') + 1])\n\
         shutil.copyfile(r'''{exe}''', out_dir / 'relink-game.exe')\n\
         shutil.copyfile(r'''{dll}''', out_dir / 'relink_vk.dll')\n\
         (out_dir / 'image.bin').write_bytes(b'img-payload')\n\
         shutil.copyfile(r'''{dll}''', out_dir / 'amd_fidelityfx_vk.dll')\n\
         (out_dir / 'LICENSE-FidelityFX.txt').write_text('MIT', encoding='utf-8')\n\
         (out_dir / 'teleport_places.bin').write_bytes(b'tp')\n\
         (out_dir / 'relink_exefs_mods.txt').write_text('mods', encoding='utf-8')\n\
         shutil.copyfile(r'''{dll}''', out_dir / 'avcodec-62.dll')\n\
         for d in ('wheel', 'prompts', 'mods', '.relink_exefs', 'vcrt'):\n\
         \x20   (out_dir / d).mkdir(parents=True, exist_ok=True)\n\
         (out_dir / 'wheel' / 'w.bin').write_bytes(b'w')\n\
         (out_dir / 'prompts' / 'p.png').write_bytes(b'p')\n\
         (out_dir / 'mods' / 'm.txt').write_text('m', encoding='utf-8')\n\
         (out_dir / '.relink_exefs' / 'patch.ips').write_bytes(b'e')\n\
         shutil.copyfile(r'''{dll}''', out_dir / 'vcrt' / 'vcruntime140.dll')\n",
        exe = fx.pe_exe_template.display(),
        dll = fx.pe_dll_template.display(),
    );
    fs::write(fx.source.join("nx2/make_game.py"), script).unwrap();

    let generation =
        build_windows_relink_game(&fx.game_spec(), &fx.accepted, &fx.out, || false).unwrap();
    let record = verify_windows_relink_game_generation(&generation).unwrap();
    let sidecar_names: Vec<&str> = record.sidecars.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        sidecar_names,
        vec![
            "LICENSE-FidelityFX.txt",
            "amd_fidelityfx_vk.dll",
            "avcodec-62.dll",
            "relink_exefs_mods.txt",
            "teleport_places.bin",
        ]
    );

    // Invalid (non-PE) DLL placed inside `vcrt/` must fail verification.
    fs::write(generation.join("vcrt/bad.dll"), b"not-a-pe-dll").unwrap();
    assert!(matches!(
        verify_windows_relink_game_generation(&generation),
        Err(VerifyError::InvalidWindowsPe(_))
    ));
}

#[test]
fn overlays_and_scratch_cpm_ffmpeg_win64_are_staged_without_mutating_cpm() {
    let fx = fixture();

    // Populate `cpm` with Vulkan header only (no `ffmpeg/` subdir), and populate `ffmpeg_dir`.
    fs::create_dir_all(fx.cpm.join("vulkanheaders/v1.4.345/include/vulkan")).unwrap();
    fs::write(
        fx.cpm
            .join("vulkanheaders/v1.4.345/include/vulkan/vulkan.h"),
        b"// vk",
    )
    .unwrap();
    fs::create_dir_all(fx.ffmpeg_dir.join("include/libavcodec")).unwrap();
    fs::write(fx.ffmpeg_dir.join("include/libavcodec/avcodec.h"), b"// av").unwrap();
    fs::create_dir_all(fx.ffmpeg_dir.join("lib")).unwrap();
    for lib in ["avcodec.lib", "avutil.lib", "swresample.lib", "swscale.lib"] {
        fs::write(fx.ffmpeg_dir.join("lib").join(lib), b"lib").unwrap();
    }
    fs::create_dir_all(fx.ffmpeg_dir.join("bin")).unwrap();
    fs::write(fx.ffmpeg_dir.join("bin/avcodec-62.dll"), b"dll").unwrap();

    // Create `third_party_overlay` and `work_profile_overlay`.
    let tp_overlay = fx.temp.path().join("tp-overlay");
    fs::create_dir_all(tp_overlay.join("ffx")).unwrap();
    fs::write(tp_overlay.join("ffx/ffx_runtime.bin"), b"ffx-bytes").unwrap();
    let work_overlay = fx.temp.path().join("work-overlay");
    fs::create_dir_all(work_overlay.join("pgo")).unwrap();
    fs::write(work_overlay.join("pgo/default.profdata"), b"profdata-bytes").unwrap();

    let report_out = fx.temp.path().join("staging-check.txt");
    let script = format!(
        "import os, pathlib, shutil, sys\n\
         work_dir = pathlib.Path(sys.argv[sys.argv.index('--work') + 1])\n\
         out_dir = pathlib.Path(sys.argv[sys.argv.index('--out') + 1])\n\
         cpm_dir = pathlib.Path(os.environ['RX_CPM'])\n\
         checks = [\n\
             f'rx_cpm={{cpm_dir}}',\n\
             f'vk={{(cpm_dir / \"vulkanheaders/v1.4.345/include/vulkan/vulkan.h\").is_file()}}',\n\
             f'ff_inc={{(cpm_dir / \"ffmpeg/win64/include/libavcodec/avcodec.h\").is_file()}}',\n\
             f'ff_lib={{(cpm_dir / \"ffmpeg/win64/lib/avcodec.lib\").is_file()}}',\n\
             f'ff_bin={{(cpm_dir / \"ffmpeg/win64/bin/avcodec-62.dll\").is_file()}}',\n\
             f'src_tp={{(pathlib.Path(\"third_party/ffx/ffx_runtime.bin\")).read_bytes().decode()}}',\n\
             f'src_work={{(pathlib.Path(\"work/pgo/default.profdata\")).read_bytes().decode()}}',\n\
             f'arg_work={{(work_dir / \"pgo/default.profdata\").read_bytes().decode()}}',\n\
         ]\n\
         pathlib.Path(r'''{rep}''').write_text('\\n'.join(checks), encoding='utf-8')\n\
         shutil.copyfile(r'''{exe}''', out_dir / 'relink-game.exe')\n\
         shutil.copyfile(r'''{dll}''', out_dir / 'relink_vk.dll')\n\
         (out_dir / 'image.bin').write_bytes(b'img')\n",
        rep = report_out.display(),
        exe = fx.pe_exe_template.display(),
        dll = fx.pe_dll_template.display(),
    );
    fs::write(fx.source.join("nx2/make_game.py"), script).unwrap();

    let spec = fx
        .game_spec()
        .with_third_party_overlay(tp_overlay)
        .with_work_profile_overlay(work_overlay);
    let generation = build_windows_relink_game(&spec, &fx.accepted, &fx.out, || false).unwrap();
    assert!(verify_windows_relink_game_generation(&generation).is_ok());

    let checks: BTreeMap<String, String> = fs::read_to_string(&report_out)
        .unwrap()
        .lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();
    assert_ne!(
        Path::new(checks.get("rx_cpm").unwrap()),
        fx.cpm.as_path(),
        "RX_CPM should point to scratch/cpm when ffmpeg/win64 was staged"
    );
    assert_eq!(checks.get("vk").map(String::as_str), Some("True"));
    assert_eq!(checks.get("ff_inc").map(String::as_str), Some("True"));
    assert_eq!(checks.get("ff_lib").map(String::as_str), Some("True"));
    assert_eq!(checks.get("ff_bin").map(String::as_str), Some("True"));
    assert_eq!(checks.get("src_tp").map(String::as_str), Some("ffx-bytes"));
    assert_eq!(
        checks.get("src_work").map(String::as_str),
        Some("profdata-bytes")
    );
    assert_eq!(
        checks.get("arg_work").map(String::as_str),
        Some("profdata-bytes")
    );
    // Original caller `cpm` directory must stay untouched.
    assert!(!fx.cpm.join("ffmpeg").exists());
}

#[test]
fn published_windows_generation_tolerates_runtime_files_and_persists_work_cache_log() {
    let fx = fixture();
    let key = fx.game_spec().cache_key(&fx.accepted).unwrap();
    let staged = fx.stage_authored_game("stage-runtime-files", 0x33, 256);
    fs::copy(&fx.pe_dll_template, staged.join("SDL2.dll")).unwrap();
    fs::write(staged.join("language.txt"), b"en-US\n").unwrap();
    fs::write(staged.join("relink_pipelines.bin"), b"seed-v1").unwrap();
    let gen_dir = publish_keyed_windows_relink_game_generation(
        &fx.out,
        &staged,
        fx.accepted.accepted_digest(),
        key,
    )
    .unwrap();
    assert!(verify_windows_relink_game_generation(&gen_dir).is_ok());

    // Simulate runtime outputs created by `--prepare-shaders` and live play.
    for rt_file in [
        "relink_options.ini",
        "relink_env.txt",
        "relink_log.txt",
        "relink_programs.bin",
        "relink_programs.idx",
        "relink_pipelines_warm.txt",
    ] {
        assert!(is_tolerated_windows_runtime_file(rt_file));
        fs::write(gen_dir.join(rt_file), b"runtime-data").unwrap();
    }
    fs::create_dir_all(gen_dir.join("teleport_pictures")).unwrap();
    fs::write(gen_dir.join("teleport_pictures/pic.bin"), b"pic").unwrap();
    fs::create_dir_all(gen_dir.join("screenshots")).unwrap();
    fs::write(gen_dir.join("screenshots/shot.png"), b"png").unwrap();

    // Mutating mutable non-code sidecars in place keeps the generation valid.
    fs::write(gen_dir.join("language.txt"), b"fr\n").unwrap();
    fs::write(gen_dir.join("relink_pipelines.bin"), b"seed-v2-grown").unwrap();
    fs::write(gen_dir.join("relink_computes_shipped.bin"), b"comp-v1").unwrap();
    assert!(verify_windows_relink_game_generation(&gen_dir).is_ok());
    assert!(verify_keyed_windows_relink_game_generation(
        &gen_dir,
        key,
        fx.accepted.accepted_digest()
    )
    .is_ok());

    // Modifying an immutable DLL (`SDL2.dll`) still fails with DigestMismatch.
    let mut sdl = fs::read(gen_dir.join("SDL2.dll")).unwrap();
    let last = sdl.len() - 1;
    sdl[last] ^= 0xFF;
    fs::write(gen_dir.join("SDL2.dll"), sdl).unwrap();
    assert!(matches!(
        verify_windows_relink_game_generation(&gen_dir),
        Err(VerifyError::DigestMismatch)
    ));
    // Restore SDL2.dll, then verify unlisted executable/DLL still fails closed.
    fs::copy(&fx.pe_dll_template, gen_dir.join("SDL2.dll")).unwrap();
    assert!(verify_windows_relink_game_generation(&gen_dir).is_ok());
    fs::copy(&fx.pe_dll_template, gen_dir.join("unlisted.dll")).unwrap();
    assert!(matches!(
        verify_windows_relink_game_generation(&gen_dir),
        Err(VerifyError::UnexpectedGameEntries)
    ));
    fs::remove_file(gen_dir.join("unlisted.dll")).unwrap();
    fs::copy(&fx.pe_exe_template, gen_dir.join("rogue.exe")).unwrap();
    assert!(matches!(
        verify_windows_relink_game_generation(&gen_dir),
        Err(VerifyError::UnexpectedGameEntries)
    ));

    // Verify persistent `work_cache_dir` receives `--work` and saves `last-worker.log` on error.
    let work_cache = fx.temp.path().join("persistent-work");
    let fail_script = "import pathlib, sys\n\
                       work_dir = pathlib.Path(sys.argv[sys.argv.index('--work') + 1])\n\
                       (work_dir / 'cache-marker.txt').write_text('kept', encoding='utf-8')\n\
                       print('synthetic-build-failure-line', flush=True)\n\
                       raise SystemExit(7)\n";
    fs::write(fx.source.join("nx2/make_game.py"), fail_script).unwrap();
    let spec = fx.game_spec().with_work_cache_dir(work_cache.clone());
    let err = build_windows_relink_game(&spec, &fx.accepted, &fx.out, || false).unwrap_err();
    assert!(matches!(
        err,
        BuildError::GameWorkerFailed {
            status: Some(7),
            ..
        }
    ));
    assert_eq!(
        fs::read_to_string(work_cache.join("cache-marker.txt")).unwrap(),
        "kept"
    );
    let saved_log = fs::read_to_string(work_cache.join("last-worker.log")).unwrap();
    assert!(saved_log.contains("synthetic-build-failure-line"));
}
