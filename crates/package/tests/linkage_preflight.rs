// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for `oot_package::linkage_preflight` using synthetic in-memory ELF64
//! and PE32/PE32+ fixtures (zero prebuilt binaries checked into git).

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use oot_package::linkage_preflight::{
    verify_player_binary_linkage, verify_staged_player_linkage, LinkagePreflightError,
};
use oot_platform_support::player_assemble::AssembleOs;

fn temp_dir(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("oot-w25-link-{tag}-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

/// Builds a minimal valid 64-bit little-endian ELF buffer with `DT_NEEDED` and `DT_RUNPATH`.
fn synthetic_elf64(needed: &[&str], runpath: &str) -> Vec<u8> {
    let mut strtab = vec![0u8];
    let mut dyn_entries: Vec<(u64, u64)> = Vec::new();
    for lib in needed {
        let off = strtab.len() as u64;
        strtab.extend_from_slice(lib.as_bytes());
        strtab.push(0);
        dyn_entries.push((1, off)); // DT_NEEDED
    }
    if !runpath.is_empty() {
        let off = strtab.len() as u64;
        strtab.extend_from_slice(runpath.as_bytes());
        strtab.push(0);
        dyn_entries.push((29, off)); // DT_RUNPATH
    }
    let dyn_off: u64 = 64 + 56 * 2;
    let dyn_count = dyn_entries.len() + 3; // DT_STRTAB, DT_STRSZ, DT_NULL
    let dyn_size = (dyn_count * 16) as u64;
    let strtab_off = dyn_off + dyn_size;
    let strtab_vaddr = 0x40_0000 + strtab_off;
    let total_size = (strtab_off as usize) + strtab.len();

    let mut buf = vec![0u8; total_size];
    buf[..6].copy_from_slice(b"\x7fELF\x02\x01");
    buf[0x20..0x28].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    buf[0x36..0x38].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    buf[0x38..0x3a].copy_from_slice(&2u16.to_le_bytes()); // e_phnum

    // PT_LOAD covering the whole file
    let p0 = 64;
    buf[p0..p0 + 4].copy_from_slice(&1u32.to_le_bytes());
    buf[p0 + 8..p0 + 16].copy_from_slice(&0u64.to_le_bytes());
    buf[p0 + 16..p0 + 24].copy_from_slice(&0x40_0000u64.to_le_bytes());
    buf[p0 + 32..p0 + 40].copy_from_slice(&(total_size as u64).to_le_bytes());

    // PT_DYNAMIC
    let p1 = 64 + 56;
    buf[p1..p1 + 4].copy_from_slice(&2u32.to_le_bytes());
    buf[p1 + 8..p1 + 16].copy_from_slice(&dyn_off.to_le_bytes());
    buf[p1 + 16..p1 + 24].copy_from_slice(&(0x40_0000 + dyn_off).to_le_bytes());
    buf[p1 + 32..p1 + 40].copy_from_slice(&dyn_size.to_le_bytes());

    // Dynamic entries
    dyn_entries.push((5, strtab_vaddr)); // DT_STRTAB
    dyn_entries.push((10, strtab.len() as u64)); // DT_STRSZ
    dyn_entries.push((0, 0)); // DT_NULL
    for (i, (tag, val)) in dyn_entries.iter().enumerate() {
        let at = (dyn_off as usize) + i * 16;
        buf[at..at + 8].copy_from_slice(&tag.to_le_bytes());
        buf[at + 8..at + 16].copy_from_slice(&val.to_le_bytes());
    }
    buf[strtab_off as usize..].copy_from_slice(&strtab);
    buf
}

/// Builds a minimal valid PE32+ (`0x20b`) or PE32 (`0x10b`) buffer importing `dlls`.
fn synthetic_pe(pe_magic: u16, dlls: &[&str]) -> Vec<u8> {
    let pe_off: usize = 0x40;
    let opt_size: usize = if pe_magic == 0x20b { 112 + 16 } else { 96 + 16 };
    let sec_off = pe_off + 24 + opt_size;
    let sec_raw: usize = 0x200;
    let sec_rva: u32 = 0x1000;

    let mut sec = vec![0u8; (dlls.len() + 1) * 20];
    let mut name_offsets = Vec::new();
    for dll in dlls {
        let off = sec.len();
        sec.extend_from_slice(dll.as_bytes());
        sec.push(0);
        name_offsets.push(off);
    }
    for (i, name_off) in name_offsets.iter().enumerate() {
        let at = i * 20 + 12;
        let rva = sec_rva + (*name_off as u32);
        sec[at..at + 4].copy_from_slice(&rva.to_le_bytes());
    }

    let mut buf = vec![0u8; sec_raw + sec.len()];
    buf[..2].copy_from_slice(b"MZ");
    buf[0x3c..0x40].copy_from_slice(&(pe_off as u32).to_le_bytes());
    buf[pe_off..pe_off + 4].copy_from_slice(b"PE\0\0");
    buf[pe_off + 6..pe_off + 8].copy_from_slice(&1u16.to_le_bytes()); // 1 section
    buf[pe_off + 20..pe_off + 22].copy_from_slice(&(opt_size as u16).to_le_bytes());

    let opt = pe_off + 24;
    buf[opt..opt + 2].copy_from_slice(&pe_magic.to_le_bytes());
    let dir_off = opt + if pe_magic == 0x20b { 112 } else { 96 };
    buf[dir_off - 4..dir_off].copy_from_slice(&2u32.to_le_bytes()); // NumberOfRvaAndSizes
    buf[dir_off + 8..dir_off + 12].copy_from_slice(&sec_rva.to_le_bytes()); // Import table RVA

    // Section header 0
    buf[sec_off + 8..sec_off + 12].copy_from_slice(&(sec.len() as u32).to_le_bytes());
    buf[sec_off + 12..sec_off + 16].copy_from_slice(&sec_rva.to_le_bytes());
    buf[sec_off + 16..sec_off + 20].copy_from_slice(&(sec.len() as u32).to_le_bytes());
    buf[sec_off + 20..sec_off + 24].copy_from_slice(&(sec_raw as u32).to_le_bytes());

    buf[sec_raw..].copy_from_slice(&sec);
    buf
}

#[test]
fn linux_elf64_passes_with_bundled_sdl3_and_system_libc() {
    let elf = synthetic_elf64(&["libc.so.6", "libSDL3.so.0"], "${ORIGIN}/../lib");
    let staged: BTreeSet<String> = ["bin/oot-universal", "lib/libSDL3.so.0"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    let report =
        verify_player_binary_linkage(AssembleOs::Linux, "bin/oot-universal", &elf, &staged)
            .unwrap();
    assert_eq!(report.system_dependencies, ["libc.so.6"]);
    assert_eq!(report.bundled_dependencies, ["libSDL3.so.0"]);
}

#[test]
fn linux_elf64_fails_when_non_system_lib_is_missing() {
    let elf = synthetic_elf64(&["libc.so.6", "libvpx.so.9"], "$ORIGIN/../lib");
    let staged = BTreeSet::new();
    let err = verify_player_binary_linkage(AssembleOs::Linux, "bin/oot-universal", &elf, &staged)
        .unwrap_err();
    assert_eq!(
        err,
        LinkagePreflightError::MissingDependencies {
            executable: "bin/oot-universal".to_owned(),
            missing: vec!["libvpx.so.9".to_owned()],
        }
    );
}

#[test]
fn windows_pe32_and_pe32_plus_verify_imports_and_api_sets() {
    for magic in [0x10bu16, 0x20bu16] {
        let pe = synthetic_pe(
            magic,
            &[
                "KERNEL32.dll",
                "api-ms-win-crt-runtime-l1-1-0.dll",
                "SDL3.dll",
            ],
        );
        let staged: BTreeSet<String> = ["sdl3.dll"].into_iter().map(str::to_owned).collect();
        let report =
            verify_player_binary_linkage(AssembleOs::Windows, "oot-universal.exe", &pe, &staged)
                .unwrap();
        assert_eq!(report.bundled_dependencies, ["SDL3.dll"]);
        assert_eq!(report.system_dependencies.len(), 2);
    }
}

#[test]
fn staged_dir_detects_crt_folder_and_rejects_r28_contraband_without_leaking_paths() {
    let dir = temp_dir("contraband");
    fs::create_dir_all(dir.join("Microsoft.VC143.CRT")).unwrap();
    let pe = synthetic_pe(0x20b, &["kernel32.dll"]);
    fs::write(dir.join("oot-universal.exe"), &pe).unwrap();

    let ok = verify_staged_player_linkage(AssembleOs::Windows, &dir, "oot-universal.exe").unwrap();
    assert_eq!(ok.crt_redist_folders, ["Microsoft.VC143.CRT"]);

    fs::write(dir.join("dump.z64"), b"fake").unwrap();
    let err =
        verify_staged_player_linkage(AssembleOs::Windows, &dir, "oot-universal.exe").unwrap_err();
    assert!(matches!(err, LinkagePreflightError::Contraband(_)));
    let msg = err.to_string();
    assert!(msg.contains("dump.z64"));
    assert!(!msg.contains(&dir.to_string_lossy().into_owned()));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_unsupported_os_and_corrupt_binaries() {
    assert!(matches!(
        verify_player_binary_linkage(AssembleOs::Mac, "oot", &[], &BTreeSet::new()),
        Err(LinkagePreflightError::UnsupportedOs(AssembleOs::Mac))
    ));
    assert!(matches!(
        verify_player_binary_linkage(
            AssembleOs::Linux,
            "bin/oot",
            b"not-an-elf",
            &BTreeSet::new()
        ),
        Err(LinkagePreflightError::InvalidBinary { .. })
    ));
}
