// SPDX-License-Identifier: MIT
// Copyright (c) 2026 seedds
// Copyright (c) 2026 Swap2-Native / BananaNative contributors
// Adapted from BananaNative's CopyPlan.java and PickedPath.java at
// bf88eb129dc87d83700d59c93a8dd2c598ce8b91.
// See licenses/banananative-MIT.txt for the retained copyright and permission notice.

//! Pure Storage Access Framework (SAF) copy-import planning and byte-count verification.
//!
//! Android `DocumentsProvider` streams picked by the user do not expose direct
//! POSIX paths and can terminate early without raising an OS read error (for
//! example when a cloud or MTP provider drops a connection). This module adapts
//! the peer's pure copy-planning rules without Android JNI/framework bindings:
//! - enforces an overflow-safe 2 GiB free-space reserve above the expected copy size;
//! - validates and trims provider display names without repairing unsafe names;
//! - derives deterministic sibling `.part` staging and final
//!   `picked/<16-hex-digest>/<sanitized_name>` relative paths from caller-supplied
//!   SHA-256 or 64-bit digest bytes; and
//! - detects silent truncation (`short_by`) or unexpected extra bytes on completion.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fmt;
use std::path::PathBuf;

/// Minimum free storage (2 GiB) kept unallocated after a SAF copy for build work and saves.
pub const SAF_FREE_SPACE_RESERVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Maximum UTF-8 byte length of a sanitized SAF display filename so `<name>.part` fits `NAME_MAX`.
pub const MAX_SAF_DISPLAY_NAME_BYTES: usize = 200;

/// Exact character count (16 lowercase ASCII hex digits = 64-bit prefix) of a SAF URI folder key.
pub const SAF_DIGEST_HEX_LEN: usize = 16;

/// Fixed top-level relative directory under app-private storage holding SAF stand-in/copied items.
pub const SAF_PICKED_DIR: &str = "picked";

/// Lowercase hexadecimal lookup table used to format 8-byte digest prefixes without allocation.
const LOWER_HEX: [u8; 16] = *b"0123456789abcdef";

/// Stack-allocated 16-character lowercase hexadecimal key identifying one picked SAF document URI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SafUriKey {
    /// Sixteen lowercase ASCII hex bytes (`b'0'..=b'9'`, `b'a'..=b'f'`).
    hex: [u8; SAF_DIGEST_HEX_LEN],
}

impl SafUriKey {
    /// Formats the first 8 bytes (64 bits) of a caller-computed 32-byte SHA-256 digest.
    pub const fn from_sha256(digest: &[u8; 32]) -> Self {
        Self::from_prefix_bytes([
            digest[0], digest[1], digest[2], digest[3], digest[4], digest[5], digest[6], digest[7],
        ])
    }

    /// Formats an 8-byte (64-bit) digest prefix into 16 lowercase hexadecimal characters.
    pub const fn from_prefix_bytes(prefix: [u8; 8]) -> Self {
        let mut hex = [0u8; SAF_DIGEST_HEX_LEN];
        let mut i = 0;
        while i < 8 {
            let byte = prefix[i];
            hex[i * 2] = LOWER_HEX[(byte >> 4) as usize];
            hex[i * 2 + 1] = LOWER_HEX[(byte & 0x0F) as usize];
            i += 1;
        }
        Self { hex }
    }

    /// Formats a big-endian `u64` digest prefix into 16 lowercase hexadecimal characters.
    pub const fn from_u64_be(prefix: u64) -> Self {
        Self::from_prefix_bytes(prefix.to_be_bytes())
    }

    /// Parses and validates an existing 16-character lowercase hexadecimal digest string.
    pub fn parse_hex(raw_hex: &str) -> Result<Self, SafCopyError> {
        let bytes = raw_hex.as_bytes();
        if bytes.len() != SAF_DIGEST_HEX_LEN {
            return Err(SafCopyError::InvalidDigestHex);
        }
        let mut hex = [0u8; SAF_DIGEST_HEX_LEN];
        for (slot, &byte) in hex.iter_mut().zip(bytes.iter()) {
            if !matches!(byte, b'0'..=b'9' | b'a'..=b'f') {
                return Err(SafCopyError::InvalidDigestHex);
            }
            *slot = byte;
        }
        Ok(Self { hex })
    }

    /// Returns the 16-byte lowercase ASCII hexadecimal slice.
    pub const fn as_bytes(&self) -> &[u8; SAF_DIGEST_HEX_LEN] {
        &self.hex
    }

    /// Returns the 16-character lowercase hexadecimal `&str` view without allocation.
    pub fn as_str(&self) -> &str {
        // Every constructed `SafUriKey` contains only ASCII `[0-9a-f]`.
        std::str::from_utf8(&self.hex).unwrap_or("0000000000000000")
    }
}

