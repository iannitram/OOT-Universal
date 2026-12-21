// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Player staging classification, binary dynamic-dependency inspection, and `R28`
//! contraband guards for `OOT-Universal`.
//!
//! Adapted from `iannitram/universal-libs`:
//! - `crates/universal-core/src/assemble.rs` & `tests/assemble.rs`
//!   (commits `34a0e686e569463c667a416c99fe41ea2ad5ab49`,
//!   `7b3a12fae6c93d86edfa3a6766858124e61a6d35`)
//! - `crates/linux/src/lib.rs` (`BUNDLED_LIBS`, `LIBRARY_FOLDERS`) and
//!   `crates/windows/src/lib.rs` (`SYSTEM_DLLS`, `is_system_dll`, `is_crt_redist_folder`)
//!   (commit `6667a5b64fefb5b578577559e9590c0a019f0042`)
//!
//! Lineage: `iannitram/ACNH-Universal` `crates/core/src/assemble.rs` @
//! `be6fcad466986c959d8fd518a9806b31715f99f3` & `b7cc8f74405e32454a227ebd36d80239091b688a`
//! (upstream `Nycolazs/ACNHRecomp`, Copyright (c) 2026 BelmanteGu and ACNHRecomp contributors).
//!
//! Pure `std`, zero `unsafe`, and `M10`-redacted diagnostics.

use std::fmt;
use std::path::{Path, PathBuf};

use crate::no_game_data::{scan_bytes_for_game_data, scan_filename_for_game_data, ContrabandKind};

/// Maximum ELF64 program headers inspected by [`elf_dynamic_dependencies`].
const MAX_ELF_PROGRAM_HEADERS: usize = 4096;

/// Maximum ELF64 `PT_DYNAMIC` entries inspected by [`elf_dynamic_dependencies`].
const MAX_ELF_DYNAMIC_ENTRIES: usize = 4096;

/// Maximum length in bytes of any NUL-terminated ELF dynamic string.
const MAX_ELF_STR_LEN: usize = 4096;

/// Maximum PE section headers inspected by [`pe_imported_dlls`].
const MAX_PE_SECTIONS: usize = 4096;

/// Maximum PE import descriptors inspected by [`pe_imported_dlls`].
const MAX_PE_IMPORT_DESCRIPTORS: usize = 4096;

/// Maximum length in bytes of any NUL-terminated PE imported DLL name.
const MAX_PE_NAME_LEN: usize = 512;

/// Active 4-platform target operating systems supported for 1.0 player assembly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AssembleOs {
    /// Linux / SteamOS desktop and handheld builds.
    Linux,
    /// Windows x86_64 builds.
    Windows,
    /// macOS Apple Silicon builds (uses `.app` bundle closure checks instead).
    Mac,
    /// Android ARM64 builds (uses APK native library packaging instead).
    Android,
}

impl AssembleOs {
    /// Returns a lowercase identifier for this platform.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Windows => "windows",
            Self::Mac => "macos",
            Self::Android => "android",
        }
    }
}

/// Shared library name prefixes bundled alongside the Linux player binary.
pub const BUNDLED_LIBS: [&str; 4] = ["libSDL3", "libvpx", "libvorbis", "libogg"];

/// Standard Linux system library search directories.
pub const LIBRARY_FOLDERS: [&str; 7] = [
    "/usr/local/lib",
    "/usr/lib",
    "/usr/lib64",
    "/usr/lib/x86_64-linux-gnu",
    "/usr/lib/aarch64-linux-gnu",
    "/lib",
    "/lib64",
];

/// Baseline Linux system SONAMEs expected from the host OS rather than bundled.
pub const LINUX_SYSTEM_SONAMES: [&str; 22] = [
    "libc.so.6",
    "libm.so.6",
    "libdl.so.2",
    "libpthread.so.0",
    "librt.so.1",
    "libgcc_s.so.1",
    "libstdc++.so.6",
    "ld-linux-x86-64.so.2",
    "ld-linux-aarch64.so.1",
    "libvulkan.so.1",
    "libwayland-client.so.0",
    "libwayland-egl.so.1",
    "libwayland-cursor.so.0",
    "libxkbcommon.so.0",
    "libX11.so.6",
    "libXext.so.6",
    "libXcursor.so.1",
    "libXi.so.6",
    "libXrandr.so.2",
    "libasound.so.2",
    "libpulse.so.0",
    "libpipewire-0.3.so.0",
];

