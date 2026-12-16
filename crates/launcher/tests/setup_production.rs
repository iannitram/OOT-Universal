//! Integration tests for `ProductionSetupService` (E6, Issue #288).
//!
//! Uses authored synthetic NUPs, local temporary git repositories, and fake
//! toolchain/provisioning/build scripts only; never touches any owner game
//! copy, real Steam install, or network.

#![cfg(target_os = "linux")]

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{symlink, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use oot_build_probe::provision::ProvisionSpec;
use oot_build_probe::relink_source::{FileHash, PatchEntry, PatchManifest};
use oot_build_probe::toolchain::ToolchainSpec;
use oot_build_probe::{
    verify_keyed_relink_game_generation, verify_relink_game_generation, GameRetentionPolicy,
    GameSandbox,
};
use oot_contracts::setup_progress::{
    CopyRefusalReason, ProductionSetupStage, SetupEvent, SetupFailure, SetupStage, SetupState,
};
use oot_contracts::{
    AboutSummary, Architecture, CopyIdentity, LauncherPage, LicenseInfo, SaveSyncStatus,
    SavesViewModel, Settings, TargetPlatform, TargetProfile, ToolchainConsent,
};
use oot_copy::nup::crc32_ieee;
use oot_launcher::services::{
    ProductionSetupConfig, ProductionSetupService, RuntimeShaderPrepHook, SetupRequest,
    SetupService, SetupServiceError, SetupUpdate, ShaderPrepContext, ShaderPrepError,
    ShaderPrepHook, ShaderPrepReport,
};
use oot_launcher::{App, AppEffect, AppEvent};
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

static NEXT_TMP: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = NEXT_TMP.fetch_add(1, Ordering::Relaxed);
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let dir = base.join(format!(
            "oot-prod-setup-{prefix}-{}-{}-{seq}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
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

/// Minimal 64-bit little-endian x86-64 ET_DYN with PT_LOAD and PT_DYNAMIC,
/// plus PT_INTERP when `interp` is true.
fn elf(interp: bool, salt: u8) -> Vec<u8> {
    let kinds: &[u32] = if interp { &[3, 1, 2] } else { &[1, 2] };
    let table_end = 64 + 56 * kinds.len();
    let total = table_end + 16;
    let mut bytes = vec![0_u8; total];
    bytes[..4].copy_from_slice(b"\x7fELF");
    bytes[4] = 2;
    bytes[5] = 1;
    bytes[6] = 1;
    bytes[16..18].copy_from_slice(&3_u16.to_le_bytes());
    bytes[18..20].copy_from_slice(&62_u16.to_le_bytes());
    bytes[20..24].copy_from_slice(&1_u32.to_le_bytes());
    bytes[32..40].copy_from_slice(&64_u64.to_le_bytes());
    bytes[52..54].copy_from_slice(&64_u16.to_le_bytes());
    bytes[54..56].copy_from_slice(&56_u16.to_le_bytes());
    bytes[56..58].copy_from_slice(&(kinds.len() as u16).to_le_bytes());
    for (index, kind) in kinds.iter().enumerate() {
        let at = 64 + 56 * index;
        bytes[at..at + 4].copy_from_slice(&kind.to_le_bytes());
        bytes[at + 32..at + 40].copy_from_slice(&(total as u64).to_le_bytes());
        bytes[at + 40..at + 48].copy_from_slice(&(total as u64).to_le_bytes());
    }
    bytes[total - 1] = salt;
    bytes
}

fn host_tool(name: &str) -> PathBuf {
    let path_var = std::env::var_os("PATH").expect("PATH must be set");
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!("required host POSIX utility `{name}` not found on PATH");
}

static WRITE_EXEC_LOCK: Mutex<()> = Mutex::new(());
static WRITE_EXEC_SEQ: AtomicUsize = AtomicUsize::new(0);

fn write_exec(path: &Path, body: &str) {
    let script = format!("#!/bin/sh\nset -eu\n{body}\n");
    write_exec_bytes(path, script.as_bytes());
}

fn write_exec_bytes(path: &Path, bytes: &[u8]) {
    let _guard = WRITE_EXEC_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).unwrap();
    let base_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("exec");
    let seq = WRITE_EXEC_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tmp_path = parent.join(format!(".tmp-{base_name}-{seq}-{nanos}"));
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&tmp_path)
            .unwrap();
        file.write_all(bytes).unwrap();
        file.set_permissions(fs::Permissions::from_mode(0o755))
            .unwrap();
        file.sync_all().unwrap();
    }
    fs::rename(&tmp_path, path).unwrap();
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

struct ProductionFixture {
    root: TempDir,
    nup_path: PathBuf,
    extracted_dir: PathBuf,
    git_dir: PathBuf,
    patch_dir: PathBuf,
    patch_manifest: PatchManifest,
    source_staging_root: PathBuf,
    output_root: PathBuf,
    toolchain: ToolchainSpec,
    provision: ProvisionSpec,
    relink_bin: PathBuf,
    relink_vk_so: PathBuf,
    image_bin: PathBuf,
    provision_log: PathBuf,
}

impl ProductionFixture {
    fn new(prefix: &str, python_initially_ready: bool, build_should_fail: bool) -> Self {
        let root = TempDir::new(prefix);
        let base = root.0.clone();

        // 1. Authored synthetic NUP
        let nup_path = base.join("authored.nup");
        fs::write(&nup_path, assemble_authored_nup(0x33)).unwrap();
        let extracted_dir = base.join("extracted");

        // 2. Fake local git repo + patch series
        let repo = base.join("relink-repo");
        fs::create_dir_all(repo.join("nx2")).unwrap();
        git(&repo, &["init", "-q"]);
        let donor_make_game = "# authored donor make_game\nVERSION = 1\n";
        let patched_make_game = "# authored donor make_game\nVERSION = 2\n";
        let patch_text = "diff --git a/nx2/make_game.py b/nx2/make_game.py\n\
--- a/nx2/make_game.py\n\
+++ b/nx2/make_game.py\n\
@@ -1,2 +1,2 @@\n \
# authored donor make_game\n\
-VERSION = 1\n\
+VERSION = 2\n";
        fs::write(repo.join("nx2/make_game.py"), donor_make_game).unwrap();
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "authored pin"]);
        let pin = git(&repo, &["rev-parse", "HEAD"]);

        let patch_dir = base.join("patches");
        fs::create_dir_all(&patch_dir).unwrap();
        fs::write(patch_dir.join("0001-game.patch"), patch_text).unwrap();
        let patch_manifest = PatchManifest {
            pin,
            patches: vec![PatchEntry {
                name: "0001-game.patch".to_owned(),
                sha256: sha_hex(patch_text.as_bytes()),
                before: vec![FileHash {
                    path: "nx2/make_game.py".to_owned(),
                    sha256: sha_hex(donor_make_game.as_bytes()),
                }],
                after: vec![FileHash {
                    path: "nx2/make_game.py".to_owned(),
                    sha256: sha_hex(patched_make_game.as_bytes()),
                }],
            }],
        };

        // 3. Authored ELF & image outputs for fake make_game.py
        let relink_bin = base.join("authored-relink");
        write_exec_bytes(&relink_bin, &elf(true, 1));
        let relink_vk_so = base.join("authored-relink_vk.so");
        fs::write(&relink_vk_so, elf(false, 2)).unwrap();
        let image_bin = base.join("authored-image.bin");
        fs::write(&image_bin, b"authored game image payload").unwrap();

        // 4. Fake toolchain scripts
        let bin_dir = base.join("toolchain-bin");
        fs::create_dir_all(&bin_dir).unwrap();
        let clang_script = "case \"$1\" in\n\
            --version) echo 'clang version 22.1.8 (https://github.com/llvm/llvm-project abcdef)'; echo 'InstalledDir: /private/host/bin';;\n\
            -dumpmachine) echo x86_64-unknown-linux-gnu;;\n\
            *) exit 3;;\n\
        esac";
        write_exec(&bin_dir.join("clang"), clang_script);
        write_exec(&bin_dir.join("clang++"), clang_script);
        write_exec(&bin_dir.join("ld.lld"), "echo 'LLD 22.1.8'");
        write_exec(
            &bin_dir.join("pkg-config"),
            "case \"$2\" in sdl2) echo 2.32.74;; *) echo 60.26.103;; esac",
        );
        write_exec(
            &bin_dir.join("df"),
            "echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n\
             echo 'fake 999999999 1 80000000 1% /fake'",
        );

        let mkdir_bin = host_tool("mkdir");
        let cp_bin = host_tool("cp");
        let chmod_bin = host_tool("chmod");
        let ln_bin = host_tool("ln");
        let game_runner_body = if build_should_fail {
            "echo 'synthetic compile error at /home/secret/private.cpp' >&2\nexit 17".to_owned()
        } else {
            format!(
                "out_dir=\"\"\n\
                 while [ $# -gt 0 ]; do\n\
                   case \"$1\" in\n\
                     --out) out_dir=\"$2\"; shift 2;;\n\
                     *) shift;;\n\
                   esac\n\
                 done\n\
                 printf '@@stage read Reading /secret/home/alice/game.nup\\n'\n\
                 printf '@@progress 0.5\\n'\n\
                 printf 'progress 0.250 Translating /home/bob/work/module\\n'\n\
                 printf '@@stage compile Compiling /secret/src/unit.cpp\\n'\n\
                 printf 'progress 0.750 Linking runtime\\n'\n\
                 printf '@@times 4.0 2.5 -1\\n'\n\
                 printf '@@done /secret/out dir\\n'\n\
                 '{}' -p \"$out_dir/romfs/Pack\"\n\
                 '{}' '{}' \"$out_dir/relink\"\n\
                 '{}' 0755 \"$out_dir/relink\"\n\
                 '{}' '{}' \"$out_dir/relink_vk.so\"\n\
                 '{}' '{}' \"$out_dir/image.bin\"\n\
                 printf 'built-asset' > \"$out_dir/romfs/Pack/asset.bin\"\n",
                mkdir_bin.display(),
                cp_bin.display(),
                relink_bin.display(),
                chmod_bin.display(),
                cp_bin.display(),
                relink_vk_so.display(),
                cp_bin.display(),
                image_bin.display(),
            )
        };

        let python_body = |ready: bool| -> String {
            let probe_out = if ready {
                "echo 'ok '\"$m\"''"
            } else {
                "echo 'missing '\"$m\"''"
            };
            format!(
                "if [ \"${{1:-}}\" = \"-I\" ] && [ \"${{2:-}}\" = \"-c\" ]; then\n\
                   echo 'python 3 14'\n\
                   shift 3\n\
                   for m in \"$@\"; do\n\
                     if [ \"$m\" = \"unicorn\" ]; then\n\
                       echo \"missing $m\"\n\
                     else\n\
                       {probe_out}\n\
                     fi\n\
                   done\n\
                   exit 0\n\
                 fi\n\
                 if [ \"${{1:-}}\" = \"-I\" ] && [ \"${{2:-}}\" = \"-m\" ] && [ \"${{3:-}}\" = \"venv\" ]; then\n\
                   venv_target=\"$5\"\n\
                   '{}' -p \"$venv_target/bin\"\n\
                   '{}' \"$0\" \"$venv_target/bin/python3\"\n\
                   '{}' 0755 \"$venv_target/bin/python3\"\n\
                   exit 0\n\
                 fi\n\
                 if [ \"${{1:-}}\" = \"-I\" ] && [ \"${{2:-}}\" = \"-m\" ] && [ \"${{3:-}}\" = \"pip\" ]; then\n\
                   exit 0\n\
                 fi\n\
                 if [ \"${{1:-}}\" = \"-I\" ] && [ \"${{2:-}}\" = \"-u\" ] && [ \"${{3:-}}\" = \"nx2/make_game.py\" ]; then\n\
                   {game_runner_body}\n\
                   exit 0\n\
                 fi\n\
                 exit 2",
                mkdir_bin.display(),
                cp_bin.display(),
                chmod_bin.display(),
            )
        };

        // Keep provisioning log and write a clean base python3 + pip-installed venv python3.
        let provision_log = base.join("provision-invocations.log");
        let base_python = bin_dir.join("python3");
        let ready_python_path = base.join("ready-python3");
        write_exec(&ready_python_path, &python_body(true));
        if python_initially_ready {
            write_exec(&base_python, &python_body(true));
        } else {
            let log_escaped = provision_log.display().to_string();
            let ready_escaped = ready_python_path.display().to_string();
            let venv_body = format!(
                "if [ \"${{1:-}}\" = \"-I\" ] && [ \"${{2:-}}\" = \"-c\" ]; then\n\
                   echo 'python 3 14'\n\
                   shift 3\n\
                   for m in \"$@\"; do echo \"missing $m\"; done\n\
                   exit 0\n\
                 fi\n\
                 if [ \"${{1:-}}\" = \"-I\" ] && [ \"${{2:-}}\" = \"-m\" ] && [ \"${{3:-}}\" = \"venv\" ]; then\n\
                   printf 'venv\\n' >> '{log_escaped}'\n\
                   venv_target=\"$5\"\n\
                   '{}' -p \"$venv_target/bin\"\n\
                   '{}' -s '{ready_escaped}' \"$venv_target/bin/python3\"\n\
                   exit 0\n\
                 fi\n\
                 if [ \"${{1:-}}\" = \"-I\" ] && [ \"${{2:-}}\" = \"-m\" ] && [ \"${{3:-}}\" = \"pip\" ]; then\n\
                   printf 'pip\\n' >> '{log_escaped}'\n\
                   exit 0\n\
                 fi\n\
                 exit 2",
                mkdir_bin.display(),
                ln_bin.display(),
            );
            write_exec(&base_python, &venv_body);
        }

        let flatpak_script = base.join("fake-flatpak");
        write_exec(
            &flatpak_script,
            &format!(
                "printf 'flatpak %s\\n' \"$*\" >> '{}'\n",
                provision_log.display()
            ),
        );

        let cpm = base.join("cpm");
        for rel in [
            "vk/include/vulkan/vulkan.h",
            "sp/include/spirv/unified1/spirv.h",
            "vma/include/vk_mem_alloc.h",
        ] {
            let p = cpm.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, "").unwrap();
        }
        let cpuinfo = base.join("cpuinfo");
        fs::write(&cpuinfo, "flags : fpu sse4_2 avx avx2 bmi2\n").unwrap();
        let work_dir = base.join("work");
        fs::create_dir_all(&work_dir).unwrap();

        let mut toolchain = ToolchainSpec::new(vec![bin_dir.clone()], cpm, work_dir);
        toolchain.cpuinfo_path = cpuinfo;
        toolchain.tool_timeout = Duration::from_secs(10);

        let mut provision = ProvisionSpec::new(
            flatpak_script,
            base.join("home"),
            base.join("data_home"),
            base.join("venv/env"),
            base.join("provision-logs"),
        );
        provision.python = Some(base_python);
        provision.tool_path = vec![bin_dir.clone(), PathBuf::from("/usr/bin")];

        Self {
            root,
            nup_path,
            extracted_dir,
            git_dir: repo.join(".git"),
            patch_dir,
            patch_manifest,
            source_staging_root: base.join("source-staging"),
            output_root: base.join("generations"),
            toolchain,
            provision,
            relink_bin,
            relink_vk_so,
            image_bin,
            provision_log,
        }
    }

    fn config(&self, with_provision: bool) -> ProductionSetupConfig {
        let mut cfg = ProductionSetupConfig::new(
            self.extracted_dir.clone(),
            self.toolchain.clone(),
            self.git_dir.clone(),
            self.patch_manifest.clone(),
            self.patch_dir.clone(),
            self.source_staging_root.clone(),
            self.output_root.clone(),
        );
        cfg.nup_path = Some(self.nup_path.clone());
        cfg.required_assets = vec![REQUIRED_ASSET.to_owned()];
        cfg.sandbox = GameSandbox::Direct;
        cfg.jobs = 2;
        cfg.build_deadline = Duration::from_secs(20);
        if with_provision {
            cfg.provision = Some(self.provision.clone());
        }
        cfg
    }
}