impl fmt::Display for SafUriKey {
    /// Writes the 16-character lowercase hexadecimal URI digest key.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Validation, space-budget, or byte-count error during SAF copy-import planning and verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafCopyError {
    /// Caller-supplied hex key was not exactly 16 lowercase hexadecimal digits.
    InvalidDigestHex,
    /// Provider display filename was empty or consisted solely of spaces.
    EmptyDisplayName,
    /// Provider display filename was `"."` or `".."`.
    DotSegmentName,
    /// Provider display filename contained `'/'` or `'\\'`.
    PathSeparatorInName,
    /// Provider display filename contained an embedded NUL (`'\0'`) byte.
    NulByteInName,
    /// Provider display filename contained an ASCII control byte (`0x01..=0x1F` or `0x7F`).
    ControlCharacterInName,
    /// Trimmed display filename exceeded [`MAX_SAF_DISPLAY_NAME_BYTES`].
    DisplayNameTooLong {
        /// Observed byte length of the trimmed display filename.
        len_bytes: usize,
        /// Maximum permitted byte length.
        max_bytes: usize,
    },
    /// `expected_bytes + SAF_FREE_SPACE_RESERVE_BYTES` overflowed `u64`.
    SizeOverflow,
    /// Volume free space cannot hold both `expected_bytes` and [`SAF_FREE_SPACE_RESERVE_BYTES`].
    InsufficientFreeSpace {
        /// Expected size of the incoming copy in bytes.
        expected_bytes: u64,
        /// Mandatory free-space reserve in bytes (2 GiB).
        reserve_bytes: u64,
        /// Total required free space (`expected_bytes + reserve_bytes`).
        required_bytes: u64,
        /// Caller-observed usable free bytes on the target app-private filesystem.
        usable_free_bytes: u64,
    },
    /// Completed copy wrote fewer bytes than the provider promised (silent stream truncation).
    ShortCopy {
        /// Provider-reported expected size in bytes.
        expected_bytes: u64,
        /// Actual byte count written to the staging `.part` file.
        written_bytes: u64,
        /// Missing byte count (`expected_bytes - written_bytes`).
        short_by: u64,
    },
    /// Completed copy wrote more bytes than the provider reported at planning time.
    OversizeCopy {
        /// Provider-reported expected size in bytes.
        expected_bytes: u64,
        /// Actual byte count written to the staging `.part` file.
        written_bytes: u64,
        /// Surplus byte count (`written_bytes - expected_bytes`).
        extra_bytes: u64,
    },
}

impl fmt::Display for SafCopyError {
    /// Formats a path-safe diagnostic describing the SAF copy planning or verification failure.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDigestHex => {
                f.write_str("SAF URI key must be 16 lowercase hexadecimal characters")
            }
            Self::EmptyDisplayName => f.write_str("SAF display filename is empty"),
            Self::DotSegmentName => f.write_str("SAF display filename cannot be '.' or '..'"),
            Self::PathSeparatorInName => {
                f.write_str("SAF display filename cannot contain path separators")
            }
            Self::NulByteInName => f.write_str("SAF display filename contains a NUL byte"),
            Self::ControlCharacterInName => {
                f.write_str("SAF display filename contains a control character")
            }
            Self::DisplayNameTooLong {
                len_bytes,
                max_bytes,
            } => write!(
                f,
                "SAF display filename length ({len_bytes} bytes) exceeds {max_bytes}-byte limit"
            ),
            Self::SizeOverflow => {
                f.write_str("expected SAF copy size plus 2 GiB reserve overflowed u64")
            }
            Self::InsufficientFreeSpace {
                expected_bytes,
                reserve_bytes,
                required_bytes,
                usable_free_bytes,
            } => write!(
                f,
                "insufficient free space: need {required_bytes} bytes ({expected_bytes} copy + {reserve_bytes} reserve), {usable_free_bytes} bytes usable"
            ),
            Self::ShortCopy {
                expected_bytes,
                written_bytes,
                short_by,
            } => write!(
                f,
                "SAF copy truncated by {short_by} bytes (wrote {written_bytes} of {expected_bytes} expected bytes)"
            ),
            Self::OversizeCopy {
                expected_bytes,
                written_bytes,
                extra_bytes,
            } => write!(
                f,
                "SAF copy exceeded expected size by {extra_bytes} bytes (wrote {written_bytes} of {expected_bytes} expected bytes)"
            ),
        }
    }
}

impl std::error::Error for SafCopyError {}

/// Validated, deterministic SAF staging and publication plan relative to app-private storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafCopyPlan {
    /// Sixteen-character lowercase hex digest prefix identifying the source document URI.
    pub uri_key: SafUriKey,
    /// Validated single-component filename stripped of surrounding ASCII spaces.
    pub sanitized_name: String,
    /// Relative sibling staging path `picked/<uri_key>/<sanitized_name>.part` for atomic rename.
    pub staging_rel_path: PathBuf,
    /// Relative final destination path `picked/<uri_key>/<sanitized_name>`.
    pub final_rel_path: PathBuf,
    /// Expected byte size checked against the 2 GiB reserve before copying.
    pub expected_bytes: u64,
    /// Remaining usable bytes beyond `expected_bytes + SAF_FREE_SPACE_RESERVE_BYTES`.
    pub headroom_after_reserve_bytes: u64,
}

