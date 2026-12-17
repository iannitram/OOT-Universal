// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! macOS Apple Silicon (`arm64`) Mach-O verification, game build orchestration (`relink-game`,
//! `librelink_game.dylib`, `image.bin`), C10 keyed receipts, and C11 generation retention.
//!
//! - **Mach-O `arm64` Verifier**: [`validate_macos_macho_arm64`] parses the 32-byte 64-bit
//!   little-endian `mach_header_64` (`0xFEEDFACF`), enforces `CPU_TYPE_ARM64` (`0x0100_000C`),
//!   verifies `MH_EXECUTE` (`0x2`) vs. `MH_DYLIB` (`0x6`), checks bounded `ncmds`/`sizeofcmds`,
//!   and rejects fat/universal, `x86_64`, truncated, non-Mach-O, symlink, or oversize files
//!   with strictly host-path-free errors (`M10`).
//! - **Game Build & C10**: [`build_macos_relink_game`] / [`build_macos_relink_game_with_progress`]
//!   re-verify the extracted copy via [`verify_extracted_copy_cancellable`], run the build worker
//!   in a cleared environment (`RX_TARGET=macos`, `RELINK_VK_PREBUILT_OFF=1`,
//!   `RELINK_NO_UPDATE_CHECK=1`, `RELINK_NGX_SDK` unset, `DYLD_*` scrubbed), forward C2
//!   `relink_progress` lines live, validate Mach-O `arm64` outputs, and seal `artifact.manifest`
//!   + `artifact.key` (`oot-build.relink-game-macos.v1`).
//! - **C11 Retention**: [`MacosGameGenerationLock`], [`prune_macos_relink_game_generations`], and
//!   [`evict_macos_relink_game_generation`] protect active/in-use generations and refuse symlinks.
//!
//! ## Physical Hardware Gate (`M16`)
//! Cross-platform fake-toolchain and authored Mach-O fixture tests validate orchestration,
//! Mach-O gating, C10 receipts, and C11 retention on Linux/macOS/Windows, but do **not** prove
//! physical Apple Silicon compilation or Metal presentation (`M16`).

pub use super::cache_key::UpscalingBuildOption;
use super::windows_relink_game::strip_windows_verbatim_prefix;
use super::worker::{run_worker, LineObserver, WorkerSpec, WorkerStream};
use super::{
    check_cancelled, create_staging_dir, decode_hex_32, encode_hex, is_active_staging,
    metadata_is_symlink_or_reparse, open_regular_file, valid_hex, BuildError, CacheKeyError,
    CacheKeyField, CacheLookupError, CompilerIdentity, CpuBaseline, ProductionCacheKey,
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

/// Artifact identifier recorded in `artifact.manifest` and `artifact.key` for macOS game generations.
pub const MACOS_RELINK_GAME_ARTIFACT_ID: &str = "oot-build.relink-game-macos.v1";

/// Pinned ProjectReLink version label stamped into macOS builds (`v0.7.9.2`).
pub const MACOS_RELINK_VERSION: &str = "v0.7.9.2";

/// Default Apple Silicon CPU baseline token recorded in the macOS production cache key.
pub const MACOS_DEFAULT_CPU_BASELINE: &str = "apple-m1";

/// Primary macOS `arm64` Mach-O game executable name.
pub const MACOS_GAME_EXECUTABLE_NAME: &str = "relink-game";

/// macOS `arm64` Mach-O dynamic library name.
pub const MACOS_GAME_DYLIB_NAME: &str = "librelink_game.dylib";

/// Recompiled game image payload name.
pub const MACOS_IMAGE_BIN_NAME: &str = "image.bin";

/// Optional allowlisted sidecar files emitted into a macOS game generation directory.
pub const MACOS_OPTIONAL_SIDECAR_FILES: [&str; 8] = [
    "libSDL2.dylib",
    "libSDL3.dylib",
    "language.txt",
    "relink_version.txt",
    "relink_shaders.metallib",
    "relink_pipelines.bin",
    "relink_pipeline_states_shipped.bin",
    "relink_computes_shipped.bin",
];

/// Default number of last-good rollback generations retained alongside `active`.
pub const MACOS_DEFAULT_KEEP_ROLLBACKS: usize = 2;

/// Default maximum total disk bytes retained under the macOS game generation root (64 GiB).
pub const MACOS_DEFAULT_MAX_GAME_ROOT_BYTES: u64 = 64 * 1024 * 1024 * 1024;

const TOLERATED_DIRS: [&str; 2] = ["romfs", "cache"];
const SCRATCH_NAME: &str = "scratch";
const LOG_NAME: &str = "worker.log";
const MAX_JOBS: u32 = 64;
const MAX_LOG_BYTES: u64 = 64 * 1024;

const MAX_GAME_MANIFEST_BYTES: usize = 4096;
const MAX_GAME_KEY_RECEIPT_BYTES: usize = 512;
const MAX_MACHO_EXECUTABLE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_MACHO_DYLIB_BYTES: u64 = 128 * 1024 * 1024;
const MAX_IMAGE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_SIDECAR_BYTES: u64 = 512 * 1024 * 1024;

const MAX_TOLERATED_ENTRIES: usize = 200_000;
const MAX_TOLERATED_DEPTH: usize = 64;
const MAX_RETENTION_SCAN_ENTRIES: usize = 1024;

// Mach-O 64-bit header constants.
const MH_MAGIC_64: u32 = 0xFEED_FACF;
const FAT_MAGIC: u32 = 0xCAFE_BABE;
const FAT_CIGAM: u32 = 0xBEBA_FECA;
const FAT_MAGIC_64: u32 = 0xCAFE_BABF;
const FAT_CIGAM_64: u32 = 0xBFBA_FECA;
const CPU_TYPE_ARM64: u32 = 0x0100_000C;
const MH_EXECUTE: u32 = 0x2;
const MH_DYLIB: u32 = 0x6;
const MACH_HEADER_64_SIZE: u64 = 32;
const MAX_MACHO_LOAD_COMMANDS: u32 = 4096;

// ---------------------------------------------------------------------------
// Mach-O `arm64` role verifier and minimal authored fixture builder
// ---------------------------------------------------------------------------

/// Expected role of a macOS Apple Silicon (`arm64`) Mach-O binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacosMachoRole {
    /// Standalone Mach-O executable (`MH_EXECUTE == 0x2`).
    Executable,
    /// Dynamic shared library (`MH_DYLIB == 0x6`).
    Dylib,
}

