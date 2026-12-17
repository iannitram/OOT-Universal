//! Cross-platform authored/fake-toolchain integration tests for [`MacosProductionSetupService`]
//! and [`MacosRuntimeShaderPrepHook`].
//!
//! Note: These tests verify orchestration, consent gating, C10/C11 generation lifecycle, Metal
//! `U07` invocation integration, and `M10` host-path redaction on Linux/macOS/Windows CI hosts;
//! physical Apple Silicon hardware acceptance remains gated on `M16`.

#![cfg(any(target_os = "linux", target_os = "macos", windows))]

use oot_build_probe::macos_relink_game::{
    minimal_macho_arm64_bytes, verify_keyed_macos_relink_game_generation, MacosMachoRole,
    MACOS_GAME_DYLIB_NAME, MACOS_GAME_EXECUTABLE_NAME, MACOS_IMAGE_BIN_NAME,
};
use oot_build_probe::macos_toolchain::{MacosToolchainSpec, MACOS_FFMPEG_LIBS};
use oot_build_probe::prepare_cpm::DEFAULT_CPM_PINS;
use oot_build_probe::relink_source::PatchManifest;
use oot_contracts::relink_invocation::{
    MetalInvocationConfig, RuntimeInvocation, ENV_METAL_BACKEND, ENV_METAL_CACHE_KEY,
    ENV_METAL_COMPILE_FLAGS,
};
use oot_contracts::setup_progress::{SetupEvent, SetupFailure, SetupProgress, SetupStage};
use oot_contracts::{RuntimeLaunchConfig, ToolchainConsent, UpscalerCapability};
use oot_copy::nup::crc32_ieee;
use oot_launcher::services::{
    MacosCpmProvisionConfig, MacosProductionSetupConfig, MacosProductionSetupService, SetupRequest,
    SetupServiceError, SetupUpdate, ShaderPrepContext, ShaderPrepError, ShaderPrepHook,
    ShaderPrepReport,
};
use oot_platform_support::apple_metal::{
    build_metal_runtime_env, canonicalize_metal_cache_key, AppleGpuFamily, AppleMetalTarget,
    MetalRuntimeConfig, DEFAULT_METAL_BACKEND_NAME, ENV_METAL_CACHE_DIR,
};
use sha2::{Digest, Sha256};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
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
            "oot-macos-setup-{prefix}-{}-{stamp}-{id}",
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