/// Baseline Windows system DLLs expected from the OS rather than bundled.
pub const SYSTEM_DLLS: [&str; 16] = [
    "kernel32.dll",
    "user32.dll",
    "shell32.dll",
    "imm32.dll",
    "winmm.dll",
    "dxgi.dll",
    "ole32.dll",
    "psapi.dll",
    "advapi32.dll",
    "gdi32.dll",
    "setupapi.dll",
    "version.dll",
    "oleaut32.dll",
    "ws2_32.dll",
    "bcrypt.dll",
    "ntdll.dll",
];

/// Additional ROM, extracted asset, update, and key extensions forbidden in player bundles (`R28`).
const EXTRA_FORBIDDEN_EXTENSIONS: &[&str] = &[
    "z64", "n64", "v64", "ndd", "rom", "wad", "otr", "o2r", "nup", "key", "pem",
];

/// Additional exact lowercase filenames forbidden in player bundles (`R28`).
const EXTRA_FORBIDDEN_FILENAMES: &[&str] = &["keys.txt", "titlekeys.txt", "prodkeys.txt"];

/// Directory names associated with dumped ROMs, extracted assets, or keys (`R28`).
const FORBIDDEN_DIR_NAMES: &[&str] = &["roms", "game_data", "gamedata", "keys"];

/// Errors returned by player-assembly validation helpers.
///
/// [`fmt::Display`] never embeds raw host absolute paths (`M10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssembleError {
    /// Assembly through this module is unsupported on the selected target OS.
    Unsupported(AssembleOs),
    /// A contraband game-data or key artifact was encountered (`R28`).
    Contraband {
        /// Relative path or filename label (never an absolute host path).
        entry: String,
        /// Short rule description.
        reason: String,
    },
    /// A staged binary header could not be parsed safely.
    InvalidBinary {
        /// Relative path or filename label.
        entry: String,
        /// Expected binary format label (`"ELF64"` or `"PE"`).
        format: &'static str,
    },
}

impl fmt::Display for AssembleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(os) => {
                write!(
                    f,
                    "player assembly linkage check is not supported for {}",
                    os.as_str()
                )
            }
            Self::Contraband { entry, reason } => {
                write!(f, "forbidden game data rejected at `{entry}` ({reason})")
            }
            Self::InvalidBinary { entry, format } => {
                write!(f, "invalid or truncated {format} binary at `{entry}`")
            }
        }
    }
}

impl std::error::Error for AssembleError {}

/// Returns `true` when `name` matches one of the bundled Linux library prefixes.
pub fn is_bundled_lib(name: &str) -> bool {
    BUNDLED_LIBS.iter().any(|lib| name.starts_with(lib))
}

/// Returns `true` when `name` is a baseline Linux system SONAME provided by the host OS.
pub fn is_linux_system_soname(name: &str) -> bool {
    LINUX_SYSTEM_SONAMES.contains(&name)
}

/// Returns `true` when `name` is a Windows system DLL or API set (case-insensitive).
pub fn is_system_dll(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("api-ms-win-")
        || lower.starts_with("ext-ms-")
        || SYSTEM_DLLS.contains(&lower.as_str())
}

/// Returns `true` when a directory name matches a Visual C++ CRT redistributable folder.
pub fn is_crt_redist_folder(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("microsoft.vc") && lower.ends_with(".crt")
}

/// Returns `true` if a relative path component or filename is prohibited by `R28`.
pub fn is_contraband_game_data(relative_path: &str) -> bool {
    contraband_reason(relative_path).is_some()
}

/// Returns a short `R28` reason string when `relative_path` matches a forbidden file or folder.
pub fn contraband_reason(relative_path: &str) -> Option<String> {
    for segment in relative_path.split(['/', '\\']).filter(|s| !s.is_empty()) {
        let lower = segment.to_ascii_lowercase();
        if FORBIDDEN_DIR_NAMES.contains(&lower.as_str()) {
            return Some(format!("forbidden directory `{lower}`"));
        }
    }
    let filename = relative_path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(relative_path);
    if let Some(kind) = scan_filename_for_game_data(filename) {
        return Some(format_contraband_kind(&kind));
    }
    let lower = filename.to_ascii_lowercase();
    if EXTRA_FORBIDDEN_FILENAMES.contains(&lower.as_str()) {
        return Some(format!("forbidden filename `{lower}`"));
    }
    if let Some((_, ext)) = lower.rsplit_once('.') {
        if EXTRA_FORBIDDEN_EXTENSIONS.contains(&ext) {
            return Some(format!("forbidden extension `.{ext}`"));
        }
    }
    None
}

