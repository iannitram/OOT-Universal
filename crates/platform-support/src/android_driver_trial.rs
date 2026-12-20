// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Crash-safe one-shot custom Android Vulkan driver trial state machine (`U12`/`M18`)
//! and pure-Rust ELF64 AArch64 16 KiB `PT_LOAD` segment alignment verifier.
//!
//! Adapted from `iannitram/universal-libs` (`driver_trial.rs` and `proof.rs`) at commit
//! `b9766eba18fad132cf24f34225b66f62abd141dc` (`MIT`). See
//! `crates/platform-support/licenses/universal-libs-MIT.txt`.

use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Starts in a row that may fail before the trial finishes; the next start falls back.
pub const STARTS: i32 = 2;

/// Seconds the app must remain running after its first presented frame to promote a driver.
pub const TRIAL_SECS: u64 = 20;

/// Fallback setting value when no driver has worked yet or a custom driver file changed.
pub const AUTO: &str = "auto";

/// Prefix identifying a custom Vulkan driver by file metadata (`custom:<name>:<size>:<mtime>`).
pub const CUSTOM: &str = "custom";

/// 16 KiB page alignment required for arm64 Android `PT_LOAD` segments (`0x4000`).
pub const PAGE_ALIGN_16K: u64 = 16_384;

/// `PT_LOAD` ELF program header type.
const PT_LOAD: u32 = 1;
/// Size of an ELF64 file header.
const EHDR_LEN: usize = 64;
/// Size of an ELF64 program header entry.
const PHDR_LEN: usize = 56;
/// `EM_AARCH64` ELF machine ID.
const EM_AARCH64: u16 = 183;

/// Builds a custom driver identity string `custom:<name>:<size>:<mtime_secs>`.
#[must_use]
pub fn custom_driver_id(name: &str, size: u64, mtime_secs: i64) -> String {
    format!("{CUSTOM}:{name}:{size}:{mtime_secs}")
}

/// Computes [`custom_driver_id`] for a driver file on disk, or `None` if unreadable.
#[must_use]
pub fn custom_driver_id_of(path: &Path) -> Option<String> {
    let meta = fs::metadata(path).ok()?;
    let name = path.file_name()?.to_string_lossy();
    let mtime = meta.modified().ok()?;
    let secs = match mtime.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
        Err(e) => {
            let d = e.duration();
            let whole = i64::try_from(d.as_secs()).unwrap_or(i64::MAX);
            -whole - i64::from(d.subsec_nanos() > 0)
        }
    };
    Some(custom_driver_id(&name, meta.len(), secs))
}

/// Returns the setting value prefix before the first `:`.
fn driver_value(driver: &str) -> &str {
    driver.split(':').next().unwrap_or(driver)
}

/// Parses a leading signed decimal integer matching C `atoi` with saturation.
fn parse_starts(s: &str) -> i32 {
    let s = s.trim_start();
    let (neg, digits) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let mut n: i64 = 0;
    for b in digits.bytes().take_while(u8::is_ascii_digit) {
        n = (n * 10 + i64::from(b - b'0')).min(i64::from(i32::MAX) + 1);
    }
    let n = if neg { -n } else { n };
    i32::try_from(n).unwrap_or(if neg { i32::MIN } else { i32::MAX })
}

/// Crash-safe Vulkan driver trial state machine persisted as a 4-line atomic state file.
#[derive(Debug, Clone)]
pub struct DriverTrial {
    file: PathBuf,
    good: String,
    trying: String,
    starts: i32,
    counted: bool,
    left: bool,
    notice: bool,
}

