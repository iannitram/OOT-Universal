// SPDX-License-Identifier: GPL-3.0-only
//! Windows `x86_64` PE32+ verification, standalone renderer (`relink_vk.dll`) and game
//! (`relink-game.exe`, `relink_vk.dll`, `image.bin`) build orchestration, C10 keyed receipts,
//! and C11 generation retention and eviction.
//!
//! - **PE32+ Verifier**: [`validate_windows_pe`] checks `MZ` DOS magic, bounded `e_lfanew`,
//!   `PE\0\0` signature, `IMAGE_FILE_MACHINE_AMD64` (`0x8664`), `PE32+` magic (`0x020B`),
//!   `IMAGE_FILE_EXECUTABLE_IMAGE` (`0x0002`), role-specific `IMAGE_FILE_DLL` (`0x2000`),
//!   optional header geometry, and section bounds without following symlinks or reparse points.
//! - **Renderer Build**: [`build_windows_relink_renderer`] runs `python -I -u nx2/build.py --standalone --jobs N`
//!   in a cleared environment (`RX_VK_ONLY=1`, `RX_TARGET=windows`, `RX_RELEASE=1`,
//!   `RELINK_VK_PREBUILT_OFF=1`, `RELINK_NGX_SDK` unset) and publishes `oot-build.relink-renderer-windows.v1`.
//! - **Game Build & C10**: [`build_windows_relink_game`] / [`build_windows_relink_game_with_progress`]
//!   re-verifies the extracted copy via [`verify_extracted_copy_cancellable`] before running
//!   `python -I -u nx2/make_game.py --exefs ... --romfs ... --out ... --work ... --jobs N --progress-lines`,
//!   streams stdout lines live to the caller callback, validates PE32+ outputs and optional sidecars,
//!   and seals `artifact.manifest` + `artifact.key` (`oot-build.relink-game-windows.v1`).
//! - **C11 Retention**: [`WindowsGameGenerationLock`], [`prune_windows_relink_game_generations`],
//!   and [`evict_windows_relink_game_generation`] protect active/in-use generations, refuse symlinks
//!   and Win32 reparse points, and drop lock handles cleanly before removing files on Windows.
//!
//! ## Remaining / Implementation Guide (`U13`, `M13`, `M15`)
//! - **Implemented today:** Windows `x86_64` PE32+ verification, standalone `relink_vk.dll`
//!   and `relink-game.exe`/`image.bin` build orchestration, C10 keyed receipts, and C11
//!   reparse-safe retention tested with fake workers and authored PE32+ fixtures.
//! - **Missing:**
//!   1. **Upscaling hook integration (`U13`, `M13`):** Add FSR-Vulkan upscaler build option
//!      tokens to `WindowsGameBuildSpec::build_options` and wire renderer upscaling build
//!      hooks once `U13` lands (keeping `RELINK_NGX_SDK` unset and `RELINK_VK_PREBUILT_OFF=1`).
//!   2. **Physical Windows 11 / RTX 3090 Ti acceptance (`M15`):** Real owner-copy compile
//!      via `WindowsProductionSetupService` and runtime verification on owner hardware.
//! - **Invariants to preserve:** `R28`/`M10` (no game files/keys or host paths in keys or
//!   diagnostics), C10 receipt binding, and C11 Win32 reparse-point refusal.

pub use super::cache_key::UpscalingBuildOption;
use super::worker::{run_worker, LineObserver, WorkerSpec, WorkerStream};
use super::{
    check_cancelled, check_existing_ancestors_not_symlink, create_staging_dir, decode_hex_32,
    encode_hex, hash_limited, is_active_staging, metadata_is_symlink_or_reparse,
    normalize_absolute_no_parent, open_regular_file, strip_windows_verbatim_prefix, valid_hex,
    BuildError, CacheKeyError, CacheLookupError, CompilerIdentity, CpuBaseline, ProductionCacheKey,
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
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::{mpsc, Arc};
use std::time::{Duration, UNIX_EPOCH};

/// Artifact identifier recorded in `artifact.manifest` for a Windows standalone renderer generation.
pub const WINDOWS_RELINK_RENDERER_ARTIFACT_ID: &str = "oot-build.relink-renderer-windows.v1";

/// Artifact identifier recorded in `artifact.manifest` and `artifact.key` for a Windows game generation.
pub const WINDOWS_RELINK_GAME_ARTIFACT_ID: &str = "oot-build.relink-game-windows.v1";

/// Pinned ProjectReLink version label stamped into builds (`v0.7.9.2`).
pub const WINDOWS_RELINK_VERSION: &str = "v0.7.9.2";

/// Primary Windows game executable emitted by pinned `nx2/make_game.py` (`LINUX = False`).
pub const WINDOWS_RELINK_EXE_NAME: &str = "relink-game.exe";

/// Windows Vulkan renderer DLL emitted by pinned `nx2/build.py` and `nx2/make_game.py`.
pub const WINDOWS_RELINK_VK_DLL_NAME: &str = "relink_vk.dll";

/// Recompiled game image payload emitted by pinned `nx2/make_game.py`.
pub const WINDOWS_IMAGE_BIN_NAME: &str = "image.bin";

/// Optional sidecar files emitted into `<out>` by `nx2/make_game.py` on Windows.
pub const WINDOWS_OPTIONAL_SIDECAR_FILES: [&str; 13] = [
    "SDL2.dll",
    "SDL3.dll",
    "amd_fidelityfx_vk.dll",
    "LICENSE-FidelityFX.txt",
    "wgpu_native.dll",
    "teleport_places.bin",
    "relink_exefs_mods.txt",
    "language.txt",
    "relink_version.txt",
    "relink_shaders.bin",
    "relink_pipelines.bin",
    "relink_pipeline_states_shipped.bin",
    "relink_computes_shipped.bin",
];

/// Optional sidecar files emitted into `<out>` by `nx2/make_game.py` on Windows that may be
/// created or updated in place by `relink-game.exe` at runtime.
const WINDOWS_MUTABLE_SIDECAR_FILES: [&str; 3] = [
    "language.txt",
    "relink_pipelines.bin",
    "relink_computes_shipped.bin",
];

fn is_mutable_windows_sidecar(name: &str) -> bool {
    WINDOWS_MUTABLE_SIDECAR_FILES.contains(&name)
}

/// Non-executable regular files that `relink-game.exe` (or `nx2/make_game.py` metadata) may
/// write beside `relink-game.exe` in a published Windows game generation.
pub const WINDOWS_RUNTIME_ONLY_FILES: [&str; 26] = [
    "relink_options.ini",
    "relink_env.txt",
    "relink_env.txt.txt",
    "wheel_layout.txt",
    "relink_log.txt",
    "relink_log.1.txt",
    "relink_log.2.txt",
    "relink_log.3.txt",
    "relink_log.4.txt",
    "relink_programs.bin",
    "relink_programs.idx",
    "relink_pipeline_states.bin",
    "relink_computes.bin",
    "relink_prepared.bin",
    "relink_pipelines_warm.txt",
    "relink_pipelines_warm.txt.stuck",
    "relink_prepare_skipped",
    "relink_exefs_mods_told.txt",
    "mkw_vk_pipelines.bin",
    "relink_passes_hang.txt",
    "relink_driver_fault_1.spv",
    "relink_driver_fault_2.spv",
    ".relink_romfs",
    "relink-game.map",
    "relink_vk.map",
    "relink_vk.dll.key",
];

/// Returns `true` if `name` is an allowlisted non-executable runtime file (or a transient `.tmp`
/// staging file for an allowlisted runtime file or mutable sidecar) that may appear inside a
/// published Windows game generation directory.
pub fn is_tolerated_windows_runtime_file(name: &str) -> bool {
    if WINDOWS_RUNTIME_ONLY_FILES.contains(&name) {
        return true;
    }
    name.strip_suffix(".tmp").is_some_and(|stem| {
        WINDOWS_RUNTIME_ONLY_FILES.contains(&stem) || is_mutable_windows_sidecar(stem)
    })
}

/// Returns `true` if `name` is an allowlisted Windows sidecar file (either in
/// [`WINDOWS_OPTIONAL_SIDECAR_FILES`] or a shared FFmpeg runtime DLL matching
/// `(avcodec-|avutil-|swresample-|swscale-)*.dll`).
pub fn is_allowed_windows_sidecar(name: &str) -> bool {
    if WINDOWS_OPTIONAL_SIDECAR_FILES.contains(&name) {
        return true;
    }
    if name.contains(['/', '\\', ':', '\0', '\r', '\n']) {
        return false;
    }
    let Some(stem) = name.strip_suffix(".dll") else {
        return false;
    };
    const FFMPEG_PREFIXES: [&str; 4] = ["avcodec-", "avutil-", "swresample-", "swscale-"];
    FFMPEG_PREFIXES.iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
    })
}

/// Default parallel compile jobs for Windows `nx2/make_game.py` and `nx2/build.py`,
/// derived from `std::thread::available_parallelism()` clamped to `1..=64` (fallback `4`).
/// `nx2/build.py` enforces its own runtime `MemoryGate` on top of this ceiling.
pub fn default_windows_compile_jobs() -> u32 {
    std::thread::available_parallelism()
        .map(|n| (n.get().min(MAX_JOBS as usize) as u32).max(1))
        .unwrap_or(4)
}

/// Default CPU baseline token recorded in the Windows production cache key.
pub const WINDOWS_DEFAULT_CPU_BASELINE: &str = "x86-64-v3";

/// Default number of last-good rollback generations retained alongside `active`.
pub const WINDOWS_DEFAULT_KEEP_ROLLBACKS: usize = 2;

/// Default maximum total disk bytes retained under the Windows game generation root (64 GiB).
pub const WINDOWS_DEFAULT_MAX_GAME_ROOT_BYTES: u64 = 64 * 1024 * 1024 * 1024;

const TOLERATED_DIRS: [&str; 10] = [
    "romfs",
    "cache",
    ".relink_exefs",
    "mods",
    "wheel",
    "prompts",
    "vcrt",
    "teleport_pictures",
    "screenshots",
    "user",
];
const MAX_DYNAMIC_FFMPEG_SIDECARS: usize = 16;
const SCRATCH_NAME: &str = "scratch";
const LOG_NAME: &str = "worker.log";
const MAX_JOBS: u32 = 64;
const MAX_LOG_BYTES: u64 = 512 * 1024;

const MAX_RENDERER_MANIFEST_BYTES: usize = 4096;
const MAX_GAME_MANIFEST_BYTES: usize = 8192;
const MAX_GAME_KEY_RECEIPT_BYTES: usize = 512;
const MAX_RELINK_EXE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_RELINK_VK_DLL_BYTES: u64 = 512 * 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_SIDECAR_BYTES: u64 = 2 * 1024 * 1024 * 1024;

const MAX_TOLERATED_ENTRIES: usize = 500_000;
const MAX_TOLERATED_DEPTH: usize = 64;
const MAX_OVERLAY_ENTRIES: usize = 100_000;
const MAX_OVERLAY_DEPTH: usize = 32;
const MAX_RETENTION_SCAN_ENTRIES: usize = 1024;

const IMAGE_DOS_SIGNATURE: &[u8; 2] = b"MZ";
const IMAGE_NT_SIGNATURE: &[u8; 4] = b"PE\0\0";
const IMAGE_FILE_MACHINE_AMD64: u16 = 0x8664;
const IMAGE_FILE_EXECUTABLE_IMAGE: u16 = 0x0002;
const IMAGE_FILE_LARGE_ADDRESS_AWARE: u16 = 0x0020;
const IMAGE_FILE_DLL: u16 = 0x2000;
const IMAGE_NT_OPTIONAL_HDR64_MAGIC: u16 = 0x020B;
const MAX_PE_HEADER_OFFSET: u64 = 16 * 1024 * 1024;
const MIN_PE32_PLUS_OPTIONAL_HEADER_SIZE: u16 = 112;
const MAX_PE_OPTIONAL_HEADER_SIZE: u16 = 4096;
const MAX_PE_SECTIONS: u16 = 256;
const PE_SECTION_HEADER_SIZE: usize = 40;

// ---------------------------------------------------------------------------
// PE32+ (`x86_64`) role verifier and minimal authored fixture builder
// ---------------------------------------------------------------------------

/// Expected role of a Windows `x86_64` PE32+ binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowsPeRole {
    /// Standalone Windows executable (`IMAGE_FILE_EXECUTABLE_IMAGE` set, `IMAGE_FILE_DLL` clear).
    Executable,
    /// Dynamic-link library (`IMAGE_FILE_EXECUTABLE_IMAGE` and `IMAGE_FILE_DLL` both set).
    Dll,
}