impl SafCopyPlan {
    /// Verifies that the completed `.part` copy matches [`Self::expected_bytes`] before rename.
    pub fn verify_written_bytes(&self, written_bytes: u64) -> Result<u64, SafCopyError> {
        verify_copied_bytes(Some(self.expected_bytes), written_bytes)
    }
}

/// Validates and trims outer ASCII spaces from a provider-supplied display filename.
///
/// Unsafe names (`"."`, `".."`, names with `'/'` or `'\\'`, NUL bytes, control
/// bytes, empty names, or names exceeding [`MAX_SAF_DISPLAY_NAME_BYTES`]) are
/// rejected rather than silently rewritten.
pub fn sanitize_display_name(raw_name: &str) -> Result<&str, SafCopyError> {
    if raw_name.as_bytes().contains(&0) {
        return Err(SafCopyError::NulByteInName);
    }
    if raw_name.bytes().any(|byte| byte < 0x20 || byte == 0x7F) {
        return Err(SafCopyError::ControlCharacterInName);
    }
    let trimmed = raw_name.trim_matches(' ');
    if trimmed.is_empty() {
        return Err(SafCopyError::EmptyDisplayName);
    }
    if trimmed == "." || trimmed == ".." {
        return Err(SafCopyError::DotSegmentName);
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        return Err(SafCopyError::PathSeparatorInName);
    }
    if trimmed.len() > MAX_SAF_DISPLAY_NAME_BYTES {
        return Err(SafCopyError::DisplayNameTooLong {
            len_bytes: trimmed.len(),
            max_bytes: MAX_SAF_DISPLAY_NAME_BYTES,
        });
    }
    Ok(trimmed)
}

/// Checks whether `usable_free_bytes` covers `expected_bytes` plus [`SAF_FREE_SPACE_RESERVE_BYTES`].
///
/// Uses checked `u64` addition so extreme provider-reported sizes never wrap around.
/// Returns the remaining headroom above the 2 GiB reserve when sufficient.
pub fn check_saf_free_space(
    expected_bytes: u64,
    usable_free_bytes: u64,
) -> Result<u64, SafCopyError> {
    let required_bytes = expected_bytes
        .checked_add(SAF_FREE_SPACE_RESERVE_BYTES)
        .ok_or(SafCopyError::SizeOverflow)?;
    if usable_free_bytes < required_bytes {
        return Err(SafCopyError::InsufficientFreeSpace {
            expected_bytes,
            reserve_bytes: SAF_FREE_SPACE_RESERVE_BYTES,
            required_bytes,
            usable_free_bytes,
        });
    }
    Ok(usable_free_bytes - required_bytes)
}

/// Builds a deterministic SAF copy plan after checking filename safety and the 2 GiB space reserve.
pub fn plan_saf_copy(
    uri_key: SafUriKey,
    display_name: &str,
    expected_bytes: u64,
    usable_free_bytes: u64,
) -> Result<SafCopyPlan, SafCopyError> {
    let sanitized = sanitize_display_name(display_name)?;
    let headroom = check_saf_free_space(expected_bytes, usable_free_bytes)?;

    let mut dir = PathBuf::from(SAF_PICKED_DIR);
    dir.push(uri_key.as_str());

    let final_rel_path = dir.join(sanitized);
    let mut staging_name = String::with_capacity(sanitized.len() + 5);
    staging_name.push_str(sanitized);
    staging_name.push_str(".part");
    let staging_rel_path = dir.join(staging_name);

    Ok(SafCopyPlan {
        uri_key,
        sanitized_name: sanitized.to_owned(),
        staging_rel_path,
        final_rel_path,
        expected_bytes,
        headroom_after_reserve_bytes: headroom,
    })
}

/// Verifies the byte count written to a `.part` staging file against an optional provider size.
///
/// When `expected_bytes` is `Some(expected)`, any short write returns
/// [`SafCopyError::ShortCopy`] with `short_by = expected - written_bytes`, and
/// any longer write returns [`SafCopyError::OversizeCopy`]. When the provider
/// omitted a size (`None`), `written_bytes` is accepted as-is, matching the
/// donor's `CopyPlan.shortBy` unknown-length handling.
pub fn verify_copied_bytes(
    expected_bytes: Option<u64>,
    written_bytes: u64,
) -> Result<u64, SafCopyError> {
    if let Some(expected) = expected_bytes {
        if written_bytes < expected {
            return Err(SafCopyError::ShortCopy {
                expected_bytes: expected,
                written_bytes,
                short_by: expected - written_bytes,
            });
        }
        if written_bytes > expected {
            return Err(SafCopyError::OversizeCopy {
                expected_bytes: expected,
                written_bytes,
                extra_bytes: written_bytes - expected,
            });
        }
    }
    Ok(written_bytes)
}
