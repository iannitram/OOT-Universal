#![forbid(unsafe_code)]
#![cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
//! Integration tests for [`AndroidProductionSetupService`] and [`AndroidRuntimeShaderPrepHook`].
//!
//! Note: These tests use authored NUP/ELF64 fixtures and fake `:compiler` sandbox toolchains.
//! Physical Android SM-X840 `:compiler` APK proof and on-device Vulkan/Adreno hardware
//! acceptance remain gated on `M15`, `M18`, and `#198`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use oot_build_probe::android_relink_game::{
    minimal_elf_aarch64_so_bytes, ANDROID_GAME_SO_NAME, ANDROID_IMAGE_BIN_NAME,
};
use oot_build_probe::android_toolchain::AndroidToolchainSpec;
use oot_build_probe::prepare_cpm::{CpmPackagePin, DEFAULT_CPM_PINS};
use oot_build_probe::relink_source::PatchManifest;
use oot_contracts::setup_progress::{
    ProductionSetupEvent, ProductionSetupFailure, ProductionSetupStage, SetupEvent, SetupFailure,
    SetupProgress, SetupStage,
};
use oot_contracts::{ToolchainConsent, UpscalerCapability};
use oot_copy::nup::crc32_ieee;
use oot_launcher::services::{
    AndroidCpmProvisionConfig, AndroidProductionSetupConfig, AndroidProductionSetupService,
    AndroidRuntimeShaderPrepHook, SetupRequest, SetupServiceError, SetupUpdate, ShaderPrepContext,
    ShaderPrepError, ShaderPrepHook, ShaderPrepReport,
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
            "oot-android-setup-{prefix}-{}-{stamp}-{id}",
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

fn write_executable(dir: &Path, name: &str, unix_body: &str, win_body: &str) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = win_body;
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/sh\n{unix_body}\n")).expect("write unix shim");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("chmod shim");
        path
    }
    #[cfg(windows)]
    {
        let _ = unix_body;
        let path = dir.join(format!("{name}.cmd"));
        fs::write(&path, format!("@echo off\r\n{win_body}\r\n")).expect("write cmd shim");
        path
    }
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
    run_git(&["commit", "-q", "-m", "initial"]);
    let sha = run_git(&["rev-parse", "HEAD"]);
    (repo.join(".git"), sha)
}

