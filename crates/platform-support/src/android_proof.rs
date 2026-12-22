// SPDX-License-Identifier: MIT
//! Pure host-testable checks for Android device proof output and ELF64 alignment.
//!
//! Adapted verbatim from `iannitram/universal-libs` `v0.4.0`
//! (`b9766eba18fad132cf24f34225b66f62abd141dc`),
//! `crates/android/src/proof.rs` (MIT).
//!
//! Copyright (c) 2026 iannitram and universal-libs contributors

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The label `cmd game list-modes <package>` prints before the bracketed mode list.
pub const GAME_MODES_LABEL: &str = "available game modes:";

/// The modes from `cmd game list-modes <package>` output, in the order printed: the text
/// between the brackets after [`GAME_MODES_LABEL`], split on commas, each trimmed. Empty when
/// the label or the brackets are missing.
pub fn parse_game_modes(list_modes_output: &str) -> Vec<&str> {
    let Some(at) = list_modes_output.find(GAME_MODES_LABEL) else {
        return Vec::new();
    };
    let rest = list_modes_output[at + GAME_MODES_LABEL.len()..].trim_start();
    let Some(inner) = rest.strip_prefix('[') else {
        return Vec::new();
    };
    let Some(end) = inner.find(']') else {
        return Vec::new();
    };
    inner[..end]
        .split(',')
        .map(str::trim)
        .filter(|mode| !mode.is_empty())
        .collect()
}

/// Whether `cmd game list-modes <package>` shows the Game Mode config took: both
/// `performance` and `battery` listed.
pub fn game_modes_ok(list_modes_output: &str) -> bool {
    let modes = parse_game_modes(list_modes_output);
    let has = |want: &str| modes.iter().any(|mode| mode.eq_ignore_ascii_case(want));
    has("performance") && has("battery")
}

/// Log text that looks like an error but is harmless: every process logs it on Android 16
/// and 17, system ones included.
pub const KNOWN_NOISE: &[&str] = &["Session ID too large, must fit 32-bit integer"];

/// Whether a log line is one of [`KNOWN_NOISE`].
pub fn is_known_noise(line: &str) -> bool {
    KNOWN_NOISE.iter().any(|noise| line.contains(noise))
}

/// Whether `adb install` output says the install worked. Both forms count: the streamed one
/// (`Performing Streamed Install` then `Success`) and the plain one (`Success` alone, or after
/// the push lines). Any `Failure [...]` line, or adb's own `adb: failed to install`, refuses
/// it even when a `Success` line is also there.
pub fn adb_install_succeeded(output: &str) -> bool {
    let mut success = false;
    for line in output.lines().map(str::trim) {
        if line.starts_with("Failure") || line.starts_with("adb: failed") {
            return false;
        }
        if line == "Success" {
            success = true;
        }
    }
    success
}

/// Whether a logcat line (the default `threadtime` format:
/// `MM-DD hh:mm:ss.mmm  PID  TID L tag: message`) is this run's completion line: its PID field
/// is exactly `pid` and its message holds `nonce` as a whole word. An empty nonce never
/// matches, and neither does a nonce that is only part of a longer word.
pub fn logcat_completion_matches(line: &str, pid: u32, nonce: &str) -> bool {
    if nonce.is_empty() {
        return false;
    }
    let rest = line;
    let Some((_date, rest)) = next_field(rest) else {
        return false;
    };
    let Some((_time, rest)) = next_field(rest) else {
        return false;
    };
    let Some((pid_field, rest)) = next_field(rest) else {
        return false;
    };
    let Some((_tid, rest)) = next_field(rest) else {
        return false;
    };
    let Some((_level, tag_and_message)) = next_field(rest) else {
        return false;
    };
    if pid_field.parse::<u32>() != Ok(pid) {
        return false;
    }
    // The message is everything after the tag's ": ".
    let Some(colon) = tag_and_message.find(": ") else {
        return false;
    };
    has_word(&tag_and_message[colon + 2..], nonce)
}

/// The first whitespace-separated field of `text` and what follows it.
fn next_field(text: &str) -> Option<(&str, &str)> {
    let text = text.trim_start();
    if text.is_empty() {
        return None;
    }
    let end = text.find(char::is_whitespace).unwrap_or(text.len());
    Some((&text[..end], &text[end..]))
}