impl MacosMachoRole {
    const fn expected_filetype(self) -> u32 {
        match self {
            Self::Executable => MH_EXECUTE,
            Self::Dylib => MH_DYLIB,
        }
    }

    const fn max_bytes(self) -> u64 {
        match self {
            Self::Executable => MAX_MACHO_EXECUTABLE_BYTES,
            Self::Dylib => MAX_MACHO_DYLIB_BYTES,
        }
    }
}

/// Validates that `path` is a regular, non-symlink/non-reparse 64-bit little-endian Mach-O
/// `arm64` binary matching `role`.
///
/// Rejects fat/universal archives, `x86_64` binaries, truncated headers, load-command overflows,
/// symlinks, and oversize files with strictly host-path-free errors (`M10`).
pub fn validate_macos_macho_arm64(path: &Path, role: MacosMachoRole) -> Result<(), VerifyError> {
    let mut file = open_regular_file(path)?;
    let file_size = file.metadata()?.len();
    if file_size < MACH_HEADER_64_SIZE {
        return Err(VerifyError::InvalidMacosMachO(
            "file is smaller than 64-bit Mach-O header",
        ));
    }
    if file_size > role.max_bytes() {
        return Err(VerifyError::InvalidMacosMachO(
            "Mach-O binary exceeds size limit",
        ));
    }

    let mut hdr = [0_u8; 32];
    file.read_exact(&mut hdr)?;
    let magic = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    if matches!(magic, FAT_MAGIC | FAT_CIGAM | FAT_MAGIC_64 | FAT_CIGAM_64) {
        return Err(VerifyError::InvalidMacosMachO(
            "fat/universal Mach-O binaries are rejected; require single-arch arm64",
        ));
    }
    if magic != MH_MAGIC_64 {
        return Err(VerifyError::InvalidMacosMachO(
            "Mach-O 64-bit little-endian magic (0xFEEDFACF) is missing",
        ));
    }

    let cputype = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    if cputype != CPU_TYPE_ARM64 {
        return Err(VerifyError::InvalidMacosMachO(
            "expected arm64 (CPU_TYPE_ARM64) Mach-O binary",
        ));
    }

    let filetype = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]);
    if filetype != role.expected_filetype() {
        return match role {
            MacosMachoRole::Executable => Err(VerifyError::InvalidMacosMachO(
                "expected Mach-O executable (MH_EXECUTE)",
            )),
            MacosMachoRole::Dylib => Err(VerifyError::InvalidMacosMachO(
                "expected Mach-O dylib (MH_DYLIB)",
            )),
        };
    }

    let ncmds = u32::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]);
    let sizeofcmds = u32::from_le_bytes([hdr[20], hdr[21], hdr[22], hdr[23]]);
    if ncmds > MAX_MACHO_LOAD_COMMANDS {
        return Err(VerifyError::InvalidMacosMachO(
            "Mach-O load command count exceeds bound",
        ));
    }
    let cmds_end = MACH_HEADER_64_SIZE
        .checked_add(u64::from(sizeofcmds))
        .ok_or(VerifyError::InvalidMacosMachO(
            "Mach-O load command size overflow",
        ))?;
    if cmds_end > file_size {
        return Err(VerifyError::InvalidMacosMachO(
            "Mach-O load commands extend past end of file",
        ));
    }

    Ok(())
}

