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

use super::cli::RelayCliError;
use super::manifest::ManifestError;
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
        }
    }
}

impl std::error::Error for ProvisionError {}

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

/// Encodes a 32-byte digest as 64 lowercase hexadecimal characters.
fn encode_hex(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

/// Minimal streaming FIPS 180-4 SHA-256 implementation (zero external dependencies).
const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

struct Sha256 {
    state: [u32; 8],
    block: [u8; 64],
    filled: usize,
    length: u64,
}

impl Sha256 {
    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            block: [0; 64],
            filled: 0,
            length: 0,
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.length = self.length.wrapping_add(data.len() as u64);
        self.absorb(&mut data);
    }

    fn absorb(&mut self, data: &mut &[u8]) {
        while !data.is_empty() {
            let take = (64 - self.filled).min(data.len());
            self.block[self.filled..self.filled + take].copy_from_slice(&data[..take]);
            self.filled += take;
            *data = &data[take..];
            if self.filled == 64 {
                let block = self.block;
                self.compress(&block);
                self.filled = 0;
            }
        }
    }

    fn finish(mut self) -> [u8; 32] {
        let bit_length = self.length.wrapping_mul(8);
        self.absorb(&mut &[0x80u8][..]);
        while self.filled != 56 {
            self.absorb(&mut &[0u8][..]);
        }
        self.absorb(&mut &bit_length.to_be_bytes()[..]);
        let mut out = [0u8; 32];
        for (chunk, word) in out.chunks_mut(4).zip(self.state) {
            chunk.copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(value);
        }
    }
}
