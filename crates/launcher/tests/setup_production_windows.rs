//! Cross-OS integration tests for `WindowsProductionSetupService` (`U04`, Issue `#341`).
//!
//! Runs on Linux, Windows, and macOS CI (`#![cfg(any(target_os = "linux", target_os = "macos", windows))]`)
//! using authored synthetic NUPs, local temporary git repositories, authored `PE32+` `x86_64`
//! `.exe`/`.dll` headers, fake LLVM/Python probe scripts, and real Python 3 stdlib execution of
//! authored `nx2/make_game.py` — zero game bytes, keys, or network access.

#![cfg(any(target_os = "linux", target_os = "macos", windows))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use oot_build_probe::prepare_cpm::DEFAULT_CPM_PINS;
use oot_build_probe::relink_source::{FileHash, PatchEntry, PatchManifest};
use oot_build_probe::windows_relink_game::{
    minimal_pe32_plus_x64_bytes, verify_keyed_windows_relink_game_generation,
    verify_windows_relink_game_generation,
};
use oot_build_probe::windows_toolchain::WindowsToolchainSpec;
use oot_contracts::setup_progress::{
    CopyRefusalReason, ProductionSetupEvent, ProductionSetupProgress, ProductionSetupState,
    SetupEvent, SetupFailure, SetupProgress, SetupStage,
};
use oot_contracts::ToolchainConsent;
use oot_copy::nup::crc32_ieee;
use oot_launcher::headless::resolve_windows_game_executable;
use oot_launcher::services::setup_production_windows::sanitize_status_message;
use oot_launcher::services::{
    SetupRequest, SetupService, SetupServiceError, ShaderPrepContext, ShaderPrepError,
    ShaderPrepHook, ShaderPrepReport, WindowsCpmProvisionConfig, WindowsProductionSetupConfig,
    WindowsProductionSetupService, WindowsRuntimeShaderPrepHook,
};
use sha2::{Digest, Sha256};