fn populate_fake_android_bin(bin_dir: &Path) {
    fs::create_dir_all(bin_dir).expect("create fake bin");
    let unix_clang = "if [ \"$1\" = \"-dumpmachine\" ]; then echo 'aarch64-linux-android28'; exit 0; fi\necho 'Android clang version 18.1.8'\necho 'Target: aarch64-linux-android28'";
    let win_clang = "if \"%~1\"==\"-dumpmachine\" goto dm\r\necho Android clang version 18.1.8\r\necho Target: aarch64-linux-android28\r\nexit /b 0\r\n:dm\r\necho aarch64-linux-android28\r\nexit /b 0";
    write_executable(bin_dir, "clang", unix_clang, win_clang);
    write_executable(bin_dir, "clang++", unix_clang, win_clang);
    write_executable(
        bin_dir,
        "cmake",
        "echo 'cmake version 3.29.3'",
        "echo cmake version 3.29.3",
    );
    write_executable(bin_dir, "ninja", "echo '1.12.1'", "echo 1.12.1");
    write_executable(
        bin_dir,
        "df",
        "printf 'Filesystem 1024-blocks Used Available Capacity Mounted on\\n/dev/block/dm-0 100000000 10000000 90000000 10%% /\\n'",
        "echo Filesystem 1024-blocks Used Available Capacity Mounted on\r\necho /dev/block/dm-0 100000000 10000000 90000000 10%% /",
    );

    let elf_hex: String = minimal_elf_aarch64_so_bytes()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();

    let unix_py = format!(
        r#"if [ "$1" = "--version" ]; then
  echo "Python 3.12.4"
  exit 0
fi
if [ "$1" = "-I" ] && [ "$2" = "-c" ]; then
  echo "python 3 12"
  echo "ok capstone"
  echo "ok lz4"
  echo "ok numpy"
  echo "ok zstandard"
  exit 0
fi
OUT_DIR="$PWD/out"
while [ $# -gt 0 ]; do
  if [ "$1" = "--out" ]; then
    OUT_DIR="$2"
    shift 2
    continue
  fi
  shift
done
echo "RELINK_PROGRESS stage build Building Android ARM64 library"
echo "RELINK_PROGRESS step 0.50 Compiling librelink_game.so"
mkdir -p "$OUT_DIR"
printf '%s' "{elf_hex}" | xxd -r -p > "$OUT_DIR/{so_name}" 2>/dev/null || \
  awk 'BEGIN {{ h="{elf_hex}"; for(i=1;i<=length(h);i+=2) printf "%c", strtonum("0x" substr(h,i,2)) }}' > "$OUT_DIR/{so_name}" 2>/dev/null || \
  /usr/bin/python3 -c 'import sys; open(sys.argv[1],"wb").write(bytes.fromhex(sys.argv[2]))' "$OUT_DIR/{so_name}" "{elf_hex}"
printf 'SYNTHETIC-IMAGE-BIN' > "$OUT_DIR/{img_name}"
echo "@@done ok"
exit 0"#,
        elf_hex = elf_hex,
        so_name = ANDROID_GAME_SO_NAME,
        img_name = ANDROID_IMAGE_BIN_NAME,
    );

    // Windows .cmd without any ')' inside if (...) blocks, using goto labels and full PowerShell path.
    let win_py = format!(
        "if \"%~1\"==\"--version\" goto ver\r\n\
         if \"%~2\"==\"-c\" goto probe\r\n\
         set \"OUT_DIR=%CD%\\out\"\r\n\
         :argloop\r\n\
         if \"%~1\"==\"\" goto runbuild\r\n\
         if \"%~1\"==\"--out\" goto setout\r\n\
         shift\r\n\
         goto argloop\r\n\
         :setout\r\n\
         set \"OUT_DIR=%~2\"\r\n\
         shift\r\n\
         shift\r\n\
         goto argloop\r\n\
         :runbuild\r\n\
         echo RELINK_PROGRESS stage build Building Android ARM64 library\r\n\
         echo RELINK_PROGRESS step 0.50 Compiling librelink_game.so\r\n\
         if not exist \"%OUT_DIR%\" mkdir \"%OUT_DIR%\"\r\n\
         \"%SystemRoot%\\System32\\WindowsPowerShell\\v1.0\\powershell.exe\" -NoProfile -Command \"$h='{elf_hex}'; $b=New-Object byte[] ($h.Length/2); for($i=0;$i -lt $b.Length;$i++){{$b[$i]=[Convert]::ToByte($h.Substring($i*2,2),16)}}; [IO.File]::WriteAllBytes('%OUT_DIR%\\{so_name}',$b); [IO.File]::WriteAllText('%OUT_DIR%\\{img_name}','SYNTHETIC-IMAGE-BIN')\"\r\n\
         echo @@done ok\r\n\
         exit /b 0\r\n\
         :ver\r\n\
         echo Python 3.12.4\r\n\
         exit /b 0\r\n\
         :probe\r\n\
         echo python 3 12\r\n\
         echo ok capstone\r\n\
         echo ok lz4\r\n\
         echo ok numpy\r\n\
         echo ok zstandard\r\n\
         exit /b 0",
        elf_hex = elf_hex,
        so_name = ANDROID_GAME_SO_NAME,
        img_name = ANDROID_IMAGE_BIN_NAME,
    );

    write_executable(bin_dir, "python3", &unix_py, &win_py);
}

fn build_fixture_config(
    root: &Path,
    with_cpm_populated: bool,
) -> (AndroidProductionSetupConfig, PathBuf) {
    let nup_path = root.join("game.nup");
    fs::write(&nup_path, assemble_authored_nup(3)).expect("write nup");

    let sandbox_root = root.join("compiler-sandbox");
    let bin_dir = sandbox_root.join("bin");
    populate_fake_android_bin(&bin_dir);

    let rx_cpm = root.join("rx-cpm");
    fs::create_dir_all(&rx_cpm).expect("rx-cpm dir");
    if with_cpm_populated {
        populate_rx_cpm(&rx_cpm);
    }

    let work_dir = root.join("work");
    fs::create_dir_all(&work_dir).expect("work dir");

    let (git_dir, commit_sha) = init_fake_relink_git_repo(root);
    let patch_dir = root.join("patches");
    fs::create_dir_all(&patch_dir).expect("patch dir");
    let patch_content = concat!(
        "--- a/nx2/build.py\n",
        "+++ b/nx2/build.py\n",
        "@@ -1 +1,2 @@\n",
        " # fake build.py\n",
        "+# android-test-patch\n",
    );
    fs::write(patch_dir.join("0001-marker.patch"), patch_content).expect("write patch");
    let patch_sha: String = Sha256::digest(patch_content.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let before_sha: String = Sha256::digest(b"# fake build.py\n")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let after_sha: String = Sha256::digest(b"# fake build.py\n# android-test-patch\n")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let manifest_text = format!(
        "format oot-relink-patches.v1\npin {commit_sha}\npatch 0001-marker.patch {patch_sha}\nbefore nx2/build.py {before_sha}\nafter nx2/build.py {after_sha}\n"
    );
    let patch_manifest = PatchManifest::parse(&manifest_text).expect("parse manifest");

    let toolchain =
        AndroidToolchainSpec::new(sandbox_root.clone(), vec![bin_dir], rx_cpm, work_dir);

    let mut cfg = AndroidProductionSetupConfig::new(
        root.join("extracted"),
        sandbox_root,
        toolchain,
        git_dir,
        patch_manifest,
        patch_dir,
        root.join("source-staging"),
        root.join("builds"),
    );
    cfg.nup_path = Some(nup_path.clone());
    cfg.upscaling = Some(UpscalerCapability::FsrVulkan);
    (cfg, nup_path)
}

#[derive(Debug)]
struct FailingShaderHook {
    reason: String,
}

impl ShaderPrepHook for FailingShaderHook {
    fn prepare_shaders(
        &mut self,
        _context: &ShaderPrepContext,
        _on_progress: &mut dyn FnMut(u16, &str),
        _cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<ShaderPrepReport, ShaderPrepError> {
        Err(ShaderPrepError::Failed(self.reason.clone()))
    }
}

#[test]
fn android_production_setup_succeeds_end_to_end_with_runtime_shader_hook() {
    let tmp = TempDir::new("e2e-ok");
    let (cfg, nup_path) = build_fixture_config(tmp.path(), true);

    let mut svc = AndroidProductionSetupService::with_shader_prep_hook(
        cfg,
        Box::new(AndroidRuntimeShaderPrepHook::new()),
    );
    let attempt = SetupProgress::new().attempt();
    let req = SetupRequest::for_nup(attempt, nup_path, ToolchainConsent::Granted);
    let mut updates: Vec<SetupUpdate> = Vec::new();

    let report = svc
        .run_production_setup(&req, &mut |u| updates.push(u))
        .expect("android setup should succeed");

    assert!(report.outcome.generation_verified);
    assert!(report.accepted_digest.is_some());
    assert!(report.toolchain.is_some());
    assert!(report.cache_key.is_some());
    assert!(report.shader_prep.is_some());
    assert!(report.retention.is_some());
    let gen_dir = report.generation.as_ref().expect("generation dir");
    assert!(gen_dir.join(ANDROID_GAME_SO_NAME).is_file());
    assert!(gen_dir.join(ANDROID_IMAGE_BIN_NAME).is_file());
    assert_eq!(svc.last_generation().as_deref(), Some(gen_dir.as_path()));

    // M10: no host temp paths leaked in any emitted status update.
    let needle = tmp.path().to_str().unwrap_or("");
    for u in &updates {
        assert!(
            !u.status_message.contains(needle),
            "M10 violation: host path leaked in status {:?}",
            u.status_message
        );
    }
}

#[test]
fn android_production_setup_fails_closed_when_cpm_provision_lacks_consent() {
    let tmp = TempDir::new("consent-gate");
    let (mut cfg, nup_path) = build_fixture_config(tmp.path(), false);
    let rx_cpm = cfg.toolchain.rx_cpm.clone();
    let search_dirs = cfg.toolchain.search_dirs.clone();
    cfg.cpm_provision = Some(AndroidCpmProvisionConfig::new(rx_cpm, search_dirs));

    let mut svc = AndroidProductionSetupService::new(cfg);
    let attempt = SetupProgress::new().attempt();
    let req = SetupRequest::for_nup(attempt, nup_path, ToolchainConsent::NotRequired);

    let err = svc
        .run_production_setup(&req, &mut |_| {})
        .expect_err("must fail closed without ToolchainConsent::Granted");
    assert_eq!(err, SetupServiceError::ToolchainConsentRequired);
    assert!(!tmp.path().join("extracted").exists());
    assert!(!tmp.path().join("builds").exists());
}

#[test]
fn android_production_setup_evicts_new_generation_when_shader_prep_fails() {
    let tmp = TempDir::new("shader-rollback");
    let (cfg, nup_path) = build_fixture_config(tmp.path(), true);
    let builds_root = cfg.output_root.clone();

    let hook = FailingShaderHook {
        reason: format!(
            "Adreno pipeline error at {}/secret.spv",
            tmp.path().display()
        ),
    };
    let mut svc = AndroidProductionSetupService::with_shader_prep_hook(cfg, Box::new(hook));
    let attempt = SetupProgress::new().attempt();
    let req = SetupRequest::for_nup(attempt, nup_path, ToolchainConsent::Granted);

    let report = svc
        .run_production_setup(&req, &mut |_| {})
        .expect("pipeline returns failure report");

    assert!(!report.outcome.generation_verified);
    assert!(report.generation.is_none());
    assert!(report.production_events.iter().any(|e| matches!(
        e,
        ProductionSetupEvent::Failed {
            failure: ProductionSetupFailure::VerificationFailed,
            ..
        }
    )));
    assert!(report.outcome.events.iter().any(|e| matches!(
        e,
        SetupEvent::Failed {
            failure: SetupFailure::BuildFailed,
            ..
        }
    )));

    // Newly built generation must be evicted on shader prep failure (C10/C11 rollback).
    let remaining_gens: Vec<_> = fs::read_dir(&builds_root)
        .expect("read builds root")
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| n.starts_with("generation-"))
        })
        .collect();
    assert!(
        remaining_gens.is_empty(),
        "failed generation should have been evicted"
    );

    // M10: host path redacted from error_summary.
    let summary = report.error_summary.as_deref().unwrap_or("");
    assert!(!summary.contains(tmp.path().to_str().unwrap_or("")));
    assert!(summary.contains("<path>"));
}