/// Validates that `path` is a regular, non-symlink/non-reparse Windows `x86_64` `PE32+`
/// executable or DLL matching `role`.
pub fn validate_windows_pe(path: &Path, role: WindowsPeRole) -> Result<(), VerifyError> {
    let mut file = open_regular_file(path)?;
    let file_size = file.metadata()?.len();
    if file_size < 0x40 + 24 + u64::from(MIN_PE32_PLUS_OPTIONAL_HEADER_SIZE) {
        return Err(VerifyError::InvalidWindowsPe(
            "file is smaller than PE32+ headers",
        ));
    }

    let mut dos = [0_u8; 0x40];
    file.read_exact(&mut dos)?;
    if &dos[0..2] != IMAGE_DOS_SIGNATURE {
        return Err(VerifyError::InvalidWindowsPe("MZ DOS magic is missing"));
    }
    let e_lfanew = u32::from_le_bytes([dos[0x3C], dos[0x3D], dos[0x3E], dos[0x3F]]);
    let pe_offset = u64::from(e_lfanew);
    if !(0x40..=MAX_PE_HEADER_OFFSET).contains(&pe_offset) {
        return Err(VerifyError::InvalidWindowsPe(
            "PE header offset e_lfanew is out of bounds",
        ));
    }
    let opt_offset = pe_offset
        .checked_add(24)
        .ok_or(VerifyError::InvalidWindowsPe("PE header offset overflow"))?;
    if opt_offset > file_size {
        return Err(VerifyError::InvalidWindowsPe("PE COFF header is truncated"));
    }

    file.seek(SeekFrom::Start(pe_offset))?;
    let mut nt_coff = [0_u8; 24];
    file.read_exact(&mut nt_coff)?;
    if &nt_coff[0..4] != IMAGE_NT_SIGNATURE {
        return Err(VerifyError::InvalidWindowsPe("PE signature is missing"));
    }
    let coff = &nt_coff[4..24];
    let machine = u16::from_le_bytes([coff[0], coff[1]]);
    if machine != IMAGE_FILE_MACHINE_AMD64 {
        return Err(VerifyError::InvalidWindowsPe(
            "expected x86_64 (AMD64) PE machine",
        ));
    }
    let num_sections = u16::from_le_bytes([coff[2], coff[3]]);
    if num_sections == 0 || num_sections > MAX_PE_SECTIONS {
        return Err(VerifyError::InvalidWindowsPe("PE section count is invalid"));
    }
    let opt_size = u16::from_le_bytes([coff[16], coff[17]]);
    if !(MIN_PE32_PLUS_OPTIONAL_HEADER_SIZE..=MAX_PE_OPTIONAL_HEADER_SIZE).contains(&opt_size) {
        return Err(VerifyError::InvalidWindowsPe(
            "PE32+ optional header size is invalid",
        ));
    }
    let characteristics = u16::from_le_bytes([coff[18], coff[19]]);
    if characteristics & IMAGE_FILE_EXECUTABLE_IMAGE == 0 {
        return Err(VerifyError::InvalidWindowsPe(
            "PE image is not marked executable",
        ));
    }
    let is_dll = (characteristics & IMAGE_FILE_DLL) != 0;
    match role {
        WindowsPeRole::Executable if is_dll => {
            return Err(VerifyError::InvalidWindowsPe(
                "expected Windows executable, found DLL",
            ));
        }
        WindowsPeRole::Dll if !is_dll => {
            return Err(VerifyError::InvalidWindowsPe(
                "expected Windows DLL, found executable",
            ));
        }
        _ => {}
    }

    let sec_offset =
        opt_offset
            .checked_add(u64::from(opt_size))
            .ok_or(VerifyError::InvalidWindowsPe(
                "optional header extent overflow",
            ))?;
    let sec_table_bytes = u64::from(num_sections)
        .checked_mul(PE_SECTION_HEADER_SIZE as u64)
        .ok_or(VerifyError::InvalidWindowsPe(
            "section table byte count overflow",
        ))?;
    let sec_table_end =
        sec_offset
            .checked_add(sec_table_bytes)
            .ok_or(VerifyError::InvalidWindowsPe(
                "section table extent overflow",
            ))?;
    if sec_table_end > file_size {
        return Err(VerifyError::InvalidWindowsPe(
            "optional header or section table is truncated",
        ));
    }

    let mut opt = vec![0_u8; usize::from(opt_size)];
    file.read_exact(&mut opt)?;
    let magic = u16::from_le_bytes([opt[0], opt[1]]);
    if magic != IMAGE_NT_OPTIONAL_HDR64_MAGIC {
        return Err(VerifyError::InvalidWindowsPe(
            "expected 64-bit PE32+ optional header magic",
        ));
    }
    let section_alignment = u32::from_le_bytes([opt[32], opt[33], opt[34], opt[35]]);
    let file_alignment = u32::from_le_bytes([opt[36], opt[37], opt[38], opt[39]]);
    if file_alignment == 0
        || !file_alignment.is_power_of_two()
        || section_alignment < file_alignment
        || !section_alignment.is_power_of_two()
    {
        return Err(VerifyError::InvalidWindowsPe(
            "PE32+ alignment fields are invalid",
        ));
    }
    let size_of_image = u32::from_le_bytes([opt[56], opt[57], opt[58], opt[59]]);
    let size_of_headers = u32::from_le_bytes([opt[60], opt[61], opt[62], opt[63]]);
    if size_of_headers == 0
        || u64::from(size_of_headers) > file_size
        || sec_table_end > u64::from(size_of_headers)
        || size_of_image < size_of_headers
    {
        return Err(VerifyError::InvalidWindowsPe(
            "PE32+ image or header size is invalid",
        ));
    }
    let subsystem = u16::from_le_bytes([opt[68], opt[69]]);
    if subsystem == 0 {
        return Err(VerifyError::InvalidWindowsPe("PE32+ subsystem is invalid"));
    }
    let num_rva_and_sizes = u32::from_le_bytes([opt[108], opt[109], opt[110], opt[111]]);
    let dir_bytes = u64::from(num_rva_and_sizes)
        .checked_mul(8)
        .and_then(|b| b.checked_add(u64::from(MIN_PE32_PLUS_OPTIONAL_HEADER_SIZE)))
        .ok_or(VerifyError::InvalidWindowsPe(
            "data directory size overflow",
        ))?;
    if num_rva_and_sizes > 64 || dir_bytes > u64::from(opt_size) {
        return Err(VerifyError::InvalidWindowsPe(
            "data directory count exceeds optional header",
        ));
    }

    let mut sections = vec![0_u8; sec_table_bytes as usize];
    file.read_exact(&mut sections)?;
    for section in sections.as_chunks::<PE_SECTION_HEADER_SIZE>().0 {
        let virtual_size = u32::from_le_bytes([section[8], section[9], section[10], section[11]]);
        let virtual_addr = u32::from_le_bytes([section[12], section[13], section[14], section[15]]);
        let raw_size = u32::from_le_bytes([section[16], section[17], section[18], section[19]]);
        let raw_ptr = u32::from_le_bytes([section[20], section[21], section[22], section[23]]);
        if raw_size > 0 {
            let raw_end = u64::from(raw_ptr)
                .checked_add(u64::from(raw_size))
                .ok_or(VerifyError::InvalidWindowsPe("section raw extent overflow"))?;
            if u64::from(raw_ptr) < sec_table_end || raw_end > file_size {
                return Err(VerifyError::InvalidWindowsPe(
                    "section raw data is out of bounds",
                ));
            }
        }
        let virt_span = virtual_size.max(raw_size);
        if virt_span > 0 {
            let virt_end = u64::from(virtual_addr)
                .checked_add(u64::from(virtual_size))
                .ok_or(VerifyError::InvalidWindowsPe(
                    "section virtual extent overflow",
                ))?;
            if virt_end > u64::from(size_of_image) {
                return Err(VerifyError::InvalidWindowsPe(
                    "section virtual extent exceeds SizeOfImage",
                ));
            }
        }
    }
    Ok(())
}

/// Constructs an authored, game-free minimal 1024-byte `x86_64` `PE32+` binary (`.exe` when
/// `is_dll == false`, `.dll` when `is_dll == true`) for clean-room unit and integration tests.
pub fn minimal_pe32_plus_x64_bytes(is_dll: bool) -> Vec<u8> {
    let mut bytes = vec![0_u8; 0x400];
    // DOS header (`0x00..0x40`).
    bytes[0..2].copy_from_slice(IMAGE_DOS_SIGNATURE);
    bytes[0x3C..0x40].copy_from_slice(&0x40_u32.to_le_bytes());

    // PE signature (`0x40..0x44`).
    bytes[0x40..0x44].copy_from_slice(IMAGE_NT_SIGNATURE);

    // COFF file header (`0x44..0x58`).
    bytes[0x44..0x46].copy_from_slice(&IMAGE_FILE_MACHINE_AMD64.to_le_bytes());
    bytes[0x46..0x48].copy_from_slice(&1_u16.to_le_bytes()); // NumberOfSections = 1
    bytes[0x54..0x56].copy_from_slice(&240_u16.to_le_bytes()); // SizeOfOptionalHeader = 240
    let mut characteristics = IMAGE_FILE_EXECUTABLE_IMAGE | IMAGE_FILE_LARGE_ADDRESS_AWARE;
    if is_dll {
        characteristics |= IMAGE_FILE_DLL;
    }
    bytes[0x56..0x58].copy_from_slice(&characteristics.to_le_bytes());

    // PE32+ optional header (`0x58..0x148`, 240 bytes).
    let opt = 0x58;
    bytes[opt..opt + 2].copy_from_slice(&IMAGE_NT_OPTIONAL_HDR64_MAGIC.to_le_bytes());
    bytes[opt + 2] = 14; // MajorLinkerVersion
    bytes[opt + 4..opt + 8].copy_from_slice(&0x200_u32.to_le_bytes()); // SizeOfCode
    bytes[opt + 16..opt + 20].copy_from_slice(&0x1000_u32.to_le_bytes()); // AddressOfEntryPoint
    bytes[opt + 20..opt + 24].copy_from_slice(&0x1000_u32.to_le_bytes()); // BaseOfCode
    let image_base: u64 = if is_dll {
        0x0000_0001_8000_0000
    } else {
        0x0000_0001_4000_0000
    };
    bytes[opt + 24..opt + 32].copy_from_slice(&image_base.to_le_bytes());
    bytes[opt + 32..opt + 36].copy_from_slice(&0x1000_u32.to_le_bytes()); // SectionAlignment
    bytes[opt + 36..opt + 40].copy_from_slice(&0x200_u32.to_le_bytes()); // FileAlignment
    bytes[opt + 40..opt + 42].copy_from_slice(&6_u16.to_le_bytes()); // MajorOperatingSystemVersion
    bytes[opt + 48..opt + 50].copy_from_slice(&6_u16.to_le_bytes()); // MajorSubsystemVersion
    bytes[opt + 56..opt + 60].copy_from_slice(&0x2000_u32.to_le_bytes()); // SizeOfImage
    bytes[opt + 60..opt + 64].copy_from_slice(&0x200_u32.to_le_bytes()); // SizeOfHeaders
    bytes[opt + 68..opt + 70].copy_from_slice(&3_u16.to_le_bytes()); // IMAGE_SUBSYSTEM_WINDOWS_CUI
    bytes[opt + 70..opt + 72].copy_from_slice(&0x8160_u16.to_le_bytes()); // DllCharacteristics
    bytes[opt + 108..opt + 112].copy_from_slice(&16_u32.to_le_bytes()); // NumberOfRvaAndSizes

    // Single `.text` section header (`0x148..0x170`, 40 bytes).
    let sec = 0x148;
    bytes[sec..sec + 6].copy_from_slice(b".text\0");
    bytes[sec + 8..sec + 12].copy_from_slice(&16_u32.to_le_bytes()); // VirtualSize
    bytes[sec + 12..sec + 16].copy_from_slice(&0x1000_u32.to_le_bytes()); // VirtualAddress
    bytes[sec + 16..sec + 20].copy_from_slice(&0x200_u32.to_le_bytes()); // SizeOfRawData
    bytes[sec + 20..sec + 24].copy_from_slice(&0x200_u32.to_le_bytes()); // PointerToRawData
    bytes[sec + 36..sec + 40].copy_from_slice(&0x6000_0020_u32.to_le_bytes()); // CODE | EXEC | READ

    // Raw `.text` payload (`0x200..0x400`): single `ret` instruction (`0xC3`).
    bytes[0x200] = 0xC3;
    bytes
}

// ---------------------------------------------------------------------------
// Path normalization & verbatim `\\?\` stripping helpers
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

fn validate_python_and_tool_paths(
    python: &Path,
    tool_path: &[PathBuf],
    mingw_root: Option<&Path>,
    ffmpeg_prefix: Option<&Path>,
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
    if let Some(mingw) = mingw_root {
        require_dir(
            mingw,
            "mingw_root must be an absolute non-symlink directory",
        )?;
    }
    if let Some(ffmpeg) = ffmpeg_prefix {
        require_dir(
            ffmpeg,
            "ffmpeg_prefix must be an absolute non-symlink directory",
        )?;
    }
    Ok(python)
}

