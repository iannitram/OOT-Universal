// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Pure-Rust Mach-O 64-bit `CPU_TYPE_ARM64` `LC_BUILD_VERSION` (`PLATFORM_MACOS`)
//! verifier checking `minos`/`sdk` metadata without executing external tools (`M16`).
//!
//! Adapted from `iannitram/universal-libs` (`build_platform.rs` and `mach.rs`) at commit
//! `b9766eba18fad132cf24f34225b66f62abd141dc` (`MIT`). See
//! `crates/platform-support/licenses/universal-libs-MIT.txt`.

use std::fmt;

/// Mach-O `CPU_TYPE_ARM64` constant (Apple Silicon).
pub const CPU_TYPE_ARM64: u32 = 0x0100_000c;

/// Mach-O `CPU_TYPE_X86_64` constant (64-bit Intel).
pub const CPU_TYPE_X86_64: u32 = 0x0100_0007;

/// Mach-O `LC_BUILD_VERSION` load command identifier.
pub const LC_BUILD_VERSION: u32 = 0x32;

/// Mach-O `PLATFORM_MACOS` tag.
pub const PLATFORM_MACOS: u32 = 1;

const MACH64_HEADER_LEN: usize = 32;

/// Platform identifier decoded from `LC_BUILD_VERSION`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildPlatform {
    /// macOS (`1`).
    MacOs,
    /// iOS device (`2`).
    Ios,
    /// Mac Catalyst (`6`).
    MacCatalyst,
    /// iOS Simulator (`7`).
    IosSimulator,
    /// Any other platform tag.
    Other(u32),
}

/// Decoded Mach-O `LC_BUILD_VERSION` summary (`minos`/`sdk` packed as `major.minor.patch`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MachBuildVersion {
    /// Target platform reported by `LC_BUILD_VERSION`.
    pub platform: BuildPlatform,
    /// Minimum OS version packed as `(major << 16) | (minor << 8) | patch`.
    pub minos: u32,
    /// SDK version packed as `(major << 16) | (minor << 8) | patch`.
    pub sdk: u32,
}

/// Errors produced when verifying a Mach-O 64-bit ARM64 macOS binary (`M16`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachBuildError {
    /// Input is not a thin 64-bit little-endian Mach-O binary.
    NotMachO64,
    /// Input is a universal (fat) Mach-O archive rather than a thin slice.
    FatBinary,
    /// Input CPU type is not `CPU_TYPE_ARM64`.
    UnsupportedCpu(u32),
    /// Header or load command is truncated or malformed.
    TruncatedOrMalformed,
    /// Binary lacks an `LC_BUILD_VERSION` command.
    MissingBuildVersion,
    /// Binary contains conflicting `LC_BUILD_VERSION` platform tags (for example zippered).
    ConflictingPlatforms,
    /// Binary targets a platform other than `PLATFORM_MACOS`.
    NotMacOs(BuildPlatform),
}

impl fmt::Display for MachBuildError {
    /// Formats a path-free diagnostic for Mach-O build-platform verification (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotMachO64 => f.write_str("binary is not a thin 64-bit little-endian Mach-O"),
            Self::FatBinary => {
                f.write_str("universal (fat) Mach-O binaries are rejected; expected arm64 slice")
            }
            Self::UnsupportedCpu(CPU_TYPE_X86_64) => {
                f.write_str("x86_64 Mach-O slice is rejected; expected CPU_TYPE_ARM64")
            }
            Self::UnsupportedCpu(cpu) => {
                write!(
                    f,
                    "unsupported Mach-O CPU type {cpu:#x}; expected CPU_TYPE_ARM64"
                )
            }
            Self::TruncatedOrMalformed => f.write_str("Mach-O header or load command is truncated"),
            Self::MissingBuildVersion => f.write_str("Mach-O binary is missing LC_BUILD_VERSION"),
            Self::ConflictingPlatforms => {
                f.write_str("Mach-O binary contains conflicting LC_BUILD_VERSION platforms")
            }
            Self::NotMacOs(platform) => {
                write!(
                    f,
                    "Mach-O binary targets {platform:?}, expected PLATFORM_MACOS"
                )
            }
        }
    }
}

impl std::error::Error for MachBuildError {}