#[derive(Debug)]
struct RecordingShaderHook {
    seen_contexts: Vec<ShaderPrepContext>,
    fail_with: Option<ShaderPrepError>,
}

impl RecordingShaderHook {
    fn succeed() -> Self {
        Self {
            seen_contexts: Vec::new(),
            fail_with: None,
        }
    }

    fn failing(err: ShaderPrepError) -> Self {
        Self {
            seen_contexts: Vec::new(),
            fail_with: Some(err),
        }
    }
}

impl ShaderPrepHook for RecordingShaderHook {
    fn prepare_shaders(
        &mut self,
        context: &ShaderPrepContext,
        on_progress: &mut dyn FnMut(u16, &str),
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<ShaderPrepReport, ShaderPrepError> {
        if cancelled() {
            return Err(ShaderPrepError::Cancelled);
        }
        assert!(
            context.generation_dir.is_dir(),
            "shader hook must receive an existing verified generation dir"
        );
        assert!(
            verify_relink_game_generation(&context.generation_dir).is_ok(),
            "generation must already verify before shader hook runs"
        );
        self.seen_contexts.push(context.clone());
        on_progress(500, "Warming graphics pipeline shaders...");
        if let Some(err) = &self.fail_with {
            return Err(err.clone());
        }
        on_progress(1000, "Shader warmup complete.");
        Ok(ShaderPrepReport {
            warmed_pipelines: 12,
            summary: "Warmed 12 shader pipelines.".to_owned(),
        })
    }
}

fn unverified_app() -> App {
    let copy = CopyIdentity::new("0400486024DEC000", "v131072", "E0F3CCFA").unwrap();
    let target = TargetProfile::new(Architecture::X86_64, TargetPlatform::Linux).unwrap();
    let about = AboutSummary::new("0.1.0", copy, target, LicenseInfo::gpl_v3_default()).unwrap();
    let saves = SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::Synced);
    App::new(Settings::default(), saves, about, false)
}

