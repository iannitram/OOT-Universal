// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Android Storage Access Framework (SAF) `OwnedFd`-backed [`StableSource`] ingestion (`U12`, `M18`).
//!
//! Android `DocumentsProvider` pickers return a `ParcelFileDescriptor` rather than a direct
//! POSIX path. Wrapping the detached [`std::os::fd::OwnedFd`] directly as a [`StableSource`]
//! lets [`crate::nup::accept_nup_stable`] and [`crate::extract::extract_nup`] verify and
//! extract a multi-GiB `.nup` package in place without first copying the entire archive into
//! app-private storage.
//!
//! ## Physical Hardware Gate (`M15`, `M18`)
//! Cross-platform unit and integration tests exercise [`SafFdSource`] (Unix `OwnedFd`) and
//! [`SafSliceSource`] (all hosts) against authored NUP fixtures; physical Android
//! `DocumentsProvider` / `ParcelFileDescriptor.detachFd()` behavior across local storage,
//! SD cards, and USB OTG remains gated on physical Android hardware acceptance (`M15`, `M18`).

use std::fmt;
use std::io::{self, Read, Seek, SeekFrom};

use crate::nup::{SourceFingerprint, StableSource};

#[cfg(unix)]
use std::fs::File;
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::os::unix::fs::{FileExt, MetadataExt};

/// Maximum UTF-8 byte length permitted for a SAF display filename.
pub const MAX_SAF_DISPLAY_NAME_BYTES: usize = 200;

/// Upper bound on a SAF `.nup` document size (64 GiB) to reject bogus or overflowed sizes.
pub const MAX_SAF_NUP_BYTES: u64 = 64 * 1024 * 1024 * 1024;

/// Provider-supplied metadata describing an opened Android SAF document descriptor.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SafDescriptorMetadata {
    /// Single-component display filename reported by `OpenableColumns.DISPLAY_NAME`.
    pub display_name: String,
    /// Declared document byte length reported by `OpenableColumns.SIZE`.
    pub declared_size: u64,
    /// Whether the underlying `ParcelFileDescriptor` supports random-access seeking (`lseek`/`pread`).
    pub is_seekable: bool,
}

impl SafDescriptorMetadata {
    /// Creates a new [`SafDescriptorMetadata`] record.
    pub fn new(display_name: impl Into<String>, declared_size: u64, is_seekable: bool) -> Self {
        Self {
            display_name: display_name.into(),
            declared_size,
            is_seekable,
        }
    }
}

/// Strictly host-path-free error returned when validating or opening a SAF NUP source (`M10`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SafSourceError {
    /// Provider display filename was empty or whitespace-only.
    EmptyDisplayName,
    /// Provider display filename exceeded [`MAX_SAF_DISPLAY_NAME_BYTES`].
    DisplayNameTooLong {
        /// Observed UTF-8 byte length.
        len_bytes: usize,
        /// Maximum permitted byte length.
        max_bytes: usize,
    },
    /// Provider display filename contained a NUL byte, control character, path separator, or `.`/`..`.
    InvalidDisplayName(&'static str),
    /// Declared document size was zero bytes.
    EmptyDocument,
    /// Declared document size exceeded [`MAX_SAF_NUP_BYTES`].
    DocumentTooLarge {
        /// Provider-declared byte length.
        declared_size: u64,
        /// Maximum permitted byte length.
        max_bytes: u64,
    },
    /// Descriptor is not seekable (streaming-only pipe/socket cannot satisfy random-access NUP reads).
    NotSeekable,
    /// Underlying descriptor size did not match `declared_size`.
    SizeMismatch {
        /// Provider-declared byte length.
        declared_size: u64,
        /// Actual observed byte length on the descriptor.
        actual_size: u64,
    },
    /// Underlying OS I/O error (path-free [`io::ErrorKind`] only, `M10`).
    Io(io::ErrorKind),
}