/// Whether `word` appears in `text` with no letter, digit, `_` or `-` on either side.
fn has_word(text: &str, word: &str) -> bool {
    let joins = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    text.match_indices(word).any(|(at, _)| {
        let before = text[..at].chars().next_back();
        let after = text[at + word.len()..].chars().next();
        !before.is_some_and(joins) && !after.is_some_and(joins)
    })
}

/// What a failed `dlopen` means for the port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DlopenFailure {
    /// The linker said the library does not exist: `library "<name>" not found`, alone or
    /// followed by `: needed by ...`. Holds the library name as the linker gave it.
    NotFound(String),
    /// Anything else (permission, namespace, wrong ABI, a bad segment): the message with the
    /// `dlopen failed:` prefixes stripped.
    Other(String),
}

/// The prefix bionic puts on `dlerror()` text; wrappers can repeat it.
const DLOPEN_FAILED: &str = "dlopen failed:";

/// Sorts a `dlerror()` message. Repeated `dlopen failed:` prefixes are stripped first; then
/// only the linker's exact not-found wording is [`DlopenFailure::NotFound`]. A message that
/// mentions "not found" any other way, or names a permission or ABI problem, is
/// [`DlopenFailure::Other`], so it is never mistaken for a missing file.
pub fn classify_dlopen_error(msg: &str) -> DlopenFailure {
    let mut rest = msg.trim();
    while let Some(stripped) = rest.strip_prefix(DLOPEN_FAILED) {
        rest = stripped.trim_start();
    }
    let rest = rest.trim_end();
    not_found_name(rest).map_or_else(
        || DlopenFailure::Other(rest.to_owned()),
        |name| DlopenFailure::NotFound(name.to_owned()),
    )
}

/// The name in `library "<name>" not found` (optionally followed by `: ...`).
fn not_found_name(msg: &str) -> Option<&str> {
    let inner = msg.strip_prefix("library \"")?;
    let close = inner.find('"')?;
    let name = &inner[..close];
    let tail = inner[close + 1..].strip_prefix(" not found")?;
    (!name.is_empty() && (tail.is_empty() || tail.starts_with(':'))).then_some(name)
}

/// 16 KiB: the page size arm64 Android devices are moving to. A `.so` whose loadable segments
/// are aligned to less will not load on a 16 KiB-page device.
pub const PAGE_ALIGN_16K: u64 = 0x4000;

/// `PT_LOAD`, a loadable segment.
pub(crate) const PT_LOAD: u32 = 1;
/// The size of an ELF64 file header.
pub(crate) const EHDR_LEN: usize = 64;
/// The size of an ELF64 program header the fields below need.
pub(crate) const PHDR_LEN: usize = 56;
/// `EM_AARCH64` ELF machine ID.
pub(crate) const EM_AARCH64: u16 = 183;

/// Shared failure reason returned by [`check_elf64_load_align`] and
/// [`check_elf64_aarch64_load_align_16k`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ElfLoadAlignFailure {
    /// Input does not begin with `\x7fELF`.
    NotElf,
    /// Input is a 32-bit ELF (`ELFCLASS32`).
    Elf32,
    /// Input has an unrecognized `EI_CLASS` byte.
    UnknownClass,
    /// Input is a big-endian ELF (`ELFDATA2MSB`).
    BigEndian,
    /// Input has an unrecognized `EI_DATA` byte.
    UnknownEndian,
    /// Header is shorter than `EHDR_LEN` bytes.
    TruncatedHeader,
    /// Input machine type is not `EM_AARCH64` (`183`).
    NotAarch64,
    /// Extended program header count (`0xffff`) is unsupported.
    UnsupportedPhnum,
    /// Program header entry size is smaller than `PHDR_LEN` (56 bytes).
    ProgramHeaderTooSmall,
    /// Program header table offsets overflow or extend past EOF.
    ProgramHeadersOutOfBounds,
    /// A `PT_LOAD` segment has a non-zero, non-power-of-two `p_align`.
    InvalidAlignment { index: usize, align: u64 },
    /// No `PT_LOAD` segment was present.
    NoLoadableSegment,
    /// A `PT_LOAD` segment had `p_align < min`.
    MisalignedSegment { index: usize, align: u64 },
}