impl DriverTrial {
    /// Reads trial state from `file`. Missing or malformed files yield an empty state.
    #[must_use]
    pub fn open(file: impl Into<PathBuf>) -> Self {
        let file = file.into();
        let bytes = fs::read(&file).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes);
        let mut lines = text
            .split_inclusive('\n')
            .map(|l| l.strip_suffix('\n').unwrap_or(l))
            .map(|l| l.strip_suffix('\r').unwrap_or(l));
        let mut trial = Self {
            file,
            good: String::new(),
            trying: String::new(),
            starts: 0,
            counted: false,
            left: false,
            notice: false,
        };
        if let (Some(good), Some(trying), Some(n)) = (lines.next(), lines.next(), lines.next()) {
            trial.good = good.to_owned();
            trial.trying = trying.to_owned();
            trial.starts = parse_starts(n);
            trial.notice = lines.next() == Some("1");
        }
        if trial.starts < 0 || trial.starts > STARTS || trial.trying.is_empty() {
            trial.trying.clear();
            trial.starts = 0;
        }
        trial
    }

    /// Arms a trial before `dlopen` / `vkCreateInstance` for `driver`.
    ///
    /// Returns `Some(fallback)` when `driver` has already crashed [`STARTS`] times in a row;
    /// returns `None` to proceed with `driver`.
    pub fn arm_driver_trial(&mut self, driver: &str, custom: &str) -> Option<String> {
        self.start(driver, custom)
    }

    /// Records a start attempt for `driver` (`custom` is the active custom file id, or `""`).
    pub fn start(&mut self, driver: &str, custom: &str) -> Option<String> {
        if driver == self.good {
            if !self.trying.is_empty() {
                self.trying.clear();
                self.starts = 0;
                self.notice = false;
                self.save();
            }
            return None;
        }
        if driver != self.trying {
            self.trying = driver.to_owned();
            self.starts = 0;
            self.notice = false;
        }
        if self.starts >= STARTS {
            let to = self.fallback(custom).to_owned();
            if to == driver {
                return None;
            }
            let before = self.clone();
            self.trying = if to == self.good {
                String::new()
            } else {
                to.clone()
            };
            self.counted = !self.trying.is_empty();
            self.starts = i32::from(self.counted);
            self.notice = true;
            if self.save() {
                return Some(driver_value(&to).to_owned());
            }
            *self = before;
            return None;
        }
        self.starts += 1;
        self.counted = true;
        self.save();
        None
    }

    /// Marks the current start as inconclusive (user quit, backgrounded, or low-memory kill).
    pub fn left(&mut self) {
        self.left = true;
        if self.counted {
            self.counted = false;
            self.starts -= 1;
            self.save();
        }
    }

    /// Disarms the trial and promotes the active driver after the first presented frame window.
    pub fn worked(&mut self) {
        if self.left || self.trying.is_empty() {
            return;
        }
        self.good = std::mem::take(&mut self.trying);
        self.starts = 0;
        self.counted = false;
        self.save();
    }

    /// Returns `true` when a driver is currently on trial.
    #[must_use]
    pub fn on_trial(&self) -> bool {
        !self.trying.is_empty()
    }

    /// Returns `true` when a fallback occurred and the user has not been notified yet.
    #[must_use]
    pub fn notice(&self) -> bool {
        self.notice
    }

    /// Clears the pending fallback notice after displaying it.
    pub fn notice_shown(&mut self) {
        if self.notice {
            self.notice = false;
            self.save();
        }
    }

    /// Returns the fallback target for a failed trial driver.
    fn fallback(&self, custom: &str) -> &str {
        if self.good.is_empty() || (driver_value(&self.good) == CUSTOM && self.good != custom) {
            return AUTO;
        }
        &self.good
    }

    /// Atomically writes the 4-line trial state via `<file>.tmp`.
    fn save(&self) -> bool {
        let mut tmp = self.file.clone().into_os_string();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        let text = format!(
            "{}\n{}\n{}\n{}\n",
            self.good,
            self.trying,
            self.starts,
            u8::from(self.notice)
        );
        let written = fs::File::create(&tmp).and_then(|mut f| f.write_all(text.as_bytes()));
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
            return false;
        }
        fs::rename(&tmp, &self.file).is_ok()
    }
}

/// Errors produced by [`verify_android_elf64_16k_alignment`] (path-free per `M10`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElfAlignmentError {
    /// Input does not begin with the ELF magic header.
    NotElf,
    /// ELF header is not 64-bit (`ELFCLASS64`).
    NotElf64,
    /// ELF header is not little-endian (`ELFDATA2LSB`).
    NotLittleEndian,
    /// ELF machine type is not `EM_AARCH64` (`183`).
    NotAarch64,
    /// Header or program header table is truncated or out of bounds.
    Truncated,
    /// Extended program header counts (`0xffff`) are unsupported.
    UnsupportedPhnum,
    /// Program header entry size is smaller than the ELF64 56-byte header.
    ProgramHeaderTooSmall,
    /// ELF file contains no `PT_LOAD` segments.
    NoLoadableSegment,
    /// A `PT_LOAD` segment has `p_align < PAGE_ALIGN_16K` (`0x4000`).
    MisalignedSegment {
        /// Zero-based program header index of the misaligned segment.
        index: usize,
        /// Observed `p_align` value in bytes.
        align: u64,
    },
}