fn copy_overlay_tree(src: &Path, dst: &Path) -> Result<(), BuildError> {
    let src_meta = fs::symlink_metadata(src)?;
    if metadata_is_symlink_or_reparse(&src_meta) || !src_meta.file_type().is_dir() {
        return Err(invalid(
            "overlay source must be a real non-symlink directory",
        ));
    }
    ensure_real_overlay_dir(dst)?;
    let mut stack = vec![(src.to_path_buf(), dst.to_path_buf(), 0_usize)];
    let mut entries = 0_usize;
    while let Some((cur_src, cur_dst, depth)) = stack.pop() {
        if depth > MAX_OVERLAY_DEPTH {
            return Err(invalid("overlay directory nesting exceeds bound"));
        }
        for entry in fs::read_dir(&cur_src)? {
            let entry = entry?;
            entries += 1;
            if entries > MAX_OVERLAY_ENTRIES {
                return Err(invalid("overlay entry count exceeds bound"));
            }
            let entry_path = entry.path();
            let meta = fs::symlink_metadata(&entry_path)?;
            if metadata_is_symlink_or_reparse(&meta) {
                return Err(invalid(
                    "overlay tree must not contain symlinks or reparse points",
                ));
            }
            let target = cur_dst.join(entry.file_name());
            if meta.file_type().is_dir() {
                ensure_real_overlay_dir(&target)?;
                stack.push((entry_path, target, depth + 1));
            } else if meta.file_type().is_file() {
                if let Ok(existing) = fs::symlink_metadata(&target) {
                    if metadata_is_symlink_or_reparse(&existing) || !existing.file_type().is_file()
                    {
                        return Err(invalid(
                            "overlay destination collides with a symlink or non-file",
                        ));
                    }
                }
                let mut reader = open_regular_file(&entry_path)?;
                let mut writer = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&target)?;
                io::copy(&mut reader, &mut writer)?;
            } else {
                return Err(invalid("overlay tree contains a non-regular entry"));
            }
        }
    }
    Ok(())
}

fn ensure_real_overlay_dir(dir: &Path) -> Result<(), BuildError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                return Err(invalid(
                    "overlay destination directory is a symlink, reparse point, or non-directory",
                ));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dir)?;
            let meta = fs::symlink_metadata(dir)?;
            if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                return Err(invalid(
                    "created overlay directory resolved to a symlink or reparse point",
                ));
            }
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

fn cpm_has_windows_ffmpeg(cpm: &Path) -> bool {
    let ff_root = cpm.join("ffmpeg");
    let Ok(root_meta) = fs::symlink_metadata(&ff_root) else {
        return false;
    };
    if metadata_is_symlink_or_reparse(&root_meta) || !root_meta.file_type().is_dir() {
        return false;
    }
    let Ok(entries) = fs::read_dir(&ff_root) else {
        return false;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if name.contains("linux") {
            continue;
        }
        let sub = entry.path();
        let Ok(sub_meta) = fs::symlink_metadata(&sub) else {
            continue;
        };
        if metadata_is_symlink_or_reparse(&sub_meta) || !sub_meta.file_type().is_dir() {
            continue;
        }
        let lib_dir = sub.join("lib");
        let Ok(lib_meta) = fs::symlink_metadata(&lib_dir) else {
            continue;
        };
        if metadata_is_symlink_or_reparse(&lib_meta) || !lib_meta.file_type().is_dir() {
            continue;
        }
        let all_libs = ["avcodec", "avutil", "swresample", "swscale"]
            .iter()
            .all(|lib| {
                [
                    format!("{lib}.lib"),
                    format!("lib{lib}.a"),
                    format!("lib{lib}.dll.a"),
                ]
                .iter()
                .any(|cand| {
                    fs::symlink_metadata(lib_dir.join(cand)).is_ok_and(|m| {
                        !metadata_is_symlink_or_reparse(&m) && m.file_type().is_file()
                    })
                })
            });
        if all_libs {
            return true;
        }
    }
    false
}

/// On Windows, `nx2/build.py` ignores `RELINK_FFMPEG` and searches `RX_CPM/ffmpeg/<subdir>/`
/// (non-linux `<subdir>` with `lib/`). When `ffmpeg_prefix` is supplied and `cpm` lacks that
/// tree, stages a combined read-write copy of `cpm` plus `<ffmpeg_prefix>/{include,lib,bin}`
/// under `<scratch>/cpm/ffmpeg/win64/` so caller-owned `spec.cpm` remains untouched.
fn prepare_effective_cpm(
    cpm: &Path,
    ffmpeg: Option<&Path>,
    scratch: &Path,
) -> Result<PathBuf, BuildError> {
    let Some(ff) = ffmpeg else {
        return Ok(cpm.to_path_buf());
    };
    if cpm_has_windows_ffmpeg(cpm) {
        return Ok(cpm.to_path_buf());
    }
    let scratch_cpm = scratch.join("cpm");
    copy_overlay_tree(cpm, &scratch_cpm)?;
    let win64_dst = scratch_cpm.join("ffmpeg").join("win64");
    ensure_real_overlay_dir(&win64_dst)?;
    for sub in ["include", "lib", "bin"] {
        let src_sub = ff.join(sub);
        match fs::symlink_metadata(&src_sub) {
            Ok(meta) => {
                if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                    return Err(invalid(
                        "ffmpeg_prefix subdirectory must be a real non-symlink directory",
                    ));
                }
                copy_overlay_tree(&src_sub, &win64_dst.join(sub))?;
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(scratch_cpm)
}

fn build_windows_worker_env(
    tool_path: &[PathBuf],
    cpm: &Path,
    scratch: &Path,
    mingw_root: Option<&Path>,
    ffmpeg_prefix: Option<&Path>,
    vk_only: bool,
    upscaling: Option<oot_contracts::UpscalerCapability>,
) -> Result<Vec<(OsString, OsString)>, BuildError> {
    let mut cleaned_tools = Vec::with_capacity(tool_path.len() + 2);
    for dir in tool_path {
        let norm = normalize_absolute_no_parent(
            dir,
            "tool_path entries must be absolute paths without '..'",
        )?;
        cleaned_tools.push(strip_windows_verbatim_prefix(&norm));
    }

    #[cfg(windows)]
    let system_root = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("SYSTEMROOT"))
        .filter(|val| {
            !val.as_encoded_bytes()
                .iter()
                .any(|b| matches!(b, 0 | b'\r' | b'\n'))
        });

    #[cfg(windows)]
    if let Some(ref sysroot) = system_root {
        let sysroot_path = strip_windows_verbatim_prefix(Path::new(sysroot));
        for extra in [
            sysroot_path.join("System32"),
            sysroot_path
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0"),
        ] {
            if !cleaned_tools.contains(&extra) {
                cleaned_tools.push(extra);
            }
        }
    }

    let joined_path = std::env::join_paths(&cleaned_tools)
        .map_err(|_| invalid("tool_path contains an unjoinable PATH entry"))?;

    let scratch_clean = strip_windows_verbatim_prefix(scratch);
    let temp_dir = scratch_clean.join("temp");
    let local_app_data = scratch_clean.join("localappdata");
    let user_profile = scratch_clean.join("userprofile");
    let cpm_clean = strip_windows_verbatim_prefix(cpm);

    let mut env: Vec<(OsString, OsString)> = vec![
        ("PATH".into(), joined_path),
        ("RX_TARGET".into(), "windows".into()),
        ("RX_RELEASE".into(), "1".into()),
        ("RELINK_VK_PREBUILT_OFF".into(), "1".into()),
        ("RX_CPM".into(), cpm_clean.into_os_string()),
        ("RELINK_VERSION".into(), WINDOWS_RELINK_VERSION.into()),
        ("PYTHONDONTWRITEBYTECODE".into(), "1".into()),
        ("TEMP".into(), temp_dir.clone().into_os_string()),
        ("TMP".into(), temp_dir.clone().into_os_string()),
        ("TMPDIR".into(), temp_dir.into_os_string()),
        ("LOCALAPPDATA".into(), local_app_data.into_os_string()),
        ("USERPROFILE".into(), user_profile.clone().into_os_string()),
        ("HOME".into(), user_profile.into_os_string()),
    ];

    if vk_only {
        env.push(("RX_VK_ONLY".into(), "1".into()));
        env.push((
            "OOT_WORK".into(),
            scratch_clean.join("work").into_os_string(),
        ));
    }
    if let Some(mingw) = mingw_root {
        let mingw_clean = strip_windows_verbatim_prefix(mingw);
        env.push(("RELINK_MINGW".into(), mingw_clean.into_os_string()));
    }
    if let Some(ffmpeg) = ffmpeg_prefix {
        let ffmpeg_clean = strip_windows_verbatim_prefix(ffmpeg);
        env.push(("RELINK_FFMPEG".into(), ffmpeg_clean.into_os_string()));
    }
    match upscaling {
        None => {}
        Some(oot_contracts::UpscalerCapability::FsrVulkan) => {
            env.push(("RX_VK_FSR_ENABLE".into(), "1".into()));
        }
        Some(
            oot_contracts::UpscalerCapability::MetalFxSpatial
            | oot_contracts::UpscalerCapability::MetalFxTemporal,
        ) => {
            return Err(invalid(
                "Windows Vulkan build does not support MetalFX upscaling",
            ));
        }
    }

    #[cfg(windows)]
    {
        if let Some(sysroot) = system_root {
            env.push(("SystemRoot".into(), sysroot.clone()));
            env.push(("SYSTEMROOT".into(), sysroot));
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

    debug_assert!(!env
        .iter()
        .any(|(k, _)| k.to_string_lossy() == "RELINK_NGX_SDK"));
    Ok(env)
}

// ---------------------------------------------------------------------------
// Standalone Windows renderer (`relink_vk.dll`) build & verification
// ---------------------------------------------------------------------------

/// Build specification for the game-free Windows standalone renderer (`relink_vk.dll`).
#[derive(Debug, Clone)]
pub struct WindowsRendererBuildSpec {
    /// Staged, patched ProjectReLink source tree (absolute).
    pub source: PathBuf,
    /// Prepared SHA-pinned `RX_CPM` directory (absolute).
    pub cpm: PathBuf,
    /// Absolute path of the Python 3 executable.
    pub python: PathBuf,
    /// Explicit tool directories placed on `PATH`.
    pub tool_path: Vec<PathBuf>,
    /// Optional `llvm-mingw` root passed via `RELINK_MINGW`.
    pub mingw_root: Option<PathBuf>,
    /// Optional Windows FFmpeg prefix directory staged into `<scratch>/cpm/ffmpeg/win64/` when missing from `cpm`.
    pub ffmpeg_prefix: Option<PathBuf>,
    /// Optional `third_party` runtime assets overlay staged into `<source>/third_party/`.
    pub third_party_overlay: Option<PathBuf>,
    /// Parallel compile jobs (`1..=64`).
    pub jobs: u32,
    /// Maximum wall-clock duration permitted for the renderer build.
    pub deadline: Duration,
    /// Optional U13 upscaler build hook (`Some(UpscalerCapability::FsrVulkan)` on Windows).
    pub upscaling: Option<oot_contracts::UpscalerCapability>,
}

impl WindowsRendererBuildSpec {
    /// Creates a Windows renderer build specification with `default_windows_compile_jobs()` and a 1-hour deadline.
    pub fn new(source: PathBuf, cpm: PathBuf, python: PathBuf, tool_path: Vec<PathBuf>) -> Self {
        Self {
            source,
            cpm,
            python,
            tool_path,
            mingw_root: None,
            ffmpeg_prefix: None,
            third_party_overlay: None,
            jobs: default_windows_compile_jobs(),
            deadline: Duration::from_secs(3600),
            upscaling: None,
        }
    }

    /// Sets an explicit `llvm-mingw` root directory (`RELINK_MINGW`).
    pub fn with_mingw_root(mut self, mingw_root: PathBuf) -> Self {
        self.mingw_root = Some(mingw_root);
        self
    }

    /// Sets an explicit Windows FFmpeg prefix directory.
    pub fn with_ffmpeg_prefix(mut self, ffmpeg_prefix: PathBuf) -> Self {
        self.ffmpeg_prefix = Some(ffmpeg_prefix);
        self
    }

    /// Sets an optional `third_party` runtime assets overlay directory.
    pub fn with_third_party_overlay(mut self, dir: PathBuf) -> Self {
        self.third_party_overlay = Some(dir);
        self
    }

    /// Enables or disables an optional U13 upscaler build hook on this Windows renderer spec.
    pub fn with_upscaling(mut self, upscaling: Option<oot_contracts::UpscalerCapability>) -> Self {
        self.upscaling = upscaling;
        self
    }
}

/// Verified metadata record of a published Windows `relink_vk.dll` renderer generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsRendererRecord {
    pub format_version: u32,
    pub artifact_id: String,
    pub size: u64,
    pub sha256: String,
}

fn bad_renderer_manifest(reason: &'static str) -> VerifyError {
    VerifyError::InvalidSharedLibraryManifest(reason)
}

fn measure_windows_renderer(dir: &Path) -> Result<WindowsRendererRecord, VerifyError> {
    let dll_path = dir.join(WINDOWS_RELINK_VK_DLL_NAME);
    validate_windows_pe(&dll_path, WindowsPeRole::Dll)?;
    let (size, sha256) = hash_limited(open_regular_file(&dll_path)?, MAX_RELINK_VK_DLL_BYTES)?;
    Ok(WindowsRendererRecord {
        format_version: 1,
        artifact_id: WINDOWS_RELINK_RENDERER_ARTIFACT_ID.to_owned(),
        size,
        sha256,
    })
}

fn render_renderer_manifest(record: &WindowsRendererRecord) -> String {
    format!(
        "format_version={}\nartifact_id={}\nrelink_vk_size={}\nrelink_vk_sha256={}\n",
        record.format_version, record.artifact_id, record.size, record.sha256,
    )
}

fn write_renderer_manifest(dir: &Path, record: &WindowsRendererRecord) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dir.join(MANIFEST_NAME))?;
    file.write_all(render_renderer_manifest(record).as_bytes())?;
    file.sync_all()
}