/// Validates every `PT_LOAD` segment of a 64-bit little-endian ELF against `min`
/// alignment, enforcing that every non-zero `p_align` is a power of two.
pub(crate) fn check_elf64_load_align(
    bytes: &[u8],
    min: u64,
    require_aarch64: bool,
) -> Result<(), ElfLoadAlignFailure> {
    if !bytes.starts_with(b"\x7fELF") {
        return Err(ElfLoadAlignFailure::NotElf);
    }
    match bytes.get(4) {
        Some(2) => {}
        Some(1) => return Err(ElfLoadAlignFailure::Elf32),
        Some(_) => return Err(ElfLoadAlignFailure::UnknownClass),
        None => return Err(ElfLoadAlignFailure::TruncatedHeader),
    }
    match bytes.get(5) {
        Some(1) => {}
        Some(2) => return Err(ElfLoadAlignFailure::BigEndian),
        Some(_) => return Err(ElfLoadAlignFailure::UnknownEndian),
        None => return Err(ElfLoadAlignFailure::TruncatedHeader),
    }
    if bytes.len() < EHDR_LEN {
        return Err(ElfLoadAlignFailure::TruncatedHeader);
    }
    if require_aarch64 {
        let machine = read_u16(bytes, 0x12).ok_or(ElfLoadAlignFailure::TruncatedHeader)?;
        if machine != EM_AARCH64 {
            return Err(ElfLoadAlignFailure::NotAarch64);
        }
    }
    let phoff = read_u64(bytes, 0x20).ok_or(ElfLoadAlignFailure::TruncatedHeader)?;
    let phentsize = usize::from(read_u16(bytes, 0x36).ok_or(ElfLoadAlignFailure::TruncatedHeader)?);
    let phnum = usize::from(read_u16(bytes, 0x38).ok_or(ElfLoadAlignFailure::TruncatedHeader)?);
    if phnum == 0xffff {
        return Err(ElfLoadAlignFailure::UnsupportedPhnum);
    }
    if phnum > 0 && phentsize < PHDR_LEN {
        return Err(ElfLoadAlignFailure::ProgramHeaderTooSmall);
    }
    let start =
        usize::try_from(phoff).map_err(|_| ElfLoadAlignFailure::ProgramHeadersOutOfBounds)?;
    let mut loads = 0usize;
    for index in 0..phnum {
        let at = index
            .checked_mul(phentsize)
            .and_then(|offset| offset.checked_add(start))
            .ok_or(ElfLoadAlignFailure::ProgramHeadersOutOfBounds)?;
        let header = at
            .checked_add(PHDR_LEN)
            .and_then(|end| bytes.get(at..end))
            .ok_or(ElfLoadAlignFailure::ProgramHeadersOutOfBounds)?;
        if read_u32(header, 0) != Some(PT_LOAD) {
            continue;
        }
        loads += 1;
        let align = read_u64(header, 48).ok_or(ElfLoadAlignFailure::ProgramHeadersOutOfBounds)?;
        if align != 0 && !align.is_power_of_two() {
            return Err(ElfLoadAlignFailure::InvalidAlignment { index, align });
        }
        if align < min {
            return Err(ElfLoadAlignFailure::MisalignedSegment { index, align });
        }
    }
    if loads == 0 {
        return Err(ElfLoadAlignFailure::NoLoadableSegment);
    }
    Ok(())
}

/// Verifies that `bytes` is a 64-bit little-endian `EM_AARCH64` ELF whose every
/// `PT_LOAD` segment has a valid power-of-two `p_align >= PAGE_ALIGN_16K` (`0x4000`).
pub(crate) fn check_elf64_aarch64_load_align_16k(bytes: &[u8]) -> Result<(), ElfLoadAlignFailure> {
    check_elf64_load_align(bytes, PAGE_ALIGN_16K, true)
}