/// Constructs an authored, game-free minimal 64-byte `arm64` Mach-O binary (`MH_EXECUTE` or
/// `MH_DYLIB`) for clean-room unit and integration tests.
pub fn minimal_macho_arm64_bytes(role: MacosMachoRole) -> Vec<u8> {
    let mut bytes = vec![0_u8; 64];
    bytes[0..4].copy_from_slice(&MH_MAGIC_64.to_le_bytes());
    bytes[4..8].copy_from_slice(&CPU_TYPE_ARM64.to_le_bytes());
    bytes[8..12].copy_from_slice(&0_u32.to_le_bytes()); // CPU_SUBTYPE_ARM64_ALL
    bytes[12..16].copy_from_slice(&role.expected_filetype().to_le_bytes());
    bytes[16..20].copy_from_slice(&0_u32.to_le_bytes()); // ncmds = 0
    bytes[20..24].copy_from_slice(&0_u32.to_le_bytes()); // sizeofcmds = 0
    bytes[24..28].copy_from_slice(&0x0020_0085_u32.to_le_bytes()); // MH_NOUNDEFS | MH_DYLDLINK | MH_TWOLEVEL | MH_PIE
    bytes[28..32].copy_from_slice(&0_u32.to_le_bytes()); // reserved
                                                         // Minimal body (`arm64` `ret` = `0xD65F03C0` little-endian).
    bytes[32..36].copy_from_slice(&0xD65F_03C0_u32.to_le_bytes());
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

fn normalize_absolute_no_parent(path: &Path, what: &'static str) -> Result<PathBuf, BuildError> {
    if path.as_os_str().is_empty() || !path.is_absolute() || has_control_bytes(path) {
        return Err(invalid(what));
    }
    let stripped = strip_windows_verbatim_prefix(path);
    let mut normalized = PathBuf::new();
    for component in stripped.components() {
        match component {
            Component::ParentDir => return Err(invalid(what)),
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(invalid(what));
    }
    Ok(normalized)
}

fn check_existing_ancestors_not_symlink(
    normalized: &Path,
    what: &'static str,
) -> Result<(), BuildError> {
    let mut cursor = PathBuf::new();
    for component in normalized.components() {
        cursor.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if metadata_is_symlink_or_reparse(&meta) {
                    return Err(invalid(what));
                }
                if cursor != normalized && !meta.file_type().is_dir() {
                    return Err(invalid(what));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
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
    ffmpeg_prefix: Option<&Path>,
    macos_sdk: Option<&Path>,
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
    if let Some(ffmpeg) = ffmpeg_prefix {
        require_dir(
            ffmpeg,
            "ffmpeg_prefix must be an absolute non-symlink directory",
        )?;
    }
    if let Some(sdk) = macos_sdk {
        require_dir(sdk, "macos_sdk must be an absolute non-symlink directory")?;
    }
    Ok(python)
}

#[allow(clippy::too_many_arguments)]
fn build_macos_worker_env(
    tool_path: &[PathBuf],
    cpm: &Path,
    scratch: &Path,
    ffmpeg_prefix: Option<&Path>,
    macos_sdk: Option<&Path>,
    upscaling: Option<oot_contracts::UpscalerCapability>,
    metal_cache_key: Option<&str>,
    metal_compile_flags: &[String],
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

    let mut env: Vec<(OsString, OsString)> = vec![
        ("PATH".into(), joined_path),
        ("LC_ALL".into(), "C".into()),
        ("RX_TARGET".into(), "macos".into()),
        ("RX_RELEASE".into(), "1".into()),
        ("RELINK_VK_PREBUILT_OFF".into(), "1".into()),
        ("RELINK_NO_UPDATE_CHECK".into(), "1".into()),
        ("RX_CPM".into(), cpm_clean.into_os_string()),
        ("RELINK_VERSION".into(), MACOS_RELINK_VERSION.into()),
        ("PYTHONDONTWRITEBYTECODE".into(), "1".into()),
        ("TMPDIR".into(), temp_dir.into_os_string()),
        ("HOME".into(), home_dir.into_os_string()),
    ];

    if let Some(ffmpeg) = ffmpeg_prefix {
        env.push((
            "RELINK_FFMPEG".into(),
            strip_windows_verbatim_prefix(ffmpeg).into_os_string(),
        ));
    }
    if let Some(sdk) = macos_sdk {
        env.push((
            "SDKROOT".into(),
            strip_windows_verbatim_prefix(sdk).into_os_string(),
        ));
    }
    if let Some(key) = metal_cache_key {
        if !valid_hex(key, 64) {
            return Err(invalid("metal_cache_key must be 64 lowercase hex digits"));
        }
        env.push(("OOT_METAL_CACHE_KEY".into(), key.into()));
    }
    if !metal_compile_flags.is_empty() {
        let joined_flags = metal_compile_flags.join(" ");
        if !joined_flags
            .bytes()
            .all(|b| b.is_ascii() && !b.is_ascii_control())
        {
            return Err(invalid("metal_compile_flags must be printable ASCII"));
        }
        env.push(("OOT_METAL_COMPILE_FLAGS".into(), joined_flags.into()));
    }

    match upscaling {
        None => {}
        Some(
            oot_contracts::UpscalerCapability::MetalFxSpatial
            | oot_contracts::UpscalerCapability::MetalFxTemporal,
        ) => {
            env.push(("OOT_METALFX_BUILD".into(), "1".into()));
        }
        Some(oot_contracts::UpscalerCapability::FsrVulkan) => {
            return Err(invalid(
                "macOS Metal build does not support FSR-Vulkan upscaling",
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
        s == "RELINK_NGX_SDK" || s.starts_with("DYLD_")
    }));
    Ok(env)
}

fn hash_limited(file: fs::File, limit: u64) -> io::Result<(u64, String)> {
    let mut file = file.take(limit + 1);
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "file exceeds the verification size limit",
            ));
        }
        hasher.update(&buffer[..read]);
    }
    Ok((size, encode_hex(&hasher.finalize())))
}

// ---------------------------------------------------------------------------
// macOS game build specification, report, and orchestration
// ---------------------------------------------------------------------------

/// Verified size and SHA-256 record for one emitted file in a macOS game generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosGameFileRecord {
    /// Exact byte size of the file.
    pub size: u64,
    /// Lowercase 64-character SHA-256 hex digest.
    pub sha256: String,
}

/// Verified metadata record of a published macOS game generation (`artifact.manifest`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosGameArtifactRecord {
    /// Manifest schema version (`1`).
    pub format_version: u32,
    /// Artifact identifier (`oot-build.relink-game-macos.v1`).
    pub artifact_id: String,
    /// Verified `relink-game` Mach-O `arm64` executable record.
    pub relink_exe: MacosGameFileRecord,
    /// Verified `librelink_game.dylib` Mach-O `arm64` dylib record.
    pub relink_dylib: MacosGameFileRecord,
    /// Verified `image.bin` payload record.
    pub image: MacosGameFileRecord,
    /// Sorted list of verified allowlisted sidecar files.
    pub sidecars: Vec<(String, MacosGameFileRecord)>,
}

/// Strictly parsed `artifact.key` receipt binding a macOS game generation to `cache_key`,
/// `accepted_digest`, and `manifest_sha256` (`C10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosGameKeyReceipt {
    /// Receipt format version (`1`).
    pub format_version: u32,
    /// Artifact identifier (`oot-build.relink-game-macos.v1`).
    pub artifact_id: String,
    /// Deterministic C10 [`ProductionCacheKey`].
    pub cache_key: ProductionCacheKey,
    /// Canonical SHA-256 digest of the verified `AcceptedCopy`.
    pub accepted_digest: [u8; 32],
    /// SHA-256 digest of `artifact.manifest`.
    pub manifest_sha256: [u8; 32],
}

/// Combined verified artifact record and C10 key receipt for a macOS game generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosGameKeyedRecord {
    /// Verified artifact manifest record.
    pub artifact: MacosGameArtifactRecord,
    /// Verified C10 key receipt.
    pub receipt: MacosGameKeyReceipt,
}

/// Result returned by [`build_macos_relink_game`] and [`build_macos_relink_game_with_progress`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosGameBuildReport {
    /// Published immutable `generation-*` directory path.
    pub generation: PathBuf,
    /// Deterministic C10 [`ProductionCacheKey`] bound into `artifact.key`.
    pub cache_key: ProductionCacheKey,
    /// Verified [`MacosGameArtifactRecord`] sealed in `artifact.manifest`.
    pub artifact: MacosGameArtifactRecord,
}