fn init_fake_relink_git_repo(root: &Path) -> (PathBuf, String) {
    let repo = root.join("relink-repo");
    fs::create_dir_all(repo.join("nx2")).expect("create repo nx2");
    fs::write(repo.join("nx2/make_game.py"), "# fake make_game.py\n").expect("write make_game.py");
    fs::write(repo.join("nx2/build.py"), "# fake build.py\n").expect("write build.py");

    let run_git = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .output()
            .expect("run git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };

    run_git(&["init", "-q"]);
    run_git(&["add", "."]);
    run_git(&["commit", "-q", "-m", "init"]);
    let sha = run_git(&["rev-parse", "HEAD"]);
    (repo.join(".git"), sha)
}

fn populate_fake_macos_tools(bin_dir: &Path) -> PathBuf {
    fs::create_dir_all(bin_dir).expect("create bin dir");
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
        write_executable(
            bin_dir,
            "clang",
            "case \"${1:-}\" in\n\
             --version) echo 'Apple clang version 16.0.0 (clang-1600.0.26.4)'; echo 'Target: arm64-apple-darwin24.0.0';;\n\
             -dumpmachine) echo 'arm64-apple-darwin24.0.0';;\n\
             -dM) printf '#define __APPLE__ 1\\n#define __aarch64__ 1\\n#define __ARM_FEATURE_ATOMICS 1\\n';;\n\
             *) echo 'Apple clang version 16.0.0';;\n\
             esac",
        );
        write_executable(
            bin_dir,
            "clang++",
            "echo 'Apple clang version 16.0.0 (clang-1600.0.26.4)'\n\
             echo 'Target: arm64-apple-darwin24.0.0'",
        );
        write_executable(bin_dir, "cmake", "echo 'cmake version 3.30.2'");
        write_executable(bin_dir, "ninja", "echo '1.12.1'");
        write_executable(bin_dir, "xcrun", "echo 'xcrun version 70'");
        write_executable(bin_dir, "metal", "echo 'Apple metal version 32023.335'");
        write_executable(
            bin_dir,
            "metallib",
            "echo 'Apple metallib version 32023.335'",
        );
        write_executable(
            bin_dir,
            "python3",
            "printf 'python 3 12\\nok capstone\\nok lz4\\nok numpy\\nok zstandard\\n'",
        );
        write_executable(
            bin_dir,
            "df",
            "printf 'Filesystem 1024-blocks Used Available Capacity Mounted on\\n/dev/disk3s1 100000000 10000000 90000000 10%% /\\n'",
        );
        write_executable(
            bin_dir,
            "fake-builder",
            &format!(
                "out_dir=''\n\
                 while [ $# -gt 0 ]; do\n\
                   if [ \"$1\" = '--out' ]; then shift; out_dir=\"$1\"; fi\n\
                   shift || true\n\
                 done\n\
                 echo '@@stage compile Compiling macOS arm64 game'\n\
                 echo '@@progress 0.50'\n\
                 /usr/bin/python3 -c \"import os, pathlib, sys; d = pathlib.Path(sys.argv[1]); d.mkdir(parents=True, exist_ok=True); (d / '{MACOS_GAME_EXECUTABLE_NAME}').write_bytes(bytes.fromhex('{exe_hex}')); (d / '{MACOS_GAME_DYLIB_NAME}').write_bytes(bytes.fromhex('{dylib_hex}')); (d / '{MACOS_IMAGE_BIN_NAME}').write_bytes(b'relink-macos-image'); os.chmod(d / '{MACOS_GAME_EXECUTABLE_NAME}', 0o755); os.chmod(d / '{MACOS_GAME_DYLIB_NAME}', 0o755)\" \"$out_dir\"\n\
                 echo '@@done'\n"
            ),
        )
    }

    #[cfg(windows)]
    {
        write_executable(
            bin_dir,
            "clang",
            "if \"%~1\"==\"--version\" goto do_ver\r\n\
             if \"%~1\"==\"-dumpmachine\" goto do_dump\r\n\
             if \"%~1\"==\"-dM\" goto do_dm\r\n\
             echo Apple clang version 16.0.0\r\n\
             exit /b 0\r\n\
             :do_ver\r\n\
             echo Apple clang version 16.0.0 (clang-1600.0.26.4)\r\n\
             echo Target: arm64-apple-darwin24.0.0\r\n\
             exit /b 0\r\n\
             :do_dump\r\n\
             echo arm64-apple-darwin24.0.0\r\n\
             exit /b 0\r\n\
             :do_dm\r\n\
             echo #define __APPLE__ 1\r\n\
             echo #define __aarch64__ 1\r\n\
             echo #define __ARM_FEATURE_ATOMICS 1\r\n\
             exit /b 0",
        );
        write_executable(
            bin_dir,
            "clang++",
            "echo Apple clang version 16.0.0 (clang-1600.0.26.4)\r\n\
             echo Target: arm64-apple-darwin24.0.0\r\n\
             exit /b 0",
        );
        write_executable(bin_dir, "cmake", "echo cmake version 3.30.2\r\nexit /b 0");
        write_executable(bin_dir, "ninja", "echo 1.12.1\r\nexit /b 0");
        write_executable(bin_dir, "xcrun", "echo xcrun version 70\r\nexit /b 0");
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
        write_executable(
            bin_dir,
            "python3",
            "echo python 3 12\r\n\
             echo ok capstone\r\n\
             echo ok lz4\r\n\
             echo ok numpy\r\n\
             echo ok zstandard\r\n\
             exit /b 0",
        );
        write_executable(
            bin_dir,
            "df",
            "echo Filesystem 1024-blocks Used Available Capacity Mounted on\r\necho /dev/disk3s1 100000000 10000000 90000000 10%% /\r\nexit /b 0",
        );
        write_executable(
            bin_dir,
            "fake-builder",
            &format!(
                "set \"OUT_DIR=\"\r\n\
                 :parse_args\r\n\
                 if \"%~1\"==\"\" goto done_args\r\n\
                 if \"%~1\"==\"--out\" (\r\n\
                   set \"OUT_DIR=%~2\"\r\n\
                   shift\r\n\
                 )\r\n\
                 shift\r\n\
                 goto parse_args\r\n\
                 :done_args\r\n\
                 echo @@stage compile Compiling macOS arm64 game\r\n\
                 echo @@progress 0.50\r\n\
                 mkdir \"%OUT_DIR%\" 2>nul\r\n\
                 \"%SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -NoProfile -Command \"$out=$env:OUT_DIR; $b=[byte[]]::new(64); $hex='{exe_hex}'; for($i=0;$i -lt 64;$i++){{$b[$i]=[Convert]::ToByte($hex.Substring($i*2,2),16)}}; [IO.File]::WriteAllBytes((Join-Path $out '{MACOS_GAME_EXECUTABLE_NAME}'),$b); $d=[byte[]]::new(64); $dhex='{dylib_hex}'; for($i=0;$i -lt 64;$i++){{$d[$i]=[Convert]::ToByte($dhex.Substring($i*2,2),16)}}; [IO.File]::WriteAllBytes((Join-Path $out '{MACOS_GAME_DYLIB_NAME}'),$d); [IO.File]::WriteAllText((Join-Path $out '{MACOS_IMAGE_BIN_NAME}'),'relink-macos-image')\"\r\n\
                 echo @@done\r\n\
                 exit /b 0"
            ),
        )
    }
}