impl fmt::Display for SafSourceError {
    /// Formats a host-path-free diagnostic for SAF descriptor validation or I/O failures (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyDisplayName => f.write_str("SAF document display name is empty"),
            Self::DisplayNameTooLong {
                len_bytes,
                max_bytes,
            } => write!(
                f,
                "SAF document display name ({len_bytes} bytes) exceeds {max_bytes}-byte limit"
            ),
            Self::InvalidDisplayName(reason) => {
                write!(f, "SAF document display name is invalid: {reason}")
            }
            Self::EmptyDocument => f.write_str("SAF document declared size is zero bytes"),
            Self::DocumentTooLarge {
                declared_size,
                max_bytes,
            } => write!(
                f,
                "SAF document declared size ({declared_size} bytes) exceeds {max_bytes}-byte limit"
            ),
            Self::NotSeekable => {
                f.write_str("SAF document descriptor is not seekable for direct NUP reading")
            }
            Self::SizeMismatch {
                declared_size,
                actual_size,
            } => write!(
                f,
                "SAF document size mismatch: declared {declared_size} bytes, observed {actual_size} bytes"
            ),
            Self::Io(kind) => write!(f, "SAF document I/O failed: {kind:?}"),
        }
    }
}

impl std::error::Error for SafSourceError {}

impl From<io::Error> for SafSourceError {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

/// Validates provider-supplied [`SafDescriptorMetadata`] before wrapping a descriptor or buffer.
///
/// Rejects empty, whitespace-only, oversize, NUL/control-containing, separator-containing, or
/// dot-segment display names, as well as zero-byte, oversize, or non-seekable descriptors.
pub fn validate_saf_metadata(metadata: &SafDescriptorMetadata) -> Result<(), SafSourceError> {
    let raw = metadata.display_name.as_str();
    if raw.as_bytes().contains(&0) {
        return Err(SafSourceError::InvalidDisplayName(
            "contains an embedded NUL byte",
        ));
    }
    if raw.bytes().any(|b| (0x01..=0x1F).contains(&b) || b == 0x7F) {
        return Err(SafSourceError::InvalidDisplayName(
            "contains an ASCII control character",
        ));
    }
    let trimmed = raw.trim_matches(' ');
    if trimmed.is_empty() {
        return Err(SafSourceError::EmptyDisplayName);
    }
    if trimmed.len() > MAX_SAF_DISPLAY_NAME_BYTES {
        return Err(SafSourceError::DisplayNameTooLong {
            len_bytes: trimmed.len(),
            max_bytes: MAX_SAF_DISPLAY_NAME_BYTES,
        });
    }
    if trimmed == "." || trimmed == ".." {
        return Err(SafSourceError::InvalidDisplayName("cannot be '.' or '..'"));
    }
    if trimmed.contains('/') || trimmed.contains('\\') {
        return Err(SafSourceError::InvalidDisplayName(
            "cannot contain path separators",
        ));
    }
    if !metadata.is_seekable {
        return Err(SafSourceError::NotSeekable);
    }
    if metadata.declared_size == 0 {
        return Err(SafSourceError::EmptyDocument);
    }
    if metadata.declared_size > MAX_SAF_NUP_BYTES {
        return Err(SafSourceError::DocumentTooLarge {
            declared_size: metadata.declared_size,
            max_bytes: MAX_SAF_NUP_BYTES,
        });
    }
    Ok(())
}

/// Computes a bounded seek target relative to `[0, len]`, rejecting negative or overflowing offsets.
fn compute_seek_target(position: u64, len: u64, pos: SeekFrom) -> io::Result<u64> {
    let target: i128 = match pos {
        SeekFrom::Start(offset) => i128::from(offset),
        SeekFrom::End(delta) => i128::from(len) + i128::from(delta),
        SeekFrom::Current(delta) => i128::from(position) + i128::from(delta),
    };
    if target < 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "cannot seek before start of SAF document",
        ));
    }
    u64::try_from(target).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "SAF document seek position overflowed u64",
        )
    })
}

/// Safe `OwnedFd`-backed Android Storage Access Framework [`StableSource`] (zero `unsafe_code`).
///
/// Wraps a detached Android `ParcelFileDescriptor` (`OwnedFd`) converted via [`File::from`] and
/// enforces exact bounded reads against `metadata.declared_size` so [`crate::nup::accept_nup_stable`]
/// and [`crate::extract::extract_nup`] can stream directly from the picked SAF document without
/// copying the multi-GiB `.nup` first.
#[cfg(unix)]
#[derive(Debug)]
pub struct SafFdSource {
    file: File,
    metadata: SafDescriptorMetadata,
    position: u64,
    len: u64,
}