fn parse_renderer_manifest(dir: &Path) -> Result<WindowsRendererRecord, VerifyError> {
    let bytes = read_bounded_text(&dir.join(MANIFEST_NAME), MAX_RENDERER_MANIFEST_BYTES)?;
    let text =
        std::str::from_utf8(&bytes).map_err(|_| bad_renderer_manifest("manifest is not UTF-8"))?;
    if !text.ends_with('\n') {
        return Err(bad_renderer_manifest("missing final newline"));
    }
    let lines: Vec<&str> = text.split_terminator('\n').collect();
    if lines.len() != 4
        || lines[0] != "format_version=1"
        || lines[1] != format!("artifact_id={WINDOWS_RELINK_RENDERER_ARTIFACT_ID}")
    {
        return Err(bad_renderer_manifest("manifest fields are invalid"));
    }
    let size_text = lines[2]
        .strip_prefix("relink_vk_size=")
        .ok_or(bad_renderer_manifest("manifest fields are invalid"))?;
    let size: u64 = size_text
        .parse()
        .map_err(|_| bad_renderer_manifest("size is invalid"))?;
    if size.to_string() != size_text {
        return Err(bad_renderer_manifest("size is not canonical"));
    }
    let sha256 = lines[3]
        .strip_prefix("relink_vk_sha256=")
        .ok_or(bad_renderer_manifest("manifest fields are invalid"))?;
    if !valid_hex(sha256, 64) {
        return Err(bad_renderer_manifest("digest is invalid"));
    }
    Ok(WindowsRendererRecord {
        format_version: 1,
        artifact_id: WINDOWS_RELINK_RENDERER_ARTIFACT_ID.to_owned(),
        size,
        sha256: sha256.to_owned(),
    })
}

/// Verifies an immutable Windows standalone renderer generation (`relink_vk.dll` + `artifact.manifest`).
pub fn verify_windows_relink_renderer_generation(
    generation: &Path,
) -> Result<WindowsRendererRecord, VerifyError> {
    let generation =
        normalize_verify_path(generation, VerifyError::UnexpectedSharedLibraryEntries)?;
    let gen_meta = fs::symlink_metadata(&generation)?;
    if metadata_is_symlink_or_reparse(&gen_meta) || !gen_meta.file_type().is_dir() {
        return Err(VerifyError::UnexpectedSharedLibraryEntries);
    }
    let mut seen = BTreeSet::new();
    for entry in fs::read_dir(&generation)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| VerifyError::UnexpectedSharedLibraryEntries)?;
        let meta = fs::symlink_metadata(entry.path())?;
        if metadata_is_symlink_or_reparse(&meta)
            || !meta.file_type().is_file()
            || ![WINDOWS_RELINK_VK_DLL_NAME, MANIFEST_NAME].contains(&name.as_str())
        {
            return Err(VerifyError::UnexpectedSharedLibraryEntries);
        }
        seen.insert(name);
    }
    if seen.len() != 2 {
        return Err(VerifyError::UnexpectedSharedLibraryEntries);
    }
    let expected = parse_renderer_manifest(&generation)?;
    let actual = measure_windows_renderer(&generation)?;
    if actual.size != expected.size {
        return Err(VerifyError::SizeMismatch {
            expected: expected.size,
            actual: actual.size,
        });
    }
    if actual.sha256 != expected.sha256 {
        return Err(VerifyError::DigestMismatch);
    }
    Ok(expected)
}

/// Builds and atomically publishes a game-free Windows `relink_vk.dll` generation under `output_root`.
pub fn build_windows_relink_renderer<F>(
    spec: &WindowsRendererBuildSpec,
    output_root: &Path,
    mut cancelled: F,
) -> Result<PathBuf, BuildError>
where
    F: FnMut() -> bool,
{
    check_cancelled(&mut cancelled)?;
    if spec.jobs == 0 || spec.jobs > MAX_JOBS {
        return Err(invalid("jobs must be 1 to 64"));
    }
    let source = require_dir(&spec.source, "source must be an absolute directory")?;
    let cpm = require_dir(&spec.cpm, "RX_CPM must be an absolute directory")?;
    require_regular_script(
        &source,
        "nx2",
        "build.py",
        "source has no regular nx2/build.py",
    )?;
    let python = validate_python_and_tool_paths(
        &spec.python,
        &spec.tool_path,
        spec.mingw_root.as_deref(),
        spec.ffmpeg_prefix.as_deref(),
    )?;
    let mingw = match &spec.mingw_root {
        Some(dir) => Some(require_dir(
            dir,
            "mingw_root must be an absolute non-symlink directory",
        )?),
        None => None,
    };
    let ffmpeg = match &spec.ffmpeg_prefix {
        Some(dir) => Some(require_dir(
            dir,
            "ffmpeg_prefix must be an absolute non-symlink directory",
        )?),
        None => None,
    };
    let third_party_overlay = match &spec.third_party_overlay {
        Some(dir) => Some(require_dir(
            dir,
            "third_party_overlay must be an absolute non-symlink directory",
        )?),
        None => None,
    };

    let root = prepare_output_root(output_root)?;
    let (staging, generation) = create_staging_dir(&root)?;
    let generation = strip_windows_verbatim_prefix(&generation);
    let scratch = staging.path().join(SCRATCH_NAME);
    let mut worker_drained = true;

    let outcome = (|| {
        for dir in ["temp", "localappdata", "userprofile", "work"] {
            fs::create_dir_all(scratch.join(dir))?;
        }
        if let Some(tp) = &third_party_overlay {
            copy_overlay_tree(tp, &source.join("third_party"))?;
        }
        let effective_cpm = prepare_effective_cpm(&cpm, ffmpeg.as_deref(), &scratch)?;
        let env = build_windows_worker_env(
            &spec.tool_path,
            &effective_cpm,
            &scratch,
            mingw.as_deref(),
            ffmpeg.as_deref(),
            true,
            spec.upscaling,
        )?;
        let args: Vec<OsString> = vec![
            "-I".into(),
            "-u".into(),
            "nx2/build.py".into(),
            "--standalone".into(),
            "--jobs".into(),
            spec.jobs.to_string().into(),
        ];
        let worker = WorkerSpec {
            program: python,
            args,
            current_dir: source,
            clear_env: true,
            env,
            deadline: spec.deadline,
            log_path: staging.path().join(LOG_NAME),
            max_log_bytes: MAX_LOG_BYTES,
            observer: None,
        };
        let report = match run_worker(&worker, &mut cancelled) {
            Ok(report) => report,
            Err(error) => {
                worker_drained = !matches!(error, BuildError::SharedLibraryWorkerDrain(_));
                return Err(error);
            }
        };
        if !report.status.success() {
            return Err(BuildError::SharedLibraryWorkerFailed {
                status: report.status.code(),
                stderr: report.diagnostics,
            });
        }

        let mut cursor = scratch.join("work");
        for component in ["sa", "build"] {
            cursor.push(component);
            let meta = fs::symlink_metadata(&cursor).map_err(|_| {
                BuildError::UnexpectedOutput("the build did not produce relink_vk.dll".into())
            })?;
            if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
                return Err(BuildError::UnexpectedOutput(
                    "the build output directory is not a real directory".into(),
                ));
            }
        }
        let built = cursor.join(WINDOWS_RELINK_VK_DLL_NAME);
        open_regular_file(&built).map_err(|_| {
            BuildError::UnexpectedOutput("the build did not produce relink_vk.dll".into())
        })?;
        fs::rename(&built, staging.path().join(WINDOWS_RELINK_VK_DLL_NAME))?;
        fs::remove_dir_all(&scratch)?;
        fs::remove_file(staging.path().join(LOG_NAME))?;

        let record = measure_windows_renderer(staging.path())
            .map_err(BuildError::SharedLibraryVerification)?;
        write_renderer_manifest(staging.path(), &record)?;
        verify_windows_relink_renderer_generation(staging.path())
            .map_err(BuildError::SharedLibraryVerification)?;
        check_cancelled(&mut cancelled)?;
        fs::rename(staging.path(), &generation).map_err(BuildError::Publication)?;
        Ok(())
    })();

    if outcome.is_err() && worker_drained {
        let _ = fs::remove_dir_all(staging.path());
    }
    outcome.map(|()| generation)
}

// ---------------------------------------------------------------------------
// Windows game build orchestration (`make_game.py`) and C10 keyed publication
// ---------------------------------------------------------------------------

/// Verified size and SHA-256 digest of one Windows game artifact file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsGameFileRecord {
    pub size: u64,
    pub sha256: String,
}

/// Verified record of a published Windows game install generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsGameArtifactRecord {
    pub format_version: u32,
    pub artifact_id: String,
    pub relink_exe: WindowsGameFileRecord,
    pub relink_vk_dll: WindowsGameFileRecord,
    pub image: WindowsGameFileRecord,
    /// Optional verified sidecar files (`(filename, record)`), sorted lexicographically by filename.
    pub sidecars: Vec<(String, WindowsGameFileRecord)>,
}

/// Verified C10 receipt binding a published Windows game generation to its `AcceptedCopy` digest,
/// `ProductionCacheKey`, and `artifact.manifest` digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsGameKeyReceipt {
    pub format_version: u32,
    pub artifact_id: String,
    pub cache_key: ProductionCacheKey,
    pub accepted_digest: [u8; 32],
    pub manifest_sha256: [u8; 32],
}

/// Combined verified Windows game artifact record and key receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsGameKeyedRecord {
    pub artifact: WindowsGameArtifactRecord,
    pub receipt: WindowsGameKeyReceipt,
}

/// Inputs for building a Windows game install generation via pinned `nx2/make_game.py`.
#[derive(Debug, Clone)]
pub struct WindowsGameBuildSpec {
    /// Staged, patched ProjectReLink source tree (absolute).
    pub source: PathBuf,
    /// Verified extracted copy directory holding `extract.manifest`, `exefs/`, and `romfs/` (absolute).
    pub extracted: PathBuf,
    /// Prepared SHA-pinned `RX_CPM` directory (absolute).
    pub cpm: PathBuf,
    /// Optional Windows `llvm-mingw` root directory passed as `RELINK_MINGW`.
    pub mingw_root: Option<PathBuf>,
    /// Optional Windows FFmpeg prefix directory passed as `RELINK_FFMPEG` and staged into
    /// `<scratch>/cpm/ffmpeg/win64/` when missing from `cpm`.
    pub ffmpeg_prefix: Option<PathBuf>,
    /// Optional `third_party` runtime assets overlay staged into `<source>/third_party/`.
    pub third_party_overlay: Option<PathBuf>,
    /// Optional PGO `work` profile overlay staged into `<source>/work/` and `--work`.
    pub work_profile_overlay: Option<PathBuf>,
    /// Optional persistent build cache directory passed as `--work` to `nx2/make_game.py` so
    /// `lift_kept` and `objcache` survive across rebuilds and `last-worker.log` is preserved on error.
    pub work_cache_dir: Option<PathBuf>,
    /// Absolute path of the Python 3 executable.
    pub python: PathBuf,
    /// Explicit tool directories joined into `PATH`.
    pub tool_path: Vec<PathBuf>,
    /// Parallel compile jobs (`1..=64`).
    pub jobs: u32,
    /// Maximum wall-clock build time.
    pub deadline: Duration,
    /// Pinned ProjectReLink commit SHA-1 (40 lowercase hex).
    pub relink_pin: String,
    /// Canonical patch-series SHA-256 (64 lowercase hex).
    pub patch_series_digest: String,
    /// Validated compiler identity line from toolchain preflight.
    pub compiler: CompilerIdentity,
    /// Validated Windows `x86_64` target triple from toolchain preflight.
    pub target: TargetTriple,
    /// Validated CPU baseline token.
    pub cpu_baseline: CpuBaseline,
    /// Build option tokens recorded in [`ProductionCacheKey`].
    pub build_options: Vec<String>,
    /// Optional U13 upscaler build hook (`Some(UpscalerCapability::FsrVulkan)` on Windows).
    pub upscaling: Option<oot_contracts::UpscalerCapability>,
}