const PROGRAM: u64 = 0x0400_4860_24de_c000;
const VERSION: u32 = 131_072;
const BUILD: [u8; 4] = [0xe0, 0xf3, 0xcc, 0xfa];
const HEADER: usize = 0x80;
const TOC_HEADER: usize = 0x30;
const TITLE: usize = 0x40;
const DIR: usize = 24;
const FILE: usize = 80;
const TABLE: &[u8] = b"ResourceSizeTable.Product.111.Nin_Ounce_NVN2.rsizetable.zs";
const REQUIRED_ASSET: &str = "Pack/sub/data.bin";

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
    fn new(prefix: &str) -> Self {
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let raw = std::env::temp_dir().join(format!(
            "oot-win-prod-setup-{prefix}-{}-{}-{seq}",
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

fn host_python() -> PathBuf {
    let path_var = std::env::var_os("PATH").expect("PATH must be set");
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

fn host_git_dir() -> PathBuf {
    let path_var = std::env::var_os("PATH").expect("PATH must be set");
    #[cfg(windows)]
    let names = ["git.exe", "git"];
    #[cfg(not(windows))]
    let names = ["git"];

    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let candidate = dir.join(name);
            if !candidate.is_file() {
                continue;
            }
            if let Ok(canon) = fs::canonicalize(&candidate) {
                let clean = strip_verbatim(&canon);
                if let Some(parent) = clean.parent() {
                    return parent.to_path_buf();
                }
            }
        }
    }
    panic!("no git binary found on PATH");
}

fn sha_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn put32(bytes: &mut [u8], at: usize, value: u32) {
    bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(bytes: &mut [u8], at: usize, value: u64) {
    bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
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
    let table_inner = restbl(&[(REQUIRED_ASSET.as_bytes(), 128)]);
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

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ])
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

#[cfg(unix)]
fn write_tool_script(dir: &Path, base_name: &str, unix_body: &str, _win_body: &str) {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(base_name);
    fs::write(&path, format!("#!/bin/sh\n{unix_body}\n")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(windows)]
fn write_tool_script(dir: &Path, base_name: &str, _unix_body: &str, win_body: &str) {
    let path = dir.join(format!("{base_name}.cmd"));
    fs::write(&path, win_body).unwrap();
}

fn populate_fake_windows_tools(tool_dir: &Path) {
    fs::create_dir_all(tool_dir).unwrap();
    let version = "clang version 22.1.8 (authored)";
    let target = "x86_64-w64-mingw32";
    for name in ["clang", "clang++"] {
        let unix = format!(
            "case \"$1\" in\n--version) echo '{version}'; echo 'Target: {target}';;\n-dumpmachine) echo '{target}';;\n*) exit 3;;\nesac"
        );
        let win = format!(
            "@echo off\r\nif \"%~1\"==\"--version\" goto version\r\nif \"%~1\"==\"-dumpmachine\" goto target\r\nexit /b 3\r\n:version\r\necho {version}\r\necho Target: {target}\r\nexit /b 0\r\n:target\r\necho {target}\r\nexit /b 0\r\n"
        );
        write_tool_script(tool_dir, name, &unix, &win);
    }
    write_tool_script(
        tool_dir,
        "ld.lld",
        "echo 'LLD 22.1.8 (compatible with GNU linkers)'",
        "@echo off\r\necho LLD 22.1.8 (compatible with GNU linkers)\r\n",
    );
    write_tool_script(
        tool_dir,
        "python",
        "echo \"python 3 12\"\nshift 3\nfor m in \"$@\"; do\n  echo \"ok $m\"\ndone",
        "@echo off\r\necho python 3 12\r\nshift\r\nshift\r\nshift\r\n:loop\r\nif \"%~1\"==\"\" exit /b 0\r\necho ok %~1\r\nshift\r\ngoto loop\r\n",
    );
    #[cfg(unix)]
    write_tool_script(
        tool_dir,
        "df",
        "echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\necho 'fake 999999999 1 83886080 1% /fake'",
        "",
    );
}

fn populate_cpm_headers(rx_cpm: &Path) {
    for marker in [
        "vulkanheaders/v1.4.345/include/vulkan/vulkan.h",
        "spirv-headers/vulkan-sdk-1.4.341.0/include/spirv/unified1/spirv.h",
        "vulkanmemoryallocator/v3.3.0/include/vk_mem_alloc.h",
    ] {
        let p = rx_cpm.join(marker);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(&p, b"/* authored header */\n").unwrap();
    }
}

fn populate_windows_ffmpeg(ffmpeg_prefix: &Path) {
    let inc = ffmpeg_prefix.join("include/libavcodec");
    let lib = ffmpeg_prefix.join("lib");
    fs::create_dir_all(&inc).unwrap();
    fs::create_dir_all(&lib).unwrap();
    fs::write(inc.join("avcodec.h"), b"/* authored avcodec.h */\n").unwrap();
    for archive in ["avcodec", "avutil", "swresample", "swscale"] {
        fs::write(lib.join(format!("lib{archive}.a")), b"!<arch>\n").unwrap();
    }
}

fn authored_make_game_script(exe_hex: &str, dll_hex: &str) -> String {
    format!(
        r#"import argparse, os, sys
p = argparse.ArgumentParser()
p.add_argument("--exefs", required=True)
p.add_argument("--romfs", required=True)
p.add_argument("--out", required=True)
p.add_argument("--work", required=True)
p.add_argument("--jobs", required=True)
p.add_argument("--progress-lines", action="store_true")
args = p.parse_args()

assert os.environ.get("RELINK_VK_PREBUILT_OFF") == "1", "RELINK_VK_PREBUILT_OFF must be 1"
assert "RELINK_NGX_SDK" not in os.environ, "RELINK_NGX_SDK must remain unset"
assert os.environ.get("RX_TARGET") == "windows", "RX_TARGET must be windows"

print("@@stage read Reading extracted ExeFS modules", flush=True)
print("@@stage lift Lifting functions", flush=True)
print("progress 0.50 Compiling Windows translation units", flush=True)
print("@@stage compile Compiling Windows units", flush=True)
print("@@stage finish Linking relink-game.exe and relink_vk.dll", flush=True)

os.makedirs(args.out, exist_ok=True)
with open(os.path.join(args.out, "relink-game.exe"), "wb") as f:
    f.write(bytes.fromhex("{exe_hex}"))
with open(os.path.join(args.out, "relink_vk.dll"), "wb") as f:
    f.write(bytes.fromhex("{dll_hex}"))
with open(os.path.join(args.out, "SDL2.dll"), "wb") as f:
    f.write(bytes.fromhex("{dll_hex}"))
with open(os.path.join(args.out, "image.bin"), "wb") as f:
    f.write(b"authored-windows-image-bin")
with open(os.path.join(args.out, "relink_version.txt"), "w", encoding="utf-8") as f:
    f.write("v0.7.9.2\n")
os.makedirs(os.path.join(args.out, "romfs"), exist_ok=True)
print("@@done " + args.out, flush=True)
"#
    )
}

struct WindowsSetupFixture {
    _root: TempDir,
    base: PathBuf,
    nup_path: PathBuf,
    extracted_dir: PathBuf,
    git_dir: PathBuf,
    patch_dir: PathBuf,
    patch_manifest: PatchManifest,
    source_staging_root: PathBuf,
    output_root: PathBuf,
    tool_dir: PathBuf,
    rx_cpm: PathBuf,
    ffmpeg_prefix: PathBuf,
    work_dir: PathBuf,
    cpuinfo_path: PathBuf,
}

impl WindowsSetupFixture {
    fn new(prefix: &str, pre_populate_cpm: bool) -> Self {
        let root = TempDir::new(prefix);
        let base = root.path().to_path_buf();

        let nup_path = base.join("authored.nup");
        fs::write(&nup_path, assemble_authored_nup(0x42)).unwrap();
        let extracted_dir = base.join("extracted");

        // Authored donor repo + 1-line hash-verified patch
        let exe_hex: String = minimal_pe32_plus_x64_bytes(false)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let dll_hex: String = minimal_pe32_plus_x64_bytes(true)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();

        let patched_script = authored_make_game_script(&exe_hex, &dll_hex);
        let donor_script = format!("# donor_marker = 0\n{patched_script}");
        let final_script = format!("# donor_marker = 1\n{patched_script}");

        let repo = base.join("relink-repo");
        fs::create_dir_all(repo.join("nx2")).unwrap();
        git(&repo, &["init", "-q"]);
        fs::write(repo.join("nx2/make_game.py"), &donor_script).unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "authored windows pin"]);
        let pin = git(&repo, &["rev-parse", "HEAD"]);

        fs::write(repo.join("nx2/make_game.py"), &final_script).unwrap();
        let patch_text = format!("{}\n", git(&repo, &["diff"]));
        git(&repo, &["checkout", "--", "nx2/make_game.py"]);
        let patch_dir = base.join("patches");
        fs::create_dir_all(&patch_dir).unwrap();
        fs::write(patch_dir.join("0001-win.patch"), patch_text.as_bytes()).unwrap();

        let patch_manifest = PatchManifest {
            pin,
            patches: vec![PatchEntry {
                name: "0001-win.patch".to_owned(),
                sha256: sha_hex(patch_text.as_bytes()),
                before: vec![FileHash {
                    path: "nx2/make_game.py".to_owned(),
                    sha256: sha_hex(donor_script.as_bytes()),
                }],
                after: vec![FileHash {
                    path: "nx2/make_game.py".to_owned(),
                    sha256: sha_hex(final_script.as_bytes()),
                }],
            }],
        };

        let tool_dir = base.join("tools");
        populate_fake_windows_tools(&tool_dir);

        let rx_cpm = base.join("rx-cpm");
        if pre_populate_cpm {
            populate_cpm_headers(&rx_cpm);
        }

        let ffmpeg_prefix = base.join("ffmpeg-win64");
        populate_windows_ffmpeg(&ffmpeg_prefix);

        let work_dir = base.join("work");
        fs::create_dir_all(&work_dir).unwrap();

        let cpuinfo_path = base.join("cpuinfo.txt");
        fs::write(&cpuinfo_path, "flags\t\t: fpu sse2 avx avx2 bmi1 bmi2\n").unwrap();

        let git_dir = repo.join(".git");
        let source_staging_root = base.join("staging");
        let output_root = base.join("output");

        Self {
            _root: root,
            base,
            nup_path,
            extracted_dir,
            git_dir,
            patch_dir,
            patch_manifest,
            source_staging_root,
            output_root,
            tool_dir,
            rx_cpm,
            ffmpeg_prefix,
            work_dir,
            cpuinfo_path,
        }
    }

    fn config(&self) -> WindowsProductionSetupConfig {
        let mut tc = WindowsToolchainSpec::new(
            vec![self.tool_dir.clone()],
            self.rx_cpm.clone(),
            self.ffmpeg_prefix.clone(),
            self.work_dir.clone(),
        );
        tc.required_free_bytes = 1024;
        tc.cpuinfo_path = Some(self.cpuinfo_path.clone());

        let mut cfg = WindowsProductionSetupConfig::new(
            self.extracted_dir.clone(),
            tc,
            self.git_dir.clone(),
            self.patch_manifest.clone(),
            self.patch_dir.clone(),
            self.source_staging_root.clone(),
            self.output_root.clone(),
        );
        cfg.nup_path = Some(self.nup_path.clone());
        cfg.required_assets = vec![REQUIRED_ASSET.to_owned()];
        cfg.game_python = Some(host_python());
        cfg
    }
}

#[derive(Debug)]
struct RecordingShaderHook {
    fail: Option<ShaderPrepError>,
}

impl ShaderPrepHook for RecordingShaderHook {
    fn prepare_shaders(
        &mut self,
        context: &ShaderPrepContext,
        on_progress: &mut dyn FnMut(u16, &str),
        _cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<ShaderPrepReport, ShaderPrepError> {
        let resolved = resolve_windows_game_executable(&context.generation_dir)
            .expect("verified generation must expose relink-game.exe");
        assert_eq!(resolved.file_name().unwrap(), "relink-game.exe");
        on_progress(500, "Warming 12 Windows Vulkan pipelines...");
        if let Some(err) = &self.fail {
            return Err(err.clone());
        }
        Ok(ShaderPrepReport {
            warmed_pipelines: 12,
            summary: "Warmed 12 pipelines.".to_owned(),
        })
    }
}

#[test]
fn windows_production_setup_end_to_end_verifies_pe_keyed_receipt_progress_and_exe_resolution() {
    let fx = WindowsSetupFixture::new("e2e", true);
    let cfg = fx.config();
    let mut svc = WindowsProductionSetupService::with_shader_prep_hook(
        cfg,
        Box::new(RecordingShaderHook { fail: None }),
    );

    let attempt = SetupProgress::new().attempt();
    let mut updates = Vec::new();
    let report = svc
        .run_production_setup(
            &SetupRequest::for_nup(attempt, fx.nup_path.clone(), ToolchainConsent::Granted),
            &mut |u| updates.push(u),
        )
        .expect("Windows production setup should succeed");

    assert!(
        report.outcome.generation_verified,
        "events={:?} summary={:?}",
        report.production_events, report.error_summary
    );
    assert_eq!(
        report.outcome.events,
        vec![
            SetupEvent::StageCompleted {
                attempt,
                stage: SetupStage::CopyVerification,
            },
            SetupEvent::StageCompleted {
                attempt,
                stage: SetupStage::SyntheticBuild,
            },
        ]
    );
    assert!(updates
        .iter()
        .any(|u| u.stage_label.starts_with("Build (") && u.progress_per_mille >= 500));
    assert!(updates.iter().all(|u| !u
        .status_message
        .contains(fx.base.to_string_lossy().as_ref())));

    // Replay all 8 production stages through ProductionSetupProgress
    let mut prod = ProductionSetupProgress::new();
    for ev in &report.production_events {
        assert!(prod.apply(*ev), "invalid production event sequence: {ev:?}");
    }
    assert_eq!(prod.state(), ProductionSetupState::Ready { attempt });

    let gen_dir = report.generation.as_ref().expect("generation published");
    assert_eq!(svc.last_generation().as_deref(), Some(gen_dir.as_path()));
    verify_windows_relink_game_generation(gen_dir).expect("PE32+ manifest verified");
    verify_keyed_windows_relink_game_generation(
        gen_dir,
        *report.cache_key.as_ref().unwrap(),
        report.accepted_digest.unwrap(),
    )
    .expect("C10 keyed receipt verified");
    assert_eq!(
        resolve_windows_game_executable(gen_dir).unwrap(),
        gen_dir.join("relink-game.exe")
    );
    assert_eq!(report.shader_prep.as_ref().unwrap().warmed_pipelines, 12);
}

#[test]
fn windows_production_setup_gates_cpm_provisioning_on_consent_and_provisions_from_local_git() {
    use oot_contracts::setup_progress::ProductionSetupStage;

    let fx = WindowsSetupFixture::new("cpm", false);
    let bare_root = fx.base.join("git-host");

    // 1. Without cpm_provision configured, missing RX_CPM headers fail cleanly at ToolchainCheck.
    let mut no_prov_svc = WindowsProductionSetupService::new(fx.config());
    let attempt1 = SetupProgress::new().attempt();
    let rep = no_prov_svc
        .run_production_setup(
            &SetupRequest::for_nup(attempt1, fx.nup_path.clone(), ToolchainConsent::Granted),
            &mut |_| {},
        )
        .unwrap();
    assert!(!rep.outcome.generation_verified);
    assert!(rep.outcome.events.contains(&SetupEvent::Failed {
        attempt: attempt1,
        failure: SetupFailure::BuildFailed,
    }));

    // 2. Build 3 local bare git repositories matching DEFAULT_CPM_PINS layout with authored commits.
    let mut custom_pins = Vec::new();
    for (idx, def_pin) in DEFAULT_CPM_PINS.iter().enumerate() {
        let src_repo = fx.base.join(format!("cpm-src-{idx}"));
        fs::create_dir_all(&src_repo).unwrap();
        git(&src_repo, &["init", "-q"]);
        let marker = src_repo.join(def_pin.marker.as_ref());
        fs::create_dir_all(marker.parent().unwrap()).unwrap();
        fs::write(&marker, b"/* authored local bare-git CPM header */\n").unwrap();
        git(&src_repo, &["add", "-A"]);
        git(&src_repo, &["commit", "-q", "-m", "authored cpm pin"]);
        let commit_sha = git(&src_repo, &["rev-parse", "HEAD"]);

        let bare_repo = bare_root.join(format!("{}.git", def_pin.repo));
        fs::create_dir_all(bare_repo.parent().unwrap()).unwrap();
        git(
            &fx.base,
            &[
                "clone",
                "--bare",
                "-q",
                src_repo.to_str().unwrap(),
                bare_repo.to_str().unwrap(),
            ],
        );
        custom_pins.push(def_pin.with_sha(commit_sha));
    }

    let base_url = {
        let raw = bare_root.to_string_lossy().replace("\\", "/");
        if raw.starts_with('/') {
            format!("file://{raw}")
        } else {
            format!("file:///{raw}")
        }
    };

    // 3. With cpm_provision configured and RX_CPM missing, Pending consent fails closed BEFORE extraction.
    let fresh_extracted = fx.base.join("unextracted-on-pending");
    let mut prov_cfg = fx.config();
    prov_cfg.extracted_dir = fresh_extracted.clone();
    let tool_dirs = vec![fx.tool_dir.clone(), host_git_dir()];
    prov_cfg.cpm_provision = Some(
        WindowsCpmProvisionConfig::new(fx.rx_cpm.clone(), tool_dirs)
            .with_base_url(base_url)
            .with_pins(custom_pins)
            .with_log_path(fx.work_dir.join("05-prepare-cpm-headers.log")),
    );

    let mut gated_svc = WindowsProductionSetupService::new(prov_cfg.clone());
    let err = gated_svc
        .run_setup(
            &SetupRequest::for_nup(attempt1, fx.nup_path.clone(), ToolchainConsent::Pending),
            &mut |_| {},
        )
        .unwrap_err();
    assert_eq!(err, SetupServiceError::ToolchainConsentRequired);
    assert!(
        !fresh_extracted.exists(),
        "must fail closed before extracting NUP when RX_CPM consent is Pending"
    );

    // 4. With ToolchainConsent::Granted, provisions RX_CPM from local bare git, re-probes, and builds Ready!
    let mut granted_svc = WindowsProductionSetupService::new(prov_cfg);
    let full = granted_svc
        .run_production_setup(
            &SetupRequest::for_nup(attempt1, fx.nup_path.clone(), ToolchainConsent::Granted),
            &mut |_| {},
        )
        .expect("Granted consent provisions RX_CPM and completes Windows setup");
    assert!(full.outcome.generation_verified);
    assert_eq!(
        full.cpm_provision.as_ref().unwrap().staged_packages.len(),
        3
    );
    assert!(full
        .production_events
        .contains(&ProductionSetupEvent::StageCompleted {
            attempt: attempt1,
            stage: ProductionSetupStage::ToolchainProvision,
        }));
}

#[test]
fn windows_production_setup_shader_prep_failure_evicts_new_generation_and_preserves_prior() {
    let fx = WindowsSetupFixture::new("shader-fail", true);

    // 1. Build a baseline verified generation first.
    let mut ok_svc = WindowsProductionSetupService::new(fx.config());
    let attempt1 = SetupProgress::new().attempt();
    let first = ok_svc
        .run_production_setup(
            &SetupRequest::for_nup(attempt1, fx.nup_path.clone(), ToolchainConsent::Granted),
            &mut |_| {},
        )
        .unwrap();
    let gen1 = first.generation.unwrap();
    assert!(gen1.is_dir());

    // 2. Second run with altered build option (forcing a distinct generation) and a failing shader hook.
    let mut cfg2 = fx.config();
    cfg2.build_options.push("CUSTOM_OPT=1".to_owned());
    let mut fail_svc = WindowsProductionSetupService::with_shader_prep_hook(
        cfg2,
        Box::new(RecordingShaderHook {
            fail: Some(ShaderPrepError::Failed("simulated GPU lost".to_owned())),
        }),
    );
    let mut sp = SetupProgress::new();
    sp.apply(SetupEvent::Cancelled {
        attempt: attempt1,
        stage: SetupStage::CopyVerification,
    });
    let attempt2 = sp.retry().unwrap();

    let second = fail_svc
        .run_production_setup(
            &SetupRequest::for_nup(attempt2, fx.nup_path.clone(), ToolchainConsent::Granted),
            &mut |_| {},
        )
        .unwrap();
    assert!(!second.outcome.generation_verified);
    assert!(second.generation.is_none());
    assert!(second
        .production_events
        .iter()
        .any(|e| matches!(e, ProductionSetupEvent::Failed { .. })));

    // Baseline gen1 remains intact and verified, and no second generation survived under output_root!
    verify_windows_relink_game_generation(&gen1).expect("prior generation preserved");
    let remaining: Vec<_> = fs::read_dir(&fx.output_root)
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .map(|s| s.starts_with("generation-"))
                .unwrap_or(false)
        })
        .collect();
    assert_eq!(remaining.len(), 1);
}