#[cfg(unix)]
impl SafFdSource {
    /// Wraps a detached Unix [`OwnedFd`] after validating `metadata`, confirming seekability,
    /// and verifying that the descriptor's byte length matches `metadata.declared_size`.
    pub fn from_owned_fd(
        fd: OwnedFd,
        metadata: SafDescriptorMetadata,
    ) -> Result<Self, SafSourceError> {
        validate_saf_metadata(&metadata)?;
        let mut file = File::from(fd);
        let actual_size = file.seek(SeekFrom::End(0)).map_err(|err| {
            if err.kind() == io::ErrorKind::NotSeekable || err.raw_os_error() == Some(29) {
                SafSourceError::NotSeekable
            } else {
                SafSourceError::Io(err.kind())
            }
        })?;
        file.seek(SeekFrom::Start(0))?;
        if actual_size != metadata.declared_size {
            return Err(SafSourceError::SizeMismatch {
                declared_size: metadata.declared_size,
                actual_size,
            });
        }
        Ok(Self {
            file,
            metadata,
            position: 0,
            len: actual_size,
        })
    }

    /// Returns the validated byte length of the SAF document.
    pub const fn len(&self) -> u64 {
        self.len
    }

    /// Returns `true` if the document length is zero (always `false` after validation).
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the validated [`SafDescriptorMetadata`].
    pub fn metadata(&self) -> &SafDescriptorMetadata {
        &self.metadata
    }

    /// Performs a bounded positional read (`pread`) at `offset` without mutating the cursor.
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        if offset >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let remaining = self.len - offset;
        let to_read = usize::try_from(remaining)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        self.file.read_at(&mut buf[..to_read], offset)
    }

    /// Consumes the wrapper and returns the underlying [`File`].
    pub fn into_file(self) -> File {
        self.file
    }
}

#[cfg(unix)]
impl Read for SafFdSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.read_at(self.position, buf)?;
        self.position = self.position.saturating_add(n as u64);
        Ok(n)
    }
}

#[cfg(unix)]
impl Seek for SafFdSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let next = compute_seek_target(self.position, self.len, pos)?;
        self.position = next;
        Ok(next)
    }
}

#[cfg(unix)]
impl StableSource for SafFdSource {
    fn fingerprint(&mut self) -> io::Result<SourceFingerprint> {
        let meta = self.file.metadata()?;
        Ok(SourceFingerprint {
            len: meta.len(),
            modified: meta.modified().ok(),
            identity: Some((meta.dev(), meta.ino())),
        })
    }
}

/// Cross-platform in-memory [`StableSource`] exercising [`SafDescriptorMetadata`] validation
/// and bounded `read_at`/`len` semantics on hosts without Unix `OwnedFd` (such as Windows CI).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SafSliceSource {
    bytes: Vec<u8>,
    metadata: SafDescriptorMetadata,
    position: u64,
}

impl SafSliceSource {
    /// Creates a validated in-memory SAF source from `bytes` and `metadata`.
    pub fn new(bytes: Vec<u8>, metadata: SafDescriptorMetadata) -> Result<Self, SafSourceError> {
        validate_saf_metadata(&metadata)?;
        let actual_size = bytes.len() as u64;
        if actual_size != metadata.declared_size {
            return Err(SafSourceError::SizeMismatch {
                declared_size: metadata.declared_size,
                actual_size,
            });
        }
        Ok(Self {
            bytes,
            metadata,
            position: 0,
        })
    }

    /// Returns the validated byte length of the SAF buffer.
    pub fn len(&self) -> u64 {
        self.bytes.len() as u64
    }

    /// Returns `true` if the buffer is empty (always `false` after validation).
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Returns the validated [`SafDescriptorMetadata`].
    pub fn metadata(&self) -> &SafDescriptorMetadata {
        &self.metadata
    }

    /// Performs a bounded positional read at `offset` without mutating the cursor.
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let total = self.len();
        if offset >= total || buf.is_empty() {
            return Ok(0);
        }
        let start = usize::try_from(offset)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "SAF offset exceeds usize"))?;
        let available = self.bytes.len() - start;
        let to_copy = available.min(buf.len());
        buf[..to_copy].copy_from_slice(&self.bytes[start..start + to_copy]);
        Ok(to_copy)
    }
}

impl Read for SafSliceSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.read_at(self.position, buf)?;
        self.position = self.position.saturating_add(n as u64);
        Ok(n)
    }
}

impl Seek for SafSliceSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let next = compute_seek_target(self.position, self.len(), pos)?;
        self.position = next;
        Ok(next)
    }
}

impl StableSource for SafSliceSource {
    fn fingerprint(&mut self) -> io::Result<SourceFingerprint> {
        Ok(SourceFingerprint {
            len: self.len(),
            modified: None,
            identity: None,
        })
    }
}