impl fmt::Display for ElfAlignmentError {
    /// Formats a path-free diagnostic for ELF64 16 KiB alignment verification (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotElf => f.write_str("Android shared library is not an ELF file"),
            Self::NotElf64 => f.write_str("Android shared library must be 64-bit ELF64"),
            Self::NotLittleEndian => {
                f.write_str("Android shared library must be little-endian ELF")
            }
            Self::NotAarch64 => f.write_str("Android shared library must target AArch64"),
            Self::Truncated => f.write_str("Android shared library ELF headers are truncated"),
            Self::UnsupportedPhnum => {
                f.write_str("Android shared library uses unsupported extended program header count")
            }
            Self::ProgramHeaderTooSmall => {
                f.write_str("Android shared library program header entry is too small")
            }
            Self::NoLoadableSegment => {
                f.write_str("Android shared library contains no PT_LOAD segments")
            }
            Self::MisalignedSegment { index, align } => write!(
                f,
                "Android shared library PT_LOAD segment {index} has alignment {align:#x} (< {PAGE_ALIGN_16K:#x})"
            ),
        }
    }
}

impl std::error::Error for ElfAlignmentError {}

/// Verifies that `bytes` is a 64-bit little-endian AArch64 ELF whose every `PT_LOAD`
/// segment has `p_align >= PAGE_ALIGN_16K` (`0x4000`).
pub fn verify_android_elf64_16k_alignment(bytes: &[u8]) -> Result<(), ElfAlignmentError> {
    if !bytes.starts_with(b"\x7fELF") {
        return Err(ElfAlignmentError::NotElf);
    }
    match bytes.get(4) {
        Some(2) => {}
        Some(_) => return Err(ElfAlignmentError::NotElf64),
        None => return Err(ElfAlignmentError::Truncated),
    }
    match bytes.get(5) {
        Some(1) => {}
        Some(_) => return Err(ElfAlignmentError::NotLittleEndian),
        None => return Err(ElfAlignmentError::Truncated),
    }
    if bytes.len() < EHDR_LEN {
        return Err(ElfAlignmentError::Truncated);
    }
    let machine = read_u16_le(bytes, 0x12).ok_or(ElfAlignmentError::Truncated)?;
    if machine != EM_AARCH64 {
        return Err(ElfAlignmentError::NotAarch64);
    }
    let phoff = read_u64_le(bytes, 0x20).ok_or(ElfAlignmentError::Truncated)?;
    let phentsize = usize::from(read_u16_le(bytes, 0x36).ok_or(ElfAlignmentError::Truncated)?);
    let phnum = usize::from(read_u16_le(bytes, 0x38).ok_or(ElfAlignmentError::Truncated)?);
    if phnum == 0xffff {
        return Err(ElfAlignmentError::UnsupportedPhnum);
    }
    if phnum > 0 && phentsize < PHDR_LEN {
        return Err(ElfAlignmentError::ProgramHeaderTooSmall);
    }
    let start = usize::try_from(phoff).map_err(|_| ElfAlignmentError::Truncated)?;
    let mut loads = 0usize;
    for index in 0..phnum {
        let at = index
            .checked_mul(phentsize)
            .and_then(|offset| offset.checked_add(start))
            .ok_or(ElfAlignmentError::Truncated)?;
        let header = at
            .checked_add(PHDR_LEN)
            .and_then(|end| bytes.get(at..end))
            .ok_or(ElfAlignmentError::Truncated)?;
        if read_u32_le(header, 0) != Some(PT_LOAD) {
            continue;
        }
        loads += 1;
        let align = read_u64_le(header, 48).ok_or(ElfAlignmentError::Truncated)?;
        if align < PAGE_ALIGN_16K {
            return Err(ElfAlignmentError::MisalignedSegment { index, align });
        }
    }
    if loads == 0 {
        return Err(ElfAlignmentError::NoLoadableSegment);
    }
    Ok(())
}