impl WindowsGameBuildSpec {
    /// Constructs a Windows game build specification with `default_windows_compile_jobs()`,
    /// 2-hour deadline, `PROJECT_RELINK_PIN_SHA`, `x86-64-v3` CPU baseline, and R28 release options.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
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
            source,
            extracted,
            cpm,
            mingw_root: None,
            ffmpeg_prefix: None,
            third_party_overlay: None,
            work_profile_overlay: None,
            work_cache_dir: None,
            python,
            tool_path,
            jobs: default_windows_compile_jobs(),
            deadline: Duration::from_secs(7200),
            relink_pin: PROJECT_RELINK_PIN_SHA.to_owned(),
            patch_series_digest,
            compiler,
            target,
            cpu_baseline: CpuBaseline::new(WINDOWS_DEFAULT_CPU_BASELINE)
                .expect("WINDOWS_DEFAULT_CPU_BASELINE must be valid"),
            build_options: vec![
                "RX_TARGET=windows".to_owned(),
                "RX_RELEASE=1".to_owned(),
                "RELINK_VK_PREBUILT_OFF=1".to_owned(),
                format!("RELINK_VERSION={WINDOWS_RELINK_VERSION}"),
            ],
            upscaling: None,
        }
    }

    /// Sets an explicit `llvm-mingw` root directory (`RELINK_MINGW`).
    pub fn with_mingw_root(mut self, mingw_root: PathBuf) -> Self {
        self.mingw_root = Some(mingw_root);
        self
    }

    /// Sets an explicit Windows FFmpeg prefix directory (`RELINK_FFMPEG`).
    pub fn with_ffmpeg_prefix(mut self, ffmpeg_prefix: PathBuf) -> Self {
        self.ffmpeg_prefix = Some(ffmpeg_prefix);
        self
    }

    /// Sets an optional `third_party` runtime assets overlay directory.
    pub fn with_third_party_overlay(mut self, dir: PathBuf) -> Self {
        self.third_party_overlay = Some(dir);
        self
    }

    /// Sets an optional PGO `work` profile overlay directory.
    pub fn with_work_profile_overlay(mut self, dir: PathBuf) -> Self {
        self.work_profile_overlay = Some(dir);
        self
    }

    /// Sets an optional persistent `--work` cache directory for `nx2/make_game.py`.
    pub fn with_work_cache_dir(mut self, dir: PathBuf) -> Self {
        self.work_cache_dir = Some(dir);
        self
    }

    /// Enables or disables an optional U13 upscaler build hook on this Windows game spec.
    pub fn with_upscaling(mut self, upscaling: Option<oot_contracts::UpscalerCapability>) -> Self {
        self.upscaling = upscaling;
        self
    }

    /// Computes the deterministic C10 [`ProductionCacheKey`] for this spec and `accepted`.
    pub fn cache_key(&self, accepted: &AcceptedCopy) -> Result<ProductionCacheKey, CacheKeyError> {
        let options: Vec<&str> = self.build_options.iter().map(String::as_str).collect();
        ProductionCacheKey::compute_with_upscaling(
            &ProductionCacheKeyInputs {
                accepted_copy_digest: accepted.accepted_digest(),
                relink_pin: &self.relink_pin,
                patch_series_digest: &self.patch_series_digest,
                compiler: &self.compiler,
                target: &self.target,
                cpu_baseline: &self.cpu_baseline,
                build_options: &options,
            },
            self.upscaling,
        )
    }
}

/// Builds, verifies, and atomically publishes a keyed Windows game generation under `output_root`.
pub fn build_windows_relink_game<C>(
    spec: &WindowsGameBuildSpec,
    accepted: &AcceptedCopy,
    output_root: &Path,
    cancelled: C,
) -> Result<PathBuf, BuildError>
where
    C: FnMut() -> bool,
{
    let mut ignore_lines = |_: &str| {};
    build_windows_relink_game_with_progress(
        spec,
        accepted,
        output_root,
        &mut ignore_lines,
        cancelled,
    )
}

/// Builds, verifies, and atomically publishes a keyed Windows game generation under `output_root`,
/// streaming every stdout line (including `[RELINK_PROGRESS]`, `@@stage`, and `progress` lines)
/// live to `on_line`.
pub fn build_windows_relink_game_with_progress<F, C>(
    spec: &WindowsGameBuildSpec,
    accepted: &AcceptedCopy,
    output_root: &Path,
    on_line: &mut F,
    mut cancelled: C,
) -> Result<PathBuf, BuildError>
where
    F: FnMut(&str) + ?Sized,
    C: FnMut() -> bool,
{
    // 1. Validate directories, scripts, tool paths, and production cache key inputs.
    check_cancelled(&mut cancelled)?;
    if spec.jobs == 0 || spec.jobs > MAX_JOBS {
        return Err(invalid("jobs must be 1 to 64"));
    }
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
    let python = validate_python_and_tool_paths(
        &spec.python,
        &spec.tool_path,
        spec.mingw_root.as_deref(),
        spec.ffmpeg_prefix.as_deref(),
    )?;
    let mingw = match &spec.mingw_root {
        Some(dir) => Some(require_dir(
            dir,
            "mingw_root must be an absolute non-symlink directory",
        )?),
        None => None,
    };
    let ffmpeg = match &spec.ffmpeg_prefix {
        Some(dir) => Some(require_dir(
            dir,
            "ffmpeg_prefix must be an absolute non-symlink directory",
        )?),
        None => None,
    };
    let third_party_overlay = match &spec.third_party_overlay {
        Some(dir) => Some(require_dir(
            dir,
            "third_party_overlay must be an absolute non-symlink directory",
        )?),
        None => None,
    };
    let work_profile_overlay = match &spec.work_profile_overlay {
        Some(dir) => Some(require_dir(
            dir,
            "work_profile_overlay must be an absolute non-symlink directory",
        )?),
        None => None,
    };
    let work_cache_dir = match &spec.work_cache_dir {
        Some(dir) => {
            if !dir.is_absolute() || dir.as_os_str().is_empty() || has_control_bytes(dir) {
                return Err(invalid(
                    "work_cache_dir must be an absolute non-symlink directory",
                ));
            }
            check_existing_ancestors_not_symlink(dir, "work_cache_dir")
                .map_err(|_| invalid("work_cache_dir must be an absolute non-symlink directory"))?;
            fs::create_dir_all(dir)?;
            Some(require_dir(
                dir,
                "work_cache_dir must be an absolute non-symlink directory",
            )?)
        }
        None => None,
    };

    let cache_key = spec.cache_key(accepted).map_err(BuildError::CacheKey)?;

    // 2. C10: Re-verify extracted ExeFS/RomFS tree against `accepted` before starting any worker.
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

    // 3. Run `python -I -u nx2/make_game.py` in a contained worker while streaming stdout lines.
    let outcome = (|| {
        for dir in ["temp", "localappdata", "userprofile", "work", "out"] {
            fs::create_dir_all(scratch.join(dir))?;
        }
        let effective_work_dir = work_cache_dir
            .clone()
            .unwrap_or_else(|| scratch.join("work"));
        if let Some(tp) = &third_party_overlay {
            copy_overlay_tree(tp, &source.join("third_party"))?;
        }
        if let Some(wp) = &work_profile_overlay {
            copy_overlay_tree(wp, &source.join("work"))?;
            copy_overlay_tree(wp, &effective_work_dir)?;
        }
        let effective_cpm = prepare_effective_cpm(&cpm, ffmpeg.as_deref(), &scratch)?;
        let env = build_windows_worker_env(
            &spec.tool_path,
            &effective_cpm,
            &scratch,
            mingw.as_deref(),
            ffmpeg.as_deref(),
            false,
            spec.upscaling,
        )?;
        let extracted_clean = strip_windows_verbatim_prefix(&extracted);
        let scratch_clean = strip_windows_verbatim_prefix(&scratch);
        let work_clean = strip_windows_verbatim_prefix(&effective_work_dir);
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
            work_clean.into_os_string(),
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
        if let Some(ref cache_dir) = work_cache_dir {
            let log_src = staging.path().join(LOG_NAME);
            if let Ok(meta) = fs::symlink_metadata(&log_src) {
                if !metadata_is_symlink_or_reparse(&meta) && meta.file_type().is_file() {
                    let _ = fs::copy(&log_src, cache_dir.join("last-worker.log"));
                }
            }
        }
        if !report.status.success() {
            return Err(BuildError::GameWorkerFailed {
                status: report.status.code(),
                stderr: report.diagnostics,
            });
        }

        // 4. Move verified outputs from `<scratch>/out` into staging, rejecting symlinks/reparse
        // points and unallowlisted files, then clean scratch/log and publish keyed generation.
        let scratch_out = scratch.join("out");
        let out_meta = fs::symlink_metadata(&scratch_out).map_err(|_| {
            BuildError::UnexpectedOutput("the build output directory is missing".into())
        })?;
        if metadata_is_symlink_or_reparse(&out_meta) || !out_meta.file_type().is_dir() {
            return Err(BuildError::UnexpectedOutput(
                "the build output directory is not a real directory".into(),
            ));
        }

        for required in [
            WINDOWS_RELINK_EXE_NAME,
            WINDOWS_RELINK_VK_DLL_NAME,
            WINDOWS_IMAGE_BIN_NAME,
        ] {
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
                record_unexpected_entry(work_cache_dir.as_deref(), "non-utf8-entry");
                return Err(BuildError::GameVerification(
                    VerifyError::UnexpectedGameEntries,
                ));
            };
            let is_required = matches!(
                name_str,
                WINDOWS_RELINK_EXE_NAME | WINDOWS_RELINK_VK_DLL_NAME | WINDOWS_IMAGE_BIN_NAME
            );
            let is_sidecar = is_allowed_windows_sidecar(name_str);
            let is_runtime_file = is_tolerated_windows_runtime_file(name_str);
            let is_tolerated_dir = TOLERATED_DIRS.contains(&name_str);
            if is_required || is_sidecar || is_runtime_file {
                if !meta.file_type().is_file() {
                    return Err(BuildError::UnexpectedOutput(format!(
                        "the build output {name_str} is not a regular file"
                    )));
                }
                rename_with_windows_retry(&path, &staging.path().join(name_str))?;
            } else if is_tolerated_dir {
                if !meta.file_type().is_dir() {
                    return Err(BuildError::UnexpectedOutput(format!(
                        "the build output {name_str} is not a real directory"
                    )));
                }
                rename_with_windows_retry(&path, &staging.path().join(name_str))?;
            } else {
                record_unexpected_entry(work_cache_dir.as_deref(), name_str);
                return Err(BuildError::GameVerification(
                    VerifyError::UnexpectedGameEntries,
                ));
            }
        }

        remove_dir_all_clearing_readonly(&scratch)?;
        let _ = fs::remove_file(staging.path().join(LOG_NAME));
        check_cancelled(&mut cancelled)?;

        let generation = publish_keyed_windows_relink_game_generation(
            &root,
            staging.path(),
            accepted.accepted_digest(),
            cache_key,
        )
        .map_err(BuildError::GameVerification)?;
        if staging.path().exists() {
            let _ = remove_dir_all_clearing_readonly(staging.path());
        }
        Ok(generation)
    })();

    if let Err(ref err) = outcome {
        if let Some(ref cache_dir) = work_cache_dir {
            let log_src = staging.path().join(LOG_NAME);
            if let Ok(meta) = fs::symlink_metadata(&log_src) {
                if !metadata_is_symlink_or_reparse(&meta) && meta.file_type().is_file() {
                    let _ = fs::copy(&log_src, cache_dir.join("last-worker.log"));
                }
            }
            let _ = fs::write(
                cache_dir.join("last-build-error.txt"),
                format!("{}\n", oot_platform_support_redact(&err.to_string())),
            );
        }
        if worker_drained {
            let _ = remove_dir_all_clearing_readonly(staging.path());
        }
    }
    outcome
}

fn rename_with_windows_retry(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        for attempt in 0..24_u32 {
            match fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(err) if attempt < 23 && matches!(err.raw_os_error(), Some(5) | Some(32)) => {
                    std::thread::sleep(Duration::from_millis(250));
                }
                Err(err) => return Err(err),
            }
        }
    }
    fs::rename(from, to)
}

fn remove_dir_all_clearing_readonly(root: &Path) -> io::Result<()> {
    match fs::remove_dir_all(root) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        #[cfg(windows)]
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            let mut stack = vec![root.to_path_buf()];
            while let Some(dir) = stack.pop() {
                if let Ok(entries) = fs::read_dir(&dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if let Ok(meta) = fs::symlink_metadata(&path) {
                            if metadata_is_symlink_or_reparse(&meta) {
                                continue;
                            }
                            if meta.permissions().readonly() {
                                let mut perms = meta.permissions();
                                #[allow(clippy::permissions_set_readonly_false)]
                                perms.set_readonly(false);
                                let _ = fs::set_permissions(&path, perms);
                            }
                            if meta.file_type().is_dir() {
                                stack.push(path);
                            }
                        }
                    }
                }
            }
            fs::remove_dir_all(root)
        }
        Err(err) => Err(err),
    }
}

fn oot_platform_support_redact(raw: &str) -> String {
    let mut out = Vec::new();
    for tok in raw.split_whitespace() {
        let is_path = tok.contains('\\')
            || (tok.contains('/') && !tok.contains("://"))
            || (tok.len() >= 3
                && tok.as_bytes()[1] == b':'
                && tok.as_bytes()[0].is_ascii_alphabetic());
        if is_path {
            out.push("<path>");
        } else {
            out.push(tok);
        }
    }
    out.join(" ")
}