/// Build specification for a macOS Apple Silicon (`arm64`) game generation.
#[derive(Debug, Clone)]
pub struct MacosGameBuildSpec {
    /// Staged, patched ProjectReLink source tree (absolute, read-only).
    pub source: PathBuf,
    /// Verified extracted copy directory containing `exefs/`, `romfs/`, `extract.manifest`.
    pub extracted: PathBuf,
    /// Prepared SHA-pinned `RX_CPM` directory (absolute).
    pub cpm: PathBuf,
    /// Optional explicit macOS FFmpeg prefix (`RELINK_FFMPEG`).
    pub ffmpeg_prefix: Option<PathBuf>,
    /// Optional explicit macOS SDK root (`SDKROOT`).
    pub macos_sdk: Option<PathBuf>,
    /// Absolute path to the Python 3 build driver executable.
    pub python: PathBuf,
    /// Explicit tool directories placed on `PATH` (including `clang`, `cmake`, `ninja`, `metal`).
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
    /// Validated Apple Silicon `arm64-apple-darwin*` target triple.
    pub target: TargetTriple,
    /// CPU baseline token (defaults to `apple-m1`).
    pub cpu_baseline: CpuBaseline,
    /// Host-path-free build option tokens folded into `ProductionCacheKey`.
    pub build_options: Vec<String>,
    /// Optional U13 upscaler build hook (`MetalFxSpatial`/`MetalFxTemporal` on macOS).
    pub upscaling: Option<oot_contracts::UpscalerCapability>,
    /// Optional 64-hex Metal shader cache key from `oot_platform_support::apple_metal::MetalCacheKey`.
    pub metal_cache_key: Option<String>,
    /// Optional deterministic `metal -c` compile flags from `AppleMetalTarget::compile_flags()`.
    pub metal_compile_flags: Vec<String>,
}

