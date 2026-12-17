#![forbid(unsafe_code)]
//! Integration tests for Android ARM64 (`aarch64-linux-android24+`) toolchain preflight,
//! ELF64 `EM_AARCH64` `ET_DYN` verification, keyed game build orchestration, and C11 retention.
//!
//! Note: These tests use authored fixtures and fake toolchains to verify host-side contracts
//! (`R28`, `M10`, `R11`, `C10`/`C11`, `#198`). Physical SM-X840 `:compiler` APK proof and
//! on-device Vulkan/Adreno hardware acceptance remain gated on `M15`, `M18`, and `#198`.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use oot_build_probe::android_relink_game::{
    build_android_relink_game_with_progress, evict_android_relink_game_generation,
    lookup_verified_android_relink_game_generation, minimal_elf_aarch64_so_bytes,
    prune_android_relink_game_generations, validate_android_elf_aarch64_so,
    verify_android_relink_game_generation, verify_keyed_android_relink_game_generation,
    AndroidGameBuildSpec, AndroidGameGenerationLock, AndroidGameRetentionPolicy,
    AndroidGameRetentionRequest, ANDROID_GAME_SO_NAME, ANDROID_IMAGE_BIN_NAME,
};
use oot_build_probe::android_toolchain::{
    parse_android_aarch64_api_level, probe_android_toolchain, AndroidCppDependency, AndroidTool,
    AndroidToolchainProblem, AndroidToolchainSpec,
};
use oot_build_probe::{BuildError, CompilerIdentity, TargetTriple, VerifyError};
use oot_contracts::UpscalerCapability;
use oot_copy::extract::extract_nup;
use oot_copy::nup::{accept_nup_stable, FileSource};