fn assert_no_host_paths(updates: &[SetupUpdate], forbidden_fragments: &[&str]) {
    for u in updates {
        assert!(
            !u.status_message.contains('/')
                && !u.status_message.contains('\\')
                && !u.status_message.contains('~'),
            "status_message leaked path syntax: {:?}",
            u.status_message
        );
        for frag in forbidden_fragments {
            assert!(
                !u.status_message.contains(frag),
                "status_message leaked forbidden fragment `{frag}`: {:?}",
                u.status_message
            );
        }
    }
}

fn seed_prior_generation(output_root: &Path, fx: &ProductionFixture, label: &str) -> PathBuf {
    fs::create_dir_all(output_root).unwrap();
    let gen_dir = output_root.join(format!("generation-{label}"));
    fs::create_dir_all(&gen_dir).unwrap();
    let relink = fs::read(&fx.relink_bin).unwrap();
    let vk = fs::read(&fx.relink_vk_so).unwrap();
    let img = fs::read(&fx.image_bin).unwrap();
    fs::write(gen_dir.join("relink"), &relink).unwrap();
    fs::set_permissions(gen_dir.join("relink"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::write(gen_dir.join("relink_vk.so"), &vk).unwrap();
    fs::write(gen_dir.join("image.bin"), &img).unwrap();
    let manifest = format!(
        "format_version=1\nartifact_id=oot-build.relink-game-linux.v1\n\
         relink_size={}\nrelink_sha256={}\n\
         relink_vk_size={}\nrelink_vk_sha256={}\n\
         image_size={}\nimage_sha256={}\n",
        relink.len(),
        sha_hex(&relink),
        vk.len(),
        sha_hex(&vk),
        img.len(),
        sha_hex(&img),
    );
    fs::write(gen_dir.join("artifact.manifest"), manifest).unwrap();
    gen_dir
}

#[test]
fn happy_path_accept_extract_provision_stage_build_prune_shader_hook_and_app_ready() {
    let fx = ProductionFixture::new("happy", false, false);
    let mut cfg = fx.config(true);
    // Keep 1 rollback so seeding 2 old generations prunes the oldest and keeps the newer rollback + active.
    cfg.retention_policy = GameRetentionPolicy {
        keep_rollbacks: 1,
        max_bytes: 64 * 1024 * 1024,
    };
    let old_a = seed_prior_generation(&fx.output_root, &fx, "0001-old");
    let old_b = seed_prior_generation(&fx.output_root, &fx, "0002-rollback");
    cfg.rollback_generations = vec![old_b.clone(), old_a.clone()];

    let mut app = unverified_app();
    app.set_toolchain_consent(ToolchainConsent::Granted);
    let Some(AppEffect::StartSetup { attempt }) = app.start() else {
        panic!("expected StartSetup when consent granted");
    };

    let mut svc = ProductionSetupService::with_shader_prep_hook(
        cfg,
        Box::new(RecordingShaderHook::succeed()),
    );
    let mut updates = Vec::new();
    let outcome = svc
        .run_setup(
            &SetupRequest::for_nup(attempt, fx.nup_path.clone(), ToolchainConsent::Granted),
            &mut |u| updates.push(u),
        )
        .unwrap();

    assert!(
        outcome.generation_verified,
        "expected verified generation, report={:?}, updates={:?}",
        svc.last_report(),
        updates
    );
    assert_eq!(
        outcome.events,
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

    // Check progress forwarding & redaction of secret host paths.
    let temp_str = fx.root.0.to_string_lossy().into_owned();
    assert_no_host_paths(&updates, &[&temp_str, "alice", "bob", "secret"]);
    assert!(
        updates
            .iter()
            .any(|u| u.status_message.contains("Translating <path>")),
        "expected bridged C2 progress step in updates: {updates:#?}"
    );
    assert!(
        updates.iter().any(|u| u
            .status_message
            .contains("Warming graphics pipeline shaders")),
        "expected shader-prep hook progress update: {updates:#?}"
    );

    // Inspect detailed production report.
    let report = svc.last_report().expect("last_report must be populated");
    let generation = report
        .generation
        .as_ref()
        .expect("verified generation path");
    assert!(generation.is_dir());
    let cache_key = report.cache_key.expect("production cache key");
    let provenance = report.provenance.as_ref().expect("source provenance");
    assert_eq!(provenance.patch_count, 1);
    let retention = report.retention.as_ref().expect("retention report");
    assert!(retention.kept.contains(generation));
    assert!(retention.kept.contains(&old_b));
    assert!(retention.removed.contains(&old_a));
    assert!(!old_a.exists());
    assert!(old_b.exists());
    let shader = report.shader_prep.as_ref().expect("shader prep report");
    assert_eq!(shader.warmed_pipelines, 12);
    assert!(report.production_events.iter().any(|ev| matches!(
        ev,
        oot_contracts::setup_progress::ProductionSetupEvent::StageCompleted {
            stage: ProductionSetupStage::ToolchainProvision,
            ..
        }
    )));
    assert!(
        fs::read_to_string(&fx.provision_log)
            .unwrap()
            .contains("venv"),
        "provisioning must have run"
    );
    let venv_python = report
        .provision
        .as_ref()
        .expect("provision report")
        .venv_bin
        .join("python3");
    assert!(
        fs::symlink_metadata(&venv_python)
            .unwrap()
            .file_type()
            .is_symlink(),
        "venv python3 should be a symlink matching real python3 -m venv"
    );

    // Verify the published generation on disk matches the computed cache key.
    let keyed = verify_keyed_relink_game_generation(
        generation,
        cache_key,
        report.accepted_digest.expect("accepted digest"),
    )
    .unwrap();
    assert_eq!(keyed.receipt.cache_key, cache_key);

    // Drive launcher App to Ready / Continue.
    for u in &updates {
        if let Some(ev) = u.event {
            app.apply(AppEvent::Setup(ev));
        }
        app.apply(AppEvent::SetupProgress {
            attempt,
            progress_per_mille: u.progress_per_mille,
        });
    }
    let snap = app.snapshot();
    assert!(snap.generation_verified);
    assert_eq!(snap.page, LauncherPage::Continue);
    assert!(matches!(snap.setup, SetupState::Ready { .. }));
    assert_eq!(snap.setup_view.progress_per_mille, 1000);
}

#[test]
fn bad_copy_is_refused_with_bridged_reason_before_extraction_or_build() {
    let fx = ProductionFixture::new("bad-copy", true, false);
    let bad_nup = fx.root.0.join("wrong-game.nup");
    fs::write(&bad_nup, vec![b'B'; 256]).unwrap();

    let mut cfg = fx.config(false);
    cfg.nup_path = Some(bad_nup.clone());

    let mut svc = ProductionSetupService::new(cfg);
    let attempt = unverified_app().snapshot().setup_attempt;
    let mut updates = Vec::new();
    let outcome = svc
        .run_setup(
            &SetupRequest::for_nup(attempt, bad_nup, ToolchainConsent::Granted),
            &mut |u| updates.push(u),
        )
        .unwrap();

    assert!(!outcome.generation_verified);
    assert_eq!(
        outcome.events,
        vec![SetupEvent::Failed {
            attempt,
            failure: SetupFailure::CopyRejected {
                reason: CopyRefusalReason::WrongGame,
            },
        }]
    );
    assert!(!fx.extracted_dir.exists());
    assert!(!fx.output_root.exists());
    let temp_str = fx.root.0.to_string_lossy().into_owned();
    assert_no_host_paths(&updates, &[&temp_str]);

    // Truncated / corrupt NUP is refused as Damaged.
    let damaged_nup = fx.root.0.join("damaged.nup");
    fs::write(&damaged_nup, b"NUP\x01short").unwrap();
    let outcome_damaged = svc
        .run_setup(
            &SetupRequest::for_nup(attempt, damaged_nup, ToolchainConsent::Granted),
            &mut |_| {},
        )
        .unwrap();
    assert!(!outcome_damaged.generation_verified);
    assert_eq!(
        outcome_damaged.events,
        vec![SetupEvent::Failed {
            attempt,
            failure: SetupFailure::CopyRejected {
                reason: CopyRefusalReason::Damaged,
            },
        }]
    );

    // Symlinked NUP is refused as FileChanged.
    let link_nup = fx.root.0.join("link.nup");
    symlink(&fx.nup_path, &link_nup).unwrap();
    let outcome_link = svc
        .run_setup(
            &SetupRequest::for_nup(attempt, link_nup, ToolchainConsent::Granted),
            &mut |_| {},
        )
        .unwrap();
    assert!(!outcome_link.generation_verified);
    assert_eq!(
        outcome_link.events,
        vec![SetupEvent::Failed {
            attempt,
            failure: SetupFailure::CopyRejected {
                reason: CopyRefusalReason::FileChanged,
            },
        }]
    );
}

#[test]
fn missing_toolchain_fails_closed_without_granted_consent() {
    let fx = ProductionFixture::new("no-consent", false, false);
    let cfg = fx.config(true);
    let mut svc = ProductionSetupService::new(cfg);
    let attempt = unverified_app().snapshot().setup_attempt;

    for consent in [
        ToolchainConsent::Pending,
        ToolchainConsent::Declined,
        ToolchainConsent::NotRequired,
    ] {
        let mut updates = Vec::new();
        let err = svc
            .run_setup(
                &SetupRequest::for_nup(attempt, fx.nup_path.clone(), consent),
                &mut |u| updates.push(u),
            )
            .unwrap_err();
        assert_eq!(err, SetupServiceError::ToolchainConsentRequired);
        assert!(
            !fx.extracted_dir.exists(),
            "extracted_dir must not be created when ToolchainConsentRequired is returned"
        );
        assert!(
            !updates
                .iter()
                .any(|u| matches!(u.event, Some(SetupEvent::StageCompleted { .. }))),
            "no StageCompleted event may be emitted before ToolchainConsentRequired: {updates:?}"
        );
        assert!(
            !fx.provision.venv_dir.exists(),
            "venv must not be created without Granted consent"
        );
        assert!(
            !fx.provision.log_dir.exists(),
            "provision log_dir must not be created without Granted consent"
        );
        assert!(!fx.output_root.exists());
    }

    // When provisioning is NOT configured (`provision: None`), missing toolchain runs
    // extraction and then fails cleanly as ToolchainCheckFailed rather than returning
    // ToolchainConsentRequired, producing a valid replayable ProductionSetupProgress sequence.
    let mut no_prov_svc = ProductionSetupService::new(fx.config(false));
    let outcome = no_prov_svc
        .run_setup(
            &SetupRequest::for_nup(attempt, fx.nup_path.clone(), ToolchainConsent::Pending),
            &mut |_| {},
        )
        .unwrap();
    assert!(!outcome.generation_verified);
    assert!(fx.extracted_dir.exists());
    assert!(matches!(
        outcome.events.as_slice(),
        [
            SetupEvent::StageCompleted {
                stage: SetupStage::CopyVerification,
                ..
            },
            SetupEvent::Failed {
                failure: SetupFailure::BuildFailed,
                ..
            }
        ]
    ));
    let report = no_prov_svc.last_report().unwrap();
    let mut prod_progress = oot_contracts::setup_progress::ProductionSetupProgress::new();
    for ev in &report.production_events {
        assert!(
            prod_progress.apply(*ev),
            "production event {ev:?} was rejected in state {:?}",
            prod_progress.state()
        );
    }
    assert_eq!(
        prod_progress.state(),
        oot_contracts::setup_progress::ProductionSetupState::Failed {
            attempt,
            stage: ProductionSetupStage::ToolchainCheck,
            failure: oot_contracts::setup_progress::ProductionSetupFailure::ToolchainCheckFailed,
        }
    );
}

#[test]
fn ready_toolchain_runs_with_pending_consent_and_default_noop_shader_hook() {
    let fx = ProductionFixture::new("ready-noop", true, false);
    let mut svc = ProductionSetupService::new(fx.config(false));
    let attempt = unverified_app().snapshot().setup_attempt;
    let mut updates = Vec::new();
    let outcome = svc
        .run_setup(
            &SetupRequest::for_nup(attempt, fx.nup_path.clone(), ToolchainConsent::Pending),
            &mut |u| updates.push(u),
        )
        .unwrap();
    assert!(outcome.generation_verified);
    let report = svc.last_report().unwrap();
    assert!(report.provision.is_none());
    assert_eq!(report.shader_prep.as_ref().unwrap().warmed_pipelines, 0);
    assert!(updates
        .iter()
        .any(|u| u.status_message.contains("no-op hook")));
}

#[test]
fn build_failure_preserves_prior_generation_and_emits_failed_event() {
    let fx = ProductionFixture::new("build-fail", true, true);
    let prior = seed_prior_generation(&fx.output_root, &fx, "prior-good");
    let manifest_before = fs::read(prior.join("artifact.manifest")).unwrap();

    let cfg = fx.config(false);
    let mut svc = ProductionSetupService::new(cfg);
    let attempt = unverified_app().snapshot().setup_attempt;
    let mut updates = Vec::new();
    let outcome = svc
        .run_setup(
            &SetupRequest::for_nup(attempt, fx.nup_path.clone(), ToolchainConsent::NotRequired),
            &mut |u| updates.push(u),
        )
        .unwrap();

    assert!(!outcome.generation_verified);
    assert_eq!(
        outcome.events,
        vec![
            SetupEvent::StageCompleted {
                attempt,
                stage: SetupStage::CopyVerification,
            },
            SetupEvent::Failed {
                attempt,
                failure: SetupFailure::BuildFailed,
            },
        ]
    );

    // Prior verified generation must remain completely intact.
    assert!(prior.is_dir());
    assert_eq!(
        fs::read(prior.join("artifact.manifest")).unwrap(),
        manifest_before
    );
    assert!(verify_relink_game_generation(&prior).is_ok());

    let temp_str = fx.root.0.to_string_lossy().into_owned();
    assert_no_host_paths(&updates, &[&temp_str, "secret"]);

    // Also test ShaderPrepHook failure preserves ALL prior generations (never prunes),
    // clears report.generation, and removes the failed new generation directory.
    let fx_ok_build = ProductionFixture::new("shader-fail", true, false);
    let prior_a = seed_prior_generation(&fx_ok_build.output_root, &fx_ok_build, "prior-001");
    let prior_b = seed_prior_generation(&fx_ok_build.output_root, &fx_ok_build, "prior-002");
    let mut shader_fail_cfg = fx_ok_build.config(false);
    shader_fail_cfg.retention_policy = GameRetentionPolicy {
        keep_rollbacks: 0,
        max_bytes: 64 * 1024 * 1024,
    };
    let mut svc2 = ProductionSetupService::with_shader_prep_hook(
        shader_fail_cfg,
        Box::new(RecordingShaderHook::failing(ShaderPrepError::Failed(
            "shader compiler unavailable".to_owned(),
        ))),
    );
    let outcome2 = svc2
        .run_setup(
            &SetupRequest::for_nup(
                attempt,
                fx_ok_build.nup_path.clone(),
                ToolchainConsent::NotRequired,
            ),
            &mut |_| {},
        )
        .unwrap();
    assert!(!outcome2.generation_verified);
    assert!(matches!(
        outcome2.events.last(),
        Some(SetupEvent::Failed {
            failure: SetupFailure::BuildFailed,
            ..
        })
    ));
    let report2 = svc2.last_report().unwrap();
    assert!(report2.generation.is_none());
    assert!(report2.retention.is_none());
    assert!(verify_relink_game_generation(&prior_a).is_ok());
    assert!(verify_relink_game_generation(&prior_b).is_ok());
    let remaining: Vec<_> = fs::read_dir(&fx_ok_build.output_root)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(remaining.len(), 2);
}

#[test]
fn path_validation_and_cancellation_fail_cleanly_without_host_leaks() {
    let fx = ProductionFixture::new("paths-cancel", true, false);

    // Relative / '..' / symlink configured roots are rejected before work.
    let mut bad_rel = fx.config(false);
    bad_rel.output_root = PathBuf::from("relative/generations");
    let err = ProductionSetupService::new(bad_rel)
        .run_setup(
            &SetupRequest::for_nup(
                unverified_app().snapshot().setup_attempt,
                fx.nup_path.clone(),
                ToolchainConsent::NotRequired,
            ),
            &mut |_| {},
        )
        .unwrap_err();
    assert!(matches!(err, SetupServiceError::InvalidConfig(_)));
    assert!(!err.to_string().contains("relative/generations"));

    let mut bad_parent = fx.config(false);
    bad_parent.extracted_dir = fx.root.0.join("../escape");
    let err = ProductionSetupService::new(bad_parent)
        .run_setup(
            &SetupRequest::for_nup(
                unverified_app().snapshot().setup_attempt,
                fx.nup_path.clone(),
                ToolchainConsent::NotRequired,
            ),
            &mut |_| {},
        )
        .unwrap_err();
    assert!(matches!(err, SetupServiceError::InvalidConfig(_)));

    let link_root = fx.root.0.join("symlink-output");
    let real_out = fx.root.0.join("real-out");
    fs::create_dir_all(&real_out).unwrap();
    symlink(&real_out, &link_root).unwrap();
    let mut bad_sym = fx.config(false);
    bad_sym.output_root = link_root;
    let err = ProductionSetupService::new(bad_sym)
        .run_setup(
            &SetupRequest::for_nup(
                unverified_app().snapshot().setup_attempt,
                fx.nup_path.clone(),
                ToolchainConsent::NotRequired,
            ),
            &mut |_| {},
        )
        .unwrap_err();
    assert!(matches!(err, SetupServiceError::InvalidConfig(_)));

    // Pre-cancelled request emits SetupEvent::Cancelled cleanly without touching disk.
    let mut svc = ProductionSetupService::new(fx.config(false));
    let mut req = SetupRequest::for_nup(
        unverified_app().snapshot().setup_attempt,
        fx.nup_path.clone(),
        ToolchainConsent::NotRequired,
    );
    req.cancelled = true;
    let cancelled = svc.run_setup(&req, &mut |_| {}).unwrap();
    assert!(!cancelled.generation_verified);
    assert_eq!(
        cancelled.events,
        vec![SetupEvent::Cancelled {
            attempt: req.attempt,
            stage: SetupStage::CopyVerification,
        }]
    );
    assert!(!fx.extracted_dir.exists());

    // Mid-run cancellation flag during build emits Cancelled at SyntheticBuild.
    let cancel_flag = Arc::new(AtomicBool::new(false));
    let cancel_trigger = Arc::clone(&cancel_flag);
    let mut svc_mid = ProductionSetupService::new(fx.config(false));
    let svc_flag = svc_mid.cancel_flag();
    let mut updates = Vec::new();
    let mid_outcome = svc_mid
        .run_setup(
            &SetupRequest::for_nup(
                req.attempt,
                fx.nup_path.clone(),
                ToolchainConsent::NotRequired,
            ),
            &mut |u| {
                if matches!(
                    u.event,
                    Some(SetupEvent::StageCompleted {
                        stage: SetupStage::CopyVerification,
                        ..
                    })
                ) {
                    svc_flag.store(true, Ordering::Relaxed);
                    cancel_trigger.store(true, Ordering::Relaxed);
                }
                updates.push(u);
            },
        )
        .unwrap();
    assert!(cancel_flag.load(Ordering::Relaxed));
    assert!(!mid_outcome.generation_verified);
    assert!(matches!(
        mid_outcome.events.last(),
        Some(SetupEvent::Cancelled {
            stage: SetupStage::SyntheticBuild,
            ..
        })
    ));
    assert!(!fx.output_root.exists());

    // Retrying on the SAME ProductionSetupService after cancellation resets cancel_flag and succeeds.
    let mut progress = oot_contracts::setup_progress::SetupProgress::new();
    assert!(progress.apply(SetupEvent::Cancelled {
        attempt: req.attempt,
        stage: SetupStage::CopyVerification,
    }));
    let retry_attempt = progress.retry().unwrap();
    let retry_outcome = svc_mid
        .run_setup(
            &SetupRequest::for_nup(
                retry_attempt,
                fx.nup_path.clone(),
                ToolchainConsent::NotRequired,
            ),
            &mut |_| {},
        )
        .unwrap();
    assert!(retry_outcome.generation_verified);
    assert!(svc_mid.last_report().unwrap().generation.is_some());

    // PatchManifest unsafe paths & symlinked cpuinfo_path are rejected by validate_config.
    let mut bad_patch_name = fx.config(false);
    bad_patch_name.patch_manifest.patches[0].name = "../escape.patch".to_owned();
    let err = ProductionSetupService::new(bad_patch_name)
        .run_setup(
            &SetupRequest::for_nup(
                req.attempt,
                fx.nup_path.clone(),
                ToolchainConsent::NotRequired,
            ),
            &mut |_| {},
        )
        .unwrap_err();
    assert!(matches!(err, SetupServiceError::InvalidConfig(_)));

    let mut bad_before_rel = fx.config(false);
    bad_before_rel.patch_manifest.patches[0].before[0].path = "../etc/passwd".to_owned();
    let err = ProductionSetupService::new(bad_before_rel)
        .run_setup(
            &SetupRequest::for_nup(
                req.attempt,
                fx.nup_path.clone(),
                ToolchainConsent::NotRequired,
            ),
            &mut |_| {},
        )
        .unwrap_err();
    assert!(matches!(err, SetupServiceError::InvalidConfig(_)));

    let mut bad_after_abs = fx.config(false);
    bad_after_abs.patch_manifest.patches[0].after[0].path = "/abs/file.py".to_owned();
    let err = ProductionSetupService::new(bad_after_abs)
        .run_setup(
            &SetupRequest::for_nup(
                req.attempt,
                fx.nup_path.clone(),
                ToolchainConsent::NotRequired,
            ),
            &mut |_| {},
        )
        .unwrap_err();
    assert!(matches!(err, SetupServiceError::InvalidConfig(_)));

    let link_cpuinfo = fx.root.0.join("cpuinfo-link");
    symlink(&fx.toolchain.cpuinfo_path, &link_cpuinfo).unwrap();
    let mut bad_cpuinfo = fx.config(false);
    bad_cpuinfo.toolchain.cpuinfo_path = link_cpuinfo;
    let err = ProductionSetupService::new(bad_cpuinfo)
        .run_setup(
            &SetupRequest::for_nup(
                req.attempt,
                fx.nup_path.clone(),
                ToolchainConsent::NotRequired,
            ),
            &mut |_| {},
        )
        .unwrap_err();
    assert!(matches!(err, SetupServiceError::InvalidConfig(_)));
}

#[test]
fn flatpak_sandbox_preserves_in_sandbox_paths_and_mounts_venv_ro() {
    let fx = ProductionFixture::new("flatpak-sandbox", false, false);
    let flatpak_args_log = fx.root.0.join("flatpak-game-args.log");
    let mkdir_bin = host_tool("mkdir");
    let cp_bin = host_tool("cp");
    let chmod_bin = host_tool("chmod");
    let flatpak_game_script = fx.root.0.join("fake-flatpak-game");
    write_exec(
        &flatpak_game_script,
        &format!(
            "if [ \"${{1:-}}\" = \"install\" ]; then exit 0; fi\n\
             printf '%s\\n' \"$@\" > '{}'\n\
             out_dir=\"\"\n\
             while [ $# -gt 0 ]; do\n\
               case \"$1\" in\n\
                 --out) out_dir=\"$2\"; shift 2;;\n\
                 *) shift;;\n\
               esac\n\
             done\n\
             '{}' -p \"$out_dir/romfs/Pack\"\n\
             '{}' '{}' \"$out_dir/relink\"\n\
             '{}' 0755 \"$out_dir/relink\"\n\
             '{}' '{}' \"$out_dir/relink_vk.so\"\n\
             '{}' '{}' \"$out_dir/image.bin\"\n",
            flatpak_args_log.display(),
            mkdir_bin.display(),
            cp_bin.display(),
            fx.relink_bin.display(),
            chmod_bin.display(),
            cp_bin.display(),
            fx.relink_vk_so.display(),
            cp_bin.display(),
            fx.image_bin.display(),
        ),
    );

    let mut cfg = fx.config(true);
    cfg.toolchain.pkg_config_path = vec![fx.root.0.join("host-pkgconfig")];
    fs::create_dir_all(&cfg.toolchain.pkg_config_path[0]).unwrap();
    cfg.sandbox = GameSandbox::Flatpak {
        flatpak: flatpak_game_script,
        home: fx.provision.home.clone(),
        data_home: fx.provision.data_home.clone(),
        runtime_dir: fx.root.0.join("xdg-runtime"),
        sdk_ref: oot_build_probe::DEFAULT_SDK_REF.to_owned(),
    };
    fs::create_dir_all(fx.root.0.join("xdg-runtime")).unwrap();

    let mut svc = ProductionSetupService::new(cfg);
    let attempt = unverified_app().snapshot().setup_attempt;
    let outcome = svc
        .run_setup(
            &SetupRequest::for_nup(attempt, fx.nup_path.clone(), ToolchainConsent::Granted),
            &mut |_| {},
        )
        .unwrap();
    assert!(outcome.generation_verified);

    let args_text = fs::read_to_string(&flatpak_args_log).unwrap();
    assert!(
        args_text.contains("--env=PATH=/usr/lib/sdk/llvm22/bin:/usr/bin\n"),
        "Flatpak PATH must preserve DEFAULT_SDK_PATH, got:\n{args_text}"
    );
    assert!(
        !args_text.contains("host-pkgconfig"),
        "Flatpak must not receive host pkg_config_path, got:\n{args_text}"
    );
    assert!(
        args_text.contains(&format!(
            "--filesystem={}:ro\n",
            fx.provision.venv_dir.display()
        )),
        "Flatpak must mount provisioned venv read-only, got:\n{args_text}"
    );
}

#[test]
fn runtime_shader_prep_hook_executes_relink_with_prepare_shaders_and_sanitizes_progress() {
    let dir = TempDir::new("shader-hook-ok");
    let gen_dir = dir.0.join("generation-01");
    fs::create_dir_all(gen_dir.join("romfs")).unwrap();

    let args_log = dir.0.join("args.log");
    let env_log = dir.0.join("env.log");
    let relink = gen_dir.join("relink");
    write_exec(
        &relink,
        &format!(
            "printf '%s\\n' \"$@\" > '{}'\n\
             printf '%s:%s\\n' \"${{RELINK_NO_UPDATE_CHECK-unset}}\" \"${{HOS_ENV_FILE-unset}}\" > '{}'\n\
             printf '%s\\n' 'progress 0.25 Warming shader 1 of 4'\n\
             printf '%s\\n' 'Leaked /home/private/shader.bin'\n\
             printf '%s\\n' 'progress 1.0 Warmed 4 of 4'\n\
             exit 0\n",
            args_log.display(),
            env_log.display(),
        ),
    );
    let vk_bytes = b"fake-vk-so";
    let img_bytes = b"fake-image";
    fs::write(gen_dir.join("relink_vk.so"), vk_bytes).unwrap();
    fs::write(gen_dir.join("image.bin"), img_bytes).unwrap();
    let relink_bytes = fs::read(&relink).unwrap();
    let manifest = format!(
        "format_version=1\nartifact_id=oot-build.relink-game-linux.v1\n\
         relink_size={}\nrelink_sha256={}\n\
         relink_vk_size={}\nrelink_vk_sha256={}\n\
         image_size={}\nimage_sha256={}\n",
        relink_bytes.len(),
        sha_hex(&relink_bytes),
        vk_bytes.len(),
        sha_hex(vk_bytes),
        img_bytes.len(),
        sha_hex(img_bytes),
    );
    fs::write(gen_dir.join("artifact.manifest"), manifest).unwrap();

    let mut hook = RuntimeShaderPrepHook::new().with_timeout(Duration::from_secs(5));
    let ctx = ShaderPrepContext {
        attempt: unverified_app().snapshot().setup_attempt,
        generation_dir: gen_dir.clone(),
    };
    let mut progress_updates: Vec<(u16, String)> = Vec::new();
    let report = hook
        .prepare_shaders(
            &ctx,
            &mut |pm, msg| progress_updates.push((pm, msg.to_owned())),
            &mut || false,
        )
        .unwrap();

    assert!(report.warmed_pipelines >= 1);
    assert!(!progress_updates.is_empty());
    for (_, msg) in &progress_updates {
        assert!(!msg.contains('/'), "progress leaked path: {msg}");
        assert!(!msg.contains("private"), "progress leaked path: {msg}");
    }
    assert!(progress_updates
        .iter()
        .any(|(pm, m)| *pm == 250 && m == "Warming shader 1 of 4"));
    assert!(progress_updates
        .iter()
        .any(|(_, m)| m == "Leaked <path>" || m == "<redacted>"));

    let args_text = fs::read_to_string(&args_log).unwrap();
    let lines: Vec<_> = args_text.lines().collect();
    assert_eq!(lines[0], "image.bin");
    assert_eq!(lines[1], "--romfs");
    assert_eq!(PathBuf::from(lines[2]), gen_dir.join("romfs"));
    assert_eq!(lines[3], "--user");
    assert_eq!(PathBuf::from(lines[4]), gen_dir.join("cache"));
    assert_eq!(lines[5], "--prepare-shaders");

    assert_eq!(fs::read_to_string(&env_log).unwrap().trim(), "1:unset");
    // No relink_options.ini or relink_env.txt written inside generation_dir; only tolerated `cache` dir created.
    assert!(!gen_dir.join("relink_options.ini").exists());
    assert!(!gen_dir.join("relink_env.txt").exists());
    assert!(gen_dir.join("cache").is_dir());
}

#[test]
fn runtime_shader_prep_hook_handles_failure_cancellation_and_timeout() {
    let dir = TempDir::new("shader-hook-fail");
    let gen_dir = dir.0.join("generation-01");
    fs::create_dir_all(gen_dir.join("romfs")).unwrap();
    let relink = gen_dir.join("relink");
    let ctx = ShaderPrepContext {
        attempt: unverified_app().snapshot().setup_attempt,
        generation_dir: gen_dir.clone(),
    };

    // 1. Non-zero exit -> ShaderPrepError::Failed without host path leaks.
    write_exec(
        &relink,
        "printf 'fatal error at /secret/dir\\n' >&2\nexit 7\n",
    );
    let mut hook = RuntimeShaderPrepHook::new().with_timeout(Duration::from_secs(5));
    let err = hook
        .prepare_shaders(&ctx, &mut |_, _| {}, &mut || false)
        .unwrap_err();
    match err {
        ShaderPrepError::Failed(msg) => {
            assert!(!msg.contains("/secret"), "leaked host path: {msg}");
        }
        other => panic!("expected Failed, got {other:?}"),
    }

    // 2. Mid-run cancellation kills sleeping child and returns Cancelled quickly.
    let sleep_bin = host_tool("sleep");
    write_exec(&relink, &format!("exec '{}' 30\n", sleep_bin.display()));
    let start = std::time::Instant::now();
    let mut checks = 0usize;
    let err = hook
        .prepare_shaders(&ctx, &mut |_, _| {}, &mut || {
            checks += 1;
            checks >= 3
        })
        .unwrap_err();
    assert_eq!(err, ShaderPrepError::Cancelled);
    assert!(start.elapsed() < Duration::from_secs(5));

    // 3. Timeout kills sleeping child and returns Failed.
    let mut short_hook = RuntimeShaderPrepHook::new().with_timeout(Duration::from_millis(80));
    let start = std::time::Instant::now();
    let err = short_hook
        .prepare_shaders(&ctx, &mut |_, _| {}, &mut || false)
        .unwrap_err();
    assert!(matches!(err, ShaderPrepError::Failed(_)));
    assert!(start.elapsed() < Duration::from_secs(5));

    // 4. Symlinked relink binary is refused.
    let real_other = dir.0.join("real-other");
    write_exec(&real_other, "exit 0\n");
    fs::remove_file(&relink).unwrap();
    symlink(&real_other, &relink).unwrap();
    let err = hook
        .prepare_shaders(&ctx, &mut |_, _| {}, &mut || false)
        .unwrap_err();
    assert!(matches!(err, ShaderPrepError::Failed(_)));
}

#[test]
fn headless_driver_invokes_production_setup_service_with_selected_nup() {
    let fx = ProductionFixture::new("headless-prod", true, false);
    let data = fx.root.0.join("data");
    let state = fx.root.0.join("state");
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&state).unwrap();

    let cfg = oot_launcher::headless::HeadlessConfig {
        auto_setup: true,
        production_setup: true,
        setup_nup: Some(fx.nup_path.clone()),
        grant_toolchain_consent: true,
        data_home: Some(data),
        state_home: Some(state),
        ..oot_launcher::headless::HeadlessConfig::default()
    };
    let outcome =
        oot_launcher::headless::run_headless_with_production_setup(&cfg, &[], fx.config(false))
            .unwrap();
    assert!(outcome.snapshot.generation_verified);
    assert_eq!(outcome.snapshot.page, LauncherPage::Continue);
    assert!(fx.output_root.is_dir());
}

#[test]
fn runtime_shader_prep_hook_drains_over_4096_lines_to_eof_without_epipe() {
    let dir = TempDir::new("shader-hook-chatty");
    let gen_dir = dir.0.join("generation-01");
    fs::create_dir_all(gen_dir.join("romfs")).unwrap();
    let relink = gen_dir.join("relink");

    // Emit 5200 stdout lines and 5200 stderr lines, failing immediately if any write hits EPIPE/SIGPIPE.
    write_exec(
        &relink,
        r#"i=0
while [ "$i" -lt 5200 ]; do
    printf 'progress 0.5 Step %d
' "$i" || exit 41
    printf 'stderr chatter line %d
' "$i" >&2 || exit 42
    i=$((i + 1))
done
exit 0
"#,
    );

    let mut hook = RuntimeShaderPrepHook::new().with_timeout(Duration::from_secs(15));
    let ctx = ShaderPrepContext {
        attempt: unverified_app().snapshot().setup_attempt,
        generation_dir: gen_dir,
    };
    let report = hook
        .prepare_shaders(&ctx, &mut |_, _| {}, &mut || false)
        .expect("chatty --prepare-shaders child must drain cleanly to EOF without EPIPE");
    assert_eq!(report.warmed_pipelines, 4096);
}

#[test]
fn runtime_shader_prep_hook_kills_forked_descendants_holding_pipes_on_leader_exit() {
    let dir = TempDir::new("shader-hook-descendant");
    let gen_dir = dir.0.join("generation-01");
    fs::create_dir_all(gen_dir.join("romfs")).unwrap();
    let relink = gen_dir.join("relink");
    let pid_file = dir.0.join("descendant.pid");
    let sleep_bin = host_tool("sleep");

    // Fork a background child inheriting stdout/stderr and exit the leader immediately.
    let script = format!(
        "'{}' 30 &\nprintf '%s\\n' \"$!\" > '{}'\nprintf 'progress 0.50 Warming\\n'\nexit 0\n",
        sleep_bin.display(),
        pid_file.display()
    );
    write_exec(&relink, &script);

    let mut hook = RuntimeShaderPrepHook::new().with_timeout(Duration::from_secs(10));
    let ctx = ShaderPrepContext {
        attempt: unverified_app().snapshot().setup_attempt,
        generation_dir: gen_dir,
    };
    let start = std::time::Instant::now();
    let report = hook
        .prepare_shaders(&ctx, &mut |_, _| {}, &mut || false)
        .expect("leader exit must kill forked group members and unblock pipe readers");
    assert!(
        start.elapsed() < Duration::from_secs(4),
        "join_readers blocked on descendant pipe: {:?}",
        start.elapsed()
    );
    assert_eq!(report.warmed_pipelines, 1);

    let desc_pid: u32 = fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    // Poll briefly for kernel reaping/removal from `/proc/<pid>`.
    let mut gone = false;
    for _ in 0..40 {
        let status_path = PathBuf::from(format!("/proc/{desc_pid}/status"));
        match fs::read_to_string(&status_path) {
            Err(_) => {
                gone = true;
                break;
            }
            Ok(txt) if txt.contains("State:\tZ") => {
                gone = true;
                break;
            }
            Ok(_) => std::thread::sleep(Duration::from_millis(25)),
        }
    }
    assert!(
        gone,
        "forked descendant PID {desc_pid} survived shader prep teardown"
    );
}

#[test]
fn offline_bare_git_prepare_cpm_headers_provisions_empty_rx_cpm_and_enforces_consent_and_sha_pins()
{
    use oot_build_probe::prepare_cpm::{
        CpmProvisionSpec, PREPARE_CPM_HEADERS_LOG_NAME, SPIRV_HEADERS_PIN, VULKAN_HEADERS_PIN,
        VULKAN_MEMORY_ALLOCATOR_PIN,
    };
    use oot_launcher::headless::{build_production_setup_service, parse_args};

    fn create_bare_cpm_repo(remotes: &Path, slug: &str, marker: &str, omit_marker: bool) -> String {
        let src = remotes.join("src").join(slug);
        fs::create_dir_all(&src).unwrap();
        git(&src, &["init", "-q"]);
        if omit_marker {
            fs::write(src.join("README.txt"), "incomplete header tree\n").unwrap();
        } else {
            fs::create_dir_all(src.join(Path::new(marker).parent().unwrap())).unwrap();
            fs::write(src.join(marker), format!("/* authored {slug} */\n")).unwrap();
        }
        git(&src, &["add", "-A"]);
        git(&src, &["commit", "-q", "-m", "pinned header fixture"]);
        let sha = git(&src, &["rev-parse", "HEAD"]);
        let bare = remotes.join("bare").join(slug);
        fs::create_dir_all(bare.parent().unwrap()).unwrap();
        git(
            remotes,
            &[
                "clone",
                "-q",
                "--bare",
                src.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );
        sha
    }

    for bad_url in [
        "ssh://github.com/org",
        "https://github.com/../escape",
        "file://relative/path",
        "https://github.com/bad\nline",
        "-bad",
    ] {
        assert!(
            parse_args(["--cpm-base-url", bad_url].into_iter().map(str::to_owned)).is_err(),
            "expected CLI rejection for {bad_url:?}"
        );
    }

    let fx = ProductionFixture::new("offline-cpm-provision", true, false);
    let remotes = fx.root.0.join("cpm-remotes");
    let vk_sha = create_bare_cpm_repo(
        &remotes,
        "KhronosGroup/Vulkan-Headers",
        "include/vulkan/vulkan.h",
        false,
    );
    let sp_sha = create_bare_cpm_repo(
        &remotes,
        "KhronosGroup/SPIRV-Headers",
        "include/spirv/unified1/spirv.h",
        false,
    );
    let vma_sha = create_bare_cpm_repo(
        &remotes,
        "GPUOpen-LibrariesAndSDKs/VulkanMemoryAllocator",
        "include/vk_mem_alloc.h",
        false,
    );
    let base_url = format!("file://{}", remotes.join("bare").display());

    let empty_cpm = fx.root.0.join("empty-rx-cpm");
    assert!(!empty_cpm.exists());

    let manifest_file = fx.root.0.join("patches.manifest");
    fs::write(
        &manifest_file,
        format!(
            "format oot-relink-patches.v1\npin {}\npatch {} {}\nbefore {} {}\nafter {} {}\n",
            fx.patch_manifest.pin,
            fx.patch_manifest.patches[0].name,
            fx.patch_manifest.patches[0].sha256,
            fx.patch_manifest.patches[0].before[0].path,
            fx.patch_manifest.patches[0].before[0].sha256,
            fx.patch_manifest.patches[0].after[0].path,
            fx.patch_manifest.patches[0].after[0].sha256,
        ),
    )
    .unwrap();
    let parsed_cli = parse_args(
        [
            "--production-setup",
            "--grant-toolchain-consent",
            "--provision-toolchains",
            "--cpm-base-url",
            &base_url,
            "--setup-nup",
            fx.nup_path.to_str().unwrap(),
            "--extracted-dir",
            fx.extracted_dir.to_str().unwrap(),
            "--git-dir",
            fx.git_dir.to_str().unwrap(),
            "--patch-dir",
            fx.patch_dir.to_str().unwrap(),
            "--patch-manifest",
            manifest_file.to_str().unwrap(),
            "--source-staging-root",
            fx.source_staging_root.to_str().unwrap(),
            "--output-root",
            fx.output_root.to_str().unwrap(),
            "--rx-cpm",
            empty_cpm.to_str().unwrap(),
            "--toolchain-work-dir",
            fx.toolchain.work_dir.to_str().unwrap(),
            "--tool-search-dir",
            fx.toolchain.search_dirs[0].to_str().unwrap(),
            "--cpuinfo-path",
            fx.toolchain.cpuinfo_path.to_str().unwrap(),
            "--data-home",
            fx.root.0.join("cli-data").to_str().unwrap(),
            "--state-home",
            fx.root.0.join("cli-state").to_str().unwrap(),
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .unwrap();
    assert!(parsed_cli.provision_toolchains);
    assert_eq!(parsed_cli.cpm_base_url.as_deref(), Some(base_url.as_str()));
    let _cli_svc = build_production_setup_service(&parsed_cli, None)
        .expect("CLI --provision-toolchains builds ProductionSetupService cleanly");

    let mut cfg = fx.config(true);
    cfg.toolchain.rx_cpm = empty_cpm.clone();
    let prov = cfg
        .provision
        .take()
        .unwrap()
        .with_cpm(CpmProvisionSpec::new(empty_cpm.clone()).with_base_url(base_url.clone()))
        .with_cpm_pins(vec![
            VULKAN_HEADERS_PIN.with_sha(vk_sha.clone()),
            SPIRV_HEADERS_PIN.with_sha(sp_sha.clone()),
            VULKAN_MEMORY_ALLOCATOR_PIN.with_sha(vma_sha.clone()),
        ]);
    let prov_log_dir = prov.log_dir.clone();
    cfg.provision = Some(prov);

    // 1. Non-consenting run returns `ToolchainConsentRequired` and writes nothing to `empty_cpm`.
    let mut unconsented_svc = ProductionSetupService::new(cfg.clone());
    let attempt0 = oot_contracts::setup_progress::SetupProgress::new().attempt();
    let err = unconsented_svc
        .run_setup(
            &SetupRequest::for_nup(attempt0, fx.nup_path.clone(), ToolchainConsent::Pending),
            &mut |_| {},
        )
        .expect_err("missing RX_CPM without consent must require consent");
    assert!(matches!(err, SetupServiceError::ToolchainConsentRequired));
    assert!(
        !empty_cpm.exists(),
        "non-consenting run must leave RX_CPM untouched"
    );

    // 2. Wrong 40-hex commit SHA fails and leaves `empty_cpm` untouched.
    let mut bad_sha_cfg = cfg.clone();
    let bad_sha = if let Some(rest) = vk_sha.strip_prefix('0') {
        format!("1{rest}")
    } else {
        format!("0{}", &vk_sha[1..])
    };
    bad_sha_cfg.provision = Some(bad_sha_cfg.provision.unwrap().with_cpm_pins(vec![
        VULKAN_HEADERS_PIN.with_sha(bad_sha),
        SPIRV_HEADERS_PIN.with_sha(sp_sha.clone()),
        VULKAN_MEMORY_ALLOCATOR_PIN.with_sha(vma_sha.clone()),
    ]));
    let mut bad_sha_svc = ProductionSetupService::new(bad_sha_cfg);
    let attempt1 = oot_contracts::setup_progress::SetupProgress::new().attempt();
    let bad_sha_report = bad_sha_svc
        .run_production_setup(
            &SetupRequest::for_nup(attempt1, fx.nup_path.clone(), ToolchainConsent::Granted),
            &mut |_| {},
        )
        .unwrap();
    assert!(!bad_sha_report.outcome.generation_verified);
    assert!(
        !empty_cpm.join("vulkanheaders/v1.4.345").exists(),
        "wrong commit SHA must leave RX_CPM unstaged"
    );

    // 3. Incomplete header tree fails marker verification and leaves package unstaged.
    let inc_remotes = fx.root.0.join("cpm-incomplete");
    let inc_vk_sha = create_bare_cpm_repo(
        &inc_remotes,
        "KhronosGroup/Vulkan-Headers",
        "include/vulkan/vulkan.h",
        true,
    );
    let inc_cpm = fx.root.0.join("inc-rx-cpm");
    let mut inc_cfg = cfg.clone();
    inc_cfg.toolchain.rx_cpm = inc_cpm.clone();
    inc_cfg.provision = Some(
        inc_cfg
            .provision
            .unwrap()
            .with_cpm(
                CpmProvisionSpec::new(inc_cpm.clone())
                    .with_base_url(format!("file://{}", inc_remotes.join("bare").display())),
            )
            .with_cpm_pins(vec![
                VULKAN_HEADERS_PIN.with_sha(inc_vk_sha),
                SPIRV_HEADERS_PIN.with_sha(sp_sha),
                VULKAN_MEMORY_ALLOCATOR_PIN.with_sha(vma_sha),
            ]),
    );
    let mut inc_svc = ProductionSetupService::new(inc_cfg);
    let attempt2 = oot_contracts::setup_progress::SetupProgress::new().attempt();
    let inc_report = inc_svc
        .run_production_setup(
            &SetupRequest::for_nup(attempt2, fx.nup_path.clone(), ToolchainConsent::Granted),
            &mut |_| {},
        )
        .unwrap();
    assert!(!inc_report.outcome.generation_verified);
    assert!(
        !inc_cpm.join("vulkanheaders/v1.4.345").exists(),
        "incomplete header tree must leave RX_CPM unstaged"
    );

    // 4. Consenting run with matching 40-hex commit SHAs provisions `empty_cpm`, logs to `05-prepare-cpm-headers.log`, and verifies the generation.
    let mut svc = ProductionSetupService::new(cfg);
    let mut seen_updates = Vec::new();
    let attempt3 = oot_contracts::setup_progress::SetupProgress::new().attempt();
    let report = svc
        .run_production_setup(
            &SetupRequest::for_nup(attempt3, fx.nup_path.clone(), ToolchainConsent::Granted),
            &mut |u| {
                seen_updates.push((u.progress_per_mille, u.status_message));
            },
        )
        .unwrap();
    assert!(report.outcome.generation_verified);
    assert!(seen_updates
        .iter()
        .any(|(pm, msg)| *pm == 338 && msg == "Preparing pinned Vulkan and SPIR-V headers..."));
    assert!(prov_log_dir.join(PREPARE_CPM_HEADERS_LOG_NAME).is_file());
    assert!(empty_cpm
        .join("vulkanheaders/v1.4.345/include/vulkan/vulkan.h")
        .is_file());
    assert!(empty_cpm
        .join("spirv-headers/vulkan-sdk-1.4.341.0/include/spirv/unified1/spirv.h")
        .is_file());
    assert!(empty_cpm
        .join("vulkanmemoryallocator/v3.3.0/include/vk_mem_alloc.h")
        .is_file());
}

#[test]
fn completed_production_setup_populates_last_generation_and_runs_continue_without_runtime_flag() {
    use oot_launcher::headless::{run_headless_with_production_setup, HeadlessConfig};

    let fx = ProductionFixture::new("post-setup-active-runtime", true, false);
    let true_bytes = fs::read(host_tool("true")).unwrap();
    write_exec_bytes(&fx.relink_bin, &true_bytes);

    let cfg = fx.config(false);
    let data = fx.root.0.join("active-rt-data");
    let state = fx.root.0.join("active-rt-state");
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&state).unwrap();
    let headless_cfg = HeadlessConfig {
        headless: true,
        auto_setup: true,
        production_setup: true,
        setup_nup: Some(fx.nup_path.clone()),
        grant_toolchain_consent: true,
        trigger_continue: true,
        runtime: None,
        data_home: Some(data),
        state_home: Some(state),
        ..HeadlessConfig::default()
    };
    let outcome = run_headless_with_production_setup(&headless_cfg, &[], cfg).unwrap();
    assert!(outcome.snapshot.generation_verified);
    assert_eq!(outcome.snapshot.page, LauncherPage::Continue);
    let sess = outcome
        .session_summary
        .expect("Continue launched <generation>/relink without --runtime flag");
    assert_eq!(sess.exit, "Clean");
    assert!(sess.error.is_none(), "unexpected error: {:?}", sess.error);
}
