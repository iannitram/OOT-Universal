// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Android ARM64 (`aarch64-linux-android24+`) ELF64 shared-library verification, game build
//! orchestration (`librelink_game.so`, `image.bin`), C10 keyed receipts, and C11 generation retention.
//!
//! - **ELF64 `aarch64` `ET_DYN` Verifier**: [`validate_android_elf_aarch64_so`] parses the
//!   64-byte little-endian ELF64 header (`\x7fELF`, `EI_CLASS=2`, `EI_DATA=1`, `EI_VERSION=1`,
//!   `e_type=ET_DYN (3)`, `e_machine=EM_AARCH64 (183)`, `e_version=1`), rejecting `x86_64`,
//!   `ET_EXEC`, big-endian, ELF32, truncated, symlinked, or oversize files with strictly
//!   host-path-free errors (`VerifyError::InvalidAndroidElf`, `M10`).
//! - **Game Build & C10 (`#198`)**: [`build_android_relink_game`] /
//!   [`build_android_relink_game_with_progress`] validate the isolated app-local `:compiler`
//!   sandbox root (`#198`), re-verify the extracted copy via [`verify_extracted_copy_cancellable`],
//!   run the build worker in a cleared environment (`RX_TARGET=android`, `RELINK_VK_PREBUILT_OFF=1`,
//!   `RELINK_NO_UPDATE_CHECK=1`, `LD_PRELOAD` and `RELINK_NGX_SDK` scrubbed), forward C2
//!   `relink_progress` lines live, validate `librelink_game.so` ELF64 `aarch64` output, and seal
//!   `artifact.manifest` + `artifact.key` (`oot-build.relink-game-android.v1`).
//! - **C11 Retention**: [`AndroidGameGenerationLock`], [`prune_android_relink_game_generations`],
//!   and [`evict_android_relink_game_generation`] protect active/in-use generations and refuse
//!   symlinks.
//!
//! ## Physical Hardware Gate (`M15`, `M18`, `#198`)
//! Cross-platform fake-toolchain and authored ELF64 fixture tests validate orchestration,
//! ELF64 gating, C10 receipts, and C11 retention on Linux/macOS/Windows, but do **not** prove
//! physical Android `:compiler` APK compilation (`#198`) or physical device Vulkan/Adreno
//! runtime presentation (`M15`, `M18`).

pub use super::cache_key::UpscalingBuildOption;
use super::worker::{run_worker, LineObserver, WorkerSpec, WorkerStream};
use super::{
    check_cancelled, check_existing_ancestors_not_symlink, create_staging_dir, decode_hex_32,
    encode_hex, hash_limited, is_active_staging, metadata_is_symlink_or_reparse,
    normalize_absolute_no_parent, open_regular_file, strip_windows_verbatim_prefix, BuildError,
    CacheKeyError, CacheLookupError, CompilerIdentity, CpuBaseline, ProductionCacheKey,
    ProductionCacheKeyInputs, TargetTriple, VerifyError, KEY_RECEIPT_NAME, MANIFEST_NAME,
    MAX_CACHE_LOOKUP_CANDIDATES, MAX_CACHE_LOOKUP_ENTRIES, PROJECT_RELINK_PIN_SHA,
};
use oot_copy::extract::{verify_extracted_copy_cancellable, ExtractError};
use oot_copy::nup::AcceptedCopy;
use sha2::{Digest, Sha256};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::{Duration, UNIX_EPOCH};

/// Artifact identifier recorded in `artifact.manifest` and `artifact.key` for Android game generations.
pub const ANDROID_RELINK_GAME_ARTIFACT_ID: &str = "oot-build.relink-game-android.v1";

/// Pinned ProjectReLink version label stamped into Android builds (`v0.7.9.2`).
pub const ANDROID_RELINK_VERSION: &str = "v0.7.9.2";

/// Default Android ARM64 CPU baseline token recorded in the Android production cache key.
pub const ANDROID_DEFAULT_CPU_BASELINE: &str = "armv8-a";

/// Primary Android ARM64 ELF64 `ET_DYN` game shared-library filename.
pub const ANDROID_GAME_SO_NAME: &str = "librelink_game.so";

/// Recompiled game image payload name.
pub const ANDROID_IMAGE_BIN_NAME: &str = "image.bin";

/// Optional allowlisted sidecar files emitted into an Android game generation directory.
pub const ANDROID_OPTIONAL_SIDECAR_FILES: [&str; 6] = [
    "librelink_vk.so",
    "language.txt",
    "relink_version.txt",
    "relink_pipelines.bin",
    "relink_pipeline_states_shipped.bin",
    "relink_computes_shipped.bin",
];

/// Post-launch runtime-only mutable files tolerated during Android generation verification.
pub const ANDROID_RUNTIME_ONLY_FILES: [&str; 6] = [
    "relink_options.ini",
    "relink_env.txt",
    "relink_env.txt.txt",
    "relink_programs.idx",
    "relink_pipelines_warm.txt.stuck",
    "relink_exefs_mods_told.txt",
];

/// Returns `true` when `name` is an allowlisted post-launch Android runtime file or a `.tmp`
/// sibling of an allowlisted runtime or optional sidecar file.
pub fn is_tolerated_android_runtime_file(name: &str) -> bool {
    if ANDROID_RUNTIME_ONLY_FILES.contains(&name) {
        return true;
    }
    if let Some(stem) = name.strip_suffix(".tmp") {
        return ANDROID_RUNTIME_ONLY_FILES.contains(&stem)
            || ANDROID_OPTIONAL_SIDECAR_FILES.contains(&stem);
    }
    false
}

/// Default number of last-good rollback generations retained alongside `active`.
pub const ANDROID_DEFAULT_KEEP_ROLLBACKS: usize = 2;

/// Default maximum total disk bytes retained under the Android game generation root (16 GiB).
pub const ANDROID_DEFAULT_MAX_GAME_ROOT_BYTES: u64 = 16 * 1024 * 1024 * 1024;

const TOLERATED_DIRS: [&str; 8] = [
    "romfs",
    "cache",
    ".relink_exefs",
    "mods",
    "wheel",
    "prompts",
    "teleport_pictures",
    "save_thumbnails",
];
const SCRATCH_NAME: &str = "scratch";
const LOG_NAME: &str = "worker.log";
const MAX_JOBS: u32 = 64;
const MAX_LOG_BYTES: u64 = 64 * 1024;

const MAX_GAME_MANIFEST_BYTES: usize = 8192;
const MAX_GAME_KEY_RECEIPT_BYTES: usize = 512;
const MAX_ANDROID_SO_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_SIDECAR_BYTES: u64 = 2 * 1024 * 1024 * 1024;

const MAX_TOLERATED_ENTRIES: usize = 500_000;
const MAX_TOLERATED_DEPTH: usize = 64;
const MAX_RETENTION_SCAN_ENTRIES: usize = 1024;

// ELF64 little-endian ARM64 shared-object header constants.
const ELF64_EHDR_SIZE: u64 = 64;
const ELF64_PHDR_MIN_SIZE: u16 = 56;
const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
const ELFCLASS64: u8 = 2;
const ELFDATA2LSB: u8 = 1;
const EV_CURRENT: u8 = 1;
const ET_DYN: u16 = 3;
const EM_AARCH64: u16 = 183;
const PT_LOAD: u32 = 1;
const ANDROID_MIN_PT_LOAD_ALIGN: u64 = 16_384;
const MAX_ELF_PHNUM: u16 = 256;

// ---------------------------------------------------------------------------
// ELF64 `aarch64` `ET_DYN` verifier and minimal authored fixture builder
// ---------------------------------------------------------------------------