static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        #[cfg(unix)]
        let base = fs::canonicalize(std::env::temp_dir()).expect("canonicalize temp dir");
        #[cfg(not(unix))]
        let base = std::env::temp_dir();
        let path = base.join(format!(
            "oot-android-{prefix}-{}-{stamp}-{seq}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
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

fn populate_fake_rx_cpm(rx_cpm: &Path) {
    let files = [
        rx_cpm.join("vulkan-headers/include/vulkan/vulkan.h"),
        rx_cpm.join("spirv-headers/include/spirv/unified1/spirv.h"),
        rx_cpm.join("vma/include/vk_mem_alloc.h"),
    ];
    for f in files {
        fs::create_dir_all(f.parent().unwrap()).expect("create header dir");
        fs::write(f, "// synthetic header\n").expect("write header");
    }
}

fn populate_fake_android_bin(
    bin_dir: &Path,
    target_triple: &str,
    free_kb: u64,
    emit_bad_elf: bool,
) {
    fs::create_dir_all(bin_dir).expect("create fake bin");
    let unix_clang = format!(
        "if [ \"$1\" = \"-dumpmachine\" ]; then echo '{target_triple}'; exit 0; fi\necho 'Android clang version 18.1.8'\necho 'Target: {target_triple}'"
    );
    let win_clang = format!(
        "if \"%~1\"==\"-dumpmachine\" goto dm\r\necho Android clang version 18.1.8\r\necho Target: {target_triple}\r\nexit /b 0\r\n:dm\r\necho {target_triple}\r\nexit /b 0"
    );
    write_executable(bin_dir, "clang", &unix_clang, &win_clang);
    write_executable(bin_dir, "clang++", &unix_clang, &win_clang);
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
        &format!(
            "printf 'Filesystem 1024-blocks Used Available Capacity Mounted on\\n/dev/block/dm-0 100000000 10000000 {free_kb} 10%% /\\n'"
        ),
        &format!(
            "echo Filesystem 1024-blocks Used Available Capacity Mounted on\r\necho /dev/block/dm-0 100000000 10000000 {free_kb} 10%% /"
        ),
    );

    // Fake python3: handles --version, -c import check, and nx2/build.py invocation.
    let elf_hex: String = if emit_bad_elf {
        // x86_64 ET_DYN ELF header (64 bytes)
        let mut bad = minimal_elf_aarch64_so_bytes();
        bad[18..20].copy_from_slice(&62u16.to_le_bytes());
        bad.iter().map(|b| format!("{b:02x}")).collect()
    } else {
        minimal_elf_aarch64_so_bytes()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    };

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
echo "RELINK_PROGRESS done"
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
         echo RELINK_PROGRESS done\r\n\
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

fn write_authored_nup(path: &Path) {
    use oot_copy::nup::crc32_ieee;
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

    fn put32(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn put64(bytes: &mut [u8], at: usize, value: u64) {
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }
    fn raw_zstd_frame(payload: &[u8]) -> Vec<u8> {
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
    let mut table_inner = b"RESTBL".to_vec();
    table_inner.extend_from_slice(&1u32.to_le_bytes());
    table_inner.extend_from_slice(&64u32.to_le_bytes());
    table_inner.extend_from_slice(&1u32.to_le_bytes());
    table_inner.extend_from_slice(&1u32.to_le_bytes());
    table_inner.extend_from_slice(&crc32_ieee(b"authored/crc.bin").to_le_bytes());
    table_inner.extend_from_slice(&4096u32.to_le_bytes());
    let mut slot = vec![0u8; 64];
    slot[..REQUIRED.len()].copy_from_slice(REQUIRED.as_bytes());
    table_inner.extend_from_slice(&slot);
    table_inner.extend_from_slice(&128u32.to_le_bytes());
    let table_bytes = raw_zstd_frame(&table_inner);

    let dirs: [(&[u8], &[u32]); 7] = [
        (b"root", &[1, 2]),
        (b"exefs", &[7, 8, 9]),
        (b"romfs", &[3, 5]),
        (b"System", &[4]),
        (b"Resource", &[10]),
        (b"Pack", &[6]),
        (b"sub", &[11]),
    ];
    let files: [(&[u8], Vec<u8>); 5] = [
        (b"main", nso(BUILD, 0x11)),
        (b"main.npdm", npdm()),
        (b"sdk", nso([1, 2, 3, 4], 7)),
        (TABLE, table_bytes),
        (b"data.bin", b"authored-data-android".to_vec()),
    ];
    let mut names = Vec::new();
    let mut dir_names = Vec::new();
    for (name, _) in &dirs {
        dir_names.push((names.len(), name.len()));
        names.extend_from_slice(name);
    }
    let mut file_names = Vec::new();
    for (name, _) in &files {
        file_names.push((names.len(), name.len()));
        names.extend_from_slice(name);
    }
    let children: Vec<u32> = dirs.iter().flat_map(|(_, c)| c.iter().copied()).collect();
    let dirs_at = TOC_HEADER + TITLE;
    let files_at = dirs_at + dirs.len() * DIR;
    let children_at = files_at + files.len() * FILE;
    let names_at = children_at + children.len() * 4;
    let toc_size = names_at + names.len();
    let blob = (HEADER + toc_size).next_multiple_of(16);
    let mut bytes = vec![0; blob];
    let mut extents = Vec::new();
    for (_, data) in &files {
        let at = bytes.len().next_multiple_of(16);
        bytes.resize(at, 0);
        extents.push((at as u64, data.len() as u64));
        bytes.extend_from_slice(data);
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
    for (i, (_, kids)) in dirs.iter().enumerate() {
        let off = toc + dirs_at + i * DIR;
        let (no, nl) = dir_names[i];
        put32(&mut bytes, off, no as u32);
        put32(&mut bytes, off + 4, nl as u32);
        put32(&mut bytes, off + 8, first);
        put32(&mut bytes, off + 12, kids.len() as u32);
        first += kids.len() as u32;
    }
    for (i, &c) in children.iter().enumerate() {
        put32(&mut bytes, toc + children_at + i * 4, c);
    }
    bytes[toc + names_at..toc + names_at + names.len()].copy_from_slice(&names);
    for (i, (_, data)) in files.iter().enumerate() {
        let off = toc + files_at + i * FILE;
        let (no, nl) = file_names[i];
        let (offset, size) = extents[i];
        let digest: [u8; 32] = Sha256::digest(data).into();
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
    fs::write(path, bytes).expect("write authored nup");
}

#[test]
fn parse_android_api_level_validates_aarch64_and_floor() {
    assert_eq!(
        parse_android_aarch64_api_level("aarch64-linux-android24"),
        Some(24)
    );
    assert_eq!(
        parse_android_aarch64_api_level("aarch64-linux-android34"),
        Some(34)
    );
    assert_eq!(
        parse_android_aarch64_api_level("aarch64-linux-android23"),
        Some(23)
    );
    assert_eq!(
        parse_android_aarch64_api_level("aarch64-linux-android"),
        None
    );
    assert_eq!(
        parse_android_aarch64_api_level("x86_64-linux-android34"),
        None
    );
}

#[test]
fn validate_android_elf_aarch64_so_accepts_valid_and_rejects_bad_headers() {
    let dir = TempDir::new("elf-check");
    let valid_path = dir.path().join(ANDROID_GAME_SO_NAME);
    let valid = minimal_elf_aarch64_so_bytes();
    fs::write(&valid_path, &valid).expect("write valid elf");
    validate_android_elf_aarch64_so(&valid_path).expect("valid aarch64 ET_DYN must pass");

    // Reject x86_64 machine
    let mut x86_elf = valid.clone();
    x86_elf[18..20].copy_from_slice(&62u16.to_le_bytes());
    let x86_path = dir.path().join("x86.so");
    fs::write(&x86_path, &x86_elf).expect("write x86 elf");
    assert!(matches!(
        validate_android_elf_aarch64_so(&x86_path),
        Err(VerifyError::InvalidAndroidElf(_))
    ));

    // Reject ET_EXEC (2) instead of ET_DYN (3)
    let mut exec_elf = valid.clone();
    exec_elf[16..18].copy_from_slice(&2u16.to_le_bytes());
    let exec_path = dir.path().join("exec.so");
    fs::write(&exec_path, &exec_elf).expect("write exec elf");
    assert!(matches!(
        validate_android_elf_aarch64_so(&exec_path),
        Err(VerifyError::InvalidAndroidElf(_))
    ));

    // Reject big-endian ELF
    let mut be_elf = valid.clone();
    be_elf[5] = 2;
    let be_path = dir.path().join("be.so");
    fs::write(&be_path, &be_elf).expect("write be elf");
    assert!(matches!(
        validate_android_elf_aarch64_so(&be_path),
        Err(VerifyError::InvalidAndroidElf(_))
    ));

    // Reject ELF32
    let mut elf32 = valid.clone();
    elf32[4] = 1;
    let elf32_path = dir.path().join("elf32.so");
    fs::write(&elf32_path, &elf32).expect("write elf32");
    assert!(matches!(
        validate_android_elf_aarch64_so(&elf32_path),
        Err(VerifyError::InvalidAndroidElf(_))
    ));

    // Reject truncated
    let trunc_path = dir.path().join("trunc.so");
    fs::write(&trunc_path, &valid[..16]).expect("write trunc");
    assert!(matches!(
        validate_android_elf_aarch64_so(&trunc_path),
        Err(VerifyError::InvalidAndroidElf(_))
    ));

    // Reject symlink on unix
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        let link_path = dir.path().join("link.so");
        symlink(&valid_path, &link_path).expect("symlink");
        assert!(matches!(
            validate_android_elf_aarch64_so(&link_path),
            Err(VerifyError::InvalidAndroidElf(_))
        ));
    }
}

#[test]
fn probe_android_toolchain_succeeds_with_isolated_compiler_sandbox() {
    let dir = TempDir::new("probe-ok");
    let sandbox_root = dir.path().join("compiler-sandbox");
    let bin_dir = sandbox_root.join("bin");
    let rx_cpm = dir.path().join("rx-cpm");
    let work_dir = dir.path().join("work");
    let sysroot = sandbox_root.join("sysroot");
    fs::create_dir_all(&work_dir).expect("work dir");
    fs::create_dir_all(sysroot.join("usr/include")).expect("sysroot");

    populate_fake_android_bin(&bin_dir, "aarch64-linux-android28", 90_000_000, false);
    populate_fake_rx_cpm(&rx_cpm);

    let spec = AndroidToolchainSpec::new(sandbox_root.clone(), vec![bin_dir], rx_cpm, work_dir)
        .with_android_ndk_sysroot(sysroot);

    let report = probe_android_toolchain(&spec).expect("valid android toolchain must pass");
    assert_eq!(report.api_level, 28);
    assert_eq!(report.target.as_str(), "aarch64-linux-android28");
    assert!(report.free_bytes >= spec.required_free_bytes);
}

#[test]
fn probe_android_toolchain_rejects_bad_sandbox_api_floor_and_missing_cpm() {
    let dir = TempDir::new("probe-fail");
    let sandbox_root = dir.path().join("compiler-sandbox");
    let bin_dir = sandbox_root.join("bin");
    let rx_cpm = dir.path().join("rx-cpm-empty");
    let work_dir = dir.path().join("work");
    fs::create_dir_all(&rx_cpm).expect("empty rx_cpm");
    fs::create_dir_all(&work_dir).expect("work dir");

    // API 21 (< 24) and low disk (1024 KiB)
    populate_fake_android_bin(&bin_dir, "aarch64-linux-android21", 1024, false);

    let spec = AndroidToolchainSpec::new(sandbox_root.clone(), vec![bin_dir], rx_cpm, work_dir);

    let err = probe_android_toolchain(&spec).expect_err("must fail preflight");
    let problems = err.problems();
    assert!(problems.iter().any(|p| matches!(
        p,
        AndroidToolchainProblem::ApiLevelTooLow {
            found: 21,
            minimum: 24
        }
    )));
    assert!(problems.iter().any(|p| matches!(
        p,
        AndroidToolchainProblem::CppDependencyMissing(AndroidCppDependency::VulkanHeaders)
    )));
    assert!(problems
        .iter()
        .any(|p| matches!(p, AndroidToolchainProblem::DiskTooSmall { .. })));
    // M10: error display must never leak host paths.
    let rendered = err.to_string();
    assert!(
        !rendered.contains(dir.path().to_str().unwrap_or("")),
        "M10 violation: host path leaked in {rendered}"
    );

    // Non-existent compiler sandbox root (#198)
    let missing_sandbox = dir.path().join("does-not-exist-sandbox");
    let bad_spec = AndroidToolchainSpec::new(
        missing_sandbox,
        vec![dir.path().join("missing-bin")],
        dir.path().join("rx-cpm-empty"),
        dir.path().join("work"),
    );
    let err2 = probe_android_toolchain(&bad_spec).expect_err("missing sandbox must fail");
    assert!(err2
        .problems()
        .iter()
        .any(|p| matches!(p, AndroidToolchainProblem::CompilerSandboxInvalid)));
    assert!(err2
        .problems()
        .iter()
        .any(|p| matches!(p, AndroidToolchainProblem::ToolMissing(AndroidTool::Clang))));
}

#[test]
fn build_android_relink_game_verify_lookup_and_retention() {
    let dir = TempDir::new("build-ok");
    let sandbox_root = dir.path().join("compiler-sandbox");
    let bin_dir = sandbox_root.join("bin");
    let rx_cpm = dir.path().join("rx-cpm");
    let relink_src = dir.path().join("relink-src");
    let extracted_dir = dir.path().join("extracted");
    let output_root = dir.path().join("builds");
    let nup_path = dir.path().join("game.nup");

    fs::create_dir_all(relink_src.join("nx2")).expect("nx2 dir");
    fs::write(relink_src.join("nx2/build.py"), "# fake build script\n").expect("build.py");
    fs::write(relink_src.join("nx2/make_game.py"), "# fake make_game\n").expect("make_game.py");
    fs::create_dir_all(&output_root).expect("output root");

    populate_fake_android_bin(&bin_dir, "aarch64-linux-android28", 90_000_000, false);
    populate_fake_rx_cpm(&rx_cpm);
    write_authored_nup(&nup_path);

    let mut source = FileSource::open(&nup_path).expect("open nup");
    let accepted = accept_nup_stable(&mut source, &[]).expect("accept nup");
    let cancel = std::sync::atomic::AtomicBool::new(false);
    extract_nup(&accepted, &mut source, &extracted_dir, &mut |_| {}, &cancel).expect("extract nup");

    #[cfg(windows)]
    let python_exe = bin_dir.join("python3.cmd");
    #[cfg(not(windows))]
    let python_exe = bin_dir.join("python3");

    let spec = AndroidGameBuildSpec::new(
        sandbox_root,
        relink_src,
        extracted_dir,
        rx_cpm,
        python_exe,
        vec![bin_dir],
        "a".repeat(64),
        CompilerIdentity::new("clang-android-18.1.8").unwrap(),
        TargetTriple::new("aarch64-linux-android28").unwrap(),
    )
    .with_upscaling(Some(UpscalerCapability::FsrVulkan));

    let expected_key = spec.cache_key(&accepted).expect("cache key");
    let mut progress_lines = Vec::new();
    let report = build_android_relink_game_with_progress(
        &spec,
        &accepted,
        &output_root,
        &mut |line| progress_lines.push(line.to_owned()),
        || false,
    )
    .expect("android game build must succeed");

    assert!(!progress_lines.is_empty(), "expected C2 progress lines");
    assert_eq!(report.cache_key, expected_key);
    assert!(report.generation.join(ANDROID_GAME_SO_NAME).is_file());
    assert!(report.generation.join(ANDROID_IMAGE_BIN_NAME).is_file());

    // Verify both unkeyed and keyed generation + cache lookup.
    verify_android_relink_game_generation(&report.generation)
        .expect("unkeyed verification must pass");
    verify_keyed_android_relink_game_generation(
        &report.generation,
        expected_key,
        accepted.accepted_digest(),
    )
    .expect("keyed verification must pass");

    let hit = lookup_verified_android_relink_game_generation(
        &output_root,
        expected_key,
        accepted.accepted_digest(),
    )
    .expect("lookup must not error")
    .expect("lookup must find published generation");
    assert_eq!(hit, report.generation);

    // Reject unsupported MetalFx upscaling on Android.
    let bad_upscaler = spec
        .clone()
        .with_upscaling(Some(UpscalerCapability::MetalFxSpatial));
    assert!(matches!(
        build_android_relink_game_with_progress(
            &bad_upscaler,
            &accepted,
            &output_root,
            &mut |_| {},
            || false,
        ),
        Err(BuildError::Io(_))
    ));

    // C11 lock + retention + eviction.
    let lock = AndroidGameGenerationLock::acquire(&report.generation).expect("lock generation");
    let prune = prune_android_relink_game_generations(&AndroidGameRetentionRequest {
        output_root: &output_root,
        active: Some(&report.generation),
        rollback_order: &[],
        in_use: &[],
        policy: &AndroidGameRetentionPolicy::default(),
    })
    .expect("prune must succeed");
    assert!(prune.removed.is_empty());
    drop(lock);

    evict_android_relink_game_generation(&output_root, &report.generation, None)
        .expect("evict must remove generation");
    assert!(!report.generation.exists());
}

#[test]
fn build_android_relink_game_rejects_wrong_arch_elf_from_worker() {
    let dir = TempDir::new("build-bad-elf");
    let sandbox_root = dir.path().join("compiler-sandbox");
    let bin_dir = sandbox_root.join("bin");
    let rx_cpm = dir.path().join("rx-cpm");
    let relink_src = dir.path().join("relink-src");
    let extracted_dir = dir.path().join("extracted");
    let output_root = dir.path().join("builds");
    let nup_path = dir.path().join("game.nup");

    fs::create_dir_all(relink_src.join("nx2")).expect("nx2 dir");
    fs::write(relink_src.join("nx2/build.py"), "# fake build script\n").expect("build.py");
    fs::write(relink_src.join("nx2/make_game.py"), "# fake make_game\n").expect("make_game.py");
    fs::create_dir_all(&output_root).expect("output root");

    // Emit x86_64 ELF instead of aarch64
    populate_fake_android_bin(&bin_dir, "aarch64-linux-android28", 90_000_000, true);
    populate_fake_rx_cpm(&rx_cpm);
    write_authored_nup(&nup_path);

    let mut source = FileSource::open(&nup_path).expect("open nup");
    let accepted = accept_nup_stable(&mut source, &[]).expect("accept nup");
    let cancel = std::sync::atomic::AtomicBool::new(false);
    extract_nup(&accepted, &mut source, &extracted_dir, &mut |_| {}, &cancel).expect("extract nup");

    #[cfg(windows)]
    let python_exe = bin_dir.join("python3.cmd");
    #[cfg(not(windows))]
    let python_exe = bin_dir.join("python3");

    let mut spec = AndroidGameBuildSpec::new(
        sandbox_root,
        relink_src,
        extracted_dir,
        rx_cpm,
        python_exe,
        vec![bin_dir],
        "b".repeat(64),
        CompilerIdentity::new("clang-android-18.1.8").unwrap(),
        TargetTriple::new("aarch64-linux-android28").unwrap(),
    );
    spec.deadline = Duration::from_secs(60);

    let err = build_android_relink_game_with_progress(
        &spec,
        &accepted,
        &output_root,
        &mut |_| {},
        || false,
    )
    .expect_err("x86_64 ELF output must be rejected");
    assert!(matches!(
        err,
        BuildError::GameVerification(VerifyError::InvalidAndroidElf(_))
    ));
}
