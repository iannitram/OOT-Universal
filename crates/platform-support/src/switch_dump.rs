// SPDX-License-Identifier: MIT
// Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
// Copyright (c) 2026 ACNHRecomp contributors
// Adapted from iannitram/universal-libs v0.5.0 @ 4ee2657d7fec9f88ab388bb25038e9a4c47a4044
// (crates/switch/src/{dump.rs,error.rs}).
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Pure-Rust Nintendo Switch `exefs`/`romfs` dump layout and `main.npdm` `ACI0`
//! program-ID validator.

use std::fmt;
use std::fs;
use std::path::Path;

/// Expected `main.npdm` metadata magic (`b"META"`).
pub const NPDM_META_MAGIC: [u8; 4] = *b"META";

/// Expected `ACI0` section magic inside `main.npdm` (`b"ACI0"`).
pub const NPDM_ACI0_MAGIC: [u8; 4] = *b"ACI0";

/// Errors returned while validating an extracted Switch dump layout or `main.npdm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchDumpError {
    /// Required dump directory (`exefs` or `romfs`) is missing.
    MissingDirectory(&'static str),
    /// Required ExeFS file (`main` or `main.npdm`) is missing.
    MissingFile(&'static str),
    /// `main.npdm` is truncated or lacks `META`/`ACI0` magic.
    InvalidNpdm(&'static str),
    /// Extracted program ID does not match the caller's expected title ID.
    ProgramIdMismatch {
        /// Expected 64-bit program ID.
        expected: u64,
        /// Program ID parsed from `ACI0`.
        actual: u64,
    },
    /// Filesystem read failed.
    Io(String),
}

impl fmt::Display for SwitchDumpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingDirectory(name) => write!(f, "dump is missing `{name}` directory"),
            Self::MissingFile(name) => write!(f, "dump is missing `{name}` file"),
            Self::InvalidNpdm(msg) => write!(f, "invalid main.npdm: {msg}"),
            Self::ProgramIdMismatch { expected, actual } => {
                write!(
                    f,
                    "program ID mismatch: expected {expected:016x}, got {actual:016x}"
                )
            }
            Self::Io(msg) => write!(f, "dump I/O error: {msg}"),
        }
    }
}

impl std::error::Error for SwitchDumpError {}

/// Verified metadata extracted from a Switch dump directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchDumpInfo {
    /// 64-bit program ID extracted from `main.npdm`'s `ACI0` header.
    pub program_id: u64,
    /// Whether `exefs/main` exists as a regular file.
    pub has_exefs_main: bool,
    /// Whether `romfs` exists as a directory.
    pub has_romfs: bool,
}

/// Parses the 64-bit program ID from `main.npdm` `META` -> `ACI0` header bytes.
pub fn parse_npdm_program_id(npdm: &[u8]) -> Result<u64, SwitchDumpError> {
    if npdm.len() < 0x80 {
        return Err(SwitchDumpError::InvalidNpdm("shorter than 0x80 bytes"));
    }
    if npdm[0..4] != NPDM_META_MAGIC {
        return Err(SwitchDumpError::InvalidNpdm("missing META magic"));
    }
    let aci0_off = u32::from_le_bytes([npdm[0x70], npdm[0x71], npdm[0x72], npdm[0x73]]) as usize;
    let aci0_end = aci0_off
        .checked_add(0x18)
        .ok_or(SwitchDumpError::InvalidNpdm("ACI0 offset overflow"))?;
    if aci0_end > npdm.len() {
        return Err(SwitchDumpError::InvalidNpdm("ACI0 header out of bounds"));
    }
    if npdm[aci0_off..aci0_off + 4] != NPDM_ACI0_MAGIC {
        return Err(SwitchDumpError::InvalidNpdm("missing ACI0 magic"));
    }
    let pid_bytes = &npdm[aci0_off + 0x10..aci0_off + 0x18];
    Ok(u64::from_le_bytes([
        pid_bytes[0],
        pid_bytes[1],
        pid_bytes[2],
        pid_bytes[3],
        pid_bytes[4],
        pid_bytes[5],
        pid_bytes[6],
        pid_bytes[7],
    ]))
}

fn is_link_like(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

/// Validates a Switch dump root directory containing `exefs/main`, `exefs/main.npdm`, and `romfs/`.
pub fn validate_switch_dump_layout(
    dump_root: &Path,
    expected_program_id: Option<u64>,
) -> Result<SwitchDumpInfo, SwitchDumpError> {
    use std::io::Read;
    const MAX_NPDM_BYTES: usize = 1024 * 1024;

    let exefs = dump_root.join("exefs");
    let romfs = dump_root.join("romfs");
    let exefs_meta =
        fs::symlink_metadata(&exefs).map_err(|_| SwitchDumpError::MissingDirectory("exefs"))?;
    if is_link_like(&exefs_meta) || !exefs_meta.is_dir() {
        return Err(SwitchDumpError::MissingDirectory("exefs"));
    }
    let romfs_meta =
        fs::symlink_metadata(&romfs).map_err(|_| SwitchDumpError::MissingDirectory("romfs"))?;
    if is_link_like(&romfs_meta) || !romfs_meta.is_dir() {
        return Err(SwitchDumpError::MissingDirectory("romfs"));
    }
    let main_nso = exefs.join("main");
    let main_meta =
        fs::symlink_metadata(&main_nso).map_err(|_| SwitchDumpError::MissingFile("exefs/main"))?;
    if is_link_like(&main_meta) || !main_meta.is_file() {
        return Err(SwitchDumpError::MissingFile("exefs/main"));
    }
    let npdm_path = exefs.join("main.npdm");
    let npdm_meta = fs::symlink_metadata(&npdm_path)
        .map_err(|_| SwitchDumpError::MissingFile("exefs/main.npdm"))?;
    if is_link_like(&npdm_meta) || !npdm_meta.is_file() {
        return Err(SwitchDumpError::MissingFile("exefs/main.npdm"));
    }
    let npdm_file = fs::File::open(&npdm_path)
        .map_err(|e| SwitchDumpError::Io(crate::app_dirs::redact_host_paths(&e.to_string())))?;
    let mut npdm_bytes = Vec::new();
    npdm_file
        .take(MAX_NPDM_BYTES as u64 + 1)
        .read_to_end(&mut npdm_bytes)
        .map_err(|e| SwitchDumpError::Io(crate::app_dirs::redact_host_paths(&e.to_string())))?;
    if npdm_bytes.len() > MAX_NPDM_BYTES {
        return Err(SwitchDumpError::InvalidNpdm("exceeds 1 MiB limit"));
    }
    let program_id = parse_npdm_program_id(&npdm_bytes)?;
    if let Some(expected) = expected_program_id {
        if program_id != expected {
            return Err(SwitchDumpError::ProgramIdMismatch {
                expected,
                actual: program_id,
            });
        }
    }
    Ok(SwitchDumpInfo {
        program_id,
        has_exefs_main: true,
        has_romfs: true,
    })
}