/// Validates that `path` is a regular, non-symlink/non-reparse 64-bit little-endian ELF
/// (`\x7fELF`, `EI_CLASS=2`, `EI_DATA=1`, `e_type=ET_DYN (3)`, `e_machine=EM_AARCH64 (183)`),
/// and when `PT_LOAD` program headers are present (`e_phnum > 0`), enforces Android 15+ / API 35+
/// 16 KiB segment alignment (`SA7`).
///
/// Rejects `x86_64`, `ET_EXEC`, big-endian, ELF32, truncated, non-ELF, symlink, oversize,
/// or 4 KiB-aligned `PT_LOAD` files with strictly host-path-free errors (`M10`).
pub fn validate_android_elf_aarch64_so(path: &Path) -> Result<(), VerifyError> {
    let sym = fs::symlink_metadata(path)?;
    if sym.file_type().is_symlink() {
        return Err(VerifyError::InvalidAndroidElf(
            "Android shared library must not be a symlink".to_owned(),
        ));
    }
    let mut file = open_regular_file(path)?;
    let file_size = file.metadata()?.len();
    if file_size < ELF64_EHDR_SIZE {
        return Err(VerifyError::InvalidAndroidElf(
            "file is smaller than 64-byte ELF64 header".to_owned(),
        ));
    }
    if file_size > MAX_ANDROID_SO_BYTES {
        return Err(VerifyError::InvalidAndroidElf(
            "Android shared library exceeds size limit".to_owned(),
        ));
    }

    let mut hdr = [0_u8; 64];
    file.read_exact(&mut hdr)?;
    if hdr[0..4] != ELF_MAGIC {
        return Err(VerifyError::InvalidAndroidElf(
            "ELF magic (\\x7fELF) is missing".to_owned(),
        ));
    }
    if hdr[4] != ELFCLASS64 {
        return Err(VerifyError::InvalidAndroidElf(format!(
            "expected ELFCLASS64 (2), found {}",
            hdr[4]
        )));
    }
    if hdr[5] != ELFDATA2LSB {
        return Err(VerifyError::InvalidAndroidElf(format!(
            "expected little-endian ELFDATA2LSB (1), found {}",
            hdr[5]
        )));
    }
    if hdr[6] != EV_CURRENT {
        return Err(VerifyError::InvalidAndroidElf(format!(
            "expected ELF ident version EV_CURRENT (1), found {}",
            hdr[6]
        )));
    }

    let e_type = u16::from_le_bytes([hdr[16], hdr[17]]);
    if e_type != ET_DYN {
        return Err(VerifyError::InvalidAndroidElf(format!(
            "expected ELF shared object ET_DYN (3), found {e_type}"
        )));
    }

    let e_machine = u16::from_le_bytes([hdr[18], hdr[19]]);
    if e_machine != EM_AARCH64 {
        return Err(VerifyError::InvalidAndroidElf(format!(
            "expected EM_AARCH64 (183), found {e_machine}"
        )));
    }

    let e_version = u32::from_le_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
    if e_version != u32::from(EV_CURRENT) {
        return Err(VerifyError::InvalidAndroidElf(format!(
            "expected ELF header version EV_CURRENT (1), found {e_version}"
        )));
    }

    // SA7: Android 15+ / API 35+ 16 KiB PT_LOAD page-alignment check when program headers exist.
    let e_phoff = u64::from_le_bytes([
        hdr[32], hdr[33], hdr[34], hdr[35], hdr[36], hdr[37], hdr[38], hdr[39],
    ]);
    let e_phentsize = u16::from_le_bytes([hdr[54], hdr[55]]);
    let e_phnum = u16::from_le_bytes([hdr[56], hdr[57]]);
    if e_phnum > 0 {
        if e_phnum > MAX_ELF_PHNUM {
            return Err(VerifyError::InvalidAndroidElf(
                "ELF program header count exceeds safety bound".to_owned(),
            ));
        }
        if e_phentsize < ELF64_PHDR_MIN_SIZE {
            return Err(VerifyError::InvalidAndroidElf(format!(
                "expected ELF64 e_phentsize >= {ELF64_PHDR_MIN_SIZE}, found {e_phentsize}"
            )));
        }
        let table_bytes = u64::from(e_phnum)
            .checked_mul(u64::from(e_phentsize))
            .ok_or_else(|| {
                VerifyError::InvalidAndroidElf("ELF program header table size overflow".to_owned())
            })?;
        let table_end = e_phoff.checked_add(table_bytes).ok_or_else(|| {\n            VerifyError::InvalidAndroidElf("ELF program header offset overflow".to_owned())\n        })?;
        if table_end > file_size {
            return Err(VerifyError::InvalidAndroidElf(
                "ELF program header table extends past EOF".to_owned(),
            ));
        }
        use std::io::{Seek, SeekFrom};
        let mut phdr = vec![0_u8; usize::from(e_phentsize)];
        for idx in 0..u64::from(e_phnum) {
            let offset = idx
                .checked_mul(u64::from(e_phentsize))
                .and_then(|rel| e_phoff.checked_add(rel))
                .ok_or_else(|| {
                    VerifyError::InvalidAndroidElf("ELF program header offset overflow".to_owned())
                })?;
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut phdr)?;
            let p_type = u32::from_le_bytes([phdr[0], phdr[1], phdr[2], phdr[3]]);
            if p_type != PT_LOAD {
                continue;
            }
            let p_offset = u64::from_le_bytes([
                phdr[8], phdr[9], phdr[10], phdr[11], phdr[12], phdr[13], phdr[14], phdr[15],
            ]);
            let p_vaddr = u64::from_le_bytes([
                phdr[16], phdr[17], phdr[18], phdr[19], phdr[20], phdr[21], phdr[22], phdr[23],
            ]);
            let p_align = u64::from_le_bytes([
                phdr[48], phdr[49], phdr[50], phdr[51], phdr[52], phdr[53], phdr[54], phdr[55],
            ]);
            if p_align < ANDROID_MIN_PT_LOAD_ALIGN || !p_align.is_power_of_two() {
                return Err(VerifyError::InvalidAndroidElf(format!(
                    "SA7: PT_LOAD segment {idx} p_align ({p_align}) must be a power of two >= {ANDROID_MIN_PT_LOAD_ALIGN}"
                )));
            }
            if (p_offset % p_align) != (p_vaddr % p_align) {
                return Err(VerifyError::InvalidAndroidElf(format!(
                    "SA7: PT_LOAD segment {idx} violates (p_offset % p_align) == (p_vaddr % p_align)"
                )));
            }
        }
    }

    Ok(())
}

/// Constructs an authored, game-free minimal 80-byte 64-bit little-endian `aarch64` `ET_DYN`
/// ELF shared object for clean-room unit and integration tests.
pub fn minimal_elf_aarch64_so_bytes() -> Vec<u8> {
    let mut bytes = vec![0_u8; 80];
    bytes[0..4].copy_from_slice(&ELF_MAGIC);
    bytes[4] = ELFCLASS64;
    bytes[5] = ELFDATA2LSB;
    bytes[6] = EV_CURRENT;
    bytes[16..18].copy_from_slice(&ET_DYN.to_le_bytes());
    bytes[18..20].copy_from_slice(&EM_AARCH64.to_le_bytes());
    bytes[20..24].copy_from_slice(&u32::from(EV_CURRENT).to_le_bytes());
    // Minimal body (`aarch64` `ret` = `0xD65F03C0` little-endian).
    bytes[64..68].copy_from_slice(&0xD65F_03C0_u32.to_le_bytes());
    bytes
}

// ---------------------------------------------------------------------------
// Path normalization & worker environment helpers
// ---------------------------------------------------------------------------

fn invalid(message: &'static str) -> BuildError {
    io::Error::new(io::ErrorKind::InvalidInput, message).into()
}

fn canonicalize_clean(path: &Path) -> io::Result<PathBuf> {
    path.canonicalize()
        .map(|p| strip_windows_verbatim_prefix(&p))
}

fn has_control_bytes(path: &Path) -> bool {
    path.as_os_str()
        .as_encoded_bytes()
        .iter()
        .any(|b| matches!(b, 0 | b'\r' | b'\n'))
}

fn require_dir(path: &Path, what: &'static str) -> Result<PathBuf, BuildError> {
    let normalized = normalize_absolute_no_parent(path, what)?;
    check_existing_ancestors_not_symlink(&normalized, what)?;
    let meta = fs::symlink_metadata(&normalized)?;
    if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
        return Err(invalid(what));
    }
    let canonical = canonicalize_clean(&normalized)?;
    if !canonical.is_dir() {
        return Err(invalid(what));
    }
    Ok(canonical)
}

fn require_regular_script(
    source: &Path,
    dir: &str,
    file: &str,
    what: &'static str,
) -> Result<(), BuildError> {
    let sub = source.join(dir);
    let sub_meta = fs::symlink_metadata(&sub).map_err(|_| invalid(what))?;
    if metadata_is_symlink_or_reparse(&sub_meta) || !sub_meta.file_type().is_dir() {
        return Err(invalid(what));
    }
    let script = sub.join(file);
    let script_meta = fs::symlink_metadata(&script).map_err(|_| invalid(what))?;
    if metadata_is_symlink_or_reparse(&script_meta) || !script_meta.file_type().is_file() {
        return Err(invalid(what));
    }
    Ok(())
}

fn prepare_output_root(output_root: &Path) -> Result<PathBuf, BuildError> {
    let normalized = normalize_absolute_no_parent(
        output_root,
        "output root must be an absolute path without '..'",
    )?;
    check_existing_ancestors_not_symlink(
        &normalized,
        "output root and its ancestors must not be symlinks or reparse points",
    )?;
    fs::create_dir_all(&normalized)?;
    let meta = fs::symlink_metadata(&normalized)?;
    if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
        return Err(invalid("output root must be a real directory"));
    }
    Ok(canonicalize_clean(&normalized)?)
}

fn validate_driver_and_tool_paths(
    python: &Path,
    tool_path: &[PathBuf],
    android_ndk_sysroot: Option<&Path>,
) -> Result<PathBuf, BuildError> {
    let python = normalize_absolute_no_parent(
        python,
        "python must be an absolute path without '..' or control characters",
    )?;
    if let Some(parent) = python.parent().filter(|p| !p.as_os_str().is_empty()) {
        check_existing_ancestors_not_symlink(
            parent,
            "python parent path must not traverse symlinks or reparse points",
        )?;
    }
    if let Ok(meta) = fs::symlink_metadata(&python) {
        if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_file() {
            return Err(invalid("python must be a regular non-symlink executable"));
        }
    }
    if tool_path.is_empty() {
        return Err(invalid("tool_path must not be empty"));
    }
    for dir in tool_path {
        let normalized = normalize_absolute_no_parent(
            dir,
            "tool_path entries must be absolute paths without '..'",
        )?;
        check_existing_ancestors_not_symlink(
            &normalized,
            "tool_path entries must not traverse symlinks or reparse points",
        )?;
    }
    std::env::join_paths(tool_path)
        .map_err(|_| invalid("tool_path contains an unjoinable PATH entry"))?;
    if let Some(sysroot) = android_ndk_sysroot {
        require_dir(
            sysroot,
            "android_ndk_sysroot must be an absolute non-symlink directory",
        )?;
    }
    Ok(python)
}