/// Whether every loadable (`PT_LOAD`) segment of a 64-bit little-endian ELF file has
/// `p_align >= min`. Reads only the file header and program headers, with every offset
/// bounds-checked. Errors for input that is not ELF, is 32-bit or big-endian, is cut short,
/// or has no loadable segment at all.
pub fn elf_load_align_ok(bytes: &[u8], min: u64) -> Result<bool, &'static str> {
    match check_elf64_load_align(bytes, min, false) {
        Ok(()) => Ok(true),
        Err(ElfLoadAlignFailure::MisalignedSegment { .. }) => Ok(false),
        Err(ElfLoadAlignFailure::NotElf) => Err("not an ELF file"),
        Err(ElfLoadAlignFailure::Elf32) => Err("32-bit ELF: only 64-bit is checked"),
        Err(ElfLoadAlignFailure::UnknownClass) => Err("unknown ELF class"),
        Err(ElfLoadAlignFailure::BigEndian) => Err("big-endian ELF: only little-endian is checked"),
        Err(ElfLoadAlignFailure::UnknownEndian) => Err("unknown ELF data encoding"),
        Err(ElfLoadAlignFailure::TruncatedHeader) => Err("truncated ELF header"),
        Err(ElfLoadAlignFailure::NotAarch64) => Err("not an AArch64 ELF"),
        Err(ElfLoadAlignFailure::UnsupportedPhnum) => {
            Err("extended program header count is not supported")
        }
        Err(ElfLoadAlignFailure::ProgramHeaderTooSmall) => Err("program header entry too small"),
        Err(ElfLoadAlignFailure::ProgramHeadersOutOfBounds) => Err("program headers out of bounds"),
        Err(ElfLoadAlignFailure::InvalidAlignment { .. }) => Err("invalid PT_LOAD alignment"),
        Err(ElfLoadAlignFailure::NoLoadableSegment) => Err("no loadable segment"),
    }
}

pub(crate) fn read_u16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

pub(crate) fn read_u32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