impl MacosGameBuildSpec {
    /// Creates a macOS game build specification with safe defaults (2 jobs, 1-hour deadline,
    /// `apple-m1` CPU baseline, and `R28`/`R11` build option tokens).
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
            ffmpeg_prefix: None,
            macos_sdk: None,
            python,
            tool_path,
            jobs: 2,
            deadline: Duration::from_secs(3600),
            relink_pin: PROJECT_RELINK_PIN_SHA.to_owned(),
            patch_series_digest,
            compiler,
            target,
            cpu_baseline: CpuBaseline::new(MACOS_DEFAULT_CPU_BASELINE)
                .expect("MACOS_DEFAULT_CPU_BASELINE must be valid"),
            build_options: vec![
                "RX_TARGET=macos".to_owned(),
                "RX_RELEASE=1".to_owned(),
                "RELINK_VK_PREBUILT_OFF=1".to_owned(),
                format!("RELINK_VERSION={MACOS_RELINK_VERSION}"),
            ],
            upscaling: None,
            metal_cache_key: None,
            metal_compile_flags: Vec::new(),
        }
    }

    /// Sets an explicit macOS FFmpeg prefix directory (`RELINK_FFMPEG`).
    pub fn with_ffmpeg_prefix(mut self, ffmpeg_prefix: PathBuf) -> Self {
        self.ffmpeg_prefix = Some(ffmpeg_prefix);
        self
    }

    /// Sets an explicit macOS SDK root (`SDKROOT`).
    pub fn with_macos_sdk(mut self, macos_sdk: PathBuf) -> Self {
        self.macos_sdk = Some(macos_sdk);
        self
    }

    /// Enables or disables an optional U13 MetalFX upscaler build hook.
    pub fn with_upscaling(mut self, upscaling: Option<oot_contracts::UpscalerCapability>) -> Self {
        self.upscaling = upscaling;
        self
    }

    /// Binds a deterministic 64-hex Metal cache key (`U07`) into the C10 cache key and worker env.
    pub fn with_metal_cache_key(mut self, key_hex: impl Into<String>) -> Self {
        self.metal_cache_key = Some(key_hex.into());
        self
    }

    /// Attaches deterministic `metal -c` compile flags (`U07`) passed to the build worker.
    pub fn with_metal_compile_flags(mut self, flags: Vec<String>) -> Self {
        self.metal_compile_flags = flags;
        self
    }

    /// Computes the deterministic C10 [`ProductionCacheKey`] for this spec and `accepted`,
    /// folding `UpscalingBuildOption` and optional `metal_cache_key` without leaking host paths.
    pub fn cache_key(&self, accepted: &AcceptedCopy) -> Result<ProductionCacheKey, CacheKeyError> {
        let mut owned_options = self.build_options.clone();
        if let Some(ref metal_key) = self.metal_cache_key {
            if !valid_hex(metal_key, 64) {
                return Err(CacheKeyError::InvalidCharacter(CacheKeyField::Option));
            }
            owned_options.push(format!("OOT_METAL_CACHE_KEY={metal_key}"));
        }
        let option_refs: Vec<&str> = owned_options.iter().map(String::as_str).collect();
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

/// Builds, verifies, and atomically publishes a keyed macOS `arm64` game generation under `output_root`.
pub fn build_macos_relink_game<C>(
    spec: &MacosGameBuildSpec,
    accepted: &AcceptedCopy,
    output_root: &Path,
    cancelled: C,
) -> Result<MacosGameBuildReport, BuildError>
where
    C: FnMut() -> bool,
{
    let mut ignore_lines = |_: &str| {};
    build_macos_relink_game_with_progress(spec, accepted, output_root, &mut ignore_lines, cancelled)
}

/// Builds, verifies, and atomically publishes a keyed macOS `arm64` game generation under
/// `output_root`, streaming every stdout line (including `[RELINK_PROGRESS]` and `@@stage` lines)
/// live to `on_line`.
pub fn build_macos_relink_game_with_progress<F, C>(
    spec: &MacosGameBuildSpec,
    accepted: &AcceptedCopy,
    output_root: &Path,
    on_line: &mut F,
    mut cancelled: C,
) -> Result<MacosGameBuildReport, BuildError>
where
    F: FnMut(&str) + ?Sized,
    C: FnMut() -> bool,
{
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
    let python = validate_driver_and_tool_paths(
        &spec.python,
        &spec.tool_path,
        spec.ffmpeg_prefix.as_deref(),
        spec.macos_sdk.as_deref(),
    )?;
    let ffmpeg = match &spec.ffmpeg_prefix {
        Some(dir) => Some(require_dir(
            dir,
            "ffmpeg_prefix must be an absolute non-symlink directory",
        )?),
        None => None,
    };
    let macos_sdk = match &spec.macos_sdk {
        Some(dir) => Some(require_dir(
            dir,
            "macos_sdk must be an absolute non-symlink directory",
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
        let env = build_macos_worker_env(
            &spec.tool_path,
            &cpm,
            &scratch,
            ffmpeg.as_deref(),
            macos_sdk.as_deref(),
            spec.upscaling,
            spec.metal_cache_key.as_deref(),
            &spec.metal_compile_flags,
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

        for required in [
            MACOS_GAME_EXECUTABLE_NAME,
            MACOS_GAME_DYLIB_NAME,
            MACOS_IMAGE_BIN_NAME,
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
                return Err(BuildError::GameVerification(
                    VerifyError::UnexpectedGameEntries,
                ));
            };
            let is_required = matches!(
                name_str,
                MACOS_GAME_EXECUTABLE_NAME | MACOS_GAME_DYLIB_NAME | MACOS_IMAGE_BIN_NAME
            );
            let is_sidecar = MACOS_OPTIONAL_SIDECAR_FILES.contains(&name_str);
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

        let generation = publish_keyed_macos_relink_game_generation(
            &root,
            staging.path(),
            accepted.accepted_digest(),
            cache_key,
        )
        .map_err(BuildError::GameVerification)?;
        if staging.path().exists() {
            let _ = fs::remove_dir_all(staging.path());
        }
        let verified = verify_keyed_macos_relink_game_generation(
            &generation,
            cache_key,
            accepted.accepted_digest(),
        )
        .map_err(BuildError::GameVerification)?;
        Ok(MacosGameBuildReport {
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

fn check_macos_game_layout(
    dir: &Path,
    allow_manifest: bool,
) -> Result<(PathBuf, Vec<String>), VerifyError> {
    let dir = normalize_verify_path(dir)?;
    let meta = fs::symlink_metadata(&dir)?;
    if metadata_is_symlink_or_reparse(&meta) || !meta.file_type().is_dir() {
        return Err(VerifyError::UnexpectedGameEntries);
    }
    let max_entries = 5 + MACOS_OPTIONAL_SIDECAR_FILES.len() + TOLERATED_DIRS.len();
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
            MACOS_GAME_EXECUTABLE_NAME | MACOS_GAME_DYLIB_NAME | MACOS_IMAGE_BIN_NAME => {
                file_type.is_file()
            }
            MANIFEST_NAME | KEY_RECEIPT_NAME => allow_manifest && file_type.is_file(),
            other if MACOS_OPTIONAL_SIDECAR_FILES.contains(&other) => {
                if file_type.is_file() {
                    sidecars.push(other.to_owned());
                    true
                } else {
                    false
                }
            }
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

fn measure_macos_game_file(dir: &Path, name: &str) -> Result<MacosGameFileRecord, VerifyError> {
    let path = dir.join(name);
    let limit = match name {
        MACOS_GAME_EXECUTABLE_NAME => {
            validate_macos_macho_arm64(&path, MacosMachoRole::Executable)?;
            MAX_MACHO_EXECUTABLE_BYTES
        }
        MACOS_GAME_DYLIB_NAME => {
            validate_macos_macho_arm64(&path, MacosMachoRole::Dylib)?;
            MAX_MACHO_DYLIB_BYTES
        }
        MACOS_IMAGE_BIN_NAME => MAX_IMAGE_BYTES,
        other if other.ends_with(".dylib") => {
            validate_macos_macho_arm64(&path, MacosMachoRole::Dylib)?;
            MAX_SIDECAR_BYTES
        }
        _ => MAX_SIDECAR_BYTES,
    };
    let (size, sha256) = hash_limited(open_regular_file(&path)?, limit)?;
    if name == MACOS_IMAGE_BIN_NAME && size == 0 {
        return Err(bad_game_manifest("image is empty"));
    }
    Ok(MacosGameFileRecord { size, sha256 })
}

fn render_game_manifest(record: &MacosGameArtifactRecord) -> String {
    let mut out = format!(
        "format_version={}\nartifact_id={}\nrelink_exe_size={}\nrelink_exe_sha256={}\nrelink_dylib_size={}\nrelink_dylib_sha256={}\nimage_size={}\nimage_sha256={}\n",
        record.format_version,
        record.artifact_id,
        record.relink_exe.size,
        record.relink_exe.sha256,
        record.relink_dylib.size,
        record.relink_dylib.sha256,
        record.image.size,
        record.image.sha256,
    );
    for (name, rec) in &record.sidecars {
        out.push_str(&format!("sidecar={name}:{}:{}\n", rec.size, rec.sha256));
    }
    out
}

fn render_key_receipt(receipt: &MacosGameKeyReceipt) -> String {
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

fn parse_game_manifest(dir: &Path) -> Result<(MacosGameArtifactRecord, [u8; 32]), VerifyError> {
    let bytes = read_bounded_text(&dir.join(MANIFEST_NAME), MAX_GAME_MANIFEST_BYTES)?;
    let text =
        std::str::from_utf8(&bytes).map_err(|_| bad_game_manifest("manifest is not UTF-8"))?;
    if !text.ends_with('\n') {
        return Err(bad_game_manifest("missing final newline"));
    }
    let lines: Vec<&str> = text.split_terminator('\n').collect();
    if lines.len() < 8
        || lines.len() > 8 + MACOS_OPTIONAL_SIDECAR_FILES.len()
        || lines[0] != "format_version=1"
        || lines[1] != format!("artifact_id={MACOS_RELINK_GAME_ARTIFACT_ID}")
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
        if !MACOS_OPTIONAL_SIDECAR_FILES.contains(&name) {
            return Err(bad_game_manifest(
                "manifest sidecar name is not allowlisted",
            ));
        }
        if !valid_hex(sha_str, 64) {
            return Err(bad_game_manifest("sidecar digest is invalid"));
        }
        sidecars.push((
            name.to_owned(),
            MacosGameFileRecord {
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

    let record = MacosGameArtifactRecord {
        format_version: 1,
        artifact_id: MACOS_RELINK_GAME_ARTIFACT_ID.to_owned(),
        relink_exe: MacosGameFileRecord {
            size: size_field(lines[2], "relink_exe_size=")?,
            sha256: digest_field(lines[3], "relink_exe_sha256=")?,
        },
        relink_dylib: MacosGameFileRecord {
            size: size_field(lines[4], "relink_dylib_size=")?,
            sha256: digest_field(lines[5], "relink_dylib_sha256=")?,
        },
        image: MacosGameFileRecord {
            size: size_field(lines[6], "image_size=")?,
            sha256: digest_field(lines[7], "image_sha256=")?,
        },
        sidecars,
    };
    let manifest_sha256: [u8; 32] = Sha256::digest(&bytes).into();
    Ok((record, manifest_sha256))
}

/// Reads and strictly parses `<generation>/artifact.key` without following symlinks.
pub fn read_macos_relink_game_key_receipt(
    generation: &Path,
) -> Result<MacosGameKeyReceipt, VerifyError> {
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
        || lines[1] != format!("artifact_id={MACOS_RELINK_GAME_ARTIFACT_ID}")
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
    Ok(MacosGameKeyReceipt {
        format_version: 1,
        artifact_id: MACOS_RELINK_GAME_ARTIFACT_ID.to_owned(),
        cache_key,
        accepted_digest,
        manifest_sha256,
    })
}

fn verify_macos_game_generation_inner(
    generation: &Path,
) -> Result<(PathBuf, MacosGameArtifactRecord, [u8; 32]), VerifyError> {
    let (generation, present_sidecars) = check_macos_game_layout(generation, true)?;
    let (expected, manifest_sha256) = parse_game_manifest(&generation)?;
    let expected_sidecar_names: Vec<String> =
        expected.sidecars.iter().map(|(n, _)| n.clone()).collect();
    if present_sidecars != expected_sidecar_names {
        return Err(VerifyError::UnexpectedGameEntries);
    }

    for (name, want) in [
        (MACOS_GAME_EXECUTABLE_NAME, &expected.relink_exe),
        (MACOS_GAME_DYLIB_NAME, &expected.relink_dylib),
        (MACOS_IMAGE_BIN_NAME, &expected.image),
    ] {
        let actual = measure_macos_game_file(&generation, name)?;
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
        let actual = measure_macos_game_file(&generation, name)?;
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

/// Verifies an immutable macOS game generation (`relink-game`, `librelink_game.dylib`,
/// `image.bin`, optional sidecars, `artifact.manifest`, and optional `artifact.key`).
pub fn verify_macos_relink_game_generation(
    generation: &Path,
) -> Result<MacosGameArtifactRecord, VerifyError> {
    let (generation, record, manifest_sha256) = verify_macos_game_generation_inner(generation)?;
    match fs::symlink_metadata(generation.join(KEY_RECEIPT_NAME)) {
        Ok(_) => {
            let receipt = read_macos_relink_game_key_receipt(&generation)?;
            if receipt.manifest_sha256 != manifest_sha256 {
                return Err(VerifyError::KeyManifestMismatch);
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(record)
}

/// Verifies a published keyed macOS game generation against `expected_key` and
/// `expected_accepted_digest`, requiring `artifact.key` and exact manifest binding.
pub fn verify_keyed_macos_relink_game_generation(
    generation: &Path,
    expected_key: ProductionCacheKey,
    expected_accepted_digest: [u8; 32],
) -> Result<MacosGameKeyedRecord, VerifyError> {
    let (generation, artifact, manifest_sha256) = verify_macos_game_generation_inner(generation)?;
    let receipt = read_macos_relink_game_key_receipt(&generation)?;
    if receipt.cache_key != expected_key || receipt.accepted_digest != expected_accepted_digest {
        return Err(VerifyError::KeyMismatch);
    }
    if receipt.manifest_sha256 != manifest_sha256 {
        return Err(VerifyError::KeyManifestMismatch);
    }
    Ok(MacosGameKeyedRecord { artifact, receipt })
}

/// Finds the first verified keyed macOS game generation matching `expected_key` and
/// `expected_accepted_digest` under a trusted `output_root`.
pub fn lookup_verified_macos_relink_game_generation(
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
        if verify_keyed_macos_relink_game_generation(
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

/// Seals a staged macOS game directory into an immutable content-addressed `generation-*`
/// directory under `output_root`.
pub fn publish_macos_relink_game_generation(
    output_root: &Path,
    staged: &Path,
) -> Result<PathBuf, VerifyError> {
    publish_macos_game_generation_inner(output_root, staged, None)
}

/// Seals a staged macOS game directory into an immutable keyed `generation-*` directory under
/// `output_root`, recording `accepted_digest` and `cache_key` in `artifact.key`.
pub fn publish_keyed_macos_relink_game_generation(
    output_root: &Path,
    staged: &Path,
    accepted_digest: [u8; 32],
    cache_key: ProductionCacheKey,
) -> Result<PathBuf, VerifyError> {
    publish_macos_game_generation_inner(output_root, staged, Some((cache_key, accepted_digest)))
}

fn write_new_synced(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    file.write_all(contents)?;
    file.sync_all()
}

fn publish_macos_game_generation_inner(
    output_root: &Path,
    staged: &Path,
    key_binding: Option<(ProductionCacheKey, [u8; 32])>,
) -> Result<PathBuf, VerifyError> {
    let output_root = normalize_verify_path(output_root)?;
    let (staged, sidecar_names) = check_macos_game_layout(staged, false)?;
    let mut sidecars = Vec::with_capacity(sidecar_names.len());
    for name in &sidecar_names {
        sidecars.push((name.clone(), measure_macos_game_file(&staged, name)?));
    }
    let record = MacosGameArtifactRecord {
        format_version: 1,
        artifact_id: MACOS_RELINK_GAME_ARTIFACT_ID.to_owned(),
        relink_exe: measure_macos_game_file(&staged, MACOS_GAME_EXECUTABLE_NAME)?,
        relink_dylib: measure_macos_game_file(&staged, MACOS_GAME_DYLIB_NAME)?,
        image: measure_macos_game_file(&staged, MACOS_IMAGE_BIN_NAME)?,
        sidecars,
    };
    let manifest = render_game_manifest(&record);
    let manifest_sha256: [u8; 32] = Sha256::digest(manifest.as_bytes()).into();
    let receipt = key_binding.map(|(cache_key, accepted_digest)| MacosGameKeyReceipt {
        format_version: 1,
        artifact_id: MACOS_RELINK_GAME_ARTIFACT_ID.to_owned(),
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
                let verified = verify_keyed_macos_relink_game_generation(
                    &generation,
                    expected.cache_key,
                    expected.accepted_digest,
                )?;
                if verified.artifact != record || verified.receipt != *expected {
                    return Err(VerifyError::DigestMismatch);
                }
            } else if verify_macos_relink_game_generation(&generation)? != record {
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
            let verified = verify_keyed_macos_relink_game_generation(
                &staged,
                expected.cache_key,
                expected.accepted_digest,
            )?;
            if verified.artifact != record || verified.receipt != *expected {
                return Err(VerifyError::DigestMismatch);
            }
        } else if verify_macos_relink_game_generation(&staged)? != record {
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
// C11: macOS generation retention, advisory locking, and eviction
// ---------------------------------------------------------------------------

/// Policy governing retention and eviction of published macOS game generations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosGameRetentionPolicy {
    /// Maximum number of verified last-good rollback generations kept besides `active`.
    pub keep_rollbacks: usize,
    /// Maximum total bytes kept across retained generations under `output_root`.
    pub max_bytes: u64,
}

impl Default for MacosGameRetentionPolicy {
    /// Returns the default macOS retention policy (2 rollbacks, 64 GiB max root size).
    fn default() -> Self {
        Self {
            keep_rollbacks: MACOS_DEFAULT_KEEP_ROLLBACKS,
            max_bytes: MACOS_DEFAULT_MAX_GAME_ROOT_BYTES,
        }
    }
}

/// Inputs to [`prune_macos_relink_game_generations`].
#[derive(Debug, Clone)]
pub struct MacosGameRetentionRequest<'a> {
    /// Trusted output root holding `generation-*` directories.
    pub output_root: &'a Path,
    /// Currently active generation, if any (never deleted).
    pub active: Option<&'a Path>,
    /// Ordered list of last-good rollback generations (newest first).
    pub rollback_order: &'a [PathBuf],
    /// Additional generations currently in use (never deleted).
    pub in_use: &'a [PathBuf],
    /// Retention limits to enforce.
    pub policy: &'a MacosGameRetentionPolicy,
}

/// Summary of one macOS generation retention and eviction pass.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MacosGameRetentionReport {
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

/// Path-free failure during macOS game generation retention, locking, or eviction (`M10`).
#[derive(Debug)]
pub enum MacosGameRetentionError {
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
    /// Active generation failed manifest/Mach-O verification.
    InvalidActiveGeneration(VerifyError),
    /// Underlying filesystem I/O error.
    Io(io::Error),
}

impl fmt::Display for MacosGameRetentionError {
    /// Formats a path-free diagnostic for retention, lock, symlink, or eviction failures.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPolicy(reason) => {
                write!(f, "invalid macOS game retention policy: {reason}")
            }
            Self::NotAChild => {
                f.write_str("generation is not a direct generation-* child of output root")
            }
            Self::ActiveGenerationProtected => f.write_str("refused deleting active generation"),
            Self::GenerationInUse => f.write_str("generation is currently in use"),
            Self::SymlinkRefused => {
                f.write_str("refused symlink or reparse point during macOS game retention")
            }
            Self::UnsafeEntry => f.write_str("unsafe non-regular entry in generation tree"),
            Self::InvalidActiveGeneration(error) => {
                write!(f, "active generation failed verification: {error}")
            }
            Self::Io(error) => write!(f, "macOS game retention I/O error: {}", error.kind()),
        }
    }
}

impl std::error::Error for MacosGameRetentionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidActiveGeneration(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for MacosGameRetentionError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Advisory OS lock marking a published macOS game generation as currently in use.
#[derive(Debug)]
pub struct MacosGameGenerationLock {
    file: Option<File>,
    generation: PathBuf,
    lock_path: PathBuf,
}

impl MacosGameGenerationLock {
    /// Acquires a non-blocking shared advisory lock on `generation`.
    pub fn acquire(generation: &Path) -> Result<Self, MacosGameRetentionError> {
        let generation = normalize_retention_path(generation)?;
        check_retention_ancestors_not_symlink(&generation)?;
        let Some(parent) = generation.parent().filter(|p| !p.as_os_str().is_empty()) else {
            return Err(MacosGameRetentionError::NotAChild);
        };
        let Some(name) = generation
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_owned)
        else {
            return Err(MacosGameRetentionError::NotAChild);
        };
        if !name.starts_with("generation-") {
            return Err(MacosGameRetentionError::NotAChild);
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
                        return Err(MacosGameRetentionError::Io(e));
                    }
                };
                if metadata_is_symlink_or_reparse(&lock_meta)
                    || !same_opened_file(&file, &lock_meta)?
                {
                    let _ = file.unlock();
                    drop(file);
                    return Err(MacosGameRetentionError::GenerationInUse);
                }
                Ok(Self {
                    file: Some(file),
                    generation: canon_gen,
                    lock_path,
                })
            }
            Err(TryLockError::WouldBlock) => Err(MacosGameRetentionError::GenerationInUse),
            Err(TryLockError::Error(error)) => Err(MacosGameRetentionError::Io(error)),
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

impl Drop for MacosGameGenerationLock {
    fn drop(&mut self) {
        self.close_handle();
    }
}

fn normalize_retention_path(path: &Path) -> Result<PathBuf, MacosGameRetentionError> {
    if path.as_os_str().is_empty() || !path.is_absolute() || has_control_bytes(path) {
        return Err(MacosGameRetentionError::NotAChild);
    }
    let stripped = strip_windows_verbatim_prefix(path);
    let mut normalized = PathBuf::new();
    for component in stripped.components() {
        match component {
            Component::ParentDir => return Err(MacosGameRetentionError::NotAChild),
            other => normalized.push(other.as_os_str()),
        }
    }
    if normalized.as_os_str().is_empty() {
        return Err(MacosGameRetentionError::NotAChild);
    }
    Ok(normalized)
}

fn check_retention_ancestors_not_symlink(normalized: &Path) -> Result<(), MacosGameRetentionError> {
    let mut cursor = PathBuf::new();
    for component in normalized.components() {
        cursor.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        let meta = fs::symlink_metadata(&cursor)?;
        if metadata_is_symlink_or_reparse(&meta) {
            return Err(MacosGameRetentionError::SymlinkRefused);
        }
        if cursor != normalized && !meta.file_type().is_dir() {
            return Err(MacosGameRetentionError::UnsafeEntry);
        }
    }
    Ok(())
}

fn check_real_dir_no_symlink(path: &Path) -> Result<(), MacosGameRetentionError> {
    let meta = fs::symlink_metadata(path)?;
    if metadata_is_symlink_or_reparse(&meta) {
        return Err(MacosGameRetentionError::SymlinkRefused);
    }
    if !meta.file_type().is_dir() {
        return Err(MacosGameRetentionError::UnsafeEntry);
    }
    Ok(())
}

fn sibling_lock_path(root: &Path, gen_name: &str) -> PathBuf {
    root.join(format!(".{gen_name}.lock"))
}

fn same_opened_file(
    file: &File,
    link_meta: &fs::Metadata,
) -> Result<bool, MacosGameRetentionError> {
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

fn open_lock_file(path: &Path, create: bool) -> Result<File, MacosGameRetentionError> {
    if let Ok(meta) = fs::symlink_metadata(path) {
        if metadata_is_symlink_or_reparse(&meta) {
            return Err(MacosGameRetentionError::SymlinkRefused);
        }
        if !meta.file_type().is_file() {
            return Err(MacosGameRetentionError::UnsafeEntry);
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
        let o_nofollow = if cfg!(any(target_os = "macos", target_os = "ios")) {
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
        return Err(MacosGameRetentionError::SymlinkRefused);
    }
    Ok(file)
}

fn measure_tree_bytes_no_symlink(root: &Path) -> Result<u64, MacosGameRetentionError> {
    check_real_dir_no_symlink(root)?;
    let mut total = 0_u64;
    let mut stack = vec![(root.to_path_buf(), 0_usize)];
    let mut seen = 0_usize;
    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_TOLERATED_DEPTH {
            return Err(MacosGameRetentionError::UnsafeEntry);
        }
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            seen += 1;
            if seen > MAX_TOLERATED_ENTRIES {
                return Err(MacosGameRetentionError::UnsafeEntry);
            }
            let meta = fs::symlink_metadata(entry.path())?;
            if metadata_is_symlink_or_reparse(&meta) {
                return Err(MacosGameRetentionError::SymlinkRefused);
            }
            if meta.file_type().is_dir() {
                stack.push((entry.path(), depth + 1));
            } else if meta.file_type().is_file() {
                total = total.saturating_add(meta.len());
            } else {
                return Err(MacosGameRetentionError::UnsafeEntry);
            }
        }
    }
    Ok(total)
}

fn remove_tree_no_symlink(root: &Path) -> Result<(), MacosGameRetentionError> {
    let _ = measure_tree_bytes_no_symlink(root)?;
    fs::remove_dir_all(root)?;
    Ok(())
}

fn resolve_direct_generation_child(
    canon_root: &Path,
    candidate: &Path,
) -> Result<(String, PathBuf), MacosGameRetentionError> {
    let norm = normalize_retention_path(candidate)?;
    check_retention_ancestors_not_symlink(&norm)?;
    let Some(name) = norm.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
        return Err(MacosGameRetentionError::NotAChild);
    };
    if !name.starts_with("generation-") {
        return Err(MacosGameRetentionError::NotAChild);
    }
    let Some(parent) = norm.parent() else {
        return Err(MacosGameRetentionError::NotAChild);
    };
    let canon_parent = canonicalize_clean(parent)?;
    if canon_parent != canon_root {
        return Err(MacosGameRetentionError::NotAChild);
    }
    Ok((name.clone(), canon_root.join(name)))
}

/// Evicts a single direct `generation-*` child of `output_root`, refusing to delete `active`,
/// symlinked entries, or any generation holding an active [`MacosGameGenerationLock`].
pub fn evict_macos_relink_game_generation(
    output_root: &Path,
    generation: &Path,
    active: Option<&Path>,
) -> Result<u64, MacosGameRetentionError> {
    let norm_root = normalize_retention_path(output_root)?;
    check_retention_ancestors_not_symlink(&norm_root)?;
    check_real_dir_no_symlink(&norm_root)?;
    let canon_root = canonicalize_clean(&norm_root)?;

    let (gen_name, canon_gen) = resolve_direct_generation_child(&canon_root, generation)?;
    if let Some(active_path) = active {
        let (_, canon_active) = resolve_direct_generation_child(&canon_root, active_path)?;
        if canon_active == canon_gen {
            return Err(MacosGameRetentionError::ActiveGenerationProtected);
        }
    }

    let lock_path = sibling_lock_path(&canon_root, &gen_name);
    let lock_file = open_lock_file(&lock_path, true)?;
    match lock_file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err(MacosGameRetentionError::GenerationInUse),
        Err(TryLockError::Error(error)) => return Err(MacosGameRetentionError::Io(error)),
    }

    let bytes = measure_tree_bytes_no_symlink(&canon_gen)?;
    remove_tree_no_symlink(&canon_gen)?;
    let _ = lock_file.unlock();
    drop(lock_file);
    let _ = fs::remove_file(&lock_path);
    Ok(bytes)
}

/// Prunes older or invalid macOS game generations and abandoned `staging-*` directories under
/// `request.output_root` while protecting `active`, `in_use`, and locked generations (`C11`).
pub fn prune_macos_relink_game_generations(
    request: &MacosGameRetentionRequest<'_>,
) -> Result<MacosGameRetentionReport, MacosGameRetentionError> {
    if request.policy.max_bytes == 0 {
        return Err(MacosGameRetentionError::InvalidPolicy(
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
        verify_macos_relink_game_generation(&canon_active)
            .map_err(MacosGameRetentionError::InvalidActiveGeneration)?;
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

    let mut report = MacosGameRetentionReport::default();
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
        let verified = verify_macos_relink_game_generation(&path).is_ok();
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

    // Order verified rollback candidates: explicit `rollback_order` first, then newest mtime, then name.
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
        match evict_macos_relink_game_generation(&canon_root, &cand.path, request.active) {
            Ok(freed) => {
                report.removed.push(cand.path);
                report.freed_bytes = report.freed_bytes.saturating_add(freed);
            }
            Err(MacosGameRetentionError::GenerationInUse) => {
                retained_bytes = retained_bytes.saturating_add(cand.bytes);
                kept_list.push(cand);
            }
            Err(err) => return Err(err),
        }
    }

    // Ensure active generation appears first if present, then sorted deterministically.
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