fn build_android_worker_env(
    compiler_sandbox_root: &Path,
    tool_path: &[PathBuf],
    cpm: &Path,
    scratch: &Path,
    android_ndk_sysroot: Option<&Path>,
    upscaling: Option<oot_contracts::UpscalerCapability>,
) -> Result<Vec<(OsString, OsString)>, BuildError> {
    let mut cleaned_tools = Vec::with_capacity(tool_path.len());
    for dir in tool_path {
        let norm = normalize_absolute_no_parent(
            dir,
            "tool_path entries must be absolute paths without '..'",
        )?;
        cleaned_tools.push(strip_windows_verbatim_prefix(&norm));
    }
    let joined_path = std::env::join_paths(&cleaned_tools)
        .map_err(|_| invalid("tool_path contains an unjoinable PATH entry"))?;

    let scratch_clean = strip_windows_verbatim_prefix(scratch);
    let temp_dir = scratch_clean.join("temp");
    let home_dir = scratch_clean.join("home");
    let cpm_clean = strip_windows_verbatim_prefix(cpm);
    let sandbox_clean = strip_windows_verbatim_prefix(compiler_sandbox_root);

    let mut env: Vec<(OsString, OsString)> = vec![
        ("PATH".into(), joined_path),
        ("LC_ALL".into(), "C".into()),
        ("RX_TARGET".into(), "android".into()),
        ("RX_RELEASE".into(), "1".into()),
        ("RELINK_VK_PREBUILT_OFF".into(), "1".into()),
        ("RELINK_NO_UPDATE_CHECK".into(), "1".into()),
        ("RX_CPM".into(), cpm_clean.into_os_string()),
        ("RELINK_VERSION".into(), ANDROID_RELINK_VERSION.into()),
        (
            "OOT_ANDROID_COMPILER_SANDBOX".into(),
            sandbox_clean.into_os_string(),
        ),
        ("PYTHONDONTWRITEBYTECODE".into(), "1".into()),
        ("TMPDIR".into(), temp_dir.into_os_string()),
        ("HOME".into(), home_dir.into_os_string()),
    ];

    if let Some(sysroot) = android_ndk_sysroot {
        env.push((
            "ANDROID_NDK_SYSROOT".into(),
            strip_windows_verbatim_prefix(sysroot).into_os_string(),
        ));
    }

    match upscaling {
        None => {}
        Some(oot_contracts::UpscalerCapability::FsrVulkan) => {
            env.push(("OOT_FSR_VULKAN_BUILD".into(), "1".into()));
        }
        Some(
            oot_contracts::UpscalerCapability::MetalFxSpatial
            | oot_contracts::UpscalerCapability::MetalFxTemporal,
        ) => {
            return Err(invalid(
                "Android Vulkan build does not support MetalFX upscaling",
            ));
        }
    }

    #[cfg(windows)]
    {
        if let Some(sysroot) =
            std::env::var_os("SystemRoot").or_else(|| std::env::var_os("SYSTEMROOT"))
        {
            if !sysroot
                .as_encoded_bytes()
                .iter()
                .any(|b| matches!(b, 0 | b'\r' | b'\n'))
            {
                env.push(("SystemRoot".into(), sysroot.clone()));
                env.push(("SYSTEMROOT".into(), sysroot));
            }
        }
        if let Some(comspec) = std::env::var_os("COMSPEC").or_else(|| std::env::var_os("ComSpec")) {
            if !comspec
                .as_encoded_bytes()
                .iter()
                .any(|b| matches!(b, 0 | b'\r' | b'\n'))
            {
                env.push(("COMSPEC".into(), comspec));
            }
        }
    }

    debug_assert!(!env.iter().any(|(k, _)| {
        let s = k.to_string_lossy();
        s == "RELINK_NGX_SDK" || s == "LD_PRELOAD"
    }));
    Ok(env)
}

// ---------------------------------------------------------------------------
// Android game build specification, report, and orchestration
// ---------------------------------------------------------------------------

/// Verified size and SHA-256 record for one emitted file in an Android game generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidGameFileRecord {
    /// Exact byte size of the file.
    pub size: u64,
    /// Lowercase 64-character SHA-256 hex digest.
    pub sha256: String,
}

/// Verified metadata record of a published Android game generation (`artifact.manifest`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidGameArtifactRecord {
    /// Manifest schema version (`1`).
    pub format_version: u32,
    /// Artifact identifier (`oot-build.relink-game-android.v1`).
    pub artifact_id: String,
    /// Verified `librelink_game.so` ELF64 `aarch64` `ET_DYN` shared library record.
    pub relink_so: AndroidGameFileRecord,
    /// Verified `image.bin` payload record.
    pub image: AndroidGameFileRecord,
    /// Sorted list of verified allowlisted sidecar files.
    pub sidecars: Vec<(String, AndroidGameFileRecord)>,
}

/// Strictly parsed `artifact.key` receipt binding an Android game generation to `cache_key`,
/// `accepted_digest`, and `manifest_sha256` (`C10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidGameKeyReceipt {
    /// Receipt format version (`1`).
    pub format_version: u32,
    /// Artifact identifier (`oot-build.relink-game-android.v1`).
    pub artifact_id: String,
    /// Deterministic C10 [`ProductionCacheKey`].
    pub cache_key: ProductionCacheKey,
    /// Canonical SHA-256 digest of the verified `AcceptedCopy`.
    pub accepted_digest: [u8; 32],
    /// SHA-256 digest of `artifact.manifest`.
    pub manifest_sha256: [u8; 32],
}

/// Combined verified artifact record and C10 key receipt for an Android game generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidGameKeyedRecord {
    /// Verified artifact manifest record.
    pub artifact: AndroidGameArtifactRecord,
    /// Verified C10 key receipt.
    pub receipt: AndroidGameKeyReceipt,
}

/// Result returned by [`build_android_relink_game`] and [`build_android_relink_game_with_progress`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidGameBuildReport {
    /// Published immutable `generation-*` directory path.
    pub generation: PathBuf,
    /// Deterministic C10 [`ProductionCacheKey`] bound into `artifact.key`.
    pub cache_key: ProductionCacheKey,
    /// Verified [`AndroidGameArtifactRecord`] sealed in `artifact.manifest`.
    pub artifact: AndroidGameArtifactRecord,
}

/// Build specification for an Android ARM64 (`aarch64-linux-android24+`) game generation.
#[derive(Debug, Clone)]
pub struct AndroidGameBuildSpec {
    /// Isolated app-local `:compiler` sandbox root (`#198`, validated as non-symlink dir).
    pub compiler_sandbox_root: PathBuf,
    /// Staged, patched ProjectReLink source tree (absolute, read-only).
    pub source: PathBuf,
    /// Verified extracted copy directory containing `exefs/`, `romfs/`, `extract.manifest`.
    pub extracted: PathBuf,
    /// Prepared SHA-pinned `RX_CPM` directory (absolute).
    pub cpm: PathBuf,
    /// Optional explicit Android NDK sysroot (`ANDROID_NDK_SYSROOT`).
    pub android_ndk_sysroot: Option<PathBuf>,
    /// Absolute path to the Python 3 build driver executable.
    pub python: PathBuf,
    /// Explicit tool directories placed on `PATH` (including `clang`, `cmake`, `ninja`).
    pub tool_path: Vec<PathBuf>,
    /// Parallel compile jobs (`1..=64`).
    pub jobs: u32,
    /// Maximum wall-clock duration permitted for the build.
    pub deadline: Duration,
    /// Pinned ProjectReLink commit SHA-1 (40 lowercase hex chars).
    pub relink_pin: String,
    /// SHA-256 digest of the ordered patch series (64 lowercase hex chars).
    pub patch_series_digest: String,
    /// Host-path-free compiler identity from `clang --version`.
    pub compiler: CompilerIdentity,
    /// Validated Android ARM64 `aarch64-linux-android<api>` target triple.
    pub target: TargetTriple,
    /// CPU baseline token (defaults to `armv8-a`).
    pub cpu_baseline: CpuBaseline,
    /// Host-path-free build option tokens folded into `ProductionCacheKey`.
    pub build_options: Vec<String>,
    /// Optional U13 Vulkan upscaler build hook (`FsrVulkan` on Android).
    pub upscaling: Option<oot_contracts::UpscalerCapability>,
}

impl AndroidGameBuildSpec {
    /// Creates an Android game build specification with safe defaults (2 jobs, 1-hour deadline,
    /// `armv8-a` CPU baseline, and `R28`/`R11` build option tokens).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        compiler_sandbox_root: PathBuf,
        source: PathBuf,
        extracted: PathBuf,
        cpm: PathBuf,
        python: PathBuf,
        tool_path: Vec<PathBuf>,
        patch_series_digest: String,
        compiler: CompilerIdentity,
        target: TargetTriple,
    ) -> Self {
        Self {
            compiler_sandbox_root,
            source,
            extracted,
            cpm,
            android_ndk_sysroot: None,
            python,
            tool_path,
            jobs: 2,
            deadline: Duration::from_secs(3600),
            relink_pin: PROJECT_RELINK_PIN_SHA.to_owned(),
            patch_series_digest,
            compiler,
            target,
            cpu_baseline: CpuBaseline::new(ANDROID_DEFAULT_CPU_BASELINE)
                .expect("ANDROID_DEFAULT_CPU_BASELINE must be valid"),
            build_options: vec![
                "RX_TARGET=android".to_owned(),
                "RX_RELEASE=1".to_owned(),
                "RELINK_VK_PREBUILT_OFF=1".to_owned(),
                format!("RELINK_VERSION={ANDROID_RELINK_VERSION}"),
            ],
            upscaling: None,
        }
    }

    /// Sets an explicit Android NDK sysroot directory (`ANDROID_NDK_SYSROOT`).
    pub fn with_android_ndk_sysroot(mut self, sysroot: PathBuf) -> Self {
        self.android_ndk_sysroot = Some(sysroot);
        self
    }

    /// Enables or disables an optional U13 Vulkan FSR upscaler build hook.
    pub fn with_upscaling(mut self, upscaling: Option<oot_contracts::UpscalerCapability>) -> Self {
        self.upscaling = upscaling;
        self
    }

    /// Computes the deterministic C10 [`ProductionCacheKey`] for this spec and `accepted`,
    /// folding `UpscalingBuildOption` without leaking host paths.
    pub fn cache_key(&self, accepted: &AcceptedCopy) -> Result<ProductionCacheKey, CacheKeyError> {
        let option_refs: Vec<&str> = self.build_options.iter().map(String::as_str).collect();
        ProductionCacheKey::compute_with_upscaling(
            &ProductionCacheKeyInputs {
                accepted_copy_digest: accepted.accepted_digest(),
                relink_pin: &self.relink_pin,
                patch_series_digest: &self.patch_series_digest,
                compiler: &self.compiler,
                target: &self.target,
                cpu_baseline: &self.cpu_baseline,
                build_options: &option_refs,
            },
            self.upscaling,
        )
    }
}

