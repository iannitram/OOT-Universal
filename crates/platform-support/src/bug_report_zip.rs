// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Pure-`std` ZIP writer/reader (with RFC 1951 Fixed-Huffman LZ77 DEFLATE),
//! verified bug-report packing, `M10` redaction, and 4-platform report
//! destination helpers.
//!
//! Adapted from `iannitram/universal-libs` `v0.4.0`
//! (`b9766eba18fad132cf24f34225b66f62abd141dc`, MIT), commits
//! `b91bf2fb1821a863c8521c8e66913c4fa3df1d77` and
//! `f64fef1ab4709cafb368fc658c26cab0404d7ec8`
//! (`crates/universal-core/src/{zip,logs}.rs`,
//! `crates/{linux,windows,macos}/src/lib.rs`).
//!
//! Lineage: `iannitram/ACNH-Universal` `crates/runtime/src/saves/zip.rs` &
//! `runtime/src/bug_report.{h,cpp}` (`b7cc8f74405e32454a227ebd36d80239091b688a`)
//! and Howard Hinnant's public-domain `civil_from_days` (via
//! [`crate::run_logs::civil_utc`]).
//!
//! Pure `std`, zero `unsafe`, zero external compression crates, and `M10`-safe
//! diagnostics.

use crate::device_targets::TargetOs;
use crate::run_logs::civil_utc;
use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum number of entries supported in a non-ZIP64 archive.
pub const MAX_ENTRIES: usize = 0xFFFE;

/// Maximum uncompressed or compressed file/offset size in a non-ZIP64 archive.
pub const MAX_SIZE: u64 = 0xFFFF_FFFE;

/// Maximum central directory size accepted when reading a ZIP archive (16 MiB).
pub const MAX_CENTRAL: usize = 16 << 20;

/// ZIP compression method for stored (uncompressed) entries.
pub const STORED: u16 = 0;

/// ZIP compression method for RFC 1951 DEFLATE entries.
pub const DEFLATED: u16 = 8;

/// ZIP general-purpose bit flag indicating UTF-8 filenames.
pub const UTF8_FLAG: u16 = 1 << 11;

/// Maximum number of trailing bytes copied from each run log into a report.
pub const REPORT_LOG_BYTES: usize = 512 << 10;

/// Maximum bytes read from the tail of a run log when checking for crashes.
pub const RUN_LOG_TAIL: u64 = 1 << 20;

/// Crash markers scanned by [`session_failed`] and [`previous_session_failed`].
pub const CRASH_MARKERS: &[&str] = &["Crash:"];

/// XDG user-dirs configuration file relative to `XDG_CONFIG_HOME` or `~/.config`.
pub const USER_DIRS: &str = "user-dirs.dirs";

/// macOS `sysctl` keys queried when collecting system report metadata.
pub const SYSCTL_NAMES: &[&str] = &[
    "hw.model",
    "machdep.cpu.brand_string",
    "hw.memsize",
    "kern.osproductversion",
];

/// Local file header signature (`PK\x03\x04`).
const LFH_SIG: u32 = 0x0403_4B50;
/// Central directory file header signature (`PK\x01\x02`).
const CDH_SIG: u32 = 0x0201_4B50;
/// End of central directory signature (`PK\x05\x06`).
const EOCD_SIG: u32 = 0x0605_4B50;

/// Minimum Unix timestamp representable in DOS time (`1980-01-01 00:00:00 UTC`).
const MIN_DOS_UNIX: u64 = 315_532_800;
/// Maximum Unix timestamp representable in DOS time (`2107-12-31 23:59:58 UTC`).
const MAX_DOS_UNIX: u64 = 4_354_819_198;

/// Standard IEEE 802.3 CRC-32 lookup table.
const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut b = 0;
        while b < 8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0xEDB8_8320
            } else {
                c >> 1
            };
            b += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
};

/// Errors produced by ZIP and bug-report operations (`M10`-safe `Display`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BugReportError {
    /// Underlying I/O error kind and neutral operation label.
    Io {
        /// Short operation label without raw paths.
        op: &'static str,
        /// Standard I/O error kind.
        kind: io::ErrorKind,
    },
    /// Archive or entry failed structural validation.
    InvalidArchive(&'static str),
    /// Entry name failed [`safe_zip_name`] validation.
    UnsafeEntryName,
    /// Too many archive entries (exceeds [`MAX_ENTRIES`]).
    TooManyEntries,
    /// File or archive exceeds non-ZIP64 size bounds.
    TooLarge,
    /// CRC-32 verification failed after reading back a written archive.
    CrcMismatch,
    /// Inflate verification failed while reading a deflated entry.
    InflateFailed(&'static str),
}

impl fmt::Display for BugReportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { op, kind } => write!(f, "bug report I/O error during {op}: {kind:?}"),
            Self::InvalidArchive(msg) => write!(f, "invalid zip archive: {msg}"),
            Self::UnsafeEntryName => write!(f, "unsafe zip entry name"),
            Self::TooManyEntries => write!(f, "zip archive exceeds entry limit"),
            Self::TooLarge => write!(f, "zip archive exceeds size limit"),
            Self::CrcMismatch => write!(f, "zip entry CRC-32 mismatch"),
            Self::InflateFailed(msg) => write!(f, "deflate stream error: {msg}"),
        }
    }
}

