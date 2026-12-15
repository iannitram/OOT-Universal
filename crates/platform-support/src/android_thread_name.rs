// SPDX-License-Identifier: MIT
// Copyright (c) 2026 seedds
// Copyright (c) 2026 Swap2-Native / BananaNative contributors
// Adapted from BananaNative's plat_thread_name.h at
// 05475a52e333 and bf88eb129dc87d83700d59c93a8dd2c598ce8b91.
// See licenses/banananative-MIT.txt for the retained copyright and permission notice.

//! Stack-only 15-byte printable-ASCII Linux/Android thread-name sanitizer (`TASK_COMM_LEN = 16`).
//!
//! Linux and Android Bionic limit `pthread_setname_np` and `prctl(PR_SET_NAME)`
//! to 15 non-NUL bytes plus a trailing NUL byte (`[u8; 16]`); Bionic's
//! `pthread_setname_np` returns `ERANGE` on longer strings rather than
//! truncating them. On MediaTek Android builds, vendor hooks (`boostfwk` /
//! `libged`) inspect `/proc/self/task/<tid>/comm` and assume clean printable
//! ASCII. This helper sanitizes caller-supplied names on the stack without heap
//! allocation or `unsafe` code.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::ffi::CStr;
use std::fmt;

/// Fixed Linux/Android `TASK_COMM_LEN` byte buffer length (15 payload bytes + trailing NUL).
pub const LINUX_THREAD_NAME_BUF_LEN: usize = 16;

/// Maximum number of non-NUL printable-ASCII bytes permitted in a Linux/Android thread name.
pub const MAX_LINUX_THREAD_NAME_BYTES: usize = 15;

/// Printable-ASCII replacement byte substituted for control (`< 0x20`, `0x7F`) or non-ASCII (`>= 0x80`) bytes.
pub const THREAD_NAME_REPLACEMENT_BYTE: u8 = b'_';

/// Validation failure when sanitizing a Linux/Android thread name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThreadNameError {
    /// Input thread name was empty (`0` bytes).
    Empty,
}

impl fmt::Display for ThreadNameError {
    /// Formats a plain-language diagnostic for an empty thread name.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("Linux/Android thread name must not be empty"),
        }
    }
}

impl std::error::Error for ThreadNameError {}

/// Stack-only sanitized thread name guaranteed to contain `1..=15` printable-ASCII bytes and trailing NULs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SanitizedThreadName {
    /// Zero-padded 16-byte `TASK_COMM_LEN` buffer (`buf[..len]` in `0x20..=0x7E`, `buf[len..16] == 0`).
    buf: [u8; LINUX_THREAD_NAME_BUF_LEN],
    /// Number of non-NUL printable-ASCII bytes in `1..=15`.
    len: u8,
}

impl SanitizedThreadName {
    /// Returns the non-NUL payload length in bytes (`1..=15`).
    pub const fn len(&self) -> usize {
        self.len as usize
    }

    /// Returns `false` because every constructed [`SanitizedThreadName`] is non-empty.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the exact 16-byte NUL-padded `TASK_COMM_LEN` buffer suitable for `prctl(PR_SET_NAME)`.
    pub const fn as_fixed_bytes(&self) -> &[u8; LINUX_THREAD_NAME_BUF_LEN] {
        &self.buf
    }

    /// Returns the `1..=15` printable-ASCII bytes without the trailing NUL terminator.
    pub fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len()]
    }

    /// Returns the `2..=16` byte slice including its single trailing NUL terminator.
    pub fn as_bytes_with_nul(&self) -> &[u8] {
        &self.buf[..=self.len()]
    }

    /// Returns a borrowed `&CStr` ready for `pthread_setname_np` without allocation or `unsafe`.
    pub fn as_c_str(&self) -> &CStr {
        // `buf[..len]` is strictly in `0x20..=0x7E` (no interior NUL) and `buf[len] == 0`.
        CStr::from_bytes_with_nul(self.as_bytes_with_nul())
            .expect("SanitizedThreadName invariant guarantees single trailing NUL")
    }

    /// Returns a borrowed printable-ASCII `&str` view without allocation or `unsafe`.
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(self.as_bytes())
            .expect("SanitizedThreadName invariant guarantees printable ASCII")
    }
}

impl fmt::Display for SanitizedThreadName {
    /// Writes the sanitized printable-ASCII thread name without its trailing NUL.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Returns `true` when `byte` is printable ASCII (`0x20..=0x7E`, space `' '` through tilde `'~'`).
pub const fn is_printable_ascii_thread_byte(byte: u8) -> bool {
    matches!(byte, 0x20..=0x7E)
}

/// Sanitizes an arbitrary byte slice into a 15-byte printable-ASCII + NUL `[u8; 16]` buffer.
///
/// Rejects empty input (`raw.is_empty()`), truncates inputs longer than
/// [`MAX_LINUX_THREAD_NAME_BYTES`] (`15`) bytes, replaces every control byte
/// (`0x00..=0x1F`, `0x7F`, including interior NULs) and non-ASCII byte
/// (`0x80..=0xFF`) with [`THREAD_NAME_REPLACEMENT_BYTE`] (`'_'`), and zero-fills
/// all remaining trailing bytes through index 15.
pub const fn sanitize_thread_name_bytes(
    raw: &[u8],
) -> Result<SanitizedThreadName, ThreadNameError> {
    if raw.is_empty() {
        return Err(ThreadNameError::Empty);
    }
    let capped_len = if raw.len() > MAX_LINUX_THREAD_NAME_BYTES {
        MAX_LINUX_THREAD_NAME_BYTES
    } else {
        raw.len()
    };
    let mut buf = [0u8; LINUX_THREAD_NAME_BUF_LEN];
    let mut i = 0;
    while i < capped_len {
        let byte = raw[i];
        buf[i] = if is_printable_ascii_thread_byte(byte) {
            byte
        } else {
            THREAD_NAME_REPLACEMENT_BYTE
        };
        i += 1;
    }
    Ok(SanitizedThreadName {
        buf,
        len: capped_len as u8,
    })
}

/// Sanitizes a UTF-8 `&str` thread name into a stack-only 15-byte printable-ASCII + NUL buffer.
pub const fn sanitize_thread_name(raw: &str) -> Result<SanitizedThreadName, ThreadNameError> {
    sanitize_thread_name_bytes(raw.as_bytes())
}