/// Builds, verifies, and atomically publishes a keyed Android ARM64 game generation under `output_root`.
pub fn build_android_relink_game<C>(
    spec: &AndroidGameBuildSpec,
    accepted: &AcceptedCopy,
    output_root: &Path,
    cancelled: C,
) -> Result<AndroidGameBuildReport, BuildError>
where
    C: FnMut() -> bool,
{
    let mut ignore_lines = |_: &str| {};
    build_android_relink_game_with_progress(
        spec,
        accepted,
        output_root,
        &mut ignore_lines,
        cancelled,
    )
}

/// Builds, verifies, and atomically publishes a keyed Android ARM64 game generation under
/// `output_root`, streaming every stdout line (including `[RELINK_PROGRESS]` and `@@stage` lines)
/// live to `on_line`.
pub fn build_android_relink_game_with_progress<F, C>(
    spec: &AndroidGameBuildSpec,
    accepted: &AcceptedCopy,
    output_root: &Path,
    on_line: &mut F,
    mut cancelled: C,
) -> Result<AndroidGameBuildReport, BuildError>
where
    F: FnMut(&str) + ?Sized,
    C: FnMut() -> bool,
{
    check_cancelled(&mut cancelled)?;
    if spec.jobs == 0 || spec.jobs > MAX_JOBS {
        return Err(invalid("jobs must be 1 to 64"));
    }
    let compiler_sandbox_root = require_dir(
        &spec.compiler_sandbox_root,
        "compiler_sandbox_root must be an absolute non-symlink directory (#198)",
    )?;
    let source = require_dir(&spec.source, "source must be an absolute directory")?;
    let cpm = require_dir(&spec.cpm, "RX_CPM must be an absolute directory")?;
    let extracted = require_dir(
        &spec.extracted,
        "extracted must be an absolute non-symlink directory",
    )?;
    require_regular_script(
        &source,
        "nx2",
        "make_game.py",
        "source has no regular nx2/make_game.py",
    )?;
    let python = validate_driver_and_tool_paths(
        &spec.python,
        &spec.tool_path,
        spec.android_ndk_sysroot.as_deref(),
    )?;
    let android_ndk_sysroot = match &spec.android_ndk_sysroot {
        Some(dir) => Some(require_dir(
            dir,
            "android_ndk_sysroot must be an absolute non-symlink directory",
        )?),
        None => None,
    };

    let cache_key = spec.cache_key(accepted).map_err(BuildError::CacheKey)?;

    // C10: Re-verify extracted ExeFS/RomFS tree against `accepted` before running any worker.
    verify_extracted_copy_cancellable(&extracted, accepted, &mut cancelled).map_err(|error| {
        match error {
            ExtractError::Cancelled => BuildError::Cancelled,
            other => BuildError::ExtractedCopyVerification(other),
        }
    })?;
    check_cancelled(&mut cancelled)?;

    let root = prepare_output_root(output_root)?;
    let (staging, _) = create_staging_dir(&root)?;
    let scratch = staging.path().join(SCRATCH_NAME);
    let mut worker_drained = true;

    let outcome = (|| {
        for dir in ["temp", "home", "work", "out"] {
            fs::create_dir_all(scratch.join(dir))?;
        }
        let env = build_android_worker_env(
            &compiler_sandbox_root,
            &spec.tool_path,
            &cpm,
            &scratch,
            android_ndk_sysroot.as_deref(),
            spec.upscaling,
        )?;
        let extracted_clean = strip_windows_verbatim_prefix(&extracted);
        let scratch_clean = strip_windows_verbatim_prefix(&scratch);
        let args: Vec<OsString> = vec![
            "-I".into(),
            "-u".into(),
            "nx2/make_game.py".into(),
            "--exefs".into(),
            extracted_clean.join("exefs").into_os_string(),
            "--romfs".into(),
            extracted_clean.join("romfs").into_os_string(),
            "--out".into(),
            scratch_clean.join("out").into_os_string(),
            "--work".into(),
            scratch_clean.join("work").into_os_string(),
            "--jobs".into(),
            spec.jobs.to_string().into(),
            "--progress-lines".into(),
        ];

        let (tx, rx) = mpsc::channel::<String>();
        let observer: LineObserver = Arc::new(move |stream, line| {
            if stream == WorkerStream::Stdout {
                let _ = tx.send(line.to_owned());
            }
        });
        let worker = WorkerSpec {
            program: python,
            args,
            current_dir: source,
            clear_env: true,
            env,
            deadline: spec.deadline,
            log_path: staging.path().join(LOG_NAME),
            max_log_bytes: MAX_LOG_BYTES,
            observer: Some(observer),
        };
        let mut drain_and_check = || {
            while let Ok(line) = rx.try_recv() {
                on_line(&line);
            }
            cancelled()
        };
        let worker_result = run_worker(&worker, &mut drain_and_check);
        while let Ok(line) = rx.try_recv() {
            on_line(&line);
        }
        let report = match worker_result {
            Ok(report) => report,
            Err(error) => {
                worker_drained = !matches!(error, BuildError::SharedLibraryWorkerDrain(_));
                return Err(error);
            }
        };
        if !report.status.success() {
            return Err(BuildError::GameWorkerFailed {
                status: report.status.code(),
                stderr: report.diagnostics,
            });
        }

        let scratch_out = scratch.join("out");
        let out_meta = fs::symlink_metadata(&scratch_out).map_err(|_| {
            BuildError::UnexpectedOutput("the build output directory is missing".into())
        })?;
        if metadata_is_symlink_or_reparse(&out_meta) || !out_meta.file_type().is_dir() {
            return Err(BuildError::UnexpectedOutput(
                "the build output directory is not a real directory".into(),
            ));
        }

        for required in [ANDROID_GAME_SO_NAME, ANDROID_IMAGE_BIN_NAME] {
            let built = scratch_out.join(required);
            open_regular_file(&built).map_err(|_| {
                BuildError::UnexpectedOutput(format!("the build did not produce {required}"))
            })?;
        }

        let mut out_entries = Vec::new();
        for entry in fs::read_dir(&scratch_out)? {
            out_entries.push(entry?);
        }
        for entry in out_entries {
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if metadata_is_symlink_or_reparse(&meta) {
                return Err(BuildError::UnexpectedOutput(
                    "the build output contains a symlink or reparse point".into(),
                ));
            }
            let name = entry.file_name();
            let Some(name_str) = name.to_str() else {
                return Err(BuildError::GameVerification(
                    VerifyError::UnexpectedGameEntries,
                ));
            };
            let is_required = matches!(name_str, ANDROID_GAME_SO_NAME | ANDROID_IMAGE_BIN_NAME);
            let is_sidecar = ANDROID_OPTIONAL_SIDECAR_FILES.contains(&name_str);
            let is_tolerated_dir = TOLERATED_DIRS.contains(&name_str);
            if is_required || is_sidecar {
                if !meta.file_type().is_file() {
                    return Err(BuildError::UnexpectedOutput(format!(
                        "the build output {name_str} is not a regular file"
                    )));
                }
                fs::rename(&path, staging.path().join(name_str))?;
            } else if is_tolerated_dir {
                if !meta.file_type().is_dir() {
                    return Err(BuildError::UnexpectedOutput(format!(
                        "the build output {name_str} is not a real directory"
                    )));
                }
                fs::rename(&path, staging.path().join(name_str))?;
            } else {
                return Err(BuildError::GameVerification(
                    VerifyError::UnexpectedGameEntries,
                ));
            }
        }

        fs::remove_dir_all(&scratch)?;
        fs::remove_file(staging.path().join(LOG_NAME))?;
        check_cancelled(&mut cancelled)?;

        let generation = publish_keyed_android_relink_game_generation(
            &root,
            staging.path(),
            accepted.accepted_digest(),
            cache_key,
        )
        .map_err(BuildError::GameVerification)?;
        if staging.path().exists() {
            let _ = fs::remove_dir_all(staging.path());
        }
        let verified = verify_keyed_android_relink_game_generation(
            &generation,
            cache_key,
            accepted.accepted_digest(),
        )
        .map_err(BuildError::GameVerification)?;
        Ok(AndroidGameBuildReport {
            generation,
            cache_key,
            artifact: verified.artifact,
        })
    })();

    if outcome.is_err() && worker_drained {
        let _ = fs::remove_dir_all(staging.path());
    }
    outcome
}

// ---------------------------------------------------------------------------
// Manifest, keyed receipt, publication, and lookup (`C10`)
// ---------------------------------------------------------------------------

fn bad_game_manifest(reason: &'static str) -> VerifyError {
    VerifyError::InvalidGameManifest(reason)
}