/// Checks both `relative_path` and `bytes` for prohibited `R28` game data or key material.
pub fn check_assembly_entry(relative_path: &str, bytes: &[u8]) -> Result<(), AssembleError> {
    let safe_entry = sanitize_entry_label(relative_path);
    if let Some(reason) = contraband_reason(relative_path) {
        return Err(AssembleError::Contraband {
            entry: safe_entry,
            reason,
        });
    }
    if let Some(kind) = scan_bytes_for_game_data(bytes) {
        return Err(AssembleError::Contraband {
            entry: safe_entry,
            reason: format_contraband_kind(&kind),
        });
    }
    Ok(())
}

fn format_contraband_kind(kind: &ContrabandKind) -> String {
    match kind {
        ContrabandKind::ForbiddenFilename(name) => format!("forbidden filename `{name}`"),
        ContrabandKind::ForbiddenExtension(ext) => format!("forbidden extension `.{ext}`"),
        ContrabandKind::ForbiddenMagic(magic) => format!("forbidden magic `{magic}`"),
    }
}

fn sanitize_entry_label(path: &str) -> String {
    let is_abs = path.starts_with('/')
        || path.starts_with('\\')
        || (path.len() >= 2 && path.as_bytes()[1] == b':');
    if is_abs {
        path.rsplit(['/', '\\'])
            .find(|s| !s.is_empty())
            .unwrap_or("<entry>")
            .to_owned()
    } else {
        path.to_owned()
    }
}

/// Expands ELF `DT_RUNPATH` / `DT_RPATH` entries relative to `origin_dir`.
///
/// `${ORIGIN}` is expanded **before** `$ORIGIN` so braced tokens never leave trailing `}`.
pub fn resolve_runpath_entries(runpaths: &[String], origin_dir: &Path) -> Vec<PathBuf> {
    let origin = origin_dir.to_string_lossy();
    let mut out = Vec::with_capacity(runpaths.len());
    for entry in runpaths {
        if entry.is_empty() {
            continue;
        }
        let expanded = entry
            .replace("${ORIGIN}", &origin)
            .replace("$ORIGIN", &origin);
        out.push(PathBuf::from(expanded));
    }
    out
}

fn read_le_usize(bytes: &[u8], at: usize, len: usize) -> Option<usize> {
    let end = at.checked_add(len)?;
    let part = bytes.get(at..end)?;
    let value = part
        .iter()
        .rev()
        .fold(0u64, |acc, byte| (acc << 8) | u64::from(*byte));
    usize::try_from(value).ok()
}

fn read_c_string(bytes: &[u8], at: usize, max_len: usize) -> Option<String> {
    let rest = bytes.get(at..)?;
    let limit = rest.len().min(max_len);
    let bounded = &rest[..limit];
    let end = bounded.iter().position(|byte| *byte == 0)?;
    Some(String::from_utf8_lossy(&bounded[..end]).into_owned())
}

