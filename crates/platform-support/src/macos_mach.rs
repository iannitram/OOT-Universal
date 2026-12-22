// SPDX-License-Identifier: MIT
//! Pure-Rust thin 64-bit Mach-O header and dylib load-command reader.
//!
//! Adapted from `iannitram/universal-libs` `crates/macos/src/mach.rs`
//! (commits `ca0ab9e35d11ad0a43b530a4b87e98b520fbc98a` and
//! `434b9378e31f618f7d549ea7cfba3f5f945841ba`, MIT; lineage
//! `iannitram/ACNH-Universal` `crates/core/src/assemble.rs` @
//! `b7cc8f74405e32454a227ebd36d80239091b688a` / `Nycolazs/ACNHRecomp`,
//! Copyright (c) 2026 BelmanteGu and ACNHRecomp contributors).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fmt;

/// Mach-O CPU type for Apple silicon (`CPU_TYPE_ARM64`).
pub const CPU_ARM64: u32 = 0x0100_000c;

/// Mach-O CPU type for 64-bit Intel (`CPU_TYPE_X86_64`).
pub const CPU_X86_64: u32 = 0x0100_0007;

/// Default allowed processor list: Apple silicon `arm64` only (no Rosetta).
pub const ARM64_ONLY: &[u32] = &[CPU_ARM64];

/// Load commands naming a linked library: `LC_LOAD_DYLIB`, `LC_LOAD_WEAK_DYLIB`,
/// `LC_REEXPORT_DYLIB`, `LC_LAZY_LOAD_DYLIB`, and `LC_LOAD_UPWARD_DYLIB`.
const DYLIB_COMMANDS: [u32; 5] = [0xc, 0x8000_0018, 0x8000_001f, 0x20, 0x8000_0023];

/// Reason a binary was rejected by [`mach_links`] or [`mach_links_for`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Problem {
    /// Not a thin 64-bit little-endian Mach-O file.
    NotMachO,
    /// A universal (fat) binary holding multiple processor slices.
    Fat,
    /// Built for a processor CPU type not listed in `allowed`.
    Cpu(u32),
    /// Header or load command is truncated, malformed, or out of bounds.
    Damaged,
}

/// Error returned when [`mach_links`] or [`mach_links_for`] refuses a binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MachError {
    /// Caller-supplied display name of the refused binary.
    pub file: String,
    /// Specific validation failure.
    pub problem: Problem,
}

impl fmt::Display for MachError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let file = &self.file;
        match self.problem {
            Problem::NotMachO => write!(f, "{file} is not a 64-bit Mach-O binary"),
            Problem::Fat => write!(
                f,
                "{file} is a universal (fat) binary: the app takes one processor's binaries only"
            ),
            Problem::Cpu(CPU_X86_64) => write!(
                f,
                "{file} is built for Intel (x86-64), which the app does not allow (arm64 only: Apple silicon, no Rosetta)"
            ),
            Problem::Cpu(cpu) => write!(
                f,
                "{file} is built for another processor (Mach-O CPU type {cpu:#x}), which the app does not allow"
            ),
            Problem::Damaged => write!(f, "{file} has a damaged Mach-O header"),
        }
    }
}

impl std::error::Error for MachError {}

/// Size in bytes of a thin 64-bit Mach-O header (`mach_header_64`).
pub(crate) const MACH64_HEADER_LEN: usize = 32;

/// Thin 64-bit little-endian Mach-O magic (`MH_MAGIC_64`, LE bytes).
pub(crate) const MACH64_MAGIC_LE: [u8; 4] = [0xcf, 0xfa, 0xed, 0xfe];

/// Coarse classification of a Mach-O file's leading 4-byte magic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MachMagicKind {
    /// Thin 64-bit little-endian Mach-O binary (`0xfeedfacf`).
    Thin64Le,
    /// Universal (fat) Mach-O archive in either byte order (32- or 64-bit).
    Fat,
    /// Not a recognized thin 64-bit LE or fat Mach-O header.
    Other,
}

/// Classifies the first four bytes of `bytes` as thin 64-bit LE Mach-O, fat, or other.
pub(crate) fn classify_mach_magic(bytes: &[u8]) -> MachMagicKind {
    match bytes.get(..4) {
        Some(magic) if magic == MACH64_MAGIC_LE => MachMagicKind::Thin64Le,
        Some([0xca, 0xfe, 0xba, 0xbe | 0xbf]) | Some([0xbe | 0xbf, 0xba, 0xfe, 0xca]) => {
            MachMagicKind::Fat
        }
        _ => MachMagicKind::Other,
    }
}

/// Reads a little-endian `u16` from `bytes` at `at` with bounds checking.
#[allow(dead_code)]
pub(crate) fn read_u16_le(bytes: &[u8], at: usize) -> Option<u16> {
    let end = at.checked_add(2)?;
    Some(u16::from_le_bytes(bytes.get(at..end)?.try_into().ok()?))
}

/// Reads a little-endian `u32` from `bytes` at `at` with bounds checking.
pub(crate) fn read_u32_le(bytes: &[u8], at: usize) -> Option<u32> {
    let end = at.checked_add(4)?;
    Some(u32::from_le_bytes(bytes.get(at..end)?.try_into().ok()?))
}