#[test]
fn windows_production_setup_rejects_corrupt_copy_and_unsafe_paths_and_non_pe_shader_prep() {
    let fx = WindowsSetupFixture::new("rejections", true);

    // 1. Corrupt NUP rejected with CopyRefusalReason without building
    let bad_nup = fx.base.join("corrupt.nup");
    fs::write(&bad_nup, b"NOT-A-VALID-NUP").unwrap();
    let mut svc = WindowsProductionSetupService::new(fx.config());
    let attempt = SetupProgress::new().attempt();
    let rep = svc
        .run_production_setup(
            &SetupRequest::for_nup(attempt, bad_nup, ToolchainConsent::Granted),
            &mut |_| {},
        )
        .unwrap();
    assert!(!rep.outcome.generation_verified);
    assert!(matches!(
        rep.outcome.events.as_slice(),
        [SetupEvent::Failed {
            failure: SetupFailure::CopyRejected {
                reason: CopyRefusalReason::Damaged
            },
            ..
        }]
    ));

    // 2. Relative / '..' paths rejected by validate_config
    let mut bad_cfg = fx.config();
    bad_cfg.output_root = PathBuf::from("relative/output");
    let err = WindowsProductionSetupService::new(bad_cfg)
        .run_setup(
            &SetupRequest::for_nup(attempt, fx.nup_path.clone(), ToolchainConsent::Granted),
            &mut |_| {},
        )
        .unwrap_err();
    assert!(matches!(err, SetupServiceError::InvalidConfig(_)));

    // 3. WindowsRuntimeShaderPrepHook fails closed on non-PE32+ relink-game.exe
    let fake_gen = fx.base.join("fake-gen");
    fs::create_dir_all(fake_gen.join("romfs")).unwrap();
    fs::write(fake_gen.join("image.bin"), b"img").unwrap();
    fs::write(fake_gen.join("relink-game.exe"), b"not-a-pe-binary").unwrap();
    let mut hook = WindowsRuntimeShaderPrepHook::new().with_timeout(Duration::from_secs(5));
    let hook_err = hook
        .prepare_shaders(
            &ShaderPrepContext {
                attempt,
                generation_dir: fake_gen,
            },
            &mut |_, _| {},
            &mut || false,
        )
        .unwrap_err();
    assert!(
        matches!(&hook_err, ShaderPrepError::Failed(msg) if msg.contains("PE32+")),
        "unexpected error: {hook_err:?}"
    );

    // 4. M10 path redaction covers both Unix and Windows paths
    let redacted = sanitize_status_message(
        r"compile failed in C:\host-root\work\build and /host-root/work/stage",
    );
    assert!(!redacted.contains("host-root"));
    assert_eq!(redacted, "compile failed in <path> and <path>");
}