/// Reads a little-endian `u32` from `bytes` at `at`.
fn read_u32_le(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// Converts a raw `LC_BUILD_VERSION` platform tag into [`BuildPlatform`].
fn platform_from_u32(raw: u32) -> BuildPlatform {
    match raw {
        1 => BuildPlatform::MacOs,
        2 => BuildPlatform::Ios,
        6 => BuildPlatform::MacCatalyst,
        7 => BuildPlatform::IosSimulator,
        other => BuildPlatform::Other(other),
    }
}

/// Decodes `LC_BUILD_VERSION` from any thin 64-bit little-endian Mach-O binary.
pub fn read_build_version(bytes: &[u8]) -> Result<MachBuildVersion, MachBuildError> {
    match bytes.get(..4) {
        Some([0xcf, 0xfa, 0xed, 0xfe]) => {}
        Some([0xca, 0xfe, 0xba, 0xbe | 0xbf]) | Some([0xbe | 0xbf, 0xba, 0xfe, 0xca]) => {
            return Err(MachBuildError::FatBinary);
        }
        _ => return Err(MachBuildError::NotMachO64),
    }
    if bytes.len() < MACH64_HEADER_LEN {
        return Err(MachBuildError::TruncatedOrMalformed);
    }
    let ncmds = read_u32_le(bytes, 16).ok_or(MachBuildError::TruncatedOrMalformed)?;
    let mut at = MACH64_HEADER_LEN;
    let mut found: Option<MachBuildVersion> = None;

    for _ in 0..ncmds {
        let cmd = read_u32_le(bytes, at).ok_or(MachBuildError::TruncatedOrMalformed)?;
        let cmdsize = read_u32_le(
            bytes,
            at.checked_add(4)
                .ok_or(MachBuildError::TruncatedOrMalformed)?,
        )
        .ok_or(MachBuildError::TruncatedOrMalformed)? as usize;
        if cmdsize < 8 {
            return Err(MachBuildError::TruncatedOrMalformed);
        }
        let end = at
            .checked_add(cmdsize)
            .ok_or(MachBuildError::TruncatedOrMalformed)?;
        let cmd_bytes = bytes
            .get(at..end)
            .ok_or(MachBuildError::TruncatedOrMalformed)?;
        if cmd == LC_BUILD_VERSION {
            let platform_raw =
                read_u32_le(cmd_bytes, 8).ok_or(MachBuildError::TruncatedOrMalformed)?;
            let minos = read_u32_le(cmd_bytes, 12).ok_or(MachBuildError::TruncatedOrMalformed)?;
            let sdk = read_u32_le(cmd_bytes, 16).ok_or(MachBuildError::TruncatedOrMalformed)?;
            let entry = MachBuildVersion {
                platform: platform_from_u32(platform_raw),
                minos,
                sdk,
            };
            if let Some(prev) = found {
                if prev.platform != entry.platform {
                    return Err(MachBuildError::ConflictingPlatforms);
                }
            } else {
                found = Some(entry);
            }
        }
        at = end;
    }

    found.ok_or(MachBuildError::MissingBuildVersion)
}

/// Verifies that `bytes` is a thin 64-bit `CPU_TYPE_ARM64` Mach-O binary built for
/// `PLATFORM_MACOS` and returns its decoded `minos`/`sdk` [`MachBuildVersion`].
pub fn verify_macos_arm64_build_version(bytes: &[u8]) -> Result<MachBuildVersion, MachBuildError> {
    match bytes.get(..4) {
        Some([0xcf, 0xfa, 0xed, 0xfe]) => {}
        Some([0xca, 0xfe, 0xba, 0xbe | 0xbf]) | Some([0xbe | 0xbf, 0xba, 0xfe, 0xca]) => {
            return Err(MachBuildError::FatBinary);
        }
        _ => return Err(MachBuildError::NotMachO64),
    }
    let cpu = read_u32_le(bytes, 4).ok_or(MachBuildError::TruncatedOrMalformed)?;
    if cpu != CPU_TYPE_ARM64 {
        return Err(MachBuildError::UnsupportedCpu(cpu));
    }
    let info = read_build_version(bytes)?;
    if info.platform != BuildPlatform::MacOs {
        return Err(MachBuildError::NotMacOs(info.platform));
    }
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_version_cmd(platform: u32, minos: u32, sdk: u32) -> Vec<u8> {
        let mut cmd = vec![0u8; 24];
        cmd[0..4].copy_from_slice(&LC_BUILD_VERSION.to_le_bytes());
        cmd[4..8].copy_from_slice(&24u32.to_le_bytes());
        cmd[8..12].copy_from_slice(&platform.to_le_bytes());
        cmd[12..16].copy_from_slice(&minos.to_le_bytes());
        cmd[16..20].copy_from_slice(&sdk.to_le_bytes());
        cmd
    }

    fn macho64(cpu: u32, cmds: &[Vec<u8>]) -> Vec<u8> {
        let mut out = vec![0u8; MACH64_HEADER_LEN];
        out[0..4].copy_from_slice(&[0xcf, 0xfa, 0xed, 0xfe]);
        out[4..8].copy_from_slice(&cpu.to_le_bytes());
        out[12..16].copy_from_slice(&2u32.to_le_bytes());
        out[16..20].copy_from_slice(&(cmds.len() as u32).to_le_bytes());
        let sizeofcmds: usize = cmds.iter().map(Vec::len).sum();
        out[20..24].copy_from_slice(&(sizeofcmds as u32).to_le_bytes());
        for cmd in cmds {
            out.extend_from_slice(cmd);
        }
        out
    }

    #[test]
    fn accepts_macos_arm64_and_returns_minos_sdk() {
        let minos = (14 << 16) | (2 << 8);
        let sdk = 15 << 16;
        let bytes = macho64(
            CPU_TYPE_ARM64,
            &[build_version_cmd(PLATFORM_MACOS, minos, sdk)],
        );
        assert_eq!(
            verify_macos_arm64_build_version(&bytes),
            Ok(MachBuildVersion {
                platform: BuildPlatform::MacOs,
                minos,
                sdk,
            })
        );
    }

    #[test]
    fn rejects_ios_simulator_x86_64_fat_and_truncated_inputs() {
        let ios = macho64(CPU_TYPE_ARM64, &[build_version_cmd(2, 17 << 16, 17 << 16)]);
        assert_eq!(
            verify_macos_arm64_build_version(&ios),
            Err(MachBuildError::NotMacOs(BuildPlatform::Ios))
        );

        let sim = macho64(CPU_TYPE_ARM64, &[build_version_cmd(7, 17 << 16, 17 << 16)]);
        assert_eq!(
            verify_macos_arm64_build_version(&sim),
            Err(MachBuildError::NotMacOs(BuildPlatform::IosSimulator))
        );

        let intel = macho64(
            CPU_TYPE_X86_64,
            &[build_version_cmd(PLATFORM_MACOS, 14 << 16, 15 << 16)],
        );
        assert_eq!(
            verify_macos_arm64_build_version(&intel),
            Err(MachBuildError::UnsupportedCpu(CPU_TYPE_X86_64))
        );

        let mut fat = vec![0xca, 0xfe, 0xba, 0xbe];
        fat.extend_from_slice(&[0u8; 32]);
        assert_eq!(
            verify_macos_arm64_build_version(&fat),
            Err(MachBuildError::FatBinary)
        );

        let ok = macho64(
            CPU_TYPE_ARM64,
            &[build_version_cmd(PLATFORM_MACOS, 14 << 16, 15 << 16)],
        );
        assert_eq!(
            verify_macos_arm64_build_version(&ok[..ok.len() - 4]),
            Err(MachBuildError::TruncatedOrMalformed)
        );

        assert_eq!(
            verify_macos_arm64_build_version(&macho64(CPU_TYPE_ARM64, &[])),
            Err(MachBuildError::MissingBuildVersion)
        );

        let zippered = macho64(
            CPU_TYPE_ARM64,
            &[
                build_version_cmd(PLATFORM_MACOS, 14 << 16, 15 << 16),
                build_version_cmd(6, 14 << 16, 15 << 16),
            ],
        );
        assert_eq!(
            verify_macos_arm64_build_version(&zippered),
            Err(MachBuildError::ConflictingPlatforms)
        );
    }
}
