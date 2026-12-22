//! Provisioning and integrity verification for the pinned `save-relay` binary (`D12` / `D13`).
//!
//! Before spawning an external `save-relay` executable, the launcher verifies that:
//! - the binary path is absolute and contains no parent-directory (`..`) traversal;
//! - the target is a regular file (never a symlink or Windows reparse point);
//! - the file size does not exceed [`SaveRelayBinarySpec::max_bytes`] (default
//!   [`DEFAULT_MAX_BINARY_BYTES`], 128 MiB);
//! - the streaming SHA-256 hex digest matches the pinned 64-hex expected digest
//!   (case-insensitive).
//!
//! All [`ProvisionError`] display messages are strictly path-free (`M10` host-path redaction).

use super::builtin::BuiltinRelayError;
use super::cli::RelayCliError;
use super::manifest::ManifestError;
use crate::encode_hex;
use crate::snapshot::sha256::Sha256;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

/// Default maximum permitted size for a provisioned `save-relay` binary (128 MiB).
pub const DEFAULT_MAX_BINARY_BYTES: u64 = 128 * 1024 * 1024;

#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// Caller-supplied specification for verifying a provisioned `save-relay` binary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveRelayBinarySpec {
    /// Absolute path to the `save-relay` executable on disk.
    pub path: PathBuf,
    /// Expected 64-character hexadecimal SHA-256 digest (case-insensitive).
    pub expected_sha256: String,
    /// Upper bound on binary file size in bytes.
    pub max_bytes: u64,
}

impl SaveRelayBinarySpec {
    /// Builds a verification specification with [`DEFAULT_MAX_BINARY_BYTES`].
    pub fn new(path: impl Into<PathBuf>, expected_sha256: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            expected_sha256: expected_sha256.into(),
            max_bytes: DEFAULT_MAX_BINARY_BYTES,
        }
    }

    /// Overrides the maximum permitted binary size in bytes.
    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }
}

/// Proof that a `save-relay` binary passed path, symlink/reparse, size, and SHA-256 verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedSaveRelayBinary {
    path: PathBuf,
    sha256_hex: String,
    byte_len: u64,
}

impl VerifiedSaveRelayBinary {
    /// Returns the verified absolute executable path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns the verified lowercase 64-character SHA-256 hex digest.
    pub fn sha256_hex(&self) -> &str {
        &self.sha256_hex
    }

    /// Returns the verified file length in bytes.
    pub fn byte_len(&self) -> u64 {
        self.byte_len
    }
}

/// Path-free errors produced while verifying or provisioning `save-relay` (`M10`).
#[derive(Debug)]
pub enum ProvisionError {
    /// Binary or manifest path is not absolute or contains `..` traversal.
    RelativePath,
    /// Expected SHA-256 digest is not a valid 64-character ASCII hex string.
    InvalidExpectedDigest,
    /// Target path is a symbolic link or Windows reparse point (`0x0400`).
    SymlinkOrReparsePoint,
    /// Target path is not a regular file (for example a directory, FIFO, or device).
    NotRegularFile,
    /// Target file identity changed between metadata inspection and file open.
    IdentityChanged,
    /// Target file exceeds the configured byte limit.
    TooLarge { actual: u64, max: u64 },
    /// Computed SHA-256 digest does not match the pinned expected digest.
    DigestMismatch { expected: String, actual: String },
    /// Filesystem I/O failure (kind only; never includes raw host paths).
    Io(io::ErrorKind),
    /// Manifest loading, writing, or validation failed.
    Manifest(ManifestError),
    /// Constructing the `SaveRelayCli` adapter failed.
    Cli(RelayCliError),
    /// Opening the built-in in-process `save-relay` backend failed.
    Builtin(BuiltinRelayError),
}

impl fmt::Display for ProvisionError {
    /// Formats a path-free diagnostic message (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::RelativePath => {
                f.write_str("save-relay path must be absolute and free of `..` traversal")
            }
            Self::InvalidExpectedDigest => {
                f.write_str("expected save-relay SHA-256 digest must be 64 hexadecimal characters")
            }
            Self::SymlinkOrReparsePoint => {
                f.write_str("save-relay binary must not be a symlink or reparse point")
            }
            Self::NotRegularFile => f.write_str("save-relay binary must be a regular file"),
            Self::IdentityChanged => {
                f.write_str("save-relay binary file identity changed during verification")
            }
            Self::TooLarge { actual, max } => {
                write!(
                    f,
                    "save-relay binary exceeds maximum size ({actual} > {max} bytes)"
                )
            }
            Self::DigestMismatch { expected, actual } => {
                write!(
                    f,
                    "save-relay binary SHA-256 mismatch (expected {expected}, got {actual})"
                )
            }
            Self::Io(kind) => write!(f, "save-relay provisioning I/O error ({kind:?})"),
            Self::Manifest(ManifestError::Io(err)) => {
                write!(f, "save-relay manifest I/O error ({:?})", err.kind())
            }
            Self::Manifest(err) => write!(f, "save-relay manifest error: {err}"),
            Self::Cli(RelayCliError::Spawn(err)) => {
                write!(f, "save-relay spawn error ({:?})", err.kind())
            }
            Self::Cli(RelayCliError::Process(err)) => {
                write!(f, "save-relay process error ({:?})", err.kind())
            }
            Self::Cli(err) => write!(f, "save-relay CLI error: {err}"),
            Self::Builtin(err) => write!(f, "built-in save-relay error: {err}"),
        }
    }
}