pub(crate) fn read_u64(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_modes_need_performance_and_battery() {
        let good = "package: com.example.game, available game modes: [standard,performance,battery,custom]\n";
        assert_eq!(
            parse_game_modes(good),
            ["standard", "performance", "battery", "custom"]
        );
        assert!(game_modes_ok(good));
        assert!(game_modes_ok(
            "available game modes: [ battery , performance ]"
        ));

        let stale = "package: com.example.game, available game modes: [standard,custom]\n";
        assert_eq!(parse_game_modes(stale), ["standard", "custom"]);
        assert!(!game_modes_ok(stale));
        assert!(!game_modes_ok(
            "available game modes: [standard,performance,custom]"
        ));

        assert!(parse_game_modes("").is_empty());
        assert!(parse_game_modes("Unknown package: com.example.game").is_empty());
        assert!(parse_game_modes("available game modes: [performance,battery").is_empty());
        assert!(parse_game_modes("available game modes: performance,battery").is_empty());
        assert!(!game_modes_ok("performance battery"));
    }

    #[test]
    fn session_id_warning_is_noise() {
        let line = "12-07 10:00:00.123  4321  4321 E perf_hint: Session ID too large, must fit 32-bit integer";
        assert!(is_known_noise(line));
        assert!(!is_known_noise(
            "12-07 10:00:00.123  4321  4321 E perf_hint: session refused"
        ));
    }

    #[test]
    fn adb_install_accepts_both_success_forms() {
        assert!(adb_install_succeeded(
            "Performing Streamed Install\nSuccess\n"
        ));
        assert!(adb_install_succeeded(
            "Performing Streamed Install\r\nSuccess\r\n"
        ));
        assert!(adb_install_succeeded(
            "app.apk: 1 file pushed, 0 skipped. 40.1 MB/s (1234 bytes in 0.001s)\n\tpkg: /data/local/tmp/app.apk\nSuccess\n"
        ));
        assert!(adb_install_succeeded("Success"));
    }

    #[test]
    fn adb_install_refuses_failures() {
        assert!(!adb_install_succeeded(
            "Performing Streamed Install\nadb: failed to install app.apk: Failure [INSTALL_FAILED_ALREADY_EXISTS: Attempt to re-install com.example.game without first uninstalling.]\n"
        ));
        assert!(!adb_install_succeeded(
            "Performing Streamed Install\nFailure [INSTALL_FAILED_NO_MATCHING_ABIS]\n"
        ));
        assert!(!adb_install_succeeded(
            "Success\nFailure [INSTALL_FAILED_INVALID_APK]"
        ));
        assert!(!adb_install_succeeded("Performing Streamed Install\n"));
        assert!(!adb_install_succeeded(""));
        assert!(!adb_install_succeeded("Successful? no"));
    }

    #[test]
    fn logcat_completion_needs_exact_pid_and_nonce() {
        let line = "12-07 10:00:00.123  4321  4350 I probe   : done nonce=7f3a9c ok";
        assert!(logcat_completion_matches(line, 4321, "7f3a9c"));
        assert!(logcat_completion_matches(line, 4321, "nonce=7f3a9c"));
        assert!(!logcat_completion_matches(line, 432, "7f3a9c"));
        assert!(!logcat_completion_matches(line, 43210, "7f3a9c"));
        assert!(!logcat_completion_matches(line, 4350, "7f3a9c"));
        assert!(!logcat_completion_matches(line, 4321, "5b21e0"));
        assert!(!logcat_completion_matches(line, 4321, "7f3a"));
        assert!(!logcat_completion_matches(line, 4321, ""));
        assert!(!logcat_completion_matches(
            "12-07 10:00:00.123  4321  4350 I 7f3a9c: done",
            4321,
            "7f3a9c"
        ));
        assert!(!logcat_completion_matches(
            "--------- beginning of main",
            4321,
            "7f3a9c"
        ));
        assert!(!logcat_completion_matches("", 4321, "7f3a9c"));
    }

    #[test]
    fn dlopen_not_found_after_repeated_prefixes() {
        assert_eq!(
            classify_dlopen_error("dlopen failed: library \"libgame.so\" not found"),
            DlopenFailure::NotFound("libgame.so".into())
        );
        assert_eq!(
            classify_dlopen_error(
                "dlopen failed: dlopen failed:  dlopen failed: library \"libvulkan_extra.so\" not found: needed by /data/app/x/lib/arm64/libgame.so in namespace classloader-namespace"
            ),
            DlopenFailure::NotFound("libvulkan_extra.so".into())
        );
    }

    #[test]
    fn dlopen_permission_and_abi_errors_stay_other() {
        let permission = "dlopen failed: dlopen failed: couldn't map \"/data/user/0/x/files/libgame.so\" segment 1: Permission denied";
        assert_eq!(
            classify_dlopen_error(permission),
            DlopenFailure::Other(
                "couldn't map \"/data/user/0/x/files/libgame.so\" segment 1: Permission denied"
                    .into()
            )
        );
        let namespace = "dlopen failed: library \"/system/lib64/libfoo.so\" needed or dlopened by \"/data/app/x/libgame.so\" is not accessible for the namespace \"classloader-namespace\"";
        assert!(matches!(
            classify_dlopen_error(namespace),
            DlopenFailure::Other(_)
        ));
        let abi = "dlopen failed: \"/data/app/x/lib/arm/libgame.so\" is 32-bit instead of 64-bit";
        assert!(matches!(
            classify_dlopen_error(abi),
            DlopenFailure::Other(_)
        ));
        for other in [
            "dlopen failed: library \"libgame.so\" not found or unreadable",
            "dlopen failed: symbol \"game_main\" not found",
            "dlopen failed: library \"\" not found",
            "library libgame.so not found",
            "",
        ] {
            assert!(
                matches!(classify_dlopen_error(other), DlopenFailure::Other(_)),
                "{other}"
            );
        }
    }

    fn elf(segments: &[(u32, u64)]) -> Vec<u8> {
        let mut bytes = vec![0u8; EHDR_LEN];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[6] = 1;
        bytes[0x10..0x12].copy_from_slice(&3u16.to_le_bytes());
        bytes[0x12..0x14].copy_from_slice(&183u16.to_le_bytes());
        bytes[0x20..0x28].copy_from_slice(&(EHDR_LEN as u64).to_le_bytes());
        bytes[0x34..0x36].copy_from_slice(&(EHDR_LEN as u16).to_le_bytes());
        bytes[0x36..0x38].copy_from_slice(&(PHDR_LEN as u16).to_le_bytes());
        bytes[0x38..0x3a].copy_from_slice(&(segments.len() as u16).to_le_bytes());
        for &(kind, align) in segments {
            let mut header = [0u8; PHDR_LEN];
            header[..4].copy_from_slice(&kind.to_le_bytes());
            header[48..56].copy_from_slice(&align.to_le_bytes());
            bytes.extend_from_slice(&header);
        }
        bytes
    }

    const PT_DYNAMIC: u32 = 2;
    const PT_GNU_STACK: u32 = 0x6474_e551;

    #[test]
    fn sixteen_k_aligned_passes_and_four_k_fails() {
        let aligned_16k = elf(&[(PT_LOAD, 0x4000), (PT_DYNAMIC, 8), (PT_LOAD, 0x4000)]);
        assert_eq!(elf_load_align_ok(&aligned_16k, PAGE_ALIGN_16K), Ok(true));

        let aligned_4k = elf(&[(PT_LOAD, 0x1000), (PT_LOAD, 0x1000), (PT_GNU_STACK, 16)]);
        assert_eq!(elf_load_align_ok(&aligned_4k, PAGE_ALIGN_16K), Ok(false));
        assert_eq!(elf_load_align_ok(&aligned_4k, 0x1000), Ok(true));

        let mixed = elf(&[(PT_LOAD, 0x4000), (PT_LOAD, 0x1000)]);
        assert_eq!(elf_load_align_ok(&mixed, PAGE_ALIGN_16K), Ok(false));

        let large = elf(&[(PT_LOAD, 0x10000), (PT_DYNAMIC, 8)]);
        assert_eq!(elf_load_align_ok(&large, PAGE_ALIGN_16K), Ok(true));
    }

    #[test]
    fn elf_input_that_cannot_be_checked_is_an_error() {
        assert_eq!(
            elf_load_align_ok(b"", PAGE_ALIGN_16K),
            Err("not an ELF file")
        );
        assert_eq!(
            elf_load_align_ok(b"PK\x03\x04 not a library", PAGE_ALIGN_16K),
            Err("not an ELF file")
        );

        let good = elf(&[(PT_LOAD, 0x4000)]);
        assert_eq!(
            elf_load_align_ok(&good[..4], PAGE_ALIGN_16K),
            Err("truncated ELF header")
        );
        assert_eq!(
            elf_load_align_ok(&good[..40], PAGE_ALIGN_16K),
            Err("truncated ELF header")
        );
        assert_eq!(
            elf_load_align_ok(&good[..EHDR_LEN + 20], PAGE_ALIGN_16K),
            Err("program headers out of bounds")
        );

        let mut thirty_two = good.clone();
        thirty_two[4] = 1;
        assert_eq!(
            elf_load_align_ok(&thirty_two, PAGE_ALIGN_16K),
            Err("32-bit ELF: only 64-bit is checked")
        );

        let mut big_endian = good.clone();
        big_endian[5] = 2;
        assert_eq!(
            elf_load_align_ok(&big_endian, PAGE_ALIGN_16K),
            Err("big-endian ELF: only little-endian is checked")
        );

        let mut far = good.clone();
        far[0x20..0x28].copy_from_slice(&0x7fff_0000u64.to_le_bytes());
        assert_eq!(
            elf_load_align_ok(&far, PAGE_ALIGN_16K),
            Err("program headers out of bounds")
        );
        let mut overflow = good.clone();
        overflow[0x20..0x28].copy_from_slice(&u64::MAX.to_le_bytes());
        assert!(elf_load_align_ok(&overflow, PAGE_ALIGN_16K).is_err());

        let mut small_entries = good.clone();
        small_entries[0x36..0x38].copy_from_slice(&32u16.to_le_bytes());
        assert_eq!(
            elf_load_align_ok(&small_entries, PAGE_ALIGN_16K),
            Err("program header entry too small")
        );

        assert_eq!(
            elf_load_align_ok(&elf(&[(PT_DYNAMIC, 8)]), PAGE_ALIGN_16K),
            Err("no loadable segment")
        );

        assert_eq!(
            elf_load_align_ok(&elf(&[(PT_LOAD, 0)]), PAGE_ALIGN_16K),
            Ok(false)
        );
        assert_eq!(
            elf_load_align_ok(&elf(&[(PT_LOAD, 0x5000)]), PAGE_ALIGN_16K),
            Err("invalid PT_LOAD alignment")
        );
        let mut ext_phnum = good.clone();
        ext_phnum[0x38..0x3a].copy_from_slice(&u16::MAX.to_le_bytes());
        assert_eq!(
            elf_load_align_ok(&ext_phnum, PAGE_ALIGN_16K),
            Err("extended program header count is not supported")
        );
    }
}