#[derive(Debug)]
struct FailingShaderHook {
    reason: String,
}

impl ShaderPrepHook for FailingShaderHook {
    fn prepare_shaders(
        &mut self,
        _context: &ShaderPrepContext,
        on_progress: &mut dyn FnMut(u16, &str),
        _cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<ShaderPrepReport, ShaderPrepError> {
        on_progress(250, "Warming Metal shaders...");
        Err(ShaderPrepError::Failed(self.reason.clone()))
    }
}

fn build_test_config(tmp: &TempDir, populate_cpm: bool) -> (MacosProductionSetupConfig, PathBuf) {
    let nup = tmp.path().join("authored.nup");
    fs::write(&nup, assemble_authored_nup(7)).expect("write nup");
    let extracted_dir = tmp.path().join("extracted");
    let rx_cpm = tmp.path().join("rx-cpm");
    fs::create_dir_all(&rx_cpm).unwrap();
    if populate_cpm {
        populate_rx_cpm(&rx_cpm);
    }
    let ffmpeg = tmp.path().join("ffmpeg");
    populate_ffmpeg(&ffmpeg);
    let work_dir = tmp.path().join("work");
    fs::create_dir_all(&work_dir).unwrap();
    let bin_dir = tmp.path().join("bin");
    let fake_builder = populate_fake_macos_tools(&bin_dir);
    let (git_dir, commit_sha) = init_fake_relink_git_repo(tmp.path());
    let patch_dir = tmp.path().join("patches");
    fs::create_dir_all(&patch_dir).unwrap();
    let patch_body = "--- a/nx2/build.py\n+++ b/nx2/build.py\n@@ -1 +1,2 @@\n # fake build.py\n+# macos-test-patch\n";
    let patch_file = patch_dir.join("0001-marker.patch");
    fs::write(&patch_file, patch_body).unwrap();
    let patch_sha: String = Sha256::digest(patch_body.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let before_sha: String = Sha256::digest(b"# fake build.py\n")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let after_sha: String = Sha256::digest(b"# fake build.py\n# macos-test-patch\n")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let patch_manifest = PatchManifest::parse(&format!(
        "format oot-relink-patches.v1\npin {commit_sha}\npatch 0001-marker.patch {patch_sha}\nbefore nx2/build.py {before_sha}\nafter nx2/build.py {after_sha}\n"
    ))
    .expect("parse manifest");
    let staging_root = tmp.path().join("staging");
    fs::create_dir_all(&staging_root).unwrap();
    let output_root = tmp.path().join("output");
    fs::create_dir_all(&output_root).unwrap();

    let mut toolchain = MacosToolchainSpec::new(vec![bin_dir], rx_cpm, ffmpeg, work_dir);
    toolchain.required_free_bytes = 0;

    let mut cfg = MacosProductionSetupConfig::new(
        extracted_dir,
        toolchain,
        git_dir,
        patch_manifest,
        patch_dir,
        staging_root,
        output_root,
    );
    cfg.nup_path = Some(nup.clone());
    cfg.required_assets = vec![REQUIRED.to_owned()];
    cfg.game_python = Some(fake_builder);
    (cfg, nup)
}

#[test]
fn macos_setup_requires_consent_before_extraction_when_cpm_missing() {
    let tmp = TempDir::new("consent-gate");
    let (mut cfg, nup) = build_test_config(&tmp, false);
    cfg.cpm_provision = Some(MacosCpmProvisionConfig::new(
        cfg.toolchain.rx_cpm.clone(),
        cfg.toolchain.search_dirs.clone(),
    ));
    let extracted_dir = cfg.extracted_dir.clone();

    let mut svc = MacosProductionSetupService::new(cfg);
    let attempt = SetupProgress::new().attempt();
    let req = SetupRequest {
        attempt,
        nup_path: Some(nup),
        toolchain_consent: ToolchainConsent::Declined,
        cancelled: false,
        copy_identity: None,
        fixture_dir: None,
    };

    let mut updates: Vec<SetupUpdate> = Vec::new();
    let err = svc
        .run_production_setup(&req, &mut |u| updates.push(u))
        .unwrap_err();
    assert_eq!(err, SetupServiceError::ToolchainConsentRequired);
    assert!(
        !extracted_dir.exists(),
        "extraction must not start before toolchain consent is granted"
    );
    assert!(
        !updates.iter().any(|u| matches!(
            u.event,
            Some(SetupEvent::StageCompleted {
                stage: SetupStage::CopyVerification,
                ..
            })
        )),
        "CopyVerification must not complete before consent gate"
    );
}

#[test]
fn macos_setup_end_to_end_verifies_generation_and_integrates_metal_runtime_env() {
    let tmp = TempDir::new("e2e");
    let (mut cfg, nup) = build_test_config(&tmp, true);

    let target = AppleMetalTarget::MacOs {
        min_version: "14.0".to_owned(),
        gpu_family: AppleGpuFamily::Apple7,
    };
    let metal_key = canonicalize_metal_cache_key(
        "Apple metal version 32023.335",
        "15.2",
        "b".repeat(64).as_str(),
        &target,
        &["-O1"],
    )
    .sha256_hex;

    cfg.upscaling = Some(UpscalerCapability::MetalFxSpatial);
    cfg.metal_cache_key = Some(metal_key.clone());
    cfg.metal_compile_flags = target.compile_flags();

    let mut svc = MacosProductionSetupService::new(cfg);
    let attempt = SetupProgress::new().attempt();
    let req = SetupRequest {
        attempt,
        nup_path: Some(nup),
        toolchain_consent: ToolchainConsent::Granted,
        cancelled: false,
        copy_identity: None,
        fixture_dir: None,
    };

    let mut updates: Vec<SetupUpdate> = Vec::new();
    let report = svc
        .run_production_setup(&req, &mut |u| updates.push(u))
        .expect("macOS production setup must succeed");

    assert!(report.outcome.generation_verified);
    let generation = report.generation.clone().expect("generation published");
    let cache_key = report.cache_key.expect("cache key computed");
    let digest = report.accepted_digest.expect("accepted digest");

    verify_keyed_macos_relink_game_generation(&generation, cache_key, digest)
        .expect("published macOS generation must pass C10 verification");
    assert_eq!(svc.last_generation(), Some(generation.clone()));

    // Verify cross-crate Metal U07 runtime env + RuntimeInvocation::from_config integration.
    let cache_dir = tmp.path().join("metal-cache");
    fs::create_dir_all(&cache_dir).unwrap();
    let metal_rt = MetalRuntimeConfig::new(
        DEFAULT_METAL_BACKEND_NAME,
        cache_dir.clone(),
        metal_key.clone(),
        target.clone(),
    );
    let env_pairs = build_metal_runtime_env(&metal_rt).expect("build metal runtime env");
    assert!(env_pairs.iter().any(|(k, _)| k == ENV_METAL_CACHE_DIR));

    let inv = RuntimeInvocation::from_config(
        &RuntimeLaunchConfig::default(),
        &generation.join(MACOS_GAME_EXECUTABLE_NAME),
        &cache_dir,
        Some(&MetalInvocationConfig {
            metal_backend: Some(metal_rt.backend_name.clone()),
            metal_cache_key: Some(metal_key.clone()),
            metal_compile_flags: Some(target.compile_flags().join(" ")),
        }),
    )
    .expect("RuntimeInvocation::from_config with Metal U07 must succeed");

    assert!(inv
        .env
        .iter()
        .any(|(k, v)| k == "RELINK_NO_UPDATE_CHECK" && v == "1"));
    assert!(inv
        .env
        .iter()
        .any(|(k, v)| k == ENV_METAL_BACKEND && v == "metal"));
    assert!(inv
        .env
        .iter()
        .any(|(k, v)| k == ENV_METAL_CACHE_KEY && v == &metal_key));
    assert!(inv.env.iter().any(|(k, _)| k == ENV_METAL_COMPILE_FLAGS));
}

#[test]
fn macos_setup_shader_prep_failure_evicts_new_generation_and_redacts_paths() {
    let tmp = TempDir::new("shader-evict");
    let (cfg, nup) = build_test_config(&tmp, true);
    let output_root = cfg.output_root.clone();

    // Create a pre-existing generation sentinel that must survive eviction of the failed new generation.
    let prior_gen = output_root.join("generation-00000000-prior");
    fs::create_dir_all(&prior_gen).unwrap();
    fs::write(prior_gen.join("keep.txt"), b"prior").unwrap();

    let leaked_path = format!(
        "metal shader warmup failed at {}/secret/shader.air",
        tmp.path().display()
    );
    let mut svc = MacosProductionSetupService::with_shader_prep_hook(
        cfg,
        Box::new(FailingShaderHook {
            reason: leaked_path,
        }),
    );

    let attempt = SetupProgress::new().attempt();
    let req = SetupRequest {
        attempt,
        nup_path: Some(nup),
        toolchain_consent: ToolchainConsent::Granted,
        cancelled: false,
        copy_identity: None,
        fixture_dir: None,
    };
    let mut updates: Vec<SetupUpdate> = Vec::new();
    let report = svc
        .run_production_setup(&req, &mut |u| updates.push(u))
        .expect("returns failed report");

    assert!(!report.outcome.generation_verified);
    assert!(report.generation.is_none());
    assert!(
        prior_gen.exists(),
        "prior generation must be preserved when new generation is evicted"
    );

    // Only the pre-existing generation should remain in output_root.
    let remaining: Vec<String> = fs::read_dir(&output_root)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(remaining, vec!["generation-00000000-prior".to_owned()]);

    // Verify M10 host-path redaction in error_summary and status updates.
    let host_root = tmp.path().to_string_lossy().into_owned();
    let summary = report.error_summary.expect("error summary present");
    assert!(
        !summary.contains(&host_root),
        "M10: error_summary leaked host path: {summary}"
    );
    for u in &updates {
        assert!(
            !u.status_message.contains(&host_root),
            "M10: status_message leaked host path: {}",
            u.status_message
        );
    }
}

#[test]
fn macos_setup_rejects_corrupt_nup_without_extraction_or_path_leakage() {
    let tmp = TempDir::new("corrupt-nup");
    let (cfg, _) = build_test_config(&tmp, true);
    let extracted_dir = cfg.extracted_dir.clone();
    let corrupt_nup = tmp.path().join("corrupt.nup");
    fs::write(&corrupt_nup, b"not-a-valid-nup-package").unwrap();

    let mut svc = MacosProductionSetupService::new(cfg);
    let attempt = SetupProgress::new().attempt();
    let req = SetupRequest {
        attempt,
        nup_path: Some(corrupt_nup),
        toolchain_consent: ToolchainConsent::Granted,
        cancelled: false,
        copy_identity: None,
        fixture_dir: None,
    };

    let mut updates: Vec<SetupUpdate> = Vec::new();
    let report = svc
        .run_production_setup(&req, &mut |u| updates.push(u))
        .expect("returns copy-rejected report");

    assert!(!report.outcome.generation_verified);
    assert!(!extracted_dir.exists());
    assert!(updates.iter().any(|u| matches!(
        u.event,
        Some(SetupEvent::Failed {
            failure: SetupFailure::CopyRejected { .. },
            ..
        })
    )));

    let host_root = tmp.path().to_string_lossy().into_owned();
    for u in &updates {
        assert!(
            !u.status_message.contains(&host_root),
            "M10: status_message leaked host path: {}",
            u.status_message
        );
    }
}