/// Reads `len` little-endian bytes from `bytes` starting at `at`.
#[cfg(test)]
fn le(bytes: &[u8], at: usize, len: usize) -> Option<usize> {
    let part = bytes.get(at..at.checked_add(len)?)?;
    let value = part
        .iter()
        .rev()
        .fold(0u64, |value, byte| (value << 8) | u64::from(*byte));
    usize::try_from(value).ok()
}

/// Reads a NUL-terminated UTF-8-lossy string contained within `bytes[at..end]`.
fn bounded_text(bytes: &[u8], at: usize, end: usize) -> Option<String> {
    let rest = bytes.get(at..end)?;
    let nul = rest.iter().position(|byte| *byte == 0)?;
    Some(String::from_utf8_lossy(&rest[..nul]).into_owned())
}

/// Reads all linked dylib paths from a thin 64-bit `arm64` Mach-O binary.
///
/// Equivalent to [`mach_links_for`] with [`ARM64_ONLY`].
pub fn mach_links(name: &str, bytes: &[u8]) -> Result<Vec<String>, MachError> {
    mach_links_for(name, bytes, ARM64_ONLY)
}

/// Reads all linked dylib paths from a thin 64-bit Mach-O binary whose CPU type
/// is listed in `allowed`.
///
/// Universal (fat) binaries and malformed load commands (including `cmdsize < 8`,
/// `name_at < 24`, `name_at >= cmdsize`, or commands running past EOF) are rejected.
pub fn mach_links_for(name: &str, bytes: &[u8], allowed: &[u32]) -> Result<Vec<String>, MachError> {
    let refuse = |problem| {
        Err(MachError {
            file: name.to_owned(),
            problem,
        })
    };
    match classify_mach_magic(bytes) {
        MachMagicKind::Thin64Le => {}
        MachMagicKind::Fat => return refuse(Problem::Fat),
        MachMagicKind::Other => return refuse(Problem::NotMachO),
    }
    let Some(cpu) = read_u32_le(bytes, 4) else {
        return refuse(Problem::Damaged);
    };
    if !allowed.contains(&cpu) {
        return refuse(Problem::Cpu(cpu));
    }
    let read = || {
        let ncmds = usize::try_from(read_u32_le(bytes, 16)?).ok()?;
        let sizeofcmds = usize::try_from(read_u32_le(bytes, 20)?).ok()?;
        let header_end = MACH64_HEADER_LEN;
        let cmds_end = header_end.checked_add(sizeofcmds)?;
        if cmds_end > bytes.len() {
            return None;
        }
        let mut links = Vec::new();
        let mut at = header_end;
        for _ in 0..ncmds {
            let (command, size) = (
                read_u32_le(bytes, at)?,
                usize::try_from(read_u32_le(bytes, at.checked_add(4)?)?).ok()?,
            );
            if size < 8 {
                return None;
            }
            let cmd_end = at.checked_add(size)?;
            if cmd_end > cmds_end {
                return None;
            }
            if DYLIB_COMMANDS.contains(&command) {
                if size < 24 {
                    return None;
                }
                let name_at = usize::try_from(read_u32_le(bytes, at.checked_add(8)?)?).ok()?;
                if name_at < 24 || name_at >= size {
                    return None;
                }
                let str_start = at.checked_add(name_at)?;
                links.push(bounded_text(bytes, str_start, cmd_end)?);
            }
            at = cmd_end;
        }
        Some(links)
    };
    match read() {
        Some(links) => Ok(links),
        None => refuse(Problem::Damaged),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn macho(cpu: u32, commands: &[(u32, &str)]) -> Vec<u8> {
        let mut body = Vec::new();
        for (command, library) in commands {
            let mut name = library.as_bytes().to_vec();
            name.push(0);
            while (24 + name.len()) % 8 != 0 {
                name.push(0);
            }
            let size = 24 + name.len() as u32;
            for word in [*command, size, 24, 2, 0x1_0000, 0x1_0000] {
                body.extend(word.to_le_bytes());
            }
            body.extend(name);
        }
        let mut bytes = vec![0xcf, 0xfa, 0xed, 0xfe];
        for word in [cpu, 0, 6, commands.len() as u32, body.len() as u32, 0, 0] {
            bytes.extend(word.to_le_bytes());
        }
        bytes.extend(body);
        bytes
    }

    #[test]
    fn arm64_links_are_read_in_order() {
        let bytes = macho(
            CPU_ARM64,
            &[
                (0xc, "/usr/lib/libSystem.B.dylib"),
                (0x19, "not a dylib command"),
                (0x8000_0018, "@rpath/libweak.dylib"),
                (0x8000_001f, "/opt/homebrew/opt/x/lib/libx.dylib"),
            ],
        );
        assert_eq!(
            mach_links("player", &bytes).unwrap(),
            [
                "/usr/lib/libSystem.B.dylib",
                "@rpath/libweak.dylib",
                "/opt/homebrew/opt/x/lib/libx.dylib"
            ]
        );
        assert!(mach_links("player", &macho(CPU_ARM64, &[]))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn intel_is_refused_unless_allowed() {
        let bytes = macho(CPU_X86_64, &[(0xc, "/usr/lib/libc++.1.dylib")]);
        let error = mach_links("tool", &bytes).unwrap_err();
        assert_eq!(error.problem, Problem::Cpu(CPU_X86_64));
        assert!(error.to_string().contains("Intel (x86-64)"));
        assert!(error.to_string().starts_with("tool "));
        assert_eq!(
            mach_links_for("tool", &bytes, &[CPU_ARM64, CPU_X86_64]).unwrap(),
            ["/usr/lib/libc++.1.dylib"]
        );
        let other = mach_links("tool", &macho(0x12, &[])).unwrap_err();
        assert_eq!(other.problem, Problem::Cpu(0x12));
        assert!(other.to_string().contains("0x12"));
    }

    #[test]
    fn fat_files_are_refused_in_either_byte_order() {
        for magic in [
            [0xca, 0xfe, 0xba, 0xbe],
            [0xca, 0xfe, 0xba, 0xbf],
            [0xbe, 0xba, 0xfe, 0xca],
            [0xbf, 0xba, 0xfe, 0xca],
        ] {
            let mut bytes = magic.to_vec();
            bytes.extend([0; 28]);
            let error = mach_links_for("lib", &bytes, &[CPU_ARM64, CPU_X86_64]).unwrap_err();
            assert_eq!(error.problem, Problem::Fat);
        }
    }

    #[test]
    fn other_files_are_not_mach_o() {
        for bytes in [
            &b"\x7fELF\x02\x01\x01\0"[..],
            b"MZ",
            b"",
            &[0xce, 0xfa, 0xed, 0xfe, 0, 0, 0, 0],
        ] {
            assert_eq!(
                mach_links("x", bytes).unwrap_err().problem,
                Problem::NotMachO
            );
        }
    }

    #[test]
    fn damaged_and_hostile_load_commands_are_refused() {
        assert_eq!(
            mach_links("x", &[0xcf, 0xfa, 0xed, 0xfe, 0x0c])
                .unwrap_err()
                .problem,
            Problem::Damaged
        );
        let whole = macho(CPU_ARM64, &[(0xc, "/usr/lib/libSystem.B.dylib")]);
        for cut in [40, whole.len() - 8] {
            let error = mach_links("x", &whole[..cut]).unwrap_err();
            assert_eq!(error.problem, Problem::Damaged, "cut at {cut}");
            assert_eq!(error.to_string(), "x has a damaged Mach-O header");
        }
        let mut claims_more = whole.clone();
        claims_more[16] = 9;
        assert_eq!(
            mach_links("x", &claims_more).unwrap_err().problem,
            Problem::Damaged
        );
        let mut zero_size = whole.clone();
        zero_size[36..40].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(
            mach_links("x", &zero_size).unwrap_err().problem,
            Problem::Damaged
        );
        let mut small_name_at = whole.clone();
        small_name_at[40..44].copy_from_slice(&12u32.to_le_bytes());
        assert_eq!(
            mach_links("x", &small_name_at).unwrap_err().problem,
            Problem::Damaged
        );
        let mut far = whole;
        far[40..44].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(mach_links("x", &far).unwrap_err().problem, Problem::Damaged);
    }

    #[test]
    fn missing_nul_and_sizeofcmds_truncation_are_refused() {
        // Two dylib commands; overwrite every byte of the first command's string payload with 'A'
        // so there is no NUL terminator before cmd_end, even though the second command contains NUL.
        let mut two = macho(
            CPU_ARM64,
            &[
                (0xc, "/usr/lib/first.dylib"),
                (0xc, "/usr/lib/second.dylib"),
            ],
        );
        let first_size = le(&two, 36, 4).unwrap();
        for byte in &mut two[32 + 24..32 + first_size] {
            *byte = b'A';
        }
        assert_eq!(mach_links("x", &two).unwrap_err().problem, Problem::Damaged);

        // Shrink sizeofcmds so the second command extends past header_end + sizeofcmds while still
        // remaining inside the file slice.
        let mut truncated_cmds = macho(
            CPU_ARM64,
            &[
                (0xc, "/usr/lib/first.dylib"),
                (0xc, "/usr/lib/second.dylib"),
            ],
        );
        let short_sizeofcmds = (first_size + 8) as u32;
        truncated_cmds[20..24].copy_from_slice(&short_sizeofcmds.to_le_bytes());
        assert_eq!(
            mach_links("x", &truncated_cmds).unwrap_err().problem,
            Problem::Damaged
        );

        // Dylib command with cmdsize >= 8 but < 24 must be rejected cleanly.
        let mut short_dylib = vec![0xcf, 0xfa, 0xed, 0xfe];
        for word in [CPU_ARM64, 0, 6, 1, 16, 0, 0, 0xc, 16, 24, 0] {
            short_dylib.extend(word.to_le_bytes());
        }
        assert_eq!(
            mach_links("x", &short_dylib).unwrap_err().problem,
            Problem::Damaged
        );
    }
}