fn normalize_verify_path(path: &Path) -> Result<PathBuf, VerifyError> {
    if path.as_os_str().is_empty() || has_control_bytes(path) {
        return Err(VerifyError::UnexpectedGameEntries);
    }
    let stripped = strip_windows_verbatim_prefix(path);
    let mut normalized = PathBuf::new();
    for component in stripped.components() {
        match component {
            Component::ParentDir => return Err(VerifyError::UnexpectedGameEntries),
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(VerifyError::UnexpectedGameEntries);
    }
    let mut cursor = PathBuf::new();
    for component in normalized.components() {
        cursor.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        let meta = fs::symlink_metadata(&cursor)?;
        if metadata_is_symlink_or_reparse(&meta) {
            return Err(VerifyError::UnexpectedGameEntries);
        }
        if cursor != normalized && !meta.file_type().is_dir() {
            return Err(VerifyError::UnexpectedGameEntries);
        }
    }
    Ok(normalized)
}

fn check_android_game_layout(
    dir: &Path,
    allow_manifest: bool,
) -> Result<(PathBuf, Vec<String>), VerifyError> {
    let dir = normalize_verify_path(dir)?;
    let meta = fs::symlink_metadata(&dir)?;
    if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
        return Err(VerifyError::UnexpectedGameEntries);
    }
    let max_entries = 4
        + (ANDROID_OPTIONAL_SIDECAR_FILES.len() * 2)
        + (ANDROID_RUNTIME_ONLY_FILES.len() * 2)
        + TOLERATED_DIRS.len();
    let mut seen_count = 0_usize;
    let mut seen_ci = BTreeSet::new();
    let mut sidecars = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        seen_count += 1;
        if seen_count > max_entries {
            return Err(VerifyError::UnexpectedGameEntries);
        }
        let name = entry.file_name();
        let name = name.to_str().ok_or(VerifyError::UnexpectedGameEntries)?;
        if !seen_ci.insert(name.to_ascii_lowercase()) {
            return Err(VerifyError::UnexpectedGameEntries);
        }
        let entry_meta = fs::symlink_metadata(entry.path())?;
        if metadata_is_symlink_or_reparse(&entry_meta) {
            return Err(VerifyError::UnexpectedGameEntries);
        }
        let file_type = entry_meta.file_type();
        let ok = match name {
            ANDROID_GAME_SO_NAME | ANDROID_IMAGE_BIN_NAME => file_type.is_file(),
            MANIFEST_NAME | KEY_RECEIPT_NAME => allow_manifest && file_type.is_file(),
            other if ANDROID_OPTIONAL_SIDECAR_FILES.contains(&other) => {
                if file_type.is_file() {
                    sidecars.push(other.to_owned());
                    true
                } else {
                    false
                }
            }
            other if is_tolerated_android_runtime_file(other) => file_type.is_file(),
            other if TOLERATED_DIRS.contains(&other) => file_type.is_dir(),
            _ => false,
        };
        if !ok {
            return Err(VerifyError::UnexpectedGameEntries);
        }
        if file_type.is_dir() {
            check_tolerated_tree(&entry.path())?;
        }
    }
    sidecars.sort();
    Ok((dir, sidecars))
}

fn check_tolerated_tree(root: &Path) -> Result<(), VerifyError> {
    let mut stack = vec![(root.to_path_buf(), 0_usize)];
    let mut entries = 0_usize;
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_TOLERATED_DEPTH {
            return Err(VerifyError::UnexpectedGameEntries);
        }
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            entries += 1;
            if entries > MAX_TOLERATED_ENTRIES {
                return Err(VerifyError::UnexpectedGameEntries);
            }
            let meta = fs::symlink_metadata(entry.path())?;
            if metadata_is_symlink_or_reparse(&meta) {
                return Err(VerifyError::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "symlink or reparse point inside a tolerated directory",
                )));
            }
            if meta.file_type().is_dir() {
                stack.push((entry.path(), depth + 1));
            } else if !meta.file_type().is_file() {
                return Err(VerifyError::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "special file inside a tolerated directory",
                )));
            }
        }
    }
    Ok(())
}

fn measure_android_game_file(dir: &Path, name: &str) -> Result<AndroidGameFileRecord, VerifyError> {
    let path = dir.join(name);
    let limit = match name {
        ANDROID_GAME_SO_NAME => {
            validate_android_elf_aarch64_so(&path)?;
            MAX_ANDROID_SO_BYTES
        }
        ANDROID_IMAGE_BIN_NAME => MAX_IMAGE_BYTES,
        other if other.ends_with(".so") => {
            validate_android_elf_aarch64_so(&path)?;
            MAX_SIDECAR_BYTES
        }
        _ => MAX_SIDECAR_BYTES,
    };
    let (size, sha256) = hash_limited(open_regular_file(&path)?, limit)?;
    if name == ANDROID_IMAGE_BIN_NAME && size == 0 {
        return Err(bad_game_manifest("image is empty"));
    }
    Ok(AndroidGameFileRecord { size, sha256 })
}

fn render_game_manifest(record: &AndroidGameArtifactRecord) -> String {
    let mut out = format!(
        "format_version={}\nartifact_id={}\nrelink_so_size={}\nrelink_so_sha256={}\nimage_size={}\nimage_sha256={}\n",
        record.format_version,
        record.artifact_id,
        record.relink_so.size,
        record.relink_so.sha256,
        record.image.size,
        record.image.sha256,
    );
    for (name, rec) in &record.sidecars {
        out.push_str(&format!("sidecar={name}:{}:{}\n", rec.size, rec.sha256));
    }
    out
}

fn render_key_receipt(receipt: &AndroidGameKeyReceipt) -> String {
    format!(
        "format_version={}\nartifact_id={}\ncache_key={}\naccepted_digest={}\nmanifest_sha256={}\n",
        receipt.format_version,
        receipt.artifact_id,
        receipt.cache_key,
        encode_hex(&receipt.accepted_digest),
        encode_hex(&receipt.manifest_sha256),
    )
}

fn read_bounded_text(path: &Path, max_bytes: usize) -> Result<Vec<u8>, VerifyError> {
    let file = open_regular_file(path)?;
    if file.metadata()?.len() > max_bytes as u64 {
        return Err(VerifyError::MetadataTooLarge);
    }
    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max_bytes {
        return Err(VerifyError::MetadataTooLarge);
    }
    Ok(bytes)
}

fn parse_game_manifest(dir: &Path) -> Result<(AndroidGameArtifactRecord, [u8; 32]), VerifyError> {
    let bytes = read_bounded_text(&dir.join(MANIFEST_NAME), MAX_GAME_MANIFEST_BYTES)?;
    let text =
        std::str::from_utf8(&bytes).map_err(|_| bad_game_manifest("manifest is not UTF-8"))?;
    if !text.ends_with('\n') {
        return Err(bad_game_manifest("missing final newline"));
    }
    let lines: Vec<&str> = text.split_terminator('\n').collect();
    if lines.len() < 6
        || lines.len() > 6 + ANDROID_OPTIONAL_SIDECAR_FILES.len()
        || lines[0] != "format_version=1"
        || lines[1] != format!("artifact_id={ANDROID_RELINK_GAME_ARTIFACT_ID}")
    {
        return Err(bad_game_manifest("manifest fields are invalid"));
    }
    let parse_size = |text: &str| -> Result<u64, VerifyError> {
        let value: u64 = text
            .parse()
            .map_err(|_| bad_game_manifest("size is invalid"))?;
        if value.to_string() != text {
            return Err(bad_game_manifest("size is not canonical"));
        }
        Ok(value)
    };
    let size_field = |line: &str, key: &str| -> Result<u64, VerifyError> {
        let text = line
            .strip_prefix(key)
            .ok_or(bad_game_manifest("manifest fields are invalid"))?;
        parse_size(text)
    };
    let digest_field = |line: &str, key: &str| -> Result<String, VerifyError> {
        let text = line
            .strip_prefix(key)
            .ok_or(bad_game_manifest("manifest fields are invalid"))?;
        if !super::valid_hex(text, 64) {
            return Err(bad_game_manifest("digest is invalid"));
        }
        Ok(text.to_owned())
    };

    let mut sidecars = Vec::with_capacity(lines.len() - 6);
    for line in &lines[6..] {
        let rest = line
            .strip_prefix("sidecar=")
            .ok_or(bad_game_manifest("manifest sidecar field is invalid"))?;
        let mut parts = rest.split(':');
        let (Some(name), Some(sz_str), Some(sha_str), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(bad_game_manifest("manifest sidecar entry is malformed"));
        };
        if !ANDROID_OPTIONAL_SIDECAR_FILES.contains(&name) {
            return Err(bad_game_manifest(
                "manifest sidecar name is not allowlisted",
            ));
        }
        if !super::valid_hex(sha_str, 64) {
            return Err(bad_game_manifest("sidecar digest is invalid"));
        }
        sidecars.push((
            name.to_owned(),
            AndroidGameFileRecord {
                size: parse_size(sz_str)?,
                sha256: sha_str.to_owned(),
            },
        ));
    }
    if sidecars.windows(2).any(|pair| pair[0].0 >= pair[1].0) {
        return Err(bad_game_manifest(
            "manifest sidecar list is not sorted and unique",
        ));
    }

    let record = AndroidGameArtifactRecord {
        format_version: 1,
        artifact_id: ANDROID_RELINK_GAME_ARTIFACT_ID.to_owned(),
        relink_so: AndroidGameFileRecord {
            size: size_field(lines[2], "relink_so_size=")?,
            sha256: digest_field(lines[3], "relink_so_sha256=")?,
        },
        image: AndroidGameFileRecord {
            size: size_field(lines[4], "image_size=")?,
            sha256: digest_field(lines[5], "image_sha256=")?,
        },
        sidecars,
    };
    let manifest_sha256: [u8; 32] = Sha256::digest(&bytes).into();
    Ok((record, manifest_sha256))
}