/// Parses a 64-bit little-endian ELF image's `DT_NEEDED` libraries and `DT_RPATH`/`DT_RUNPATH`
/// search entries.
///
/// Returns `None` on non-ELF64-LE input, truncated headers, arithmetic overflow, or excessive
/// header/entry counts.
pub fn elf_dynamic_dependencies(bytes: &[u8]) -> Option<(Vec<String>, Vec<String>)> {
    if bytes.get(..6)? != b"\x7fELF\x02\x01" {
        return None;
    }
    let table = read_le_usize(bytes, 0x20, 8)?;
    let entry_size = read_le_usize(bytes, 0x36, 2)?;
    let count = read_le_usize(bytes, 0x38, 2)?;
    if entry_size < 56 || count > MAX_ELF_PROGRAM_HEADERS {
        return None;
    }

    let mut loads: Vec<(usize, usize, usize)> = Vec::new();
    let mut dynamic: Option<(usize, usize)> = None;
    for index in 0..count {
        let at = table.checked_add(index.checked_mul(entry_size)?)?;
        let p_type = read_le_usize(bytes, at, 4)?;
        let offset = read_le_usize(bytes, at.checked_add(8)?, 8)?;
        let address = read_le_usize(bytes, at.checked_add(16)?, 8)?;
        let file_size = read_le_usize(bytes, at.checked_add(32)?, 8)?;
        // Validate segment lies within bounds when non-empty.
        if file_size > 0 {
            let end = offset.checked_add(file_size)?;
            if end > bytes.len() {
                return None;
            }
        }
        match p_type {
            1 => loads.push((address, offset, file_size)),
            2 => dynamic = Some((offset, file_size)),
            _ => {}
        }
    }

    let Some((dyn_offset, dyn_size)) = dynamic else {
        return Some((Vec::new(), Vec::new()));
    };

    let dyn_entries = dyn_size / 16;
    if dyn_entries > MAX_ELF_DYNAMIC_ENTRIES {
        return None;
    }

    let mut names: Vec<(usize, usize)> = Vec::new();
    let mut strtab_vaddr: Option<usize> = None;
    let mut strtab_size: Option<usize> = None;
    for index in 0..dyn_entries {
        let at = dyn_offset.checked_add(index.checked_mul(16)?)?;
        let tag = read_le_usize(bytes, at, 8)?;
        let value = read_le_usize(bytes, at.checked_add(8)?, 8)?;
        match tag {
            0 => break,
            1 | 15 | 29 => names.push((tag, value)),
            5 => strtab_vaddr = Some(value),
            10 => strtab_size = Some(value),
            _ => {}
        }
    }

    if names.is_empty() {
        return Some((Vec::new(), Vec::new()));
    }

    let vaddr = strtab_vaddr?;
    let strtab_file_off = loads
        .iter()
        .find(|(address, _, size)| vaddr >= *address && vaddr - *address < *size)
        .and_then(|(address, offset, _)| offset.checked_add(vaddr.checked_sub(*address)?))?;

    let strtab_slice = match strtab_size {
        Some(sz) => {
            let end = strtab_file_off.checked_add(sz)?;
            bytes.get(strtab_file_off..end)?
        }
        None => bytes.get(strtab_file_off..)?,
    };

    let mut needed = Vec::new();
    let mut rpath_entries = Vec::new();
    let mut runpath_entries = Vec::new();
    for (tag, str_off) in names {
        let name = read_c_string(strtab_slice, str_off, MAX_ELF_STR_LEN)?;
        match tag {
            1 => needed.push(name),
            15 => {
                rpath_entries.extend(name.split(':').filter(|f| !f.is_empty()).map(str::to_owned))
            }
            29 => {
                runpath_entries.extend(name.split(':').filter(|f| !f.is_empty()).map(str::to_owned))
            }
            _ => {}
        }
    }

    let run_path = if !runpath_entries.is_empty() {
        runpath_entries
    } else {
        rpath_entries
    };
    Some((needed, run_path))
}