impl std::error::Error for ProvisionError {}

impl From<BuiltinRelayError> for ProvisionError {
    fn from(err: BuiltinRelayError) -> Self {
        Self::Builtin(err)
    }
}

impl From<ManifestError> for ProvisionError {
    fn from(err: ManifestError) -> Self {
        Self::Manifest(err)
    }
}

impl From<RelayCliError> for ProvisionError {
    fn from(err: RelayCliError) -> Self {
        Self::Cli(err)
    }
}

/// Verifies a provisioned `save-relay` binary against [`SaveRelayBinarySpec`].
pub fn verify_save_relay_binary(
    spec: &SaveRelayBinarySpec,
) -> Result<VerifiedSaveRelayBinary, ProvisionError> {
    validate_absolute_no_traversal(&spec.path)?;
    let expected_lower = normalize_sha256_hex(&spec.expected_sha256)?;
    let (actual_hex, byte_len) = sha256_hex_file(&spec.path, spec.max_bytes)?;
    if actual_hex != expected_lower {
        return Err(ProvisionError::DigestMismatch {
            expected: expected_lower,
            actual: actual_hex,
        });
    }
    Ok(VerifiedSaveRelayBinary {
        path: spec.path.clone(),
        sha256_hex: actual_hex,
        byte_len,
    })
}

/// Validates that `expected` is exactly 64 ASCII hexadecimal characters and returns lowercase hex.
pub fn normalize_sha256_hex(expected: &str) -> Result<String, ProvisionError> {
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(ProvisionError::InvalidExpectedDigest);
    }
    Ok(expected.to_ascii_lowercase())
}

/// Computes the lowercase 64-character SHA-256 hex digest of an in-memory byte slice.
pub fn sha256_hex_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    encode_hex(&hasher.finish())
}

/// Computes the streaming lowercase SHA-256 hex digest and byte length of a regular, non-symlink
/// file at `path`, refusing symlinks, Windows reparse points (`0x0400`), non-regular files, and
/// files larger than `max_bytes`.
pub fn sha256_hex_file(path: &Path, max_bytes: u64) -> Result<(String, u64), ProvisionError> {
    validate_absolute_no_traversal(path)?;
    let meta = fs::symlink_metadata(path).map_err(|e| ProvisionError::Io(e.kind()))?;
    if is_symlink_or_reparse(&meta) {
        return Err(ProvisionError::SymlinkOrReparsePoint);
    }
    if !meta.is_file() {
        return Err(ProvisionError::NotRegularFile);
    }
    if meta.len() > max_bytes {
        return Err(ProvisionError::TooLarge {
            actual: meta.len(),
            max: max_bytes,
        });
    }

    let mut file = File::open(path).map_err(|e| ProvisionError::Io(e.kind()))?;
    let open_meta = file.metadata().map_err(|e| ProvisionError::Io(e.kind()))?;
    if is_symlink_or_reparse(&open_meta) || !open_meta.is_file() {
        return Err(ProvisionError::NotRegularFile);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if (meta.dev(), meta.ino()) != (open_meta.dev(), open_meta.ino()) {
            return Err(ProvisionError::IdentityChanged);
        }
    }

    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| ProvisionError::Io(e.kind()))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > max_bytes {
            return Err(ProvisionError::TooLarge {
                actual: total,
                max: max_bytes,
            });
        }
        hasher.update(&buf[..n]);
    }
    Ok((encode_hex(&hasher.finish()), total))
}

/// Verifies `path` is absolute and contains no `..` parent traversal segments.
pub(crate) fn validate_absolute_no_traversal(path: &Path) -> Result<(), ProvisionError> {
    if !path.is_absolute() {
        return Err(ProvisionError::RelativePath);
    }
    if path.components().any(|c| {
        matches!(c, Component::ParentDir) || matches!(c, Component::Normal(s) if s == "..")
    }) {
        return Err(ProvisionError::RelativePath);
    }
    Ok(())
}

/// Returns `true` when `meta` describes a symbolic link or a Windows reparse point (`0x0400`).
pub(crate) fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_type().is_symlink()
            || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}