fn record_unexpected_entry(cache_dir: Option<&Path>, entry_name: &str) {
    let safe_name: String = entry_name
        .chars()
        .filter(|c| !c.is_control() && *c != '/' && *c != '\\' && *c != ':')
        .take(128)
        .collect();
    eprintln!("oot-build-probe: unexpected Windows game output entry: {safe_name}");
    if let Some(dir) = cache_dir {
        let _ = fs::write(
            dir.join("last-unexpected-entry.txt"),
            format!("{safe_name}\n"),
        );
    }
}

fn bad_game_manifest(reason: &'static str) -> VerifyError {
    VerifyError::InvalidGameManifest(reason)
}

fn normalize_verify_path(path: &Path, bad_err: VerifyError) -> Result<PathBuf, VerifyError> {
    let make_bad = || match bad_err {
        VerifyError::UnexpectedSharedLibraryEntries => VerifyError::UnexpectedSharedLibraryEntries,
        _ => VerifyError::UnexpectedGameEntries,
    };
    if path.as_os_str().is_empty() || has_control_bytes(path) {
        return Err(make_bad());
    }
    let stripped = strip_windows_verbatim_prefix(path);
    let mut normalized = PathBuf::new();
    for component in stripped.components() {
        match component {
            Component::ParentDir => return Err(make_bad()),
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(make_bad());
    }
    let mut cursor = PathBuf::new();
    for component in normalized.components() {
        cursor.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        let meta = fs::symlink_metadata(&cursor)?;
        if metadata_is_symlink_or_reparse(&meta) {
            return Err(make_bad());
        }
        if cursor != normalized && !meta.file_type().is_dir() {
            return Err(make_bad());
        }
    }
    Ok(normalized)
}

/// Checks directory layout of a staged or published Windows game generation, returning
/// `(normalized_dir, present_optional_sidecar_names_sorted)`.
fn check_windows_game_layout(
    dir: &Path,
    allow_manifest: bool,
) -> Result<(PathBuf, Vec<String>), VerifyError> {
    let dir = normalize_verify_path(dir, VerifyError::UnexpectedGameEntries)?;
    let meta = fs::symlink_metadata(&dir)?;
    if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
        return Err(VerifyError::UnexpectedGameEntries);
    }
    let max_entries = 5
        + WINDOWS_OPTIONAL_SIDECAR_FILES.len()
        + WINDOWS_RUNTIME_ONLY_FILES.len()
        + MAX_DYNAMIC_FFMPEG_SIDECARS
        + TOLERATED_DIRS.len()
        + 8;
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
            WINDOWS_RELINK_EXE_NAME | WINDOWS_RELINK_VK_DLL_NAME | WINDOWS_IMAGE_BIN_NAME => {
                file_type.is_file()
            }
            MANIFEST_NAME | KEY_RECEIPT_NAME => allow_manifest && file_type.is_file(),
            other if is_allowed_windows_sidecar(other) => {
                if file_type.is_file() {
                    sidecars.push(other.to_owned());
                    true
                } else {
                    false
                }
            }
            other if is_tolerated_windows_runtime_file(other) => file_type.is_file(),
            other if TOLERATED_DIRS.contains(&other) => file_type.is_dir(),
            _ => false,
        };
        if !ok {
            record_unexpected_entry(None, name);
            return Err(VerifyError::UnexpectedGameEntries);
        }
        if file_type.is_dir() {
            check_tolerated_tree(&entry.path(), name)?;
        }
    }
    sidecars.sort();
    Ok((dir, sidecars))
}

fn check_tolerated_tree(root: &Path, dir_name: &str) -> Result<(), VerifyError> {
    let validate_vcrt_dlls = dir_name == "vcrt";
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
            let entry_path = entry.path();
            let meta = fs::symlink_metadata(&entry_path)?;
            if metadata_is_symlink_or_reparse(&meta) {
                return Err(VerifyError::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "symlink or reparse point inside a tolerated directory",
                )));
            }
            if meta.file_type().is_dir() {
                stack.push((entry_path, depth + 1));
            } else if meta.file_type().is_file() {
                if validate_vcrt_dlls
                    && entry
                        .file_name()
                        .to_string_lossy()
                        .to_ascii_lowercase()
                        .ends_with(".dll")
                {
                    validate_windows_pe(&entry_path, WindowsPeRole::Dll)?;
                }
            } else {
                return Err(VerifyError::Io(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "special file inside a tolerated directory",
                )));
            }
        }
    }
    Ok(())
}

fn measure_windows_game_file(dir: &Path, name: &str) -> Result<WindowsGameFileRecord, VerifyError> {
    let path = dir.join(name);
    let limit = match name {
        WINDOWS_RELINK_EXE_NAME => {
            validate_windows_pe(&path, WindowsPeRole::Executable)?;
            MAX_RELINK_EXE_BYTES
        }
        WINDOWS_RELINK_VK_DLL_NAME => {
            validate_windows_pe(&path, WindowsPeRole::Dll)?;
            MAX_RELINK_VK_DLL_BYTES
        }
        WINDOWS_IMAGE_BIN_NAME => MAX_IMAGE_BYTES,
        other if other.ends_with(".dll") => {
            validate_windows_pe(&path, WindowsPeRole::Dll)?;
            MAX_SIDECAR_BYTES
        }
        _ => MAX_SIDECAR_BYTES,
    };
    let (size, sha256) = hash_limited(open_regular_file(&path)?, limit)?;
    if name == WINDOWS_IMAGE_BIN_NAME && size == 0 {
        return Err(bad_game_manifest("image is empty"));
    }
    Ok(WindowsGameFileRecord { size, sha256 })
}

fn render_game_manifest(record: &WindowsGameArtifactRecord) -> String {
    let mut out = format!(
        "format_version={}\nartifact_id={}\nrelink_exe_size={}\nrelink_exe_sha256={}\nrelink_vk_dll_size={}\nrelink_vk_dll_sha256={}\nimage_size={}\nimage_sha256={}\n",
        record.format_version,
        record.artifact_id,
        record.relink_exe.size,
        record.relink_exe.sha256,
        record.relink_vk_dll.size,
        record.relink_vk_dll.sha256,
        record.image.size,
        record.image.sha256,
    );
    for (name, rec) in &record.sidecars {
        out.push_str(&format!("sidecar={name}:{}:{}\n", rec.size, rec.sha256));
    }
    out
}