/// Parses imported DLL names from a PE32 (`0x10b`) or PE32+ (`0x20b`) image's import directory.
///
/// Returns `None` on non-PE input, truncated headers, arithmetic overflow, or excessive
/// section/import counts.
pub fn pe_imported_dlls(bytes: &[u8]) -> Option<Vec<String>> {
    if bytes.get(..2)? != b"MZ" {
        return None;
    }
    let pe = read_le_usize(bytes, 0x3c, 4)?;
    if bytes.get(pe..pe.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    let sections = read_le_usize(bytes, pe.checked_add(6)?, 2)?;
    if sections > MAX_PE_SECTIONS {
        return None;
    }
    let optional = pe.checked_add(24)?;
    let opt_size = read_le_usize(bytes, pe.checked_add(20)?, 2)?;
    let table = optional.checked_add(opt_size)?;
    let magic = read_le_usize(bytes, optional, 2)?;
    let dir_offset = match magic {
        0x20b => 112,
        0x10b => 96,
        _ => return None,
    };
    let directories = optional.checked_add(dir_offset)?;
    let mut imports = Vec::new();
    if opt_size < dir_offset {
        return None;
    }
    let num_rvas = read_le_usize(bytes, directories.checked_sub(4)?, 4)?;
    if num_rvas < 2 {
        return Some(imports);
    }
    if directories.checked_add(16)? > table {
        return None;
    }
    let import_rva = read_le_usize(bytes, directories.checked_add(8)?, 4)?;
    if import_rva == 0 {
        return Some(imports);
    }

    let rva_to_offset = |rva: usize| -> Option<usize> {
        for index in 0..sections {
            let at = table.checked_add(index.checked_mul(40)?)?;
            let virt_size = read_le_usize(bytes, at.checked_add(8)?, 4)?;
            let raw_size = read_le_usize(bytes, at.checked_add(16)?, 4)?;
            let span = if virt_size == 0 {
                raw_size
            } else {
                virt_size.min(raw_size)
            };
            let virt_addr = read_le_usize(bytes, at.checked_add(12)?, 4)?;
            let raw_ptr = read_le_usize(bytes, at.checked_add(20)?, 4)?;
            if rva >= virt_addr {
                let delta = rva.checked_sub(virt_addr)?;
                if delta < span {
                    let off = raw_ptr.checked_add(delta)?;
                    if off < bytes.len() {
                        return Some(off);
                    }
                }
            }
        }
        None
    };

    let mut desc_off = rva_to_offset(import_rva)?;
    for _ in 0..MAX_PE_IMPORT_DESCRIPTORS {
        let name_rva = read_le_usize(bytes, desc_off.checked_add(12)?, 4)?;
        if name_rva == 0 {
            return Some(imports);
        }
        let name_off = rva_to_offset(name_rva)?;
        imports.push(read_c_string(bytes, name_off, MAX_PE_NAME_LEN)?);
        desc_off = desc_off.checked_add(20)?;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_and_system_classifiers_match_donor_rules() {
        assert!(is_bundled_lib("libSDL3.so.0"));
        assert!(is_bundled_lib("libvpx.so.9"));
        assert!(!is_bundled_lib("libc.so.6"));
        assert!(is_linux_system_soname("libc.so.6"));
        assert!(is_linux_system_soname("ld-linux-x86-64.so.2"));
        assert!(!is_linux_system_soname("libSDL3.so.0"));

        assert!(is_system_dll("KERNEL32.DLL"));
        assert!(is_system_dll("api-ms-win-crt-runtime-l1-1-0.dll"));
        assert!(is_system_dll("ext-ms-win-ntuser-window-l1-1-0.dll"));
        assert!(!is_system_dll("SDL3.dll"));
        assert!(is_crt_redist_folder("Microsoft.VC143.CRT"));
        assert!(!is_crt_redist_folder("Microsoft.VC143.OpenMP"));
    }

    #[test]
    fn runpath_expands_braced_origin_before_unbraced() {
        let origin = Path::new("staged/bin");
        let resolved = resolve_runpath_entries(
            &[
                "${ORIGIN}/../lib".to_owned(),
                "$ORIGIN/deps".to_owned(),
                String::new(),
            ],
            origin,
        );
        assert_eq!(
            resolved,
            vec![
                PathBuf::from("staged/bin/../lib"),
                PathBuf::from("staged/bin/deps"),
            ]
        );
    }

    #[test]
    fn contraband_guard_rejects_roms_keys_and_archives() {
        for bad in [
            "game.z64",
            "assets/oot.n64",
            "dump.v64",
            "disk.ndd",
            "patch.otr",
            "hd.o2r",
            "update.nup",
            "keys.txt",
            "prod.keys",
            "title.key",
            "signing.pem",
            "roms/anything.bin",
            "game_data/readme.txt",
        ] {
            assert!(is_contraband_game_data(bad), "expected contraband: {bad}");
        }
        assert!(!is_contraband_game_data("bin/oot-universal"));
        assert!(!is_contraband_game_data("lib/libSDL3.so.0"));
    }

    #[test]
    fn malformed_elf_and_pe_headers_never_panic() {
        assert_eq!(elf_dynamic_dependencies(b""), None);
        assert_eq!(elf_dynamic_dependencies(b"\x7fELF\x02\x01"), None);
        assert_eq!(pe_imported_dlls(b""), None);
        assert_eq!(pe_imported_dlls(b"MZ"), None);

        let mut bad_elf = vec![0u8; 64];
        bad_elf[..6].copy_from_slice(b"\x7fELF\x02\x01");
        bad_elf[0x20..0x28].copy_from_slice(&u64::MAX.to_le_bytes());
        bad_elf[0x36..0x38].copy_from_slice(&56u16.to_le_bytes());
        bad_elf[0x38..0x3a].copy_from_slice(&1u16.to_le_bytes());
        assert_eq!(elf_dynamic_dependencies(&bad_elf), None);
    }
}
