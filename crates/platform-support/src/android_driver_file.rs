//! Android custom GPU driver file naming, directory scanning, and ELF64 validation.
//!
//! Adapted from `iannitram/universal-libs` (`driver_file.rs`, commit
//! `b9766eba18fad132cf24f34225b66f62abd141dc`, MIT,
//! `Copyright (c) 2026 universal-libs contributors`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fs;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Minimum valid ELF64 header size in bytes.
const ELF64_HEADER_LEN: usize = 64;
/// ELF magic bytes (`\x7fELF`).
const ELF_MAGIC: [u8; 4] = [0x7f, b'E', b'L', b'F'];
/// `ELFCLASS64`.
const ELF_CLASS_64: u8 = 2;
/// `ELFDATA2LSB` (little-endian).
const ELF_DATA_LE: u8 = 1;
/// `ET_DYN` (shared object).
const ET_DYN: u16 = 3;
/// `EM_AARCH64`.
const EM_AARCH64: u16 = 183;
/// Size of one ELF64 program header (`Elf64_Phdr`).
const ELF64_PHDR_SIZE: u16 = 56;
/// `PT_LOAD` program header type.
const PT_LOAD: u32 = 1;

/// Returns `true` if `name` ends in lowercase `.so` with a non-empty stem.
pub fn is_loadable_driver_name(name: &str) -> bool {
    name.len() > 3 && name.ends_with(".so")
}

/// Returns the byte-order minimum loadable `.so` name from `names`, if any.
pub fn first_driver_name<'a, I>(names: I) -> Option<&'a str>
where
    I: IntoIterator<Item = &'a str>,
{
    names
        .into_iter()
        .filter(|n| is_loadable_driver_name(n))
        .min()
}

/// Scans `dir` and returns the path of the byte-minimum loadable `.so` file.
///
/// Non-UTF-8 filenames and unreadable directories are ignored gracefully.
pub fn first_driver_in(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut best: Option<String> = None;
    for entry in entries.flatten() {
        let os_name = entry.file_name();
        let Some(name) = os_name.to_str() else {
            continue;
        };
        if !is_loadable_driver_name(name) {
            continue;
        }
        let replace = best.as_deref().is_none_or(|b| name < b);
        if replace {
            best = Some(name.to_owned());
        }
    }
    best.map(|n| dir.join(n))
}

/// Selects a safe, case-insensitive collision-free lowercase `.so` filename.
///
/// - Rejects path separators or `..` components, falling back to `"driver.so"`.
/// - Normalizes any trailing `.so` suffix (case-insensitive) to lowercase `.so`.
/// - If a case-insensitive match already exists in `existing` and is loadable,
///   reuses the byte-minimum existing name.
/// - If only a non-loadable collision exists (e.g. `X.SO`), prepends `"new-"`
///   until no case-insensitive collision remains.
pub fn pick_driver_filename(existing: &[&str], wanted: &str) -> String {
    let base = if wanted.is_empty()
        || wanted.contains('/')
        || wanted.contains('\\')
        || wanted.contains("..")
    {
        "driver.so"
    } else {
        wanted
    };
    let stem = if base.len() > 3 && base.as_bytes()[base.len() - 3..].eq_ignore_ascii_case(b".so") {
        &base[..base.len() - 3]
    } else {
        base
    };
    let candidate = format!("{stem}.so");
    let matching_loadable = existing
        .iter()
        .copied()
        .filter(|e| e.eq_ignore_ascii_case(&candidate) && is_loadable_driver_name(e))
        .min();
    if let Some(found) = matching_loadable {
        return found.to_owned();
    }

    let mut out = candidate;
    while existing.iter().any(|e| e.eq_ignore_ascii_case(&out)) {
        out = format!("new-{out}");
    }
    out
}

/// Validates that `reader` contains a well-formed little-endian AArch64 ELF64
/// shared object (`ET_DYN`, `EM_AARCH64`) with all header tables and `PT_LOAD`
/// segments strictly within `file_len`.
pub fn is_aarch64_shared_object<R: Read + Seek>(mut reader: R, file_len: u64) -> bool {
    if file_len < ELF64_HEADER_LEN as u64 {
        return false;
    }
    if reader.seek(SeekFrom::Start(0)).is_err() {
        return false;
    }
    let mut ehdr = [0u8; ELF64_HEADER_LEN];
    if reader.read_exact(&mut ehdr).is_err() {
        return false;
    }
    if ehdr.get(0..4) != Some(&ELF_MAGIC) {
        return false;
    }
    if ehdr.get(4) != Some(&ELF_CLASS_64) || ehdr.get(5) != Some(&ELF_DATA_LE) {
        return false;
    }
    let Some(e_type) = read_u16_le(&ehdr, 16) else {
        return false;
    };
    let Some(e_machine) = read_u16_le(&ehdr, 18) else {
        return false;
    };
    if e_type != ET_DYN || e_machine != EM_AARCH64 {
        return false;
    }
    let Some(e_phoff) = read_u64_le(&ehdr, 32) else {
        return false;
    };
    let Some(e_shoff) = read_u64_le(&ehdr, 40) else {
        return false;
    };
    let Some(e_phentsize) = read_u16_le(&ehdr, 54) else {
        return false;
    };
    let Some(e_phnum) = read_u16_le(&ehdr, 56) else {
        return false;
    };
    let Some(e_shentsize) = read_u16_le(&ehdr, 58) else {
        return false;
    };
    let Some(e_shnum) = read_u16_le(&ehdr, 60) else {
        return false;
    };

    if e_phentsize != ELF64_PHDR_SIZE || e_phnum == 0 {
        return false;
    }
    let Some(ph_table_bytes) = u64::from(e_phentsize).checked_mul(u64::from(e_phnum)) else {
        return false;
    };
    let Some(ph_end) = e_phoff.checked_add(ph_table_bytes) else {
        return false;
    };
    if ph_end > file_len {
        return false;
    }
    if e_shnum > 0 {
        let Some(sh_table_bytes) = u64::from(e_shentsize).checked_mul(u64::from(e_shnum)) else {
            return false;
        };
        let Some(sh_end) = e_shoff.checked_add(sh_table_bytes) else {
            return false;
        };
        if sh_end > file_len {
            return false;
        }
    }

    let mut saw_load = false;
    let mut phdr = [0u8; ELF64_PHDR_SIZE as usize];
    for i in 0..u64::from(e_phnum) {
        let Some(off) = i
            .checked_mul(u64::from(ELF64_PHDR_SIZE))
            .and_then(|d| e_phoff.checked_add(d))
        else {
            return false;
        };
        if reader.seek(SeekFrom::Start(off)).is_err() || reader.read_exact(&mut phdr).is_err() {
            return false;
        }
        let Some(p_type) = read_u32_le(&phdr, 0) else {
            return false;
        };
        if p_type == PT_LOAD {
            saw_load = true;
            let Some(p_offset) = read_u64_le(&phdr, 8) else {
                return false;
            };
            let Some(p_filesz) = read_u64_le(&phdr, 32) else {
                return false;
            };
            let Some(seg_end) = p_offset.checked_add(p_filesz) else {
                return false;
            };
            if seg_end > file_len {
                return false;
            }
        }
    }
    saw_load
}