impl Error for BugReportError {}

fn io_err(op: &'static str, err: io::Error) -> BugReportError {
    BugReportError::Io {
        op,
        kind: err.kind(),
    }
}

/// Computes the standard IEEE 802.3 CRC-32 checksum of `bytes`.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    crc ^ 0xFFFF_FFFF
}

/// Converts a Unix timestamp (UTC) into DOS `(time, date)` fields.
///
/// Whole-timestamp clamping keeps outputs inside `1980-01-01 00:00:00` through
/// `2107-12-31 23:59:58` UTC.
pub fn dos_time(unix: u64) -> (u16, u16) {
    let clamped = unix.clamp(MIN_DOS_UNIX, MAX_DOS_UNIX);
    let (year, month, day, hour, minute, second) = civil_utc(clamped);
    let dos_date = (((year - 1980) as u16) << 9) | ((month as u16) << 5) | (day as u16);
    let dos_time = ((hour as u16) << 11) | ((minute as u16) << 5) | ((second as u16) / 2);
    (dos_time, dos_date)
}

/// Returns `true` if `name` is a safe relative forward-slash ZIP entry path.
pub fn safe_zip_name(name: &str) -> bool {
    if name.is_empty()
        || name.starts_with('/')
        || name.starts_with('\\')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains(':')
    {
        return false;
    }
    for part in name.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return false;
        }
    }
    true
}

/// Metadata entry returned by [`zip_list`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipEntry {
    /// Safe relative forward-slash entry path.
    pub name: String,
    /// Compression method ([`STORED`] or [`DEFLATED`]).
    pub method: u16,
    /// IEEE 802.3 CRC-32 checksum of the uncompressed payload.
    pub crc32: u32,
    /// Compressed byte length stored in the archive.
    pub compressed_size: u64,
    /// Uncompressed byte length.
    pub uncompressed_size: u64,
    /// Byte offset of the local file header inside the archive.
    pub local_header_offset: u64,
}

/// LSB-first bit writer for RFC 1951 DEFLATE streams.
struct BitWriter {
    bytes: Vec<u8>,
    acc: u64,
    bits: u32,
}

impl BitWriter {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            acc: 0,
            bits: 0,
        }
    }

    fn write_bits_lsb(&mut self, value: u32, count: u32) {
        self.acc |= u64::from(value) << self.bits;
        self.bits += count;
        while self.bits >= 8 {
            self.bytes.push((self.acc & 0xFF) as u8);
            self.acc >>= 8;
            self.bits -= 8;
        }
    }

    fn write_huffman_msb(&mut self, code: u16, len: u32) {
        let mut reversed = 0u32;
        for i in 0..len {
            reversed = (reversed << 1) | u32::from((code >> i) & 1);
        }
        self.write_bits_lsb(reversed, len);
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.bytes.push((self.acc & 0xFF) as u8);
        }
        self.bytes
    }
}

/// LSB-first bit reader for RFC 1951 inflate verification.
struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u64,
    bits: u32,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            acc: 0,
            bits: 0,
        }
    }

    fn fill(&mut self, need: u32) {
        while self.bits < need && self.pos < self.data.len() {
            self.acc |= u64::from(self.data[self.pos]) << self.bits;
            self.pos += 1;
            self.bits += 8;
        }
    }

    fn read_bits(&mut self, count: u32) -> Result<u32, BugReportError> {
        self.fill(count);
        if self.bits < count {
            return Err(BugReportError::InflateFailed("unexpected end of bitstream"));
        }
        let val = (self.acc & ((1u64 << count) - 1)) as u32;
        self.acc >>= count;
        self.bits -= count;
        Ok(val)
    }

    fn align_byte(&mut self) {
        let drop_bits = self.bits & 7;
        self.acc >>= drop_bits;
        self.bits -= drop_bits;
    }

    fn read_bytes(&mut self, count: usize) -> Result<Vec<u8>, BugReportError> {
        self.align_byte();
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            out.push(self.read_bits(8)? as u8);
        }
        Ok(out)
    }

    fn read_fixed_litlen(&mut self) -> Result<u32, BugReportError> {
        // Read MSB-first Huffman code matching RFC 1951 §3.2.6 fixed tables.
        let mut code = 0u32;
        for len in 1..=9u32 {
            code = (code << 1) | self.read_bits(1)?;
            if len == 7 && code <= 0b001_0111 {
                return Ok(256 + code);
            }
            if len == 8 && (0b0011_0000..=0b1011_1111).contains(&code) {
                return Ok(code - 0b0011_0000);
            }
            if len == 8 && (0b1100_0000..=0b1100_0111).contains(&code) {
                return Ok(280 + (code - 0b1100_0000));
            }
            if len == 9 && (0b1_1001_0000..=0b1_1111_1111).contains(&code) {
                return Ok(144 + (code - 0b1_1001_0000));
            }
        }
        Err(BugReportError::InflateFailed("invalid fixed Huffman code"))
    }
}

/// RFC 1951 length code table: `(base_length, extra_bits)`.
const LENGTH_TABLE: [(usize, u32); 29] = [
    (3, 0),
    (4, 0),
    (5, 0),
    (6, 0),
    (7, 0),
    (8, 0),
    (9, 0),
    (10, 0),
    (11, 1),
    (13, 1),
    (15, 1),
    (17, 1),
    (19, 2),
    (23, 2),
    (27, 2),
    (31, 2),
    (35, 3),
    (43, 3),
    (51, 3),
    (59, 3),
    (67, 4),
    (83, 4),
    (99, 4),
    (115, 4),
    (131, 5),
    (163, 5),
    (195, 5),
    (227, 5),
    (258, 0),
];

