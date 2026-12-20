//! Contraband Switch ROM, firmware, and key-file scanner (`R28` / `M10`).
//!
//! Scans bytes or directory trees for forbidden Nintendo Switch container
//! extensions, key-file names, and binary container magic signatures without
//! ever printing raw host paths in returned findings.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

/// Maximum prefix read from each scanned file to inspect magic bytes (`0x204`).
const MAGIC_READ_LEN: usize = 0x204;

/// Forbidden Switch ROM / archive / executable / firmware file extensions.
const FORBIDDEN_EXTENSIONS: &[&str] = &[
    "xci", "nsp", "nsz", "xcz", "nca", "nso", "nro", "nrr", "kip", "tik", "cert", "keys",
];

/// Forbidden exact lowercase filenames commonly used for dumped console keys.
const FORBIDDEN_FILENAMES: &[&str] = &["prod.keys", "title.keys", "dev.keys", "console.keys"];

/// Directories skipped during recursive repository tree scans.
const SKIPPED_DIRS: &[&str] = &[".git", "target", "node_modules"];

/// Reason a file or byte slice was flagged as prohibited game data or keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContrabandKind {
    /// Filename matches a forbidden key-file name (e.g. `prod.keys`).
    ForbiddenFilename(&'static str),
    /// Filename extension matches a forbidden ROM/key container extension.
    ForbiddenExtension(&'static str),
    /// File header matches a forbidden Switch container magic signature.
    ForbiddenMagic(&'static str),
}

/// One redacted contraband finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContrabandFinding {
    /// Path relative to the scanned root (using `/` separators; never absolute host path).
    pub relative_path: String,
    /// Specific rule that matched.
    pub kind: ContrabandKind,
}

/// Inspects a raw byte prefix for Switch container magic signatures.
///
/// Checks:
/// - `XCI` `"HEAD"` at offset `0x100`
/// - `NCA2` / `NCA3` at offset `0x200`
/// - `NSO0` at offset `0x0`
/// - `NR00` at offset `0x10`
/// - `PFS0` / `HFS0` at offset `0x0`
pub fn scan_bytes_for_game_data(bytes: &[u8]) -> Option<ContrabandKind> {
    if bytes.get(0..4) == Some(b"NSO0") {
        return Some(ContrabandKind::ForbiddenMagic("NSO0@0x0"));
    }
    if bytes.get(0..4) == Some(b"PFS0") {
        return Some(ContrabandKind::ForbiddenMagic("PFS0@0x0"));
    }
    if bytes.get(0..4) == Some(b"HFS0") {
        return Some(ContrabandKind::ForbiddenMagic("HFS0@0x0"));
    }
    if bytes.get(0x10..0x14) == Some(b"NR00") {
        return Some(ContrabandKind::ForbiddenMagic("NR00@0x10"));
    }
    if bytes.get(0x100..0x104) == Some(b"HEAD") {
        return Some(ContrabandKind::ForbiddenMagic("XCI_HEAD@0x100"));
    }
    if bytes.get(0x200..0x204) == Some(b"NCA2") {
        return Some(ContrabandKind::ForbiddenMagic("NCA2@0x200"));
    }
    if bytes.get(0x200..0x204) == Some(b"NCA3") {
        return Some(ContrabandKind::ForbiddenMagic("NCA3@0x200"));
    }
    None
}

/// Checks a filename (case-insensitive) against forbidden key names and extensions.
pub fn scan_filename_for_game_data(filename: &str) -> Option<ContrabandKind> {
    let lower = filename.to_ascii_lowercase();
    for &bad in FORBIDDEN_FILENAMES {
        if lower == bad {
            return Some(ContrabandKind::ForbiddenFilename(bad));
        }
    }
    if let Some((_, ext)) = lower.rsplit_once('.') {
        for &bad_ext in FORBIDDEN_EXTENSIONS {
            if ext == bad_ext {
                return Some(ContrabandKind::ForbiddenExtension(bad_ext));
            }
        }
    }
    None
}

/// Recursively scans `root` for prohibited game data, ROMs, and key files.
///
/// Skips `.git/`, `target/`, and `node_modules/`. Returned paths are always
/// relative to `root` to preserve `M10` host-path redaction.
pub fn scan_tree_for_game_data(root: &Path) -> Vec<ContrabandFinding> {
    let mut findings = Vec::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            let name_os = entry.file_name();
            let name = name_os.to_string_lossy();
            if meta.is_dir() {
                if SKIPPED_DIRS.iter().any(|&skip| name == skip) {
                    continue;
                }
                stack.push(path);
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .map(|p| {
                    p.components()
                        .map(|c| c.as_os_str().to_string_lossy().into_owned())
                        .collect::<Vec<_>>()
                        .join("/")
                })
                .unwrap_or_else(|_| name.as_ref().to_owned());

            if let Some(kind) = scan_filename_for_game_data(&name) {
                findings.push(ContrabandFinding {
                    relative_path: rel,
                    kind,
                });
                continue;
            }
            if let Ok(mut f) = File::open(&path) {
                let mut buf = [0u8; MAGIC_READ_LEN];
                let mut filled = 0usize;
                while filled < MAGIC_READ_LEN {
                    let Some(dst) = buf.get_mut(filled..) else {
                        break;
                    };
                    match f.read(dst) {
                        Ok(0) => break,
                        Ok(n) => filled = filled.saturating_add(n),
                        Err(_) => break,
                    }
                }
                if let Some(slice) = buf.get(..filled) {
                    if let Some(kind) = scan_bytes_for_game_data(slice) {
                        findings.push(ContrabandFinding {
                            relative_path: rel,
                            kind,
                        });
                    }
                }
            }
        }
    }

    findings.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    findings
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "oot_no_game_data_{tag}_{}_{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        dir
    }

    #[test]
    fn detects_all_switch_container_magics() {
        assert_eq!(
            scan_bytes_for_game_data(b"NSO0rest"),
            Some(ContrabandKind::ForbiddenMagic("NSO0@0x0"))
        );
        assert_eq!(
            scan_bytes_for_game_data(b"PFS0rest"),
            Some(ContrabandKind::ForbiddenMagic("PFS0@0x0"))
        );
        assert_eq!(
            scan_bytes_for_game_data(b"HFS0rest"),
            Some(ContrabandKind::ForbiddenMagic("HFS0@0x0"))
        );

        let mut nr00 = vec![0u8; 32];
        nr00[0x10..0x14].copy_from_slice(b"NR00");
        assert_eq!(
            scan_bytes_for_game_data(&nr00),
            Some(ContrabandKind::ForbiddenMagic("NR00@0x10"))
        );

        let mut xci = vec![0u8; 0x110];
        xci[0x100..0x104].copy_from_slice(b"HEAD");
        assert_eq!(
            scan_bytes_for_game_data(&xci),
            Some(ContrabandKind::ForbiddenMagic("XCI_HEAD@0x100"))
        );

        let mut nca3 = vec![0u8; 0x208];
        nca3[0x200..0x204].copy_from_slice(b"NCA3");
        assert_eq!(
            scan_bytes_for_game_data(&nca3),
            Some(ContrabandKind::ForbiddenMagic("NCA3@0x200"))
        );

        assert_eq!(scan_bytes_for_game_data(b"plain rust source"), None);
    }

    #[test]
    fn detects_forbidden_filenames_and_extensions() {
        assert_eq!(
            scan_filename_for_game_data("PROD.KEYS"),
            Some(ContrabandKind::ForbiddenFilename("prod.keys"))
        );
        assert_eq!(
            scan_filename_for_game_data("dump.nsp"),
            Some(ContrabandKind::ForbiddenExtension("nsp"))
        );
        assert_eq!(scan_filename_for_game_data("lib.rs"), None);
    }

    #[test]
    fn scans_tree_skips_target_and_redacts_host_paths() {
        let dir = temp_dir("scan");
        fs::create_dir_all(dir.join("target")).expect("mkdir");
        fs::write(dir.join("target/ignored.nsp"), b"fake").expect("write");
        fs::write(dir.join("ok.txt"), b"hello world").expect("write");
        fs::write(dir.join("bad.keys"), b"k").expect("write");
        let findings = scan_tree_for_game_data(&dir);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].relative_path, "bad.keys");
        let _ = fs::remove_dir_all(&dir);
    }
}