fn read_u16_le(bytes: &[u8], off: usize) -> Option<u16> {
    let slice = bytes.get(off..off.checked_add(2)?)?;
    let arr: [u8; 2] = slice.try_into().ok()?;
    Some(u16::from_le_bytes(arr))
}

fn read_u32_le(bytes: &[u8], off: usize) -> Option<u32> {
    let slice = bytes.get(off..off.checked_add(4)?)?;
    let arr: [u8; 4] = slice.try_into().ok()?;
    Some(u32::from_le_bytes(arr))
}

fn read_u64_le(bytes: &[u8], off: usize) -> Option<u64> {
    let slice = bytes.get(off..off.checked_add(8)?)?;
    let arr: [u8; 8] = slice.try_into().ok()?;
    Some(u64::from_le_bytes(arr))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn build_minimal_elf64_aarch64_so(machine: u16, etype: u16, seg_filesz: u64) -> Vec<u8> {
        let mut buf = vec![0u8; 256];
        buf[0..4].copy_from_slice(&ELF_MAGIC);
        buf[4] = ELF_CLASS_64;
        buf[5] = ELF_DATA_LE;
        buf[16..18].copy_from_slice(&etype.to_le_bytes());
        buf[18..20].copy_from_slice(&machine.to_le_bytes());
        buf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
        buf[54..56].copy_from_slice(&ELF64_PHDR_SIZE.to_le_bytes());
        buf[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum
                                                          // PT_LOAD at offset 64
        buf[64..68].copy_from_slice(&PT_LOAD.to_le_bytes());
        buf[64 + 8..64 + 16].copy_from_slice(&128u64.to_le_bytes()); // p_offset
        buf[64 + 32..64 + 40].copy_from_slice(&seg_filesz.to_le_bytes()); // p_filesz
        buf
    }

    #[test]
    fn validates_minimal_aarch64_elf64_so() {
        let ok = build_minimal_elf64_aarch64_so(EM_AARCH64, ET_DYN, 64);
        assert!(is_aarch64_shared_object(Cursor::new(&ok), ok.len() as u64));

        // Wrong machine (x86_64 = 62)
        let bad_arch = build_minimal_elf64_aarch64_so(62, ET_DYN, 64);
        assert!(!is_aarch64_shared_object(
            Cursor::new(&bad_arch),
            bad_arch.len() as u64
        ));

        // Wrong type (ET_EXEC = 2)
        let bad_type = build_minimal_elf64_aarch64_so(EM_AARCH64, 2, 64);
        assert!(!is_aarch64_shared_object(
            Cursor::new(&bad_type),
            bad_type.len() as u64
        ));

        // Truncated PT_LOAD
        let truncated = build_minimal_elf64_aarch64_so(EM_AARCH64, ET_DYN, 512);
        assert!(!is_aarch64_shared_object(
            Cursor::new(&truncated),
            truncated.len() as u64
        ));
    }

    #[test]
    fn pick_driver_filename_handles_collisions_and_traversal() {
        assert_eq!(pick_driver_filename(&[], "turnip.SO"), "turnip.so");
        assert_eq!(pick_driver_filename(&[], "../evil.so"), "driver.so");
        assert_eq!(pick_driver_filename(&[], "a/b.so"), "driver.so");
        assert_eq!(pick_driver_filename(&[], ""), "driver.so");
        assert_eq!(
            pick_driver_filename(&["Turnip.so", "turnip.so"], "TURNIP.SO"),
            "Turnip.so"
        );
        assert_eq!(pick_driver_filename(&["X.SO"], "x.so"), "new-x.so");
        assert_eq!(
            pick_driver_filename(&["X.SO", "new-x.so"], "x.so"),
            "new-new-x.so"
        );
    }

    #[test]
    fn first_driver_name_picks_byte_minimum_loadable() {
        assert_eq!(
            first_driver_name(["README.txt", ".so", "z.so", "a.so", "B.so"]),
            Some("B.so")
        );
        assert_eq!(first_driver_name(["only.txt", ".so"]), None);
    }
}