fn render_key_receipt(receipt: &WindowsGameKeyReceipt) -> String {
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

fn parse_game_manifest(dir: &Path) -> Result<(WindowsGameArtifactRecord, [u8; 32]), VerifyError> {
    let bytes = read_bounded_text(&dir.join(MANIFEST_NAME), MAX_GAME_MANIFEST_BYTES)?;
    let text =
        std::str::from_utf8(&bytes).map_err(|_| bad_game_manifest("manifest is not UTF-8"))?;
    if !text.ends_with('\n') {
        return Err(bad_game_manifest("missing final newline"));
    }
    let lines: Vec<&str> = text.split_terminator('\n').collect();
    if lines.len() < 8
        || lines.len() > 8 + WINDOWS_OPTIONAL_SIDECAR_FILES.len() + MAX_DYNAMIC_FFMPEG_SIDECARS
        || lines[0] != "format_version=1"
        || lines[1] != format!("artifact_id={WINDOWS_RELINK_GAME_ARTIFACT_ID}")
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
        if !valid_hex(text, 64) {
            return Err(bad_game_manifest("digest is invalid"));
        }
        Ok(text.to_owned())
    };

    let mut sidecars = Vec::with_capacity(lines.len() - 8);
    for line in &lines[8..] {
        let rest = line
            .strip_prefix("sidecar=")
            .ok_or(bad_game_manifest("manifest sidecar field is invalid"))?;
        let mut parts = rest.split(':');
        let (Some(name), Some(sz_str), Some(sha_str), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(bad_game_manifest("manifest sidecar entry is malformed"));
        };
        if !is_allowed_windows_sidecar(name) {
            return Err(bad_game_manifest(
                "manifest sidecar name is not allowlisted",
            ));
        }
        if !valid_hex(sha_str, 64) {
            return Err(bad_game_manifest("sidecar digest is invalid"));
        }
        sidecars.push((
            name.to_owned(),
            WindowsGameFileRecord {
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

    let record = WindowsGameArtifactRecord {
        format_version: 1,
        artifact_id: WINDOWS_RELINK_GAME_ARTIFACT_ID.to_owned(),
        relink_exe: WindowsGameFileRecord {
            size: size_field(lines[2], "relink_exe_size=")?,
            sha256: digest_field(lines[3], "relink_exe_sha256=")?,
        },
        relink_vk_dll: WindowsGameFileRecord {
            size: size_field(lines[4], "relink_vk_dll_size=")?,
            sha256: digest_field(lines[5], "relink_vk_dll_sha256=")?,
        },
        image: WindowsGameFileRecord {
            size: size_field(lines[6], "image_size=")?,
            sha256: digest_field(lines[7], "image_sha256=")?,
        },
        sidecars,
    };
    let manifest_sha256: [u8; 32] = Sha256::digest(&bytes).into();
    Ok((record, manifest_sha256))
}

/// Reads and strictly parses `<generation>/artifact.key` without following symlinks or reparse points.
pub fn read_windows_relink_game_key_receipt(
    generation: &Path,
) -> Result<WindowsGameKeyReceipt, VerifyError> {
    let generation = normalize_verify_path(generation, VerifyError::UnexpectedGameEntries)?;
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
        || lines[1] != format!("artifact_id={WINDOWS_RELINK_GAME_ARTIFACT_ID}")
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
    Ok(WindowsGameKeyReceipt {
        format_version: 1,
        artifact_id: WINDOWS_RELINK_GAME_ARTIFACT_ID.to_owned(),
        cache_key,
        accepted_digest,
        manifest_sha256,
    })
}

fn verify_windows_game_generation_inner(
    generation: &Path,
) -> Result<(PathBuf, WindowsGameArtifactRecord, [u8; 32]), VerifyError> {
    let (generation, present_sidecars) = check_windows_game_layout(generation, true)?;
    let (expected, manifest_sha256) = parse_game_manifest(&generation)?;
    let present_immutable: Vec<&str> = present_sidecars
        .iter()
        .map(String::as_str)
        .filter(|name| !is_mutable_windows_sidecar(name))
        .collect();
    let expected_immutable: Vec<&str> = expected
        .sidecars
        .iter()
        .map(|(name, _)| name.as_str())
        .filter(|name| !is_mutable_windows_sidecar(name))
        .collect();
    if present_immutable != expected_immutable {
        return Err(VerifyError::UnexpectedGameEntries);
    }

    for (name, want) in [
        (WINDOWS_RELINK_EXE_NAME, &expected.relink_exe),
        (WINDOWS_RELINK_VK_DLL_NAME, &expected.relink_vk_dll),
        (WINDOWS_IMAGE_BIN_NAME, &expected.image),
    ] {
        let actual = measure_windows_game_file(&generation, name)?;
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
        if !present_sidecars.contains(name) {
            return Err(VerifyError::UnexpectedGameEntries);
        }
        let actual = measure_windows_game_file(&generation, name)?;
        if is_mutable_windows_sidecar(name) {
            continue;
        }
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

/// Verifies an immutable Windows game install generation (`relink-game.exe`, `relink_vk.dll`,
/// `image.bin`, optional allowlisted sidecars, `artifact.manifest`, and optional `artifact.key`).
pub fn verify_windows_relink_game_generation(
    generation: &Path,
) -> Result<WindowsGameArtifactRecord, VerifyError> {
    let (generation, record, manifest_sha256) = verify_windows_game_generation_inner(generation)?;
    match fs::symlink_metadata(generation.join(KEY_RECEIPT_NAME)) {
        Ok(_) => {
            let receipt = read_windows_relink_game_key_receipt(&generation)?;
            if receipt.manifest_sha256 != manifest_sha256 {
                return Err(VerifyError::KeyManifestMismatch);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(record)
}

/// Verifies a published keyed Windows game generation against `expected_key` and
/// `expected_accepted_digest`, requiring `artifact.key` and exact manifest binding.
pub fn verify_keyed_windows_relink_game_generation(
    generation: &Path,
    expected_key: ProductionCacheKey,
    expected_accepted_digest: [u8; 32],
) -> Result<WindowsGameKeyedRecord, VerifyError> {
    let (generation, artifact, manifest_sha256) = verify_windows_game_generation_inner(generation)?;
    let receipt = read_windows_relink_game_key_receipt(&generation)?;
    if receipt.cache_key != expected_key || receipt.accepted_digest != expected_accepted_digest {
        return Err(VerifyError::KeyMismatch);
    }
    if receipt.manifest_sha256 != manifest_sha256 {
        return Err(VerifyError::KeyManifestMismatch);
    }
    Ok(WindowsGameKeyedRecord { artifact, receipt })
}

/// Finds the first verified keyed Windows game generation matching `expected_key` and
/// `expected_accepted_digest` under a trusted `output_root`.
pub fn lookup_verified_windows_relink_game_generation(
    output_root: &Path,
    expected_key: ProductionCacheKey,
    expected_accepted_digest: [u8; 32],
) -> Result<Option<PathBuf>, CacheLookupError> {
    let normalized = match normalize_verify_path(output_root, VerifyError::UnexpectedGameEntries) {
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
        if verify_keyed_windows_relink_game_generation(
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

/// Seals a staged Windows game directory into an immutable content-addressed `generation-*`
/// directory under `output_root`.
pub fn publish_windows_relink_game_generation(
    output_root: &Path,
    staged: &Path,
) -> Result<PathBuf, VerifyError> {
    publish_windows_game_generation_inner(output_root, staged, None)
}

/// Seals a staged Windows game directory into an immutable keyed `generation-*` directory under
/// `output_root`, recording `accepted_digest` and `cache_key` in `artifact.key`.
pub fn publish_keyed_windows_relink_game_generation(
    output_root: &Path,
    staged: &Path,
    accepted_digest: [u8; 32],
    cache_key: ProductionCacheKey,
) -> Result<PathBuf, VerifyError> {
    publish_windows_game_generation_inner(output_root, staged, Some((cache_key, accepted_digest)))
}

fn write_new_synced(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

fn publish_windows_game_generation_inner(
    output_root: &Path,
    staged: &Path,
    key_binding: Option<(ProductionCacheKey, [u8; 32])>,
) -> Result<PathBuf, VerifyError> {
    let output_root = normalize_verify_path(output_root, VerifyError::UnexpectedGameEntries)?;
    let (staged, sidecar_names) = check_windows_game_layout(staged, false)?;
    let mut sidecars = Vec::with_capacity(sidecar_names.len());
    for name in &sidecar_names {
        sidecars.push((name.clone(), measure_windows_game_file(&staged, name)?));
    }
    let record = WindowsGameArtifactRecord {
        format_version: 1,
        artifact_id: WINDOWS_RELINK_GAME_ARTIFACT_ID.to_owned(),
        relink_exe: measure_windows_game_file(&staged, WINDOWS_RELINK_EXE_NAME)?,
        relink_vk_dll: measure_windows_game_file(&staged, WINDOWS_RELINK_VK_DLL_NAME)?,
        image: measure_windows_game_file(&staged, WINDOWS_IMAGE_BIN_NAME)?,
        sidecars,
    };
    let manifest = render_game_manifest(&record);
    let manifest_sha256: [u8; 32] = Sha256::digest(manifest.as_bytes()).into();
    let receipt = key_binding.map(|(cache_key, accepted_digest)| WindowsGameKeyReceipt {
        format_version: 1,
        artifact_id: WINDOWS_RELINK_GAME_ARTIFACT_ID.to_owned(),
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
                let verified = verify_keyed_windows_relink_game_generation(
                    &generation,
                    expected.cache_key,
                    expected.accepted_digest,
                )?;
                if verified.artifact != record || verified.receipt != *expected {
                    return Err(VerifyError::DigestMismatch);
                }
            } else if verify_windows_relink_game_generation(&generation)? != record {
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
            let verified = verify_keyed_windows_relink_game_generation(
                &staged,
                expected.cache_key,
                expected.accepted_digest,
            )?;
            if verified.artifact != record || verified.receipt != *expected {
                return Err(VerifyError::DigestMismatch);
            }
        } else if verify_windows_relink_game_generation(&staged)? != record {
            return Err(VerifyError::DigestMismatch);
        }
        rename_with_windows_retry(&staged, &generation)?;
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
// C11: Windows generation retention, in-use locking, and bounded eviction
// ---------------------------------------------------------------------------

/// Policy governing retention and eviction of published Windows game generations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowsGameRetentionPolicy {
    /// Maximum number of verified last-good rollback generations kept besides `active`.
    pub keep_rollbacks: usize,
    /// Maximum total bytes kept across retained generations under `output_root`.
    /// `active` and in-use generations are never deleted even if they alone exceed `max_bytes`.
    pub max_bytes: u64,
}

impl Default for WindowsGameRetentionPolicy {
    fn default() -> Self {
        Self {
            keep_rollbacks: WINDOWS_DEFAULT_KEEP_ROLLBACKS,
            max_bytes: WINDOWS_DEFAULT_MAX_GAME_ROOT_BYTES,
        }
    }
}

/// Inputs to [`prune_windows_relink_game_generations`].
#[derive(Debug, Clone)]
pub struct WindowsGameRetentionRequest<'a> {
    /// Trusted output root holding `generation-*` directories.
    pub output_root: &'a Path,
    /// Currently active generation, if any. Never deleted.
    pub active: Option<&'a Path>,
    /// Optional ordered list of last-good rollback generations (newest first).
    pub rollback_order: &'a [PathBuf],
    /// Additional generations currently in use (never deleted).
    pub in_use: &'a [PathBuf],
    pub policy: &'a WindowsGameRetentionPolicy,
}

/// Summary of one Windows generation retention and eviction pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowsGameRetentionReport {
    pub kept: Vec<PathBuf>,
    pub removed: Vec<PathBuf>,
    pub removed_staging: Vec<PathBuf>,
    pub retained_bytes: u64,
    pub freed_bytes: u64,
    pub over_budget: bool,
    pub truncated: bool,
}

/// Path-free failure during Windows game generation retention, locking, or eviction.
#[derive(Debug)]
pub enum WindowsGameRetentionError {
    InvalidPolicy(&'static str),
    NotAChild,
    ActiveGenerationProtected,
    GenerationInUse,
    SymlinkRefused,
    UnsafeEntry,
    InvalidActiveGeneration(VerifyError),
    Io(io::Error),
}

impl fmt::Display for WindowsGameRetentionError {
    /// Formats a path-free diagnostic for retention, lock, symlink/reparse, or eviction failures.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPolicy(reason) => {
                write!(f, "invalid Windows game retention policy: {reason}")
            }
            Self::NotAChild => {
                f.write_str("generation is not a direct generation-* child of output root")
            }
            Self::ActiveGenerationProtected => f.write_str("refused deleting active generation"),
            Self::GenerationInUse => f.write_str("generation is currently in use"),
            Self::SymlinkRefused => {
                f.write_str("refused symlink or reparse point during Windows game retention")
            }
            Self::UnsafeEntry => f.write_str("unsafe non-regular entry in generation tree"),
            Self::InvalidActiveGeneration(error) => {
                write!(f, "active generation failed verification: {error}")
            }
            Self::Io(error) => write!(f, "Windows game retention I/O error: {}", error.kind()),
        }
    }
}

impl std::error::Error for WindowsGameRetentionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidActiveGeneration(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for WindowsGameRetentionError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Advisory OS lock marking a published Windows game generation as currently in use.
///
/// Uses a sibling lock file `<output_root>/.<generation_name>.lock` outside the immutable
/// generation directory so [`verify_windows_relink_game_generation`] layout stays untouched,
/// and releases its file handle cleanly on drop so Windows directory/file removal never fails
/// with `ERROR_SHARING_VIOLATION`.
#[derive(Debug)]
pub struct WindowsGameGenerationLock {
    file: Option<File>,
    generation: PathBuf,
    lock_path: PathBuf,
}

impl WindowsGameGenerationLock {
    /// Acquires a non-blocking shared advisory lock on `generation`.
    pub fn acquire(generation: &Path) -> Result<Self, WindowsGameRetentionError> {
        let generation = normalize_retention_path(generation)?;
        check_retention_ancestors_not_symlink(&generation)?;
        let Some(parent) = generation.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return Err(WindowsGameRetentionError::NotAChild);
        };
        let Some(name) = generation
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned)
        else {
            return Err(WindowsGameRetentionError::NotAChild);
        };
        if !name.starts_with("generation-") {
            return Err(WindowsGameRetentionError::NotAChild);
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
                        return Err(WindowsGameRetentionError::Io(e));
                    }
                };
                if metadata_is_symlink_or_reparse(&lock_meta)
                    || !same_opened_file(&file, &lock_meta)?
                {
                    let _ = file.unlock();
                    drop(file);
                    return Err(WindowsGameRetentionError::GenerationInUse);
                }
                Ok(Self {
                    file: Some(file),
                    generation: canon_gen,
                    lock_path,
                })
            }
            Err(TryLockError::WouldBlock) => Err(WindowsGameRetentionError::GenerationInUse),
            Err(TryLockError::Error(error)) => Err(WindowsGameRetentionError::Io(error)),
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

impl Drop for WindowsGameGenerationLock {
    fn drop(&mut self) {
        self.close_handle();
    }
}

fn normalize_retention_path(path: &Path) -> Result<PathBuf, WindowsGameRetentionError> {
    if path.as_os_str().is_empty() || !path.is_absolute() || has_control_bytes(path) {
        return Err(WindowsGameRetentionError::NotAChild);
    }
    let stripped = strip_windows_verbatim_prefix(path);
    let mut normalized = PathBuf::new();
    for component in stripped.components() {
        match component {
            Component::ParentDir => return Err(WindowsGameRetentionError::NotAChild),
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(WindowsGameRetentionError::NotAChild);
    }
    Ok(normalized)
}

fn check_retention_ancestors_not_symlink(
    normalized: &Path,
) -> Result<(), WindowsGameRetentionError> {
    let mut cursor = PathBuf::new();
    for component in normalized.components() {
        cursor.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        let meta = fs::symlink_metadata(&cursor)?;
        if metadata_is_symlink_or_reparse(&meta) {
            return Err(WindowsGameRetentionError::SymlinkRefused);
        }
        if cursor != normalized && !meta.file_type().is_dir() {
            return Err(WindowsGameRetentionError::UnsafeEntry);
        }
    }
    Ok(())
}

fn sibling_lock_path(root: &Path, gen_name: &str) -> PathBuf {
    root.join(format!(".{gen_name}.lock"))
}

fn same_opened_file(
    file: &File,
    link_meta: &fs::Metadata,
) -> Result<bool, WindowsGameRetentionError> {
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

#[cfg(unix)]
fn unix_o_nofollow() -> i32 {
    if cfg!(target_vendor = "apple") {
        0x0100
    } else if cfg!(any(target_arch = "arm", target_arch = "aarch64")) {
        0o100_000
    } else {
        0o400_000
    }
}

#[cfg(unix)]
fn is_unix_eloop(raw_os_error: Option<i32>) -> bool {
    if cfg!(target_vendor = "apple") {
        raw_os_error == Some(62)
    } else {
        raw_os_error == Some(40)
    }
}

fn open_lock_file(path: &Path, create: bool) -> Result<File, WindowsGameRetentionError> {
    if !create {
        let meta = fs::symlink_metadata(path)?;
        if metadata_is_symlink_or_reparse(&meta) {
            return Err(WindowsGameRetentionError::SymlinkRefused);
        }
        if !meta.file_type().is_file() {
            return Err(WindowsGameRetentionError::UnsafeEntry);
        }
    } else if let Ok(meta) = fs::symlink_metadata(path) {
        if metadata_is_symlink_or_reparse(&meta) {
            return Err(WindowsGameRetentionError::SymlinkRefused);
        }
        if !meta.file_type().is_file() {
            return Err(WindowsGameRetentionError::UnsafeEntry);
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
        opts.custom_flags(unix_o_nofollow());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const FILE_SHARE_ALL: u32 = 0x0000_0007;
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_ALL);
    }

    let file = opts.open(path).map_err(|error| {
        #[cfg(unix)]
        if is_unix_eloop(error.raw_os_error()) {
            return WindowsGameRetentionError::SymlinkRefused;
        }
        WindowsGameRetentionError::Io(error)
    })?;
    let meta = file.metadata()?;
    if metadata_is_symlink_or_reparse(&meta) {
        return Err(WindowsGameRetentionError::SymlinkRefused);
    }
    if !meta.is_file() {
        return Err(WindowsGameRetentionError::UnsafeEntry);
    }
    if let Ok(link_meta) = fs::symlink_metadata(path) {
        if metadata_is_symlink_or_reparse(&link_meta) || !same_opened_file(&file, &link_meta)? {
            return Err(WindowsGameRetentionError::SymlinkRefused);
        }
    }
    Ok(file)
}

fn check_real_dir_no_symlink(dir: &Path) -> Result<(), WindowsGameRetentionError> {
    let meta = fs::symlink_metadata(dir)?;
    if metadata_is_symlink_or_reparse(&meta) {
        return Err(WindowsGameRetentionError::SymlinkRefused);
    }
    if !meta.file_type().is_dir() {
        return Err(WindowsGameRetentionError::UnsafeEntry);
    }
    Ok(())
}

fn validate_direct_generation_child(
    canon_root: &Path,
    candidate: &Path,
) -> Result<(String, PathBuf), WindowsGameRetentionError> {
    let normalized = normalize_retention_path(candidate)?;
    check_retention_ancestors_not_symlink(&normalized)?;
    let Some(parent) = normalized.parent() else {
        return Err(WindowsGameRetentionError::NotAChild);
    };
    let Some(name) = normalized
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned)
    else {
        return Err(WindowsGameRetentionError::NotAChild);
    };
    if !name.starts_with("generation-") {
        return Err(WindowsGameRetentionError::NotAChild);
    }
    check_real_dir_no_symlink(parent)?;
    if canonicalize_clean(parent)? != canon_root {
        return Err(WindowsGameRetentionError::NotAChild);
    }
    let child_path = canon_root.join(&name);
    check_real_dir_no_symlink(&child_path)?;
    Ok((name, child_path))
}

fn is_lock_held(canon_root: &Path, gen_name: &str) -> Result<bool, WindowsGameRetentionError> {
    let lock_path = sibling_lock_path(canon_root, gen_name);
    match open_lock_file(&lock_path, false) {
        Ok(file) => {
            let held = match file.try_lock() {
                Ok(()) => {
                    let _ = file.unlock();
                    false
                }
                Err(TryLockError::WouldBlock) => true,
                Err(TryLockError::Error(error)) => {
                    drop(file);
                    return Err(WindowsGameRetentionError::Io(error));
                }
            };
            drop(file);
            Ok(held)
        }
        Err(WindowsGameRetentionError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            Ok(false)
        }
        Err(error) => Err(error),
    }
}

fn acquire_exclusive_lock_for_evict(
    canon_root: &Path,
    gen_name: &str,
) -> Result<(File, PathBuf), WindowsGameRetentionError> {
    let lock_path = sibling_lock_path(canon_root, gen_name);
    let file = open_lock_file(&lock_path, true)?;
    match file.try_lock() {
        Ok(()) => Ok((file, lock_path)),
        Err(TryLockError::WouldBlock) => {
            drop(file);
            Err(WindowsGameRetentionError::GenerationInUse)
        }
        Err(TryLockError::Error(error)) => {
            drop(file);
            Err(WindowsGameRetentionError::Io(error))
        }
    }
}

fn inspect_real_dir_tree(
    root: &Path,
) -> Result<(u64, Vec<PathBuf>, Vec<PathBuf>), WindowsGameRetentionError> {
    check_real_dir_no_symlink(root)?;
    let mut total_bytes = 0_u64;
    let mut files = Vec::new();
    let mut dirs = vec![root.to_path_buf()];
    let mut stack = vec![(root.to_path_buf(), 0_usize)];
    let mut entries_seen = 0_usize;

    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_TOLERATED_DEPTH {
            return Err(WindowsGameRetentionError::UnsafeEntry);
        }
        let dir_entries: Vec<fs::DirEntry> = fs::read_dir(&dir)?.collect::<io::Result<Vec<_>>>()?;
        for entry in dir_entries {
            entries_seen += 1;
            if entries_seen > MAX_TOLERATED_ENTRIES {
                return Err(WindowsGameRetentionError::UnsafeEntry);
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            if metadata_is_symlink_or_reparse(&meta) {
                return Err(WindowsGameRetentionError::SymlinkRefused);
            }
            if meta.file_type().is_dir() {
                dirs.push(path.clone());
                stack.push((path, depth + 1));
            } else if meta.file_type().is_file() {
                total_bytes = total_bytes.saturating_add(meta.len());
                files.push(path);
            } else {
                return Err(WindowsGameRetentionError::UnsafeEntry);
            }
        }
    }
    Ok((total_bytes, files, dirs))
}

fn remove_verified_real_tree(root: &Path) -> Result<u64, WindowsGameRetentionError> {
    let (bytes, files, dirs) = inspect_real_dir_tree(root)?;
    for file in files {
        #[cfg(windows)]
        #[allow(clippy::permissions_set_readonly_false)]
        if let Ok(meta) = fs::symlink_metadata(&file) {
            if !metadata_is_symlink_or_reparse(&meta) && meta.permissions().readonly() {
                let mut perms = meta.permissions();
                perms.set_readonly(false);
                let _ = fs::set_permissions(&file, perms);
            }
        }
        fs::remove_file(file)?;
    }
    for dir in dirs.into_iter().rev() {
        fs::remove_dir(dir)?;
    }
    Ok(bytes)
}

/// Explicitly evicts one published Windows game generation under `output_root`, returning freed bytes.
///
/// Refuses deleting `active`, any generation held by [`WindowsGameGenerationLock`], any path
/// outside `output_root`, or any tree containing symlinks/reparse points. Unlocks and closes
/// the exclusive sibling lock handle before unlinking the `.lock` file on Windows.
pub fn evict_windows_relink_game_generation(
    output_root: &Path,
    generation: &Path,
    active: Option<&Path>,
) -> Result<u64, WindowsGameRetentionError> {
    let normalized_root = normalize_retention_path(output_root)?;
    check_retention_ancestors_not_symlink(&normalized_root)?;
    check_real_dir_no_symlink(&normalized_root)?;
    let canon_root = canonicalize_clean(&normalized_root)?;
    let (target_name, target_path) = validate_direct_generation_child(&canon_root, generation)?;

    if let Some(active_path) = active {
        let (active_name, _) = validate_direct_generation_child(&canon_root, active_path)?;
        if active_name == target_name {
            return Err(WindowsGameRetentionError::ActiveGenerationProtected);
        }
    }

    let (held_lock, lock_path) = acquire_exclusive_lock_for_evict(&canon_root, &target_name)?;
    let remove_result = check_real_dir_no_symlink(&target_path)
        .and_then(|()| remove_verified_real_tree(&target_path));
    // Unlock and drop the open OS file handle BEFORE removing the `.lock` file on Windows.
    let _ = held_lock.unlock();
    drop(held_lock);
    let freed = remove_result?;
    let _ = fs::remove_file(lock_path);
    Ok(freed)
}

fn manifest_mtime_nanos(generation: &Path) -> u128 {
    let target = generation.join(MANIFEST_NAME);
    fs::symlink_metadata(&target)
        .or_else(|_| fs::symlink_metadata(generation))
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos())
}

/// Enforces retention (`active` + up to `policy.keep_rollbacks` last-good rollbacks) and bounded
/// disk usage (`policy.max_bytes`) across published Windows game generations under `output_root`.
pub fn prune_windows_relink_game_generations(
    request: &WindowsGameRetentionRequest<'_>,
) -> Result<WindowsGameRetentionReport, WindowsGameRetentionError> {
    let normalized_root = normalize_retention_path(request.output_root)?;
    check_retention_ancestors_not_symlink(&normalized_root)?;
    check_real_dir_no_symlink(&normalized_root)?;
    let canon_root = canonicalize_clean(&normalized_root)?;

    let active_name = if let Some(active_path) = request.active {
        let (name, path) = validate_direct_generation_child(&canon_root, active_path)?;
        verify_windows_relink_game_generation(&path)
            .map_err(WindowsGameRetentionError::InvalidActiveGeneration)?;
        Some(name)
    } else {
        None
    };

    let mut protected_names = BTreeSet::new();
    if let Some(ref name) = active_name {
        protected_names.insert(name.clone());
    }
    for path in request.in_use {
        let (name, _) = validate_direct_generation_child(&canon_root, path)?;
        protected_names.insert(name);
    }

    let mut rollback_rank = BTreeMap::new();
    for (idx, path) in request.rollback_order.iter().enumerate() {
        let (name, _) = validate_direct_generation_child(&canon_root, path)?;
        rollback_rank.entry(name).or_insert(idx);
    }

    let mut report = WindowsGameRetentionReport::default();
    let (seen_entries, truncated) = {
        let mut entries = fs::read_dir(&canon_root)?;
        let mut collected = Vec::new();
        for entry in entries.by_ref().take(MAX_RETENTION_SCAN_ENTRIES) {
            collected.push(entry?);
        }
        let more = entries.next().is_some();
        (collected, more)
    };
    report.truncated = truncated;

    struct Candidate {
        name: String,
        path: PathBuf,
        bytes: u64,
        explicit_rank: Option<usize>,
        mtime_nanos: u128,
        verified: bool,
    }

    let mut protected_entries: Vec<(String, PathBuf, u64)> = Vec::new();
    let mut rollback_candidates: Vec<Candidate> = Vec::new();
    let mut staging_candidates: Vec<PathBuf> = Vec::new();
    let mut seen_names = BTreeSet::new();

    for entry in seen_entries {
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str().map(str::to_owned) else {
            continue;
        };
        let path = canon_root.join(&name);
        if name.starts_with("staging-") {
            let meta = fs::symlink_metadata(&path)?;
            if metadata_is_symlink_or_reparse(&meta) {
                return Err(WindowsGameRetentionError::SymlinkRefused);
            }
            if meta.file_type().is_dir()
                && !is_active_staging(&path)
                && !path
                    .canonicalize()
                    .ok()
                    .is_some_and(|canon| is_active_staging(&canon))
            {
                inspect_real_dir_tree(&path)?;
                staging_candidates.push(path);
            }
            continue;
        }
        if !name.starts_with("generation-") {
            continue;
        }
        seen_names.insert(name.clone());
        let (bytes, _, _) = inspect_real_dir_tree(&path)?;
        if is_lock_held(&canon_root, &name)? || protected_names.contains(&name) {
            protected_entries.push((name, path, bytes));
        } else {
            let verified = verify_windows_relink_game_generation(&path).is_ok();
            let explicit_rank = rollback_rank.get(&name).copied();
            let mtime_nanos = manifest_mtime_nanos(&path);
            rollback_candidates.push(Candidate {
                name,
                path,
                bytes,
                explicit_rank,
                mtime_nanos,
                verified,
            });
        }
    }

    for name in &protected_names {
        if !seen_names.contains(name) {
            let path = canon_root.join(name);
            let (bytes, _, _) = inspect_real_dir_tree(&path)?;
            protected_entries.push((name.clone(), path, bytes));
        }
    }

    protected_entries.sort_by(|a, b| {
        let a_active = active_name.as_deref() == Some(a.0.as_str());
        let b_active = active_name.as_deref() == Some(b.0.as_str());
        b_active.cmp(&a_active).then_with(|| a.0.cmp(&b.0))
    });

    for (_, path, bytes) in protected_entries {
        report.retained_bytes = report.retained_bytes.saturating_add(bytes);
        report.kept.push(path);
    }

    let (mut verified_rollbacks, corrupt_rollbacks): (Vec<_>, Vec<_>) =
        rollback_candidates.into_iter().partition(|c| c.verified);

    verified_rollbacks.sort_by_key(|c| match c.explicit_rank {
        Some(idx) => (0_u8, idx, Reverse(0_u128), String::new()),
        None => (1_u8, 0_usize, Reverse(c.mtime_nanos), c.name.clone()),
    });

    let mut kept_rollbacks = 0_usize;
    let mut to_evict = corrupt_rollbacks;
    for candidate in verified_rollbacks {
        let within_count = kept_rollbacks < request.policy.keep_rollbacks;
        let within_budget =
            report.retained_bytes.saturating_add(candidate.bytes) <= request.policy.max_bytes;
        if within_count && within_budget {
            kept_rollbacks += 1;
            report.retained_bytes = report.retained_bytes.saturating_add(candidate.bytes);
            report.kept.push(candidate.path);
        } else {
            to_evict.push(candidate);
        }
    }

    for candidate in to_evict {
        match acquire_exclusive_lock_for_evict(&canon_root, &candidate.name) {
            Ok((held_lock, lock_path)) => {
                let remove_res = check_real_dir_no_symlink(&candidate.path)
                    .and_then(|()| remove_verified_real_tree(&candidate.path));
                let _ = held_lock.unlock();
                drop(held_lock);
                let freed = remove_res?;
                let _ = fs::remove_file(lock_path);
                report.freed_bytes = report.freed_bytes.saturating_add(freed);
                report.removed.push(candidate.path);
            }
            Err(WindowsGameRetentionError::GenerationInUse) => {
                report.retained_bytes = report.retained_bytes.saturating_add(candidate.bytes);
                report.kept.push(candidate.path);
            }
            Err(error) => return Err(error),
        }
    }

    for staging in staging_candidates {
        let freed = remove_verified_real_tree(&staging)?;
        report.freed_bytes = report.freed_bytes.saturating_add(freed);
        report.removed_staging.push(staging);
    }

    report.over_budget = report.retained_bytes > request.policy.max_bytes;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_verbatim_prefix_handles_drive_and_unc_paths() {
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\C:\build\out")),
            PathBuf::from(r"C:\build\out")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new(r"\\?\UNC\srv\share\out")),
            PathBuf::from(r"\\srv\share\out")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(Path::new("/tmp/build/out")),
            PathBuf::from("/tmp/build/out")
        );
    }

    #[test]
    fn tolerated_runtime_files_include_stuck_told_and_safe_tmp_staging() {
        assert!(is_tolerated_windows_runtime_file(
            "relink_pipelines_warm.txt.stuck"
        ));
        assert!(is_tolerated_windows_runtime_file(
            "relink_exefs_mods_told.txt"
        ));
        assert!(is_tolerated_windows_runtime_file("relink_options.ini.tmp"));
        assert!(is_tolerated_windows_runtime_file(
            "relink_pipelines.bin.tmp"
        ));
        assert!(!is_tolerated_windows_runtime_file("evil.exe.tmp"));
        assert!(!is_tolerated_windows_runtime_file("relink-game.exe.tmp"));
    }
}