/// Reads and strictly parses `<generation>/artifact.key` without following symlinks.
pub fn read_android_relink_game_key_receipt(
    generation: &Path,
) -> Result<AndroidGameKeyReceipt, VerifyError> {
    let generation = normalize_verify_path(generation)?;
    let path = generation.join(KEY_RECEIPT_NAME);
    let bytes = match read_bounded_text(&path, MAX_GAME_KEY_RECEIPT_BYTES) {
        Ok(bytes) => bytes,
        Err(VerifyError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            return Err(VerifyError::KeyReceiptMissing);
        }
        Err(VerifyError::MetadataTooLarge) => {
            return Err(VerifyError::MalformedKeyReceipt(
                "receipt exceeds the size limit",
            ));
        }
        Err(error) => return Err(error),
    };
    if !bytes.ends_with(b"\n") {
        return Err(VerifyError::MalformedKeyReceipt("missing final newline"));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| VerifyError::MalformedKeyReceipt("receipt is not UTF-8"))?;
    let lines: Vec<&str> = text.split_terminator('\n').collect();
    if lines.len() != 5
        || lines[0] != "format_version=1"
        || lines[1] != format!("artifact_id={ANDROID_RELINK_GAME_ARTIFACT_ID}")
    {
        return Err(VerifyError::MalformedKeyReceipt("invalid receipt header"));
    }
    let key_hex = lines[2]
        .strip_prefix("cache_key=")
        .ok_or(VerifyError::MalformedKeyReceipt("missing cache_key"))?;
    let cache_key = ProductionCacheKey::from_hex(key_hex)
        .map_err(|_| VerifyError::MalformedKeyReceipt("invalid cache_key"))?;
    let accepted_hex = lines[3]
        .strip_prefix("accepted_digest=")
        .ok_or(VerifyError::MalformedKeyReceipt("missing accepted_digest"))?;
    let accepted_digest = decode_hex_32(accepted_hex)
        .ok_or(VerifyError::MalformedKeyReceipt("invalid accepted_digest"))?;
    let manifest_hex = lines[4]
        .strip_prefix("manifest_sha256=")
        .ok_or(VerifyError::MalformedKeyReceipt("missing manifest_sha256"))?;
    let manifest_sha256 = decode_hex_32(manifest_hex)
        .ok_or(VerifyError::MalformedKeyReceipt("invalid manifest_sha256"))?;
    Ok(AndroidGameKeyReceipt {
        format_version: 1,
        artifact_id: ANDROID_RELINK_GAME_ARTIFACT_ID.to_owned(),
        cache_key,
        accepted_digest,
        manifest_sha256,
    })
}

fn verify_android_game_generation_inner(
    generation: &Path,
) -> Result<(PathBuf, AndroidGameArtifactRecord, [u8; 32]), VerifyError> {
    let (generation, present_sidecars) = check_android_game_layout(generation, true)?;
    let (expected, manifest_sha256) = parse_game_manifest(&generation)?;
    let expected_sidecar_names: Vec<String> =
        expected.sidecars.iter().map(|(n, _)| n.clone()).collect();
    if present_sidecars != expected_sidecar_names {
        return Err(VerifyError::UnexpectedGameEntries);
    }

    for (name, want) in [
        (ANDROID_GAME_SO_NAME, &expected.relink_so),
        (ANDROID_IMAGE_BIN_NAME, &expected.image),
    ] {
        let actual = measure_android_game_file(&generation, name)?;
        if actual.size != want.size {
            return Err(VerifyError::SizeMismatch {
                expected: want.size,
                actual: actual.size,
            });
        }
        if actual.sha256 != want.sha256 {
            return Err(VerifyError::DigestMismatch);
        }
    }
    for (name, want) in &expected.sidecars {
        let actual = measure_android_game_file(&generation, name)?;
        if actual.size != want.size {
            return Err(VerifyError::SizeMismatch {
                expected: want.size,
                actual: actual.size,
            });
        }
        if actual.sha256 != want.sha256 {
            return Err(VerifyError::DigestMismatch);
        }
    }
    Ok((generation, expected, manifest_sha256))
}

/// Verifies an immutable Android game generation (`librelink_game.so`, `image.bin`, optional
/// sidecars, `artifact.manifest`, and optional `artifact.key`).
pub fn verify_android_relink_game_generation(
    generation: &Path,
) -> Result<AndroidGameArtifactRecord, VerifyError> {
    let (generation, record, manifest_sha256) = verify_android_game_generation_inner(generation)?;
    match fs::symlink_metadata(generation.join(KEY_RECEIPT_NAME)) {
        Ok(_) => {
            let receipt = read_android_relink_game_key_receipt(&generation)?;
            if receipt.manifest_sha256 != manifest_sha256 {
                return Err(VerifyError::KeyManifestMismatch);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(record)
}

/// Verifies a published keyed Android game generation against `expected_key` and
/// `expected_accepted_digest`, requiring `artifact.key` and exact manifest binding.
pub fn verify_keyed_android_relink_game_generation(
    generation: &Path,
    expected_key: ProductionCacheKey,
    expected_accepted_digest: [u8; 32],
) -> Result<AndroidGameKeyedRecord, VerifyError> {
    let (generation, artifact, manifest_sha256) = verify_android_game_generation_inner(generation)?;
    let receipt = read_android_relink_game_key_receipt(&generation)?;
    if receipt.cache_key != expected_key || receipt.accepted_digest != expected_accepted_digest {
        return Err(VerifyError::KeyMismatch);
    }
    if receipt.manifest_sha256 != manifest_sha256 {
        return Err(VerifyError::KeyManifestMismatch);
    }
    Ok(AndroidGameKeyedRecord { artifact, receipt })
}

/// Finds the first verified keyed Android game generation matching `expected_key` and
/// `expected_accepted_digest` under a trusted `output_root`.
pub fn lookup_verified_android_relink_game_generation(
    output_root: &Path,
    expected_key: ProductionCacheKey,
    expected_accepted_digest: [u8; 32],
) -> Result<Option<PathBuf>, CacheLookupError> {
    let normalized = match normalize_verify_path(output_root) {
        Ok(path) => path,
        Err(VerifyError::Io(error)) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(VerifyError::Io(error)) => return Err(error.into()),
        Err(_) => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid output_root for cache lookup",
            )
            .into());
        }
    };
    let root = match canonicalize_clean(&normalized) {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let mut candidates = Vec::new();
    for (index, entry) in fs::read_dir(&root)?.enumerate() {
        if index == MAX_CACHE_LOOKUP_ENTRIES {
            return Err(CacheLookupError::EntryLimitExceeded);
        }
        let entry = entry?;
        let name = entry.file_name();
        if !name.as_encoded_bytes().starts_with(b"generation-") {
            continue;
        }
        let meta = fs::symlink_metadata(entry.path())?;
        if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
            continue;
        }
        if candidates.len() == MAX_CACHE_LOOKUP_CANDIDATES {
            return Err(CacheLookupError::CandidateLimitExceeded);
        }
        candidates.push((name, entry.path()));
    }
    candidates.sort_by(|left, right| left.0.cmp(&right.0));
    for (_, candidate) in candidates {
        if verify_keyed_android_relink_game_generation(
            &candidate,
            expected_key,
            expected_accepted_digest,
        )
        .is_ok()
        {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

/// Seals a staged Android game directory into an immutable content-addressed `generation-*`
/// directory under `output_root`.
pub fn publish_android_relink_game_generation(
    output_root: &Path,
    staged: &Path,
) -> Result<PathBuf, VerifyError> {
    publish_android_game_generation_inner(output_root, staged, None)
}

/// Seals a staged Android game directory into an immutable keyed `generation-*` directory under
/// `output_root`, recording `accepted_digest` and `cache_key` in `artifact.key`.
pub fn publish_keyed_android_relink_game_generation(
    output_root: &Path,
    staged: &Path,
    accepted_digest: [u8; 32],
    cache_key: ProductionCacheKey,
) -> Result<PathBuf, VerifyError> {
    publish_android_game_generation_inner(output_root, staged, Some((cache_key, accepted_digest)))
}

fn write_new_synced(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

fn publish_android_game_generation_inner(
    output_root: &Path,
    staged: &Path,
    key_binding: Option<(ProductionCacheKey, [u8; 32])>,
) -> Result<PathBuf, VerifyError> {
    let output_root = normalize_verify_path(output_root)?;
    let (staged, sidecar_names) = check_android_game_layout(staged, false)?;
    let mut sidecars = Vec::with_capacity(sidecar_names.len());
    for name in &sidecar_names {
        sidecars.push((name.clone(), measure_android_game_file(&staged, name)?));
    }
    let record = AndroidGameArtifactRecord {
        format_version: 1,
        artifact_id: ANDROID_RELINK_GAME_ARTIFACT_ID.to_owned(),
        relink_so: measure_android_game_file(&staged, ANDROID_GAME_SO_NAME)?,
        image: measure_android_game_file(&staged, ANDROID_IMAGE_BIN_NAME)?,
        sidecars,
    };
    let manifest = render_game_manifest(&record);
    let manifest_sha256: [u8; 32] = Sha256::digest(manifest.as_bytes()).into();
    let receipt = key_binding.map(|(cache_key, accepted_digest)| AndroidGameKeyReceipt {
        format_version: 1,
        artifact_id: ANDROID_RELINK_GAME_ARTIFACT_ID.to_owned(),
        cache_key,
        accepted_digest,
        manifest_sha256,
    });
    let receipt_text = receipt.as_ref().map(render_key_receipt);

    let mut id_hasher = Sha256::new();
    id_hasher.update(manifest.as_bytes());
    if let Some(ref text) = receipt_text {
        id_hasher.update(text.as_bytes());
    }
    let digest = encode_hex(&id_hasher.finalize());
    let generation = output_root.join(format!("generation-{}", &digest[..16]));

    match fs::symlink_metadata(&generation) {
        Ok(_) => {
            if let Some(ref expected) = receipt {
                let verified = verify_keyed_android_relink_game_generation(
                    &generation,
                    expected.cache_key,
                    expected.accepted_digest,
                )?;
                if verified.artifact != record || verified.receipt != *expected {
                    return Err(VerifyError::DigestMismatch);
                }
            } else if verify_android_relink_game_generation(&generation)? != record {
                return Err(VerifyError::DigestMismatch);
            }
            return Ok(generation);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }

    let manifest_path = staged.join(MANIFEST_NAME);
    let receipt_path = staged.join(KEY_RECEIPT_NAME);
    let outcome = (|| {
        write_new_synced(&manifest_path, manifest.as_bytes())?;
        if let Some(ref text) = receipt_text {
            write_new_synced(&receipt_path, text.as_bytes())?;
        }
        if let Some(ref expected) = receipt {
            let verified = verify_keyed_android_relink_game_generation(
                &staged,
                expected.cache_key,
                expected.accepted_digest,
            )?;
            if verified.artifact != record || verified.receipt != *expected {
                return Err(VerifyError::DigestMismatch);
            }
        } else if verify_android_relink_game_generation(&staged)? != record {
            return Err(VerifyError::DigestMismatch);
        }
        fs::rename(&staged, &generation)?;
        Ok(())
    })();
    if outcome.is_err() {
        let _ = fs::remove_file(&manifest_path);
        if receipt_text.is_some() {
            let _ = fs::remove_file(&receipt_path);
        }
    }
    outcome.map(|()| generation)
}

// ---------------------------------------------------------------------------
// C11: Android generation retention, advisory locking, and eviction
// ---------------------------------------------------------------------------

/// Policy governing retention and eviction of published Android game generations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidGameRetentionPolicy {
    /// Maximum number of verified last-good rollback generations kept besides `active`.
    pub keep_rollbacks: usize,
    /// Maximum total bytes kept across retained generations under `output_root`.
    pub max_bytes: u64,
}

impl Default for AndroidGameRetentionPolicy {
    /// Returns the default Android retention policy (2 rollbacks, 16 GiB max root size).
    fn default() -> Self {
        Self {
            keep_rollbacks: ANDROID_DEFAULT_KEEP_ROLLBACKS,
            max_bytes: ANDROID_DEFAULT_MAX_GAME_ROOT_BYTES,
        }
    }
}

/// Inputs to [`prune_android_relink_game_generations`].
#[derive(Debug, Clone)]
pub struct AndroidGameRetentionRequest<'a> {
    /// Trusted output root holding `generation-*` directories.
    pub output_root: &'a Path,
    /// Currently active generation, if any (never deleted).
    pub active: Option<&'a Path>,
    /// Ordered list of last-good rollback generations (newest first).
    pub rollback_order: &'a [PathBuf],
    /// Additional generations currently in use (never deleted).
    pub in_use: &'a [PathBuf],
    /// Retention limits to enforce.
    pub policy: &'a AndroidGameRetentionPolicy,
}

/// Summary of one Android generation retention and eviction pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AndroidGameRetentionReport {
    /// Retained generation directories.
    pub kept: Vec<PathBuf>,
    /// Evicted generation directories.
    pub removed: Vec<PathBuf>,
    /// Removed abandoned `staging-*` directories.
    pub removed_staging: Vec<PathBuf>,
    /// Total bytes retained across `kept`.
    pub retained_bytes: u64,
    /// Total bytes freed across `removed` and `removed_staging`.
    pub freed_bytes: u64,
    /// `true` when protected active/in-use generations alone exceed `policy.max_bytes`.
    pub over_budget: bool,
    /// `true` when directory scan stopped at `MAX_RETENTION_SCAN_ENTRIES`.
    pub truncated: bool,
}

/// Path-free failure during Android game generation retention, locking, or eviction (`M10`).
#[derive(Debug)]
pub enum AndroidGameRetentionError {
    /// Policy parameter was invalid.
    InvalidPolicy(&'static str),
    /// Target path is not a direct `generation-*` child of `output_root`.
    NotAChild,
    /// Refused to delete the currently active generation.
    ActiveGenerationProtected,
    /// Target generation is currently locked / in use.
    GenerationInUse,
    /// Encountered a symlink or reparse point.
    SymlinkRefused,
    /// Encountered a non-regular special file or unsafe entry.
    UnsafeEntry,
    /// Active generation failed manifest/ELF64 verification.
    InvalidActiveGeneration(VerifyError),
    /// Underlying filesystem I/O error.
    Io(io::Error),
}

impl fmt::Display for AndroidGameRetentionError {
    /// Formats a path-free diagnostic for retention, lock, symlink, or eviction failures.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPolicy(reason) => {
                write!(f, "invalid Android game retention policy: {reason}")
            }
            Self::NotAChild => {
                f.write_str("generation is not a direct generation-* child of output root")
            }
            Self::ActiveGenerationProtected => f.write_str("refused deleting active generation"),
            Self::GenerationInUse => f.write_str("generation is currently in use"),
            Self::SymlinkRefused => {
                f.write_str("refused symlink or reparse point during Android game retention")
            }
            Self::UnsafeEntry => f.write_str("unsafe non-regular entry in generation tree"),
            Self::InvalidActiveGeneration(error) => {
                write!(f, "active generation failed verification: {error}")
            }
            Self::Io(error) => write!(f, "Android game retention I/O error: {}", error.kind()),
        }
    }
}