/// RFC 1951 distance code table: `(base_distance, extra_bits)`.
const DIST_TABLE: [(usize, u32); 30] = [
    (1, 0),
    (2, 0),
    (3, 0),
    (4, 0),
    (5, 1),
    (7, 1),
    (9, 2),
    (13, 2),
    (17, 3),
    (25, 3),
    (33, 4),
    (49, 4),
    (65, 5),
    (97, 5),
    (129, 6),
    (193, 6),
    (257, 7),
    (385, 7),
    (513, 8),
    (769, 8),
    (1025, 9),
    (1537, 9),
    (2049, 10),
    (3073, 10),
    (4097, 11),
    (6145, 11),
    (8193, 12),
    (12289, 12),
    (16385, 13),
    (24577, 13),
];

fn encode_fixed_litlen(bw: &mut BitWriter, sym: u32) {
    if sym <= 143 {
        bw.write_huffman_msb((0x30 + sym) as u16, 8);
    } else if sym <= 255 {
        bw.write_huffman_msb((0x190 + (sym - 144)) as u16, 9);
    } else if sym <= 279 {
        bw.write_huffman_msb((sym - 256) as u16, 7);
    } else {
        bw.write_huffman_msb((0xC0 + (sym - 280)) as u16, 8);
    }
}

fn find_length_code(len: usize) -> (u32, u32, u32) {
    if len == 258 {
        return (285, 0, 0);
    }
    for (idx, &(base, extra)) in LENGTH_TABLE.iter().enumerate() {
        let next_base = if idx + 1 < LENGTH_TABLE.len() {
            LENGTH_TABLE[idx + 1].0
        } else {
            259
        };
        if len >= base && len < next_base {
            return (257 + idx as u32, (len - base) as u32, extra);
        }
    }
    (257, 0, 0)
}

fn find_dist_code(dist: usize) -> (u32, u32, u32) {
    for (idx, &(base, extra)) in DIST_TABLE.iter().enumerate() {
        let next_base = if idx + 1 < DIST_TABLE.len() {
            DIST_TABLE[idx + 1].0
        } else {
            32_769
        };
        if dist >= base && dist < next_base {
            return (idx as u32, (dist - base) as u32, extra);
        }
    }
    (0, 0, 0)
}

/// Pure-`std` RFC 1951 Fixed-Huffman LZ77 DEFLATE compressor.
fn deflate_fixed_lz77(input: &[u8]) -> Vec<u8> {
    const HASH_BITS: usize = 14;
    const HASH_SIZE: usize = 1 << HASH_BITS;
    let mut head = vec![u32::MAX; HASH_SIZE];

    let hash3 = |data: &[u8], pos: usize| -> usize {
        let v = (u32::from(data[pos]) << 16)
            ^ (u32::from(data[pos + 1]) << 8)
            ^ u32::from(data[pos + 2]);
        ((v.wrapping_mul(2_654_435_761)) >> (32 - HASH_BITS)) as usize
    };

    let mut bw = BitWriter::new();
    // BFINAL = 1, BTYPE = 01 (fixed Huffman)
    bw.write_bits_lsb(1, 1);
    bw.write_bits_lsb(1, 2);

    let mut pos = 0usize;
    while pos < input.len() {
        let mut best_len = 0usize;
        let mut best_dist = 0usize;

        if pos + 3 <= input.len() {
            let h = hash3(input, pos);
            let prev = head[h];
            head[h] = pos as u32;
            if prev != u32::MAX {
                let prev_pos = prev as usize;
                let dist = pos - prev_pos;
                if dist > 0 && dist <= 32_768 {
                    let max_len = (input.len() - pos).min(258);
                    let mut m = 0usize;
                    while m < max_len && input[prev_pos + m] == input[pos + m] {
                        m += 1;
                    }
                    if m >= 3 {
                        best_len = m;
                        best_dist = dist;
                    }
                }
            }
        }

        if best_len >= 3 {
            let (lcode, lextra, lbits) = find_length_code(best_len);
            encode_fixed_litlen(&mut bw, lcode);
            if lbits > 0 {
                bw.write_bits_lsb(lextra, lbits);
            }
            let (dcode, dextra, dbits) = find_dist_code(best_dist);
            bw.write_huffman_msb(dcode as u16, 5);
            if dbits > 0 {
                bw.write_bits_lsb(dextra, dbits);
            }
            // Populate hash slots across the matched span for better ratios.
            let end = pos + best_len;
            let mut step = pos + 1;
            while step < end && step + 3 <= input.len() {
                head[hash3(input, step)] = step as u32;
                step += 1;
            }
            pos = end;
        } else {
            encode_fixed_litlen(&mut bw, u32::from(input[pos]));
            pos += 1;
        }
    }

    // End-of-block symbol 256.
    encode_fixed_litlen(&mut bw, 256);
    bw.finish()
}

