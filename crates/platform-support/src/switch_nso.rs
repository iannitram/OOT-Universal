// SPDX-License-Identifier: MIT
// Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
// Copyright (c) 2026 ACNHRecomp contributors
// Adapted from iannitram/universal-libs v0.5.0 @ 4ee2657d7fec9f88ab388bb25038e9a4c47a4044
// (crates/switch/src/{nso.rs,nso2bin.rs,error.rs}).
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Pure-Rust Nintendo Switch `NSO0` header parser, build-ID extractor, and flat-image builder.

use std::fmt;
use std::fs;
use std::io;
use std::path::Path;

/// 4-byte magic header of a Switch `NSO0` executable (`b"NSO0"`).
pub const NSO_MAGIC: [u8; 4] = *b"NSO0";

/// Minimum byte length of an `NSO0` header (`0x100`).
pub const NSO_HEADER_SIZE: usize = 0x100;

/// Byte length of the full `module_id` / build ID stored in the `NSO0` header.
pub const NSO_BUILD_ID_LEN: usize = 32;

/// Short 20-byte build ID prefix length used in toolchains and crash reports.
pub const NSO_SHORT_BUILD_ID_LEN: usize = 20;

/// Errors returned while parsing an `NSO0` file or building a flat image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchNsoError {
    /// Input buffer is shorter than [`NSO_HEADER_SIZE`].
    TruncatedHeader,
    /// Input buffer does not start with [`NSO_MAGIC`].
    BadMagic,
    /// Segment offset/size overflows or lies outside the NSO buffer.
    SegmentOutOfBounds(&'static str),
    /// Compressed segment requires a caller-supplied decompressor closure.
    CompressionUnsupported(&'static str),
    /// Caller-supplied decompressor failed.
    DecompressFailed(String),
    /// Decompressed segment length does not match the header's `decompressed_size`.
    SizeMismatch {
        /// Segment name (`text`, `rodata`, or `data`).
        segment: &'static str,
        /// Expected byte length from header.
        expected: usize,
        /// Actual byte length produced.
        actual: usize,
    },
    /// Optional SHA-256 digest verification failed.
    DigestMismatch {
        /// Expected lowercase hex digest.
        expected: String,
        /// Computed lowercase hex digest.
        actual: String,
    },
    /// Atomic filesystem write failed.
    Io(String),
}

impl fmt::Display for SwitchNsoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedHeader => f.write_str("NSO header is shorter than 0x100 bytes"),
            Self::BadMagic => f.write_str("input does not start with NSO0 magic"),
            Self::SegmentOutOfBounds(seg) => write!(f, "NSO segment `{seg}` is out of bounds"),
            Self::CompressionUnsupported(seg) => {
                write!(
                    f,
                    "NSO segment `{seg}` is compressed and no decompressor was supplied"
                )
            }
            Self::DecompressFailed(msg) => write!(f, "NSO decompression failed: {msg}"),
            Self::SizeMismatch {
                segment,
                expected,
                actual,
            } => write!(
                f,
                "NSO segment `{segment}` size mismatch: expected {expected} bytes, got {actual}"
            ),
            Self::DigestMismatch { expected, actual } => {
                write!(
                    f,
                    "NSO flat-image SHA-256 mismatch: expected {expected}, got {actual}"
                )
            }
            Self::Io(msg) => write!(f, "NSO I/O error: {msg}"),
        }
    }
}

impl std::error::Error for SwitchNsoError {}

/// Parsed 32-byte `NSO0` module build identifier with 20-byte and 8-hex prefix helpers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuildId {
    /// Raw 32-byte module ID from offset `0x40..0x60` in the `NSO0` header.
    pub raw: [u8; NSO_BUILD_ID_LEN],
}

impl BuildId {
    /// Returns the first 20 bytes (`NSO_SHORT_BUILD_ID_LEN`).
    pub const fn short_bytes(&self) -> [u8; NSO_SHORT_BUILD_ID_LEN] {
        let mut out = [0u8; NSO_SHORT_BUILD_ID_LEN];
        let mut i = 0;
        while i < NSO_SHORT_BUILD_ID_LEN {
            out[i] = self.raw[i];
            i += 1;
        }
        out
    }