impl std::error::Error for AndroidGameRetentionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidActiveGeneration(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for AndroidGameRetentionError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Advisory OS lock marking a published Android game generation as currently in use.
#[derive(Debug)]
pub struct AndroidGameGenerationLock {
    file: Option<File>,
    generation: PathBuf,
    lock_path: PathBuf,
}

impl AndroidGameGenerationLock {
    /// Acquires a non-blocking shared advisory lock on `generation`.
    pub fn acquire(generation: &Path) -> Result<Self, AndroidGameRetentionError> {
        let generation = normalize_retention_path(generation)?;
        check_retention_ancestors_not_symlink(&generation)?;
        let Some(parent) = generation.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return Err(AndroidGameRetentionError::NotAChild);
        };
        let Some(name) = generation
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned)
        else {
            return Err(AndroidGameRetentionError::NotAChild);
        };
        if !name.starts_with("generation-") {
            return Err(AndroidGameRetentionError::NotAChild);
        }
        check_real_dir_no_symlink(parent)?;
        check_real_dir_no_symlink(&generation)?;
        let canon_parent = canonicalize_clean(parent)?;
        check_real_dir_no_symlink(&canon_parent)?;
        let canon_gen = canon_parent.join(&name);
        check_real_dir_no_symlink(&canon_gen)?;
        let lock_path = sibling_lock_path(&canon_parent, &name);
        let file = open_lock_file(&lock_path, true)?;
        match file.try_lock_shared() {
            Ok(()) => {
                if let Err(err) = check_real_dir_no_symlink(&canon_gen) {
                    let _ = file.unlock();
                    drop(file);
                    return Err(err);
                }
                let lock_meta = match fs::symlink_metadata(&lock_path) {
                    Ok(m) => m,
                    Err(e) => {
                        let _ = file.unlock();
                        drop(file);
                        return Err(AndroidGameRetentionError::Io(e));
                    }
                };
                if metadata_is_symlink_or_reparse(&lock_meta)
                    || !same_opened_file(&file, &lock_meta)?
                {
                    let _ = file.unlock();
                    drop(file);
                    return Err(AndroidGameRetentionError::GenerationInUse);
                }
                Ok(Self {
                    file: Some(file),
                    generation: canon_gen,
                    lock_path,
                })
            }
            Err(TryLockError::WouldBlock) => Err(AndroidGameRetentionError::GenerationInUse),
            Err(TryLockError::Error(error)) => Err(AndroidGameRetentionError::Io(error)),
        }
    }

    /// Returns the canonical path of the locked `generation-*` directory.
    pub fn generation(&self) -> &Path {
        &self.generation
    }

    /// Returns the path of the sibling advisory `.lock` file.
    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    /// Explicitly unlocks and closes the underlying OS file handle.
    pub fn release(mut self) {
        self.close_handle();
    }

    fn close_handle(&mut self) {
        if let Some(file) = self.file.take() {
            let _ = file.unlock();
            drop(file);
        }
    }
}

impl Drop for AndroidGameGenerationLock {
    fn drop(&mut self) {
        self.close_handle();
    }
}

fn normalize_retention_path(path: &Path) -> Result<PathBuf, AndroidGameRetentionError> {
    if path.as_os_str().is_empty() || !path.is_absolute() || has_control_bytes(path) {
        return Err(AndroidGameRetentionError::NotAChild);
    }
    let stripped = strip_windows_verbatim_prefix(path);
    let mut normalized = PathBuf::new();
    for component in stripped.components() {
        match component {
            Component::ParentDir => return Err(AndroidGameRetentionError::NotAChild),
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(AndroidGameRetentionError::NotAChild);
    }
    Ok(normalized)
}

fn check_retention_ancestors_not_symlink(
    normalized: &Path,
) -> Result<(), AndroidGameRetentionError> {
    let mut cursor = PathBuf::new();
    for component in normalized.components() {
        cursor.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        let meta = fs::symlink_metadata(&cursor)?;
        if metadata_is_symlink_or_reparse(&meta) {
            return Err(AndroidGameRetentionError::SymlinkRefused);
        }
        if cursor != normalized && !meta.file_type().is_dir() {
            return Err(AndroidGameRetentionError::UnsafeEntry);
        }
    }
    Ok(())
}

fn check_real_dir_no_symlink(path: &Path) -> Result<(), AndroidGameRetentionError> {
    let meta = fs::symlink_metadata(path)?;
    if metadata_is_symlink_or_reparse(&meta) {
        return Err(AndroidGameRetentionError::SymlinkRefused);
    }
    if !meta.file_type().is_dir() {
        return Err(AndroidGameRetentionError::UnsafeEntry);
    }
    Ok(())
}

fn sibling_lock_path(root: &Path, gen_name: &str) -> PathBuf {
    root.join(format!(".{gen_name}.lock"))
}

fn same_opened_file(
    file: &File,
    link_meta: &fs::Metadata,
) -> Result<bool, AndroidGameRetentionError> {
    let opened_meta = file.metadata()?;
    if metadata_is_symlink_or_reparse(&opened_meta) || !opened_meta.is_file() {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok((opened_meta.dev(), opened_meta.ino()) == (link_meta.dev(), link_meta.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = link_meta;
        Ok(true)
    }
}

fn open_lock_file(path: &Path, create: bool) -> Result<File, AndroidGameRetentionError> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if metadata_is_symlink_or_reparse(&meta) {
            return Err(AndroidGameRetentionError::SymlinkRefused);
        }
        if !meta.file_type().is_file() {
            return Err(AndroidGameRetentionError::UnsafeEntry);
        }
    }
    let mut opts = OpenOptions::new();
    opts.read(true).write(true);
    if create {
        opts.create(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let o_nofollow = if cfg!(target_vendor = "apple") {
            0x0100
        } else if cfg!(any(target_arch = "arm", target_arch = "aarch64")) {
            0o100_000
        } else {
            0o400_000
        };
        opts.custom_flags(o_nofollow);
    }
    let file = opts.open(path)?;
    let meta = file.metadata()?;
    if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_file() {
        return Err(AndroidGameRetentionError::SymlinkRefused);
    }
    Ok(file)
}

fn measure_tree_bytes_no_symlink(root: &Path) -> Result<u64, AndroidGameRetentionError> {
    check_real_dir_no_symlink(root)?;
    let mut total = 0_u64;
    let mut stack = vec![(root.to_path_buf(), 0_usize)];
    let mut seen = 0_usize;
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_TOLERATED_DEPTH {
            return Err(AndroidGameRetentionError::UnsafeEntry);
        }
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            seen += 1;
            if seen > MAX_TOLERATED_ENTRIES {
                return Err(AndroidGameRetentionError::UnsafeEntry);
            }
            let meta = fs::symlink_metadata(entry.path())?;
            if metadata_is_symlink_or_reparse(&meta) {
                return Err(AndroidGameRetentionError::SymlinkRefused);
            }
            if meta.file_type().is_dir() {
                stack.push((entry.path(), depth + 1));
            } else if meta.file_type().is_file() {
                total = total.saturating_add(meta.len());
            } else {
                return Err(AndroidGameRetentionError::UnsafeEntry);
            }
        }
    }
    Ok(total)
}