/// Pure-`std` RFC 1951 inflate supporting Type 0 (stored) and Type 1 (fixed Huffman).
fn inflate_stored_or_fixed(data: &[u8], expected_len: usize) -> Result<Vec<u8>, BugReportError> {
    let mut br = BitReader::new(data);
    let mut out = Vec::with_capacity(expected_len.min(1 << 20));
    loop {
        let bfinal = br.read_bits(1)?;
        let btype = br.read_bits(2)?;
        match btype {
            0 => {
                let hdr = br.read_bytes(4)?;
                let len = u16::from_le_bytes([hdr[0], hdr[1]]) as usize;
                let nlen = u16::from_le_bytes([hdr[2], hdr[3]]);
                if (len as u16) != !nlen {
                    return Err(BugReportError::InflateFailed(
                        "stored block len/nlen mismatch",
                    ));
                }
                let block = br.read_bytes(len)?;
                out.extend_from_slice(&block);
            }
            1 => loop {
                let sym = br.read_fixed_litlen()?;
                if sym < 256 {
                    out.push(sym as u8);
                } else if sym == 256 {
                    break;
                } else if sym <= 285 {
                    let (base_len, lbits) = LENGTH_TABLE[(sym - 257) as usize];
                    let extra_l = if lbits > 0 {
                        br.read_bits(lbits)? as usize
                    } else {
                        0
                    };
                    let length = base_len + extra_l;

                    // 5-bit fixed distance code, MSB-first.
                    let mut dcode = 0u32;
                    for _ in 0..5 {
                        dcode = (dcode << 1) | br.read_bits(1)?;
                    }
                    if dcode as usize >= DIST_TABLE.len() {
                        return Err(BugReportError::InflateFailed("invalid distance symbol"));
                    }
                    let (base_dist, dbits) = DIST_TABLE[dcode as usize];
                    let extra_d = if dbits > 0 {
                        br.read_bits(dbits)? as usize
                    } else {
                        0
                    };
                    let distance = base_dist + extra_d;
                    if distance == 0 || distance > out.len() {
                        return Err(BugReportError::InflateFailed("distance exceeds window"));
                    }
                    for _ in 0..length {
                        let b = out[out.len() - distance];
                        out.push(b);
                    }
                } else {
                    return Err(BugReportError::InflateFailed(
                        "invalid literal/length symbol",
                    ));
                }
            },
            _ => {
                return Err(BugReportError::InflateFailed(
                    "unsupported deflate block type",
                ))
            }
        }
        if out.len() as u64 > MAX_SIZE {
            return Err(BugReportError::TooLarge);
        }
        if bfinal == 1 {
            break;
        }
    }
    Ok(out)
}

/// Collect regular files under `root`, skipping symlinks and non-UTF-8 paths.
fn collect_zip_sources(
    root: &Path,
    rel: &Path,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), BugReportError> {
    let dir = if rel.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    let entries = fs::read_dir(&dir).map_err(|e| io_err("read_dir", e))?;
    for entry in entries {
        let entry = entry.map_err(|e| io_err("read_dir_entry", e))?;
        let ft = entry.file_type().map_err(|e| io_err("file_type", e))?;
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            return Err(BugReportError::UnsafeEntryName);
        };
        let child_rel = rel.join(&name);
        if ft.is_dir() {
            collect_zip_sources(root, &child_rel, out)?;
        } else if ft.is_file() {
            let entry_name = child_rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            if !safe_zip_name(&entry_name) {
                return Err(BugReportError::UnsafeEntryName);
            }
            let _ = name_str;
            out.push((entry_name, entry.path()));
        }
    }
    Ok(())
}