    /// Returns the lowercase 8-character hex prefix (e.g. `"e0f3ccfa"`).
    pub fn prefix_hex8(&self) -> String {
        format!(
            "{:02x}{:02x}{:02x}{:02x}",
            self.raw[0], self.raw[1], self.raw[2], self.raw[3]
        )
    }

    /// Returns `true` when the build ID starts with `prefix` (case-insensitive hex).
    pub fn matches_hex_prefix(&self, prefix: &str) -> bool {
        let full = self
            .raw
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        full.starts_with(&prefix.to_ascii_lowercase())
    }
}

/// Segment descriptor extracted from an `NSO0` header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NsoSegmentHeader {
    /// Offset of the segment payload inside the NSO file.
    pub file_offset: u32,
    /// Relative memory offset in the flat image.
    pub memory_offset: u32,
    /// Uncompressed segment size in bytes.
    pub decompressed_size: u32,
    /// Stored byte size in the NSO file.
    pub compressed_size: u32,
    /// Whether this segment is LZ4-compressed per the header flags word.
    pub is_compressed: bool,
}

/// Parsed `NSO0` header metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NsoHeader {
    /// Raw flags word at offset `0x0C`.
    pub flags: u32,
    /// Executable `.text` segment descriptor.
    pub text: NsoSegmentHeader,
    /// Read-only `.rodata` segment descriptor.
    pub rodata: NsoSegmentHeader,
    /// Writable `.data` segment descriptor.
    pub data: NsoSegmentHeader,
    /// Zero-initialized `.bss` size in bytes.
    pub bss_size: u32,
    /// 32-byte module build identifier.
    pub build_id: BuildId,
}

/// Parses an `NSO0` header from raw bytes.
pub fn parse_nso_header(bytes: &[u8]) -> Result<NsoHeader, SwitchNsoError> {
    if bytes.len() < NSO_HEADER_SIZE {
        return Err(SwitchNsoError::TruncatedHeader);
    }
    if bytes[0..4] != NSO_MAGIC {
        return Err(SwitchNsoError::BadMagic);
    }
    let u32_at = |off: usize| -> u32 {
        u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    };
    let flags = u32_at(0x0C);
    let text = NsoSegmentHeader {
        file_offset: u32_at(0x10),
        memory_offset: u32_at(0x14),
        decompressed_size: u32_at(0x18),
        compressed_size: u32_at(0x60),
        is_compressed: (flags & 0x01) != 0,
    };
    let rodata = NsoSegmentHeader {
        file_offset: u32_at(0x20),
        memory_offset: u32_at(0x24),
        decompressed_size: u32_at(0x28),
        compressed_size: u32_at(0x64),
        is_compressed: (flags & 0x02) != 0,
    };
    let data = NsoSegmentHeader {
        file_offset: u32_at(0x30),
        memory_offset: u32_at(0x34),
        decompressed_size: u32_at(0x38),
        compressed_size: u32_at(0x68),
        is_compressed: (flags & 0x04) != 0,
    };
    let bss_size = u32_at(0x3C);
    let mut raw = [0u8; NSO_BUILD_ID_LEN];
    raw.copy_from_slice(&bytes[0x40..0x60]);

    Ok(NsoHeader {
        flags,
        text,
        rodata,
        data,
        bss_size,
        build_id: BuildId { raw },
    })
}

/// Output summary produced by [`nso_to_flat_image`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlatImageResult {
    /// Parsed `NSO0` header.
    pub header: NsoHeader,
    /// Flat memory-laid-out image bytes (`text`, `rodata`, `data`, zero-filled `bss`).
    pub image: Vec<u8>,
    /// Lowercase hex SHA-256 digest of `image`.
    pub sha256_hex: String,
}