fn remove_tree_no_symlink(root: &Path) -> Result<(), AndroidGameRetentionError> {
    let _ = measure_tree_bytes_no_symlink(root)?;
    fs::remove_dir_all(root)?;
    Ok(())
}

fn resolve_direct_generation_child(
    canon_root: &Path,
    candidate: &Path,
) -> Result<(String, PathBuf), AndroidGameRetentionError> {
    let norm = normalize_retention_path(candidate)?;
    check_retention_ancestors_not_symlink(&norm)?;
    let Some(name) = norm.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
        return Err(AndroidGameRetentionError::NotAChild);
    };
    if !name.starts_with("generation-") {
        return Err(AndroidGameRetentionError::NotAChild);
    }
    let Some(parent) = norm.parent() else {
        return Err(AndroidGameRetentionError::NotAChild);
    };
    let canon_parent = canonicalize_clean(parent)?;
    if canon_parent != canon_root {
        return Err(AndroidGameRetentionError::NotAChild);
    }
    Ok((name.clone(), canon_root.join(name)))
}

/// Evicts a single direct `generation-*` child of `output_root`, refusing to delete `active`,
/// symlinked entries, or any generation holding an active [`AndroidGameGenerationLock`].
pub fn evict_android_relink_game_generation(
    output_root: &Path,
    generation: &Path,
    active: Option<&Path>,
) -> Result<u64, AndroidGameRetentionError> {
    let norm_root = normalize_retention_path(output_root)?;
    check_retention_ancestors_not_symlink(&norm_root)?;
    check_real_dir_no_symlink(&norm_root)?;
    let canon_root = canonicalize_clean(&norm_root)?;

    let (gen_name, canon_gen) = resolve_direct_generation_child(&canon_root, generation)?;
    if let Some(active_path) = active {
        let (_, canon_active) = resolve_direct_generation_child(&canon_root, active_path)?;
        if canon_active == canon_gen {
            return Err(AndroidGameRetentionError::ActiveGenerationProtected);
        }
    }

    let lock_path = sibling_lock_path(&canon_root, &gen_name);
    let lock_file = open_lock_file(&lock_path, true)?;
    match lock_file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(AndroidGameRetentionError::GenerationInUse),
        Err(TryLockError::Error(error)) => return Err(AndroidGameRetentionError::Io(error)),
    }

    let bytes = measure_tree_bytes_no_symlink(&canon_gen)?;
    remove_tree_no_symlink(&canon_gen)?;
    let _ = lock_file.unlock();
    drop(lock_file);
    let _ = fs::remove_file(&lock_path);
    Ok(bytes)
}

/// Prunes older or invalid Android game generations and abandoned `staging-*` directories under
/// `request.output_root` while protecting `active`, `in_use`, and locked generations (`C11`).
pub fn prune_android_relink_game_generations(
    request: &AndroidGameRetentionRequest<'_>,
) -> Result<AndroidGameRetentionReport, AndroidGameRetentionError> {
    if request.policy.max_bytes == 0 {
        return Err(AndroidGameRetentionError::InvalidPolicy(
            "max_bytes must be positive",
        ));
    }
    let norm_root = normalize_retention_path(request.output_root)?;
    check_retention_ancestors_not_symlink(&norm_root)?;
    check_real_dir_no_symlink(&norm_root)?;
    let canon_root = canonicalize_clean(&norm_root)?;

    let mut protected_names = BTreeSet::new();
    let mut active_name = None;
    if let Some(active_path) = request.active {
        let (name, canon_active) = resolve_direct_generation_child(&canon_root, active_path)?;
        verify_android_relink_game_generation(&canon_active)
            .map_err(AndroidGameRetentionError::InvalidActiveGeneration)?;
        protected_names.insert(name.clone());
        active_name = Some(name);
    }
    for in_use_path in request.in_use {
        if let Ok((name, _)) = resolve_direct_generation_child(&canon_root, in_use_path) {
            protected_names.insert(name);
        }
    }

    let mut rollback_rank: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, rb) in request.rollback_order.iter().enumerate() {
        if let Ok((name, _)) = resolve_direct_generation_child(&canon_root, rb) {
            rollback_rank.entry(name).or_insert(idx);
        }
    }

    let mut report = AndroidGameRetentionReport::default();
    struct GenCandidate {
        name: String,
        path: PathBuf,
        bytes: u64,
        verified: bool,
        protected: bool,
        mtime_ns: u128,
        rollback_rank: Option<usize>,
    }
    let mut candidates = Vec::new();

    for (idx, entry) in fs::read_dir(&canon_root)?.enumerate() {
        if idx >= MAX_RETENTION_SCAN_ENTRIES {
            report.truncated = true;
            break;
        }
        let entry = entry?;
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        let path = canon_root.join(name);
        let meta = fs::symlink_metadata(&path)?;
        if metadata_is_symlink_or_reparse(&meta) {
            continue;
        }
        if name.starts_with("staging-") && meta.file_type().is_dir() {
            if !is_active_staging(&path) {
                if let Ok(bytes) = measure_tree_bytes_no_symlink(&path) {
                    if remove_tree_no_symlink(&path).is_ok() {
                        report.removed_staging.push(path);
                        report.freed_bytes = report.freed_bytes.saturating_add(bytes);
                    }
                }
            }
            continue;
        }
        if !name.starts_with("generation-") || !meta.file_type().is_dir() {
            continue;
        }
        let bytes = measure_tree_bytes_no_symlink(&path)?;
        let verified = verify_android_relink_game_generation(&path).is_ok();
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());

        let mut locked = false;
        let lock_path = sibling_lock_path(&canon_root, name);
        if let Ok(lf) = open_lock_file(&lock_path, false) {
            if matches!(lf.try_lock(), Err(TryLockError::WouldBlock)) {
                locked = true;
            } else {
                let _ = lf.unlock();
            }
        }
        let protected = protected_names.contains(name) || locked;
        candidates.push(GenCandidate {
            name: name.to_owned(),
            path,
            bytes,
            verified,
            protected,
            mtime_ns,
            rollback_rank: rollback_rank.get(name).copied(),
        });
    }

    let mut kept_list: Vec<GenCandidate> = Vec::new();
    let mut evict_list: Vec<GenCandidate> = Vec::new();
    let mut rollback_pool: Vec<GenCandidate> = Vec::new();

    for cand in candidates {
        if cand.protected {
            kept_list.push(cand);
        } else if !cand.verified {
            evict_list.push(cand);
        } else {
            rollback_pool.push(cand);
        }
    }

    rollback_pool.sort_by_key(|c| {
        (
            c.rollback_rank.unwrap_or(usize::MAX),
            Reverse(c.mtime_ns),
            Reverse(c.name.clone()),
        )
    });

    let mut retained_bytes: u64 = kept_list.iter().map(|c| c.bytes).sum();
    let mut kept_rollbacks = 0_usize;
    for cand in rollback_pool {
        if kept_rollbacks < request.policy.keep_rollbacks
            && retained_bytes.saturating_add(cand.bytes) <= request.policy.max_bytes
        {
            retained_bytes = retained_bytes.saturating_add(cand.bytes);
            kept_rollbacks += 1;
            kept_list.push(cand);
        } else {
            evict_list.push(cand);
        }
    }

    for cand in evict_list {
        match evict_android_relink_game_generation(&canon_root, &cand.path, request.active) {
            Ok(freed) => {
                report.removed.push(cand.path);
                report.freed_bytes = report.freed_bytes.saturating_add(freed);
            }
            Err(AndroidGameRetentionError::GenerationInUse) => {
                retained_bytes = retained_bytes.saturating_add(cand.bytes);
                kept_list.push(cand);
            }
            Err(err) => return Err(err),
        }
    }

    kept_list.sort_by(|a, b| {
        let a_active = active_name.as_deref() == Some(a.name.as_str());
        let b_active = active_name.as_deref() == Some(b.name.as_str());
        b_active.cmp(&a_active).then_with(|| a.name.cmp(&b.name))
    });
    report.kept = kept_list.into_iter().map(|c| c.path).collect();
    report.removed.sort();
    report.removed_staging.sort();
    report.retained_bytes = retained_bytes;
    report.over_budget = retained_bytes > request.policy.max_bytes;
    Ok(report)
}