#[test]
fn android_production_setup_honors_cancellation_cleanly() {
    let tmp = TempDir::new("cancel");
    let (cfg, nup_path) = build_fixture_config(tmp.path(), true);
    let mut svc = AndroidProductionSetupService::new(cfg);
    let attempt = SetupProgress::new().attempt();
    let req = SetupRequest::for_nup(attempt, nup_path, ToolchainConsent::Granted);

    let report = svc
        .run_production_setup_with_cancel(&req, &mut || true, &mut |_| {})
        .expect("cancelled run returns report");

    assert!(!report.outcome.generation_verified);
    assert!(report.outcome.events.iter().any(|e| matches!(
        e,
        SetupEvent::Cancelled {
            stage: SetupStage::CopyVerification,
            ..
        }
    )));
    assert!(report.production_events.iter().any(|e| matches!(
        e,
        ProductionSetupEvent::Cancelled {
            stage: ProductionSetupStage::CopyVerify,
            ..
        }
    )));
}

#[test]
fn android_runtime_shader_prep_hook_runs_warmup_helper_with_scrubbed_env() {
    let tmp = TempDir::new("shader-hook");
    let builds_root = tmp.path().join("builds");
    let gen_dir = builds_root.join("generation-0001");
    fs::create_dir_all(&gen_dir).expect("gen dir");
    fs::write(
        gen_dir.join(ANDROID_GAME_SO_NAME),
        minimal_elf_aarch64_so_bytes(),
    )
    .expect("write valid elf");

    let runner = write_executable(
        tmp.path(),
        "warmup-helper",
        "if [ \"$RELINK_NO_UPDATE_CHECK\" != \"1\" ]; then exit 2; fi\n\
         if [ \"$RELINK_VK_PREBUILT_OFF\" != \"1\" ]; then exit 3; fi\n\
         if [ -n \"${LD_PRELOAD:-}\" ]; then exit 4; fi\n\
         echo 'progress 0.50 Warming Adreno pipeline 1'\n\
         echo '@@done ok'\n\
         exit 0",
        "if not \"%RELINK_NO_UPDATE_CHECK%\"==\"1\" exit /b 2\r\n\
         if not \"%RELINK_VK_PREBUILT_OFF%\"==\"1\" exit /b 3\r\n\
         if defined LD_PRELOAD exit /b 4\r\n\
         echo progress 0.50 Warming Adreno pipeline 1\r\n\
         echo @@done ok\r\n\
         exit /b 0",
    );

    let mut hook = AndroidRuntimeShaderPrepHook::new().with_warmup_runner(runner);
    let ctx = ShaderPrepContext {
        attempt: SetupProgress::new().attempt(),
        generation_dir: gen_dir,
    };
    let mut progress_seen = Vec::new();
    let rep = hook
        .prepare_shaders(
            &ctx,
            &mut |pm, msg| progress_seen.push((pm, msg.to_owned())),
            &mut || false,
        )
        .expect("warmup helper should succeed");

    assert_eq!(rep.warmed_pipelines, 1);
    assert!(progress_seen.iter().any(|(pm, _)| *pm == 1000));

    // Confirm AndroidCpmProvisionConfig builder helpers compile and work cleanly.
    let _cpm =
        AndroidCpmProvisionConfig::new(tmp.path().join("cpm"), vec![tmp.path().to_path_buf()])
            .with_base_url("file:///tmp")
            .with_pins(Vec::<CpmPackagePin>::new())
            .with_log_path(tmp.path().join("cpm.log"));
}