/// Writes all regular files inside `source_dir` into a ZIP archive at `zip_path`.
///
/// Skips symlinks, chooses [`DEFLATED`] whenever smaller than [`STORED`], and
/// uses deterministic UTC DOS timestamps.
pub fn zip_write(
    source_dir: &Path,
    zip_path: &Path,
    unix_time: u64,
) -> Result<usize, BugReportError> {
    let mut files = Vec::new();
    collect_zip_sources(source_dir, Path::new(""), &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    if files.len() > MAX_ENTRIES {
        return Err(BugReportError::TooManyEntries);
    }

    if let Some(parent) = zip_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| io_err("create_dir_all", e))?;
        }
    }
    let mut out = File::create(zip_path).map_err(|e| io_err("create_zip", e))?;
    let (dtime, ddate) = dos_time(unix_time);

    let mut central: Vec<ZipEntry> = Vec::with_capacity(files.len());
    let mut offset = 0u64;

    for (name, path) in &files {
        let data = fs::read(path).map_err(|e| io_err("read_entry", e))?;
        if data.len() as u64 > MAX_SIZE {
            return Err(BugReportError::TooLarge);
        }
        let sum = crc32(&data);
        let compressed = deflate_fixed_lz77(&data);
        let (method, payload): (u16, &[u8]) = if compressed.len() < data.len() {
            (DEFLATED, &compressed)
        } else {
            (STORED, &data)
        };
        let name_bytes = name.as_bytes();
        let name_len_u16 = u16::try_from(name_bytes.len()).map_err(|_| BugReportError::TooLarge)?;
        let comp_len = u32::try_from(payload.len()).map_err(|_| BugReportError::TooLarge)?;
        let uncomp_len = u32::try_from(data.len()).map_err(|_| BugReportError::TooLarge)?;

        // Local file header (30 bytes + name)
        out.write_all(&LFH_SIG.to_le_bytes())
            .map_err(|e| io_err("write_lfh", e))?;
        out.write_all(&20u16.to_le_bytes())
            .map_err(|e| io_err("write_lfh", e))?;
        out.write_all(&UTF8_FLAG.to_le_bytes())
            .map_err(|e| io_err("write_lfh", e))?;
        out.write_all(&method.to_le_bytes())
            .map_err(|e| io_err("write_lfh", e))?;
        out.write_all(&dtime.to_le_bytes())
            .map_err(|e| io_err("write_lfh", e))?;
        out.write_all(&ddate.to_le_bytes())
            .map_err(|e| io_err("write_lfh", e))?;
        out.write_all(&sum.to_le_bytes())
            .map_err(|e| io_err("write_lfh", e))?;
        out.write_all(&comp_len.to_le_bytes())
            .map_err(|e| io_err("write_lfh", e))?;
        out.write_all(&uncomp_len.to_le_bytes())
            .map_err(|e| io_err("write_lfh", e))?;
        out.write_all(&name_len_u16.to_le_bytes())
            .map_err(|e| io_err("write_lfh", e))?;
        out.write_all(&0u16.to_le_bytes())
            .map_err(|e| io_err("write_lfh", e))?;
        out.write_all(name_bytes)
            .map_err(|e| io_err("write_lfh", e))?;
        out.write_all(payload)
            .map_err(|e| io_err("write_payload", e))?;

        central.push(ZipEntry {
            name: name.clone(),
            method,
            crc32: sum,
            compressed_size: u64::from(comp_len),
            uncompressed_size: u64::from(uncomp_len),
            local_header_offset: offset,
        });
        offset = offset
            .checked_add(30 + name_bytes.len() as u64 + payload.len() as u64)
            .ok_or(BugReportError::TooLarge)?;
        if offset > MAX_SIZE {
            return Err(BugReportError::TooLarge);
        }
    }

    let cd_offset = u32::try_from(offset).map_err(|_| BugReportError::TooLarge)?;
    let mut cd_size = 0u64;
    for entry in &central {
        let name_bytes = entry.name.as_bytes();
        let name_len_u16 = u16::try_from(name_bytes.len()).map_err(|_| BugReportError::TooLarge)?;
        let comp_u32 =
            u32::try_from(entry.compressed_size).map_err(|_| BugReportError::TooLarge)?;
        let uncomp_u32 =
            u32::try_from(entry.uncompressed_size).map_err(|_| BugReportError::TooLarge)?;
        let off_u32 =
            u32::try_from(entry.local_header_offset).map_err(|_| BugReportError::TooLarge)?;
        out.write_all(&CDH_SIG.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?;
        out.write_all(&20u16.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?;
        out.write_all(&20u16.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?;
        out.write_all(&UTF8_FLAG.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?;
        out.write_all(&entry.method.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?;
        out.write_all(&dtime.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?;
        out.write_all(&ddate.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?;
        out.write_all(&entry.crc32.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?;
        out.write_all(&comp_u32.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?;
        out.write_all(&uncomp_u32.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?;
        out.write_all(&name_len_u16.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?;
        out.write_all(&0u16.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?; // extra len
        out.write_all(&0u16.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?; // comment len
        out.write_all(&0u16.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?; // disk start
        out.write_all(&0u16.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?; // internal attrs
        out.write_all(&0u32.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?; // external attrs
        out.write_all(&off_u32.to_le_bytes())
            .map_err(|e| io_err("write_cdh", e))?;
        out.write_all(name_bytes)
            .map_err(|e| io_err("write_cdh", e))?;
        cd_size = cd_size
            .checked_add(46 + name_bytes.len() as u64)
            .ok_or(BugReportError::TooLarge)?;
    }

    if cd_size > MAX_CENTRAL as u64 {
        return Err(BugReportError::TooLarge);
    }
    let cd_size_u32 = u32::try_from(cd_size).map_err(|_| BugReportError::TooLarge)?;
    let count = u16::try_from(central.len()).map_err(|_| BugReportError::TooManyEntries)?;
    out.write_all(&EOCD_SIG.to_le_bytes())
        .map_err(|e| io_err("write_eocd", e))?;
    out.write_all(&0u16.to_le_bytes())
        .map_err(|e| io_err("write_eocd", e))?;
    out.write_all(&0u16.to_le_bytes())
        .map_err(|e| io_err("write_eocd", e))?;
    out.write_all(&count.to_le_bytes())
        .map_err(|e| io_err("write_eocd", e))?;
    out.write_all(&count.to_le_bytes())
        .map_err(|e| io_err("write_eocd", e))?;
    out.write_all(&cd_size_u32.to_le_bytes())
        .map_err(|e| io_err("write_eocd", e))?;
    out.write_all(&cd_offset.to_le_bytes())
        .map_err(|e| io_err("write_eocd", e))?;
    out.write_all(&0u16.to_le_bytes())
        .map_err(|e| io_err("write_eocd", e))?;
    out.flush().map_err(|e| io_err("flush_zip", e))?;

    Ok(central.len())
}

fn read_u16_le(slice: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([slice[off], slice[off + 1]])
}

fn read_u32_le(slice: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([slice[off], slice[off + 1], slice[off + 2], slice[off + 3]])
}

/// Reads and validates the central directory of a ZIP archive at `zip_path`.
pub fn zip_list(zip_path: &Path) -> Result<Vec<ZipEntry>, BugReportError> {
    let mut file = File::open(zip_path).map_err(|e| io_err("open_zip", e))?;
    let file_len = file.metadata().map_err(|e| io_err("stat_zip", e))?.len();
    if file_len < 22 {
        return Err(BugReportError::InvalidArchive("file shorter than EOCD"));
    }

    let search_len = file_len.min(22 + 65_535) as usize;
    file.seek(SeekFrom::Start(file_len - search_len as u64))
        .map_err(|e| io_err("seek_eocd", e))?;
    let mut tail = vec![0u8; search_len];
    file.read_exact(&mut tail)
        .map_err(|e| io_err("read_eocd", e))?;

    let eocd_pos = (0..=(tail.len() - 22))
        .rev()
        .find(|&i| read_u32_le(&tail, i) == EOCD_SIG)
        .ok_or(BugReportError::InvalidArchive("missing EOCD signature"))?;

    let total_entries = read_u16_le(&tail, eocd_pos + 10) as usize;
    let cd_size = u64::from(read_u32_le(&tail, eocd_pos + 12));
    let cd_offset = u64::from(read_u32_le(&tail, eocd_pos + 16));

    if total_entries > MAX_ENTRIES {
        return Err(BugReportError::TooManyEntries);
    }
    if cd_size > MAX_CENTRAL as u64 {
        return Err(BugReportError::TooLarge);
    }
    if cd_offset.saturating_add(cd_size) > file_len {
        return Err(BugReportError::InvalidArchive(
            "central directory out of bounds",
        ));
    }

    file.seek(SeekFrom::Start(cd_offset))
        .map_err(|e| io_err("seek_cd", e))?;
    let mut cd = vec![0u8; cd_size as usize];
    file.read_exact(&mut cd).map_err(|e| io_err("read_cd", e))?;

    let mut entries = Vec::with_capacity(total_entries);
    let mut p = 0usize;
    for _ in 0..total_entries {
        if p + 46 > cd.len() || read_u32_le(&cd, p) != CDH_SIG {
            return Err(BugReportError::InvalidArchive(
                "malformed central directory entry",
            ));
        }
        let method = read_u16_le(&cd, p + 10);
        let crc = read_u32_le(&cd, p + 16);
        let comp_size = u64::from(read_u32_le(&cd, p + 20));
        let uncomp_size = u64::from(read_u32_le(&cd, p + 24));
        let name_len = read_u16_le(&cd, p + 28) as usize;
        let extra_len = read_u16_le(&cd, p + 30) as usize;
        let comment_len = read_u16_le(&cd, p + 32) as usize;
        let local_off = u64::from(read_u32_le(&cd, p + 42));
        if p + 46 + name_len + extra_len + comment_len > cd.len() {
            return Err(BugReportError::InvalidArchive(
                "truncated central directory entry",
            ));
        }
        let name = std::str::from_utf8(&cd[p + 46..p + 46 + name_len])
            .map_err(|_| BugReportError::UnsafeEntryName)?
            .to_string();
        if !safe_zip_name(&name) {
            return Err(BugReportError::UnsafeEntryName);
        }
        entries.push(ZipEntry {
            name,
            method,
            crc32: crc,
            compressed_size: comp_size,
            uncompressed_size: uncomp_size,
            local_header_offset: local_off,
        });
        p += 46 + name_len + extra_len + comment_len;
    }
    Ok(entries)
}

/// Extracts and CRC-verifies a single entry's uncompressed bytes from `zip_path`.
pub fn zip_data(zip_path: &Path, entry: &ZipEntry) -> Result<Vec<u8>, BugReportError> {
    let mut file = File::open(zip_path).map_err(|e| io_err("open_zip", e))?;
    file.seek(SeekFrom::Start(entry.local_header_offset))
        .map_err(|e| io_err("seek_lfh", e))?;
    let mut lfh = [0u8; 30];
    file.read_exact(&mut lfh)
        .map_err(|e| io_err("read_lfh", e))?;
    if read_u32_le(&lfh, 0) != LFH_SIG {
        return Err(BugReportError::InvalidArchive("invalid local file header"));
    }
    let name_len = u64::from(read_u16_le(&lfh, 26));
    let extra_len = u64::from(read_u16_le(&lfh, 28));
    file.seek(SeekFrom::Current((name_len + extra_len) as i64))
        .map_err(|e| io_err("skip_lfh_var", e))?;

    let comp_len = usize::try_from(entry.compressed_size).map_err(|_| BugReportError::TooLarge)?;
    let uncomp_len =
        usize::try_from(entry.uncompressed_size).map_err(|_| BugReportError::TooLarge)?;
    let mut raw = vec![0u8; comp_len];
    file.read_exact(&mut raw)
        .map_err(|e| io_err("read_entry_data", e))?;
    let data = match entry.method {
        STORED => raw,
        DEFLATED => inflate_stored_or_fixed(&raw, uncomp_len)?,
        _ => {
            return Err(BugReportError::InvalidArchive(
                "unsupported compression method",
            ))
        }
    };
    if crc32(&data) != entry.crc32 || data.len() as u64 != entry.uncompressed_size {
        return Err(BugReportError::CrcMismatch);
    }
    Ok(data)
}

/// Packs `folder` into `<folder>.zip` via `<folder>.zip.tmp`, reads back and
/// CRC-verifies every entry before renaming, and removes `folder` only on success.
///
/// On any failure, removes `<folder>.zip.tmp` and preserves `folder` untouched.
pub fn pack_report(folder: &Path, unix_time: u64) -> Result<PathBuf, BugReportError> {
    let zip_path = PathBuf::from(format!("{}.zip", folder.to_string_lossy()));
    let tmp_path = PathBuf::from(format!("{}.zip.tmp", folder.to_string_lossy()));
    let _ = fs::remove_file(&tmp_path);

    let result = (|| -> Result<PathBuf, BugReportError> {
        let written_count = zip_write(folder, &tmp_path, unix_time)?;
        let entries = zip_list(&tmp_path)?;
        if entries.len() != written_count {
            return Err(BugReportError::InvalidArchive(
                "entry count mismatch on verify",
            ));
        }
        for entry in &entries {
            let _ = zip_data(&tmp_path, entry)?;
        }
        fs::rename(&tmp_path, &zip_path).map_err(|e| io_err("rename_zip", e))?;
        let _ = fs::remove_dir_all(folder);
        Ok(zip_path)
    })();

    if result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }
    result
}

/// Replacement rules used by [`redact_report_text`] for `M10` hygiene.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RedactRules {
    /// Home directory prefix to replace with `~`.
    pub home: Option<String>,
    /// Optional username token to replace with `<user>`.
    pub username: Option<String>,
    /// Additional literal secret/path tokens to redact.
    pub extras: Vec<String>,
}

/// Redacts host home paths, usernames, and configured tokens from report text.
pub fn redact_report_text(text: &str, rules: &RedactRules) -> String {
    let mut out = text.to_string();
    if let Some(home) = rules.home.as_deref() {
        let trimmed = home.trim_end_matches(['/', '\\']);
        if !trimmed.is_empty() && trimmed != "/" {
            out = out.replace(trimmed, "~");
            if trimmed.contains('\\') {
                out = out.replace(&trimmed.replace('\\', "/"), "~");
            } else if trimmed.contains('/') {
                out = out.replace(&trimmed.replace('/', "\\"), "~");
            }
        }
    }
    if let Some(user) = rules.username.as_deref() {
        if !user.is_empty() {
            out = out.replace(user, "<user>");
        }
    }
    for extra in &rules.extras {
        if !extra.is_empty() {
            out = out.replace(extra, "<redacted>");
        }
    }
    out
}

/// Caller-supplied metadata included in a generated bug report bundle.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReportDetails {
    /// Short application identifier.
    pub app_name: String,
    /// Build version string.
    pub version: String,
    /// Target OS label.
    pub os_name: String,
    /// Optional summary of the problem or crash line.
    pub summary: Option<String>,
    /// Optional hardware/system lines.
    pub system_lines: Vec<String>,
    /// Extra text files to include as `(relative_name, content)`.
    pub extra_files: Vec<(String, String)>,
    /// Paths to run logs whose tails (up to [`REPORT_LOG_BYTES`]) are included.
    pub log_paths: Vec<PathBuf>,
    /// Redaction rules applied to all text included in the report.
    pub redact: RedactRules,
}

/// Reads up to the last `limit` bytes of `path` as lossy UTF-8.
fn read_tail_string(path: &Path, limit: u64) -> Result<String, BugReportError> {
    let mut file = File::open(path).map_err(|e| io_err("open_log", e))?;
    let len = file.metadata().map_err(|e| io_err("stat_log", e))?.len();
    let start = len.saturating_sub(limit);
    if start > 0 {
        file.seek(SeekFrom::Start(start))
            .map_err(|e| io_err("seek_log", e))?;
    }
    let mut buf = Vec::new();
    file.take(limit)
        .read_to_end(&mut buf)
        .map_err(|e| io_err("read_log", e))?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Writes a redacted bug-report folder inside `dest_dir` and returns its path.
pub fn create_report(dest_dir: &Path, details: &ReportDetails) -> Result<PathBuf, BugReportError> {
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let (y, m, d, hh, mm, ss) = civil_utc(unix);
    let folder_name = format!("bug-report-{y:04}{m:02}{d:02}-{hh:02}{mm:02}{ss:02}");
    let folder = dest_dir.join(folder_name);
    fs::create_dir_all(&folder).map_err(|e| io_err("create_report_dir", e))?;

    let mut summary = String::new();
    summary.push_str(&format!("app: {}\n", details.app_name));
    summary.push_str(&format!("version: {}\n", details.version));
    summary.push_str(&format!("os: {}\n", details.os_name));
    if let Some(note) = &details.summary {
        summary.push_str(&format!(
            "summary: {}\n",
            redact_report_text(note, &details.redact)
        ));
    }
    if !details.system_lines.is_empty() {
        summary.push_str("\n[system]\n");
        for line in &details.system_lines {
            summary.push_str(&redact_report_text(line, &details.redact));
            summary.push('\n');
        }
    }
    fs::write(folder.join("summary.txt"), summary.as_bytes())
        .map_err(|e| io_err("write_summary", e))?;

    for (rel, content) in &details.extra_files {
        if !safe_zip_name(rel) {
            return Err(BugReportError::UnsafeEntryName);
        }
        let target = folder.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| io_err("create_extra_dir", e))?;
        }
        let redacted = redact_report_text(content, &details.redact);
        fs::write(target, redacted.as_bytes()).map_err(|e| io_err("write_extra", e))?;
    }

    for (idx, log_path) in details.log_paths.iter().enumerate() {
        if !log_path.is_file() {
            continue;
        }
        let tail = read_tail_string(log_path, REPORT_LOG_BYTES as u64)?;
        let redacted = redact_report_text(&tail, &details.redact);
        let name = log_path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| safe_zip_name(n))
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("log-{idx}.txt"));
        fs::write(folder.join(name), redacted.as_bytes())
            .map_err(|e| io_err("write_log_copy", e))?;
    }

    Ok(folder)
}

/// Creates a redacted bug-report folder and packs it into a verified `.zip`.
pub fn create_report_zip(
    dest_dir: &Path,
    details: &ReportDetails,
    unix_time: u64,
) -> Result<PathBuf, BugReportError> {
    let folder = create_report(dest_dir, details)?;
    pack_report(&folder, unix_time)
}

/// Parses `XDG_DESKTOP_DIR` from XDG `user-dirs.dirs` contents.
pub fn xdg_desktop_dir(user_dirs_contents: &str, home: &Path) -> Option<PathBuf> {
    for raw in user_dirs_contents.lines() {
        let line = raw.trim();
        let Some(rest) = line.strip_prefix("XDG_DESKTOP_DIR=") else {
            continue;
        };
        let unquoted = rest.trim_matches('"').trim();
        if unquoted.is_empty() {
            return None;
        }
        if let Some(suffix) = unquoted.strip_prefix("$HOME/") {
            return Some(home.join(suffix));
        }
        if unquoted == "$HOME" {
            return Some(home.to_path_buf());
        }
        return Some(PathBuf::from(unquoted));
    }
    None
}

/// Candidate Linux desktop directories derived from `env` lookups.
pub fn linux_desktop_candidates<F: Fn(&str) -> Option<String>>(lookup: F) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Some(home_str) = lookup("HOME").filter(|s| !s.is_empty()) else {
        return out;
    };
    let home = PathBuf::from(&home_str);
    let config_root = lookup("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config"));
    if let Ok(text) = fs::read_to_string(config_root.join(USER_DIRS)) {
        if let Some(desk) = xdg_desktop_dir(&text, &home) {
            out.push(desk);
        }
    }
    let default_desk = home.join("Desktop");
    if !out.contains(&default_desk) {
        out.push(default_desk);
    }
    out
}

/// Candidate Windows desktop directories derived from `env` lookups.
pub fn windows_desktop_candidates<F: Fn(&str) -> Option<String>>(lookup: F) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(profile) = lookup("USERPROFILE").filter(|s| !s.is_empty()) {
        let p = PathBuf::from(profile);
        out.push(p.join("OneDrive").join("Desktop"));
        out.push(p.join("Desktop"));
    }
    out
}

/// Candidate macOS desktop directories derived from `env` lookups.
pub fn macos_desktop_candidates<F: Fn(&str) -> Option<String>>(lookup: F) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(home) = lookup("HOME").filter(|s| !s.is_empty()) {
        out.push(PathBuf::from(home).join("Desktop"));
    }
    out
}

/// Formats macOS system metadata lines from a map of [`SYSCTL_NAMES`] readings.
pub fn macos_system_lines(values: &BTreeMap<String, String>) -> Vec<String> {
    let mut lines = Vec::new();
    for &key in SYSCTL_NAMES {
        if let Some(val) = values.get(key) {
            lines.push(format!("{key}: {}", val.trim()));
        }
    }
    lines
}

/// Chooses the best report destination directory for the given 1.0 [`TargetOs`].
pub fn report_destination<F: Fn(&str) -> Option<String>>(
    os: TargetOs,
    fallback_dir: &Path,
    lookup: F,
) -> PathBuf {
    let candidates = match os {
        TargetOs::Linux => linux_desktop_candidates(lookup),
        TargetOs::Windows => windows_desktop_candidates(lookup),
        TargetOs::Mac => macos_desktop_candidates(lookup),
        TargetOs::Android => Vec::new(),
    };
    candidates
        .into_iter()
        .find(|p| p.is_dir())
        .unwrap_or_else(|| fallback_dir.to_path_buf())
}

/// Returns `true` if `log_path` exists and its tail contains any marker in [`CRASH_MARKERS`].
pub fn session_failed(log_path: &Path) -> bool {
    let Ok(tail) = read_tail_string(log_path, RUN_LOG_TAIL) else {
        return false;
    };
    CRASH_MARKERS.iter().any(|m| tail.contains(m))
}

/// Returns `true` if `previous_log` exists and its tail indicates a crash.
pub fn previous_session_failed(previous_log: Option<&Path>) -> bool {
    previous_log.is_some_and(session_failed)
}

/// Returns `true` if CLI flags or environment variables request a bug report.
pub fn report_requested(args: &[String], env_value: Option<&str>) -> bool {
    if args.iter().any(|a| a == "--bug-report" || a == "--report") {
        return true;
    }
    matches!(
        env_value.map(|s| s.trim().to_ascii_lowercase()).as_deref(),
        Some("1" | "true" | "yes" | "on")
    )
}