/// Expands an `NSO0` module into a flat memory image with zero new crate dependencies.
///
/// Uncompressed segments are copied directly. For compressed segments, callers supply
/// a `decompress` closure taking `(compressed_bytes, decompressed_size)`.
pub fn nso_to_flat_image<F>(
    nso_bytes: &[u8],
    expected_sha256_hex: Option<&str>,
    decompress: Option<F>,
) -> Result<FlatImageResult, SwitchNsoError>
where
    F: Fn(&[u8], usize) -> Result<Vec<u8>, SwitchNsoError>,
{
    let header = parse_nso_header(nso_bytes)?;
    let segments = [
        ("text", header.text),
        ("rodata", header.rodata),
        ("data", header.data),
    ];

    /// Maximum allowed flat image allocation (256 MiB).
    const MAX_FLAT_IMAGE_BYTES: usize = 256 * 1024 * 1024;
    let mut ranges: Vec<(&'static str, usize, usize)> = Vec::with_capacity(segments.len());
    let mut total_size = 0usize;
    for (name, seg) in segments {
        let start = seg.memory_offset as usize;
        let len = seg.decompressed_size as usize;
        let end = start
            .checked_add(len)
            .ok_or(SwitchNsoError::SegmentOutOfBounds(name))?;
        if len > 0 {
            for &(_prev_name, prev_start, prev_end) in &ranges {
                if start < prev_end && prev_start < end {
                    return Err(SwitchNsoError::SegmentOutOfBounds(name));
                }
            }
            ranges.push((name, start, end));
        }
        total_size = total_size.max(end);
    }
    total_size = total_size
        .checked_add(header.bss_size as usize)
        .ok_or(SwitchNsoError::SegmentOutOfBounds("bss"))?;
    if total_size > MAX_FLAT_IMAGE_BYTES {
        return Err(SwitchNsoError::SegmentOutOfBounds(
            "flat image exceeds 256 MiB",
        ));
    }

    let mut image = vec![0u8; total_size];
    for (name, seg) in segments {
        let start = seg.file_offset as usize;
        let stored_len = if seg.is_compressed {
            seg.compressed_size as usize
        } else {
            seg.decompressed_size as usize
        };
        let end = start
            .checked_add(stored_len)
            .ok_or(SwitchNsoError::SegmentOutOfBounds(name))?;
        if end > nso_bytes.len() {
            return Err(SwitchNsoError::SegmentOutOfBounds(name));
        }
        let raw_slice = &nso_bytes[start..end];
        let payload = if seg.is_compressed {
            let f = decompress
                .as_ref()
                .ok_or(SwitchNsoError::CompressionUnsupported(name))?;
            let decoded = f(raw_slice, seg.decompressed_size as usize)?;
            if decoded.len() != seg.decompressed_size as usize {
                return Err(SwitchNsoError::SizeMismatch {
                    segment: name,
                    expected: seg.decompressed_size as usize,
                    actual: decoded.len(),
                });
            }
            decoded
        } else {
            raw_slice.to_vec()
        };
        let dst_start = seg.memory_offset as usize;
        let dst_end = dst_start + payload.len();
        image[dst_start..dst_end].copy_from_slice(&payload);
    }

    let sha256_hex = sha256_hex(&image);
    if let Some(expected) = expected_sha256_hex {
        let expected_lower = expected.to_ascii_lowercase();
        if sha256_hex != expected_lower {
            return Err(SwitchNsoError::DigestMismatch {
                expected: expected_lower,
                actual: sha256_hex,
            });
        }
    }

    Ok(FlatImageResult {
        header,
        image,
        sha256_hex,
    })
}

/// Atomically writes `bytes` to `destination` using a sibling temp file and rename.
pub fn write_flat_image_atomic(destination: &Path, bytes: &[u8]) -> Result<(), SwitchNsoError> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    let parent = destination
        .parent()
        .ok_or_else(|| SwitchNsoError::Io("destination has no parent directory".to_owned()))?;
    let file_name = destination
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| SwitchNsoError::Io("destination has invalid file name".to_owned()))?;
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(".{file_name}.tmp-{}-{seq}", std::process::id()));
    let write_res: io::Result<()> = (|| {
        fs::write(&temp, bytes)?;
        fs::rename(&temp, destination)?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&temp);
        return Err(SwitchNsoError::Io(crate::app_dirs::redact_host_paths(
            &err.to_string(),
        )));
    }
    Ok(())
}

/// Computes a lowercase hexadecimal SHA-256 digest by delegating to [`crate::fsutil::sha256_hex`].
#[must_use]
pub fn sha256_hex(data: &[u8]) -> String {
    crate::fsutil::sha256_hex(data)
}

/// Computes a raw 32-byte SHA-256 digest by delegating to [`crate::fsutil::sha256`].
#[must_use]
pub fn sha256_digest(data: &[u8]) -> [u8; 32] {
    crate::fsutil::sha256(data)
}