/// Reads a little-endian `u16` at byte offset `at`.
fn read_u16_le(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

/// Reads a little-endian `u32` at byte offset `at`.
fn read_u32_le(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

/// Reads a little-endian `u64` at byte offset `at`.
fn read_u64_le(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

    struct TempFile(PathBuf);

    impl TempFile {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "oot-driver-trial-{label}-{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir.join("driver_trial.txt"))
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            if let Some(parent) = self.0.parent() {
                let _ = fs::remove_dir_all(parent);
            }
        }
    }

    fn build_elf64(machine: u16, segments: &[(u32, u64)]) -> Vec<u8> {
        let mut bytes = vec![0u8; EHDR_LEN];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[6] = 1;
        bytes[0x10..0x12].copy_from_slice(&3u16.to_le_bytes());
        bytes[0x12..0x14].copy_from_slice(&machine.to_le_bytes());
        bytes[0x20..0x28].copy_from_slice(&(EHDR_LEN as u64).to_le_bytes());
        bytes[0x34..0x36].copy_from_slice(&(EHDR_LEN as u16).to_le_bytes());
        bytes[0x36..0x38].copy_from_slice(&(PHDR_LEN as u16).to_le_bytes());
        bytes[0x38..0x3a].copy_from_slice(&(segments.len() as u16).to_le_bytes());
        for &(kind, align) in segments {
            let mut ph = [0u8; PHDR_LEN];
            ph[..4].copy_from_slice(&kind.to_le_bytes());
            ph[48..56].copy_from_slice(&align.to_le_bytes());
            bytes.extend_from_slice(&ph);
        }
        bytes
    }

    #[test]
    fn driver_trial_falls_back_after_repeated_crashes_and_promotes_on_success() {
        let state = TempFile::new("fallback");
        let custom_id = custom_driver_id("libturnip.so", 1234, 1_700_000_000);

        // First two crashes arm and keep trying custom.
        let mut t1 = DriverTrial::open(&state.0);
        assert_eq!(t1.arm_driver_trial(&custom_id, &custom_id), None);
        assert!(t1.on_trial());

        let mut t2 = DriverTrial::open(&state.0);
        assert_eq!(t2.arm_driver_trial(&custom_id, &custom_id), None);
        assert!(t2.on_trial());

        // Third launch falls back to `auto` and raises one-shot notice.
        let mut t3 = DriverTrial::open(&state.0);
        assert_eq!(
            t3.arm_driver_trial(&custom_id, &custom_id),
            Some(AUTO.to_owned())
        );
        assert!(t3.notice());
        t3.worked();
        t3.notice_shown();
        assert!(!t3.notice());
        assert!(!t3.on_trial());

        // Switching to `system` and promoting it makes `system` the fallback for future custom crashes.
        let mut t4 = DriverTrial::open(&state.0);
        assert_eq!(t4.arm_driver_trial("system", &custom_id), None);
        t4.worked();

        let new_custom = custom_driver_id("libturnip-bad.so", 5678, 1_700_000_100);
        let mut c1 = DriverTrial::open(&state.0);
        assert_eq!(c1.arm_driver_trial(&new_custom, &new_custom), None);
        let mut c2 = DriverTrial::open(&state.0);
        assert_eq!(c2.arm_driver_trial(&new_custom, &new_custom), None);
        // An inconclusive `left()` start does not consume a crash attempt.
        c2.left();
        let mut c3 = DriverTrial::open(&state.0);
        assert_eq!(c3.arm_driver_trial(&new_custom, &new_custom), None);
        let mut c4 = DriverTrial::open(&state.0);
        assert_eq!(
            c4.arm_driver_trial(&new_custom, &new_custom),
            Some("system".to_owned())
        );
    }

    #[test]
    fn elf64_aarch64_16k_alignment_verifier_accepts_16k_and_rejects_invalid() {
        let ok = build_elf64(EM_AARCH64, &[(PT_LOAD, 0x4000), (2, 8), (PT_LOAD, 0x10000)]);
        assert_eq!(verify_android_elf64_16k_alignment(&ok), Ok(()));

        let bad_4k = build_elf64(EM_AARCH64, &[(PT_LOAD, 0x4000), (PT_LOAD, 0x1000)]);
        assert_eq!(
            verify_android_elf64_16k_alignment(&bad_4k),
            Err(ElfAlignmentError::MisalignedSegment {
                index: 1,
                align: 0x1000
            })
        );

        let x86 = build_elf64(62, &[(PT_LOAD, 0x4000)]);
        assert_eq!(
            verify_android_elf64_16k_alignment(&x86),
            Err(ElfAlignmentError::NotAarch64)
        );
        assert_eq!(
            verify_android_elf64_16k_alignment(b"not-elf"),
            Err(ElfAlignmentError::NotElf)
        );
        assert_eq!(
            verify_android_elf64_16k_alignment(&ok[..24]),
            Err(ElfAlignmentError::Truncated)
        );
        assert_eq!(
            verify_android_elf64_16k_alignment(&build_elf64(EM_AARCH64, &[(2, 8)])),
            Err(ElfAlignmentError::NoLoadableSegment)
        );
    }
}
