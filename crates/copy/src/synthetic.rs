//! Synthetic-only validation of fixed, authored acceptance fixture bytes.
//!
//! The directory loader reads the two fixed files from a trusted authored fixture.

use crate::{
    validate_identity,
    zstd_decode::{decode_frame, DecodeLimits, SYNTHETIC_LIMITS},
    SupportedIdentity, UnsupportedIdentity,
};
use oot_contracts::CopyIdentity;
use std::{
    fmt, fs, io,
    path::{Component, Path, PathBuf},
};

/// Maximum number of named assets accepted for the synthetic fixture.
pub const MAX_ASSET_COUNT: usize = 2;
/// Maximum number of bytes in any one fixture asset.
pub const MAX_ASSET_BYTES: usize = 64;
/// Maximum number of bytes in any asset name.
pub const MAX_ASSET_NAME_BYTES: usize = 32;

const MANIFEST_NAME: &str = "fixture/manifest.bin";
const PAYLOAD_NAME: &str = "fixture/payload.bin";
const MANIFEST_BYTES: &[u8] = b"oot-synthetic-fixture-v1\n";
const PAYLOAD_BYTES: &[u8] = &[0x4f, 0x4f, 0x54, 0x00, 0x01, 0x7f, 0x80, 0xff];

/// A borrowed name and byte slice supplied by a synthetic fixture caller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NamedAsset<'a> {
    name: &'a str,
    bytes: &'a [u8],
}

/// A named, bounded Zstandard frame supplied by a synthetic fixture caller.
///
/// The frame is decoded only after the identity and asset descriptors have
/// passed the same preflight checks used by the uncompressed reader.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompressedNamedAsset<'a> {
    name: &'a str,
    frame: &'a [u8],
}

impl<'a> CompressedNamedAsset<'a> {
    /// Creates a borrowed compressed synthetic asset descriptor. Validation runs in
    /// [`read_compressed_synthetic_fixture`].
    pub const fn new(name: &'a str, frame: &'a [u8]) -> Self {
        Self { name, frame }
    }

    /// Returns the asset's relative fixture name.
    pub const fn name(&self) -> &'a str {
        self.name
    }

    /// Returns the raw Zstandard frame bytes for this asset.
    pub const fn frame(&self) -> &'a [u8] {
        self.frame
    }
}

impl<'a> NamedAsset<'a> {
    /// Creates a borrowed named asset. Validation is performed by
    /// [`validate_synthetic_fixture`].
    pub const fn new(name: &'a str, bytes: &'a [u8]) -> Self {
        Self { name, bytes }
    }

    /// Returns the asset's relative fixture name.
    pub const fn name(&self) -> &'a str {
        self.name
    }

    /// Returns the borrowed asset payload bytes.
    pub const fn bytes(&self) -> &'a [u8] {
        self.bytes
    }
}

/// A borrowed name and stream used to construct an owned synthetic snapshot.
///
/// The stream is consumed only after identity and descriptor validation. Each
/// stream is read through a `MAX_ASSET_BYTES + 1` byte limit.
pub struct NamedAssetReader<'a> {
    name: &'a str,
    reader: &'a mut dyn io::Read,
}

impl<'a> NamedAssetReader<'a> {
    /// Wraps a readable byte stream with its fixture asset name for [`read_synthetic_fixture`].
    pub fn new(name: &'a str, reader: &'a mut dyn io::Read) -> Self {
        Self { name, reader }
    }

    /// Returns the asset's relative fixture name.
    pub const fn name(&self) -> &'a str {
        self.name
    }
}

/// Opaque proof that identity and the exact authored synthetic fixture passed.
/// The token keeps borrows to the same immutable slices that were validated.
#[derive(Debug)]
pub struct SyntheticAcceptance<'a> {
    _identity: SupportedIdentity,
    manifest: &'a [u8],
    payload: &'a [u8],
}

impl<'a> SyntheticAcceptance<'a> {
    /// Returns the exact validated manifest bytes.
    pub const fn manifest(&self) -> &'a [u8] {
        self.manifest
    }

    /// Returns the exact validated payload bytes.
    pub const fn payload(&self) -> &'a [u8] {
        self.payload
    }

    /// Looks up one of the two exact fixture names.
    pub fn asset(&self, name: &str) -> Option<&'a [u8]> {
        match name {
            MANIFEST_NAME => Some(self.manifest),
            PAYLOAD_NAME => Some(self.payload),
            _ => None,
        }
    }
}

/// Owned proof that identity and the exact authored synthetic fixture passed.
/// The validated asset bytes remain available independently of their readers.
#[derive(Debug, Eq, PartialEq)]
pub struct OwnedSyntheticAcceptance {
    _identity: SupportedIdentity,
    manifest: Vec<u8>,
    payload: Vec<u8>,
}

impl OwnedSyntheticAcceptance {
    /// Returns the exact validated manifest bytes.
    pub fn manifest(&self) -> &[u8] {
        &self.manifest
    }

    /// Returns the exact validated payload bytes.
    pub fn payload(&self) -> &[u8] {
        &self.payload
    }

    /// Looks up one of the two exact fixture names.
    pub fn asset(&self, name: &str) -> Option<&[u8]> {
        match name {
            MANIFEST_NAME => Some(&self.manifest),
            PAYLOAD_NAME => Some(&self.payload),
            _ => None,
        }
    }
}

/// Why the synthetic identity-plus-assets acceptance failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyntheticAcceptanceError {
    UnsupportedIdentity(UnsupportedIdentity),
    TooManyAssets {
        found: usize,
        maximum: usize,
    },
    AssetNameTooLong {
        found: usize,
        maximum: usize,
    },
    AssetTooLarge {
        name: &'static str,
        found: usize,
        maximum: usize,
    },
    UnknownAsset,
    DuplicateAsset(&'static str),
    MissingAsset(&'static str),
    CorruptAsset(&'static str),
}

impl fmt::Display for SyntheticAcceptanceError {
    // Format a diagnostic describing why synthetic asset validation failed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedIdentity(error) => write!(f, "{error}"),
            Self::TooManyAssets { found, maximum } => {
                write!(
                    f,
                    "synthetic fixture has {found} assets; maximum is {maximum}"
                )
            }
            Self::AssetNameTooLong { found, maximum } => {
                write!(
                    f,
                    "synthetic asset name is {found} bytes; maximum is {maximum}"
                )
            }
            Self::AssetTooLarge {
                name,
                found,
                maximum,
            } => {
                write!(
                    f,
                    "synthetic asset {name} is {found} bytes; maximum is {maximum}"
                )
            }
            Self::UnknownAsset => f.write_str("synthetic fixture contains an unknown asset"),
            Self::DuplicateAsset(name) => write!(f, "synthetic fixture duplicates {name}"),
            Self::MissingAsset(name) => write!(f, "synthetic fixture is missing {name}"),
            Self::CorruptAsset(name) => write!(f, "synthetic fixture asset {name} does not match"),
        }
    }
}

impl std::error::Error for SyntheticAcceptanceError {
    // Expose the underlying `UnsupportedIdentity` error when identity validation failed.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::UnsupportedIdentity(error) => Some(error),
            _ => None,
        }
    }
}

/// Why owned synthetic stream acceptance failed.
#[derive(Debug)]
pub enum OwnedSyntheticAcceptanceError {
    Validation(SyntheticAcceptanceError),
    Decode {
        name: &'static str,
        source: io::Error,
    },
    Io {
        name: &'static str,
        source: io::Error,
    },
}

/// Failure while loading the fixed authored fixture directory layout.
#[derive(Debug)]
pub enum FixtureDirectoryError {
    /// Identity did not match the supported tuple. No filesystem access occurred.
    Identity(UnsupportedIdentity),
    /// A path used parent traversal, was a link, or had the wrong file type.
    InvalidPath { path: PathBuf, reason: &'static str },
    /// Metadata or open failed for a fixed path.
    Io { path: PathBuf, source: io::Error },
    /// The bytes read from the fixture failed synthetic acceptance.
    Acceptance(OwnedSyntheticAcceptanceError),
}

impl FixtureDirectoryError {
    /// Maps a synthetic fixture error to a plain user-facing refusal reason.
    pub fn refusal_reason(&self) -> oot_contracts::setup_progress::CopyRefusalReason {
        use crate::IdentityMismatch;
        use oot_contracts::setup_progress::CopyRefusalReason;
        let map_identity = |id: &UnsupportedIdentity| match id.mismatch() {
            IdentityMismatch::ProgramId { .. } => CopyRefusalReason::WrongGame,
            IdentityMismatch::Version { .. } => CopyRefusalReason::WrongUpdate,
            IdentityMismatch::BuildId { .. } => CopyRefusalReason::WrongBuild,
        };
        match self {
            Self::Identity(id) => map_identity(id),
            Self::InvalidPath { .. } => CopyRefusalReason::FileChanged,
            Self::Io { source, .. } => {
                if source.kind() == io::ErrorKind::NotFound {
                    CopyRefusalReason::Incomplete
                } else {
                    CopyRefusalReason::Damaged
                }
            }
            Self::Acceptance(OwnedSyntheticAcceptanceError::Validation(err)) => match err {
                SyntheticAcceptanceError::UnsupportedIdentity(id) => map_identity(id),
                SyntheticAcceptanceError::MissingAsset(_) => CopyRefusalReason::Incomplete,
                SyntheticAcceptanceError::TooManyAssets { .. }
                | SyntheticAcceptanceError::AssetNameTooLong { .. }
                | SyntheticAcceptanceError::AssetTooLarge { .. }
                | SyntheticAcceptanceError::UnknownAsset
                | SyntheticAcceptanceError::DuplicateAsset(_)
                | SyntheticAcceptanceError::CorruptAsset(_) => CopyRefusalReason::Damaged,
            },
            Self::Acceptance(
                OwnedSyntheticAcceptanceError::Decode { .. }
                | OwnedSyntheticAcceptanceError::Io { .. },
            ) => CopyRefusalReason::Damaged,
        }
    }
}

impl fmt::Display for FixtureDirectoryError {
    // Format a diagnostic for fixture directory validation, I/O, or acceptance failures.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Identity(error) => write!(f, "{error}"),
            Self::InvalidPath { path, reason } => {
                write!(f, "invalid fixture path {}: {reason}", path.display())
            }
            Self::Io { path, source } => write!(
                f,
                "could not access fixture path {}: {source}",
                path.display()
            ),
            Self::Acceptance(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for FixtureDirectoryError {
    // Expose underlying identity, I/O, or acceptance errors.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Identity(error) => Some(error),
            Self::Io { source, .. } => Some(source),
            Self::Acceptance(error) => Some(error),
            Self::InvalidPath { .. } => None,
        }
    }
}

/// Loads the authored `fixture/manifest.bin` and `fixture/payload.bin` tree.
///
/// The caller must provide a trusted fixture directory that remains stable for
/// the duration of this call. Parent traversal and ambiguous Windows path
/// components are rejected. Paths above the supplied root are trusted.
/// Identity is validated
/// before any filesystem I/O.
/// Only the two fixed regular files are opened, each bounded by the existing
/// synthetic reader, and the result owns the validated bytes. Path checks do
/// not make this suitable for inspecting a hostile, concurrently modified real
/// game copy; this is acceptance of authored test fixtures only.
pub fn read_synthetic_fixture_directory(
    identity: &CopyIdentity,
    root: &Path,
) -> Result<OwnedSyntheticAcceptance, FixtureDirectoryError> {
    validate_identity(identity).map_err(FixtureDirectoryError::Identity)?;
    if has_ambiguous_root_component(root) {
        return Err(FixtureDirectoryError::InvalidPath {
            path: root.to_owned(),
            reason: "ambiguous root path component",
        });
    }
    // Trim the suffix without rebuilding the root from separately parsed components.
    let components = root.components();
    let root = components.as_path();
    let fixture_dir = root.join("fixture");
    let manifest = root.join(MANIFEST_NAME);
    let payload = root.join(PAYLOAD_NAME);
    check_fixed_path(root, true)?;
    check_fixed_path(&fixture_dir, true)?;
    check_fixed_path(&manifest, false)?;
    check_fixed_path(&payload, false)?;
    let mut manifest_file =
        fs::File::open(&manifest).map_err(|source| FixtureDirectoryError::Io {
            path: manifest.clone(),
            source,
        })?;
    let mut payload_file =
        fs::File::open(&payload).map_err(|source| FixtureDirectoryError::Io {
            path: payload.clone(),
            source,
        })?;
    let mut readers = [
        NamedAssetReader::new(MANIFEST_NAME, &mut manifest_file),
        NamedAssetReader::new(PAYLOAD_NAME, &mut payload_file),
    ];
    read_synthetic_fixture(identity, &mut readers).map_err(FixtureDirectoryError::Acceptance)
}

// Check `root` for `..` traversal or Windows verbatim components containing `.` / `/` / `:`.
fn has_ambiguous_root_component(root: &Path) -> bool {
    if root.components().any(|part| part == Component::ParentDir) {
        return true;
    }
    #[cfg(windows)]
    {
        let mut components = root.components();
        // Verbatim paths preserve slashes and dots that could otherwise be
        // reinterpreted by the Windows path APIs when appending a child.
        if matches!(components.next(), Some(Component::Prefix(prefix)) if prefix.kind().is_verbatim())
        {
            return components.any(|part| match part {
                Component::CurDir => true,
                Component::Normal(name) => name
                    .as_encoded_bytes()
                    .iter()
                    .any(|byte| matches!(byte, b'/' | b':')),
                _ => false,
            });
        }
    }
    false
}

// Verify via `symlink_metadata` that `path` exists, is not a link/reparse point,
// and has the expected file or directory type.
fn check_fixed_path(path: &Path, directory: bool) -> Result<(), FixtureDirectoryError> {
    let metadata = fs::symlink_metadata(path).map_err(|source| FixtureDirectoryError::Io {
        path: path.to_owned(),
        source,
    })?;
    if metadata.file_type().is_symlink() || is_reparse_point(&metadata) {
        return Err(FixtureDirectoryError::InvalidPath {
            path: path.to_owned(),
            reason: "links and reparse points are not accepted",
        });
    }
    let expected = if directory {
        metadata.is_dir()
    } else {
        metadata.is_file()
    };
    if !expected {
        return Err(FixtureDirectoryError::InvalidPath {
            path: path.to_owned(),
            reason: if directory {
                "expected a directory"
            } else {
                "expected a regular file"
            },
        });
    }
    Ok(())
}

// Check the Windows `FILE_ATTRIBUTE_REPARSE_POINT` flag on fixture metadata.
#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

// Non-Windows targets have no Windows reparse-point attribute.
#[cfg(not(windows))]
fn is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

impl fmt::Display for OwnedSyntheticAcceptanceError {
    // Format a diagnostic for owned synthetic stream/frame validation failures.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Validation(error) => write!(f, "{error}"),
            Self::Decode { name, source } => {
                write!(f, "could not decode synthetic asset {name}: {source}")
            }
            Self::Io { name, source } => {
                write!(f, "could not read synthetic asset {name}: {source}")
            }
        }
    }
}

impl std::error::Error for OwnedSyntheticAcceptanceError {
    // Expose underlying validation, Zstandard decode, or I/O errors.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Validation(error) => Some(error),
            Self::Decode { source, .. } => Some(source),
            Self::Io { source, .. } => Some(source),
        }
    }
}

/// Decodes and validates exactly the authored fixture into an owned snapshot.
///
/// Each input must contain exactly one standard Zstandard frame. Decoding is
/// bounded by the authored fixture limits (and the caller may provide tighter
/// limits with [`read_compressed_synthetic_fixture_with_limits`]). Decoded
/// bytes use the same validation as [`read_synthetic_fixture`] and produce the
/// same `OwnedSyntheticAcceptance` token.
pub fn read_compressed_synthetic_fixture(
    identity: &CopyIdentity,
    assets: &[CompressedNamedAsset<'_>],
) -> Result<OwnedSyntheticAcceptance, OwnedSyntheticAcceptanceError> {
    read_compressed_synthetic_fixture_with_limits(identity, assets, SYNTHETIC_LIMITS)
}

/// Variant of [`read_compressed_synthetic_fixture`] that can tighten the fixture's frame limits.
pub fn read_compressed_synthetic_fixture_with_limits(
    identity: &CopyIdentity,
    assets: &[CompressedNamedAsset<'_>],
    limits: DecodeLimits,
) -> Result<OwnedSyntheticAcceptance, OwnedSyntheticAcceptanceError> {
    let limits = DecodeLimits {
        compressed_bytes: limits
            .compressed_bytes
            .min(SYNTHETIC_LIMITS.compressed_bytes),
        window_bytes: limits.window_bytes.min(SYNTHETIC_LIMITS.window_bytes),
        output_bytes: limits.output_bytes.min(MAX_ASSET_BYTES),
    };
    let supported = preflight_owned(
        identity,
        assets.len(),
        assets.iter().map(|asset| asset.name),
    )?;
    accept_owned(
        supported,
        assets.iter().map(|asset| {
            let name = known_asset_name(asset.name);
            decode_frame(asset.frame, limits)
                .map(|bytes| (name, bytes))
                .map_err(|source| OwnedSyntheticAcceptanceError::Decode { name, source })
        }),
    )
}

impl From<SyntheticAcceptanceError> for OwnedSyntheticAcceptanceError {
    // Wrap preflight or payload validation failures into `OwnedSyntheticAcceptanceError`.
    fn from(error: SyntheticAcceptanceError) -> Self {
        Self::Validation(error)
    }
}

/// Reads and validates exactly the authored fixture into an owned snapshot.
///
/// Identity, asset count, names, duplicate names, and required names are
/// validated before any stream is read. Each stream is bounded to at most one
/// byte beyond [`MAX_ASSET_BYTES`] so oversized input can be rejected without
/// reading an unbounded source. Exact bytes are checked the same way as
/// in [`validate_synthetic_fixture`]. The result owns the validated bytes and
/// does not retain a borrow of any reader.
pub fn read_synthetic_fixture<'a>(
    identity: &CopyIdentity,
    assets: &mut [NamedAssetReader<'a>],
) -> Result<OwnedSyntheticAcceptance, OwnedSyntheticAcceptanceError> {
    let supported = preflight_owned(
        identity,
        assets.len(),
        assets.iter().map(|asset| asset.name),
    )?;
    accept_owned(
        supported,
        assets.iter_mut().map(|asset| {
            let name = known_asset_name(asset.name);
            read_bounded(&mut *asset.reader)
                .map(|bytes| (name, bytes))
                .map_err(|source| OwnedSyntheticAcceptanceError::Io { name, source })
        }),
    )
}

// Validate identity, asset count, name length, duplicates, and required fixture names
// before decoding or reading any asset payloads.
fn preflight_owned<'a>(
    identity: &CopyIdentity,
    count: usize,
    names: impl Iterator<Item = &'a str>,
) -> Result<SupportedIdentity, SyntheticAcceptanceError> {
    let supported =
        validate_identity(identity).map_err(SyntheticAcceptanceError::UnsupportedIdentity)?;
    if count > MAX_ASSET_COUNT {
        return Err(SyntheticAcceptanceError::TooManyAssets {
            found: count,
            maximum: MAX_ASSET_COUNT,
        });
    }

    let (mut has_manifest, mut has_payload) = (false, false);
    for name in names {
        if name.len() > MAX_ASSET_NAME_BYTES {
            return Err(SyntheticAcceptanceError::AssetNameTooLong {
                found: name.len(),
                maximum: MAX_ASSET_NAME_BYTES,
            });
        }
        match name {
            MANIFEST_NAME if !has_manifest => has_manifest = true,
            MANIFEST_NAME => return Err(SyntheticAcceptanceError::DuplicateAsset(MANIFEST_NAME)),
            PAYLOAD_NAME if !has_payload => has_payload = true,
            PAYLOAD_NAME => return Err(SyntheticAcceptanceError::DuplicateAsset(PAYLOAD_NAME)),
            _ => return Err(SyntheticAcceptanceError::UnknownAsset),
        }
    }
    if !has_manifest {
        return Err(SyntheticAcceptanceError::MissingAsset(MANIFEST_NAME));
    }
    if !has_payload {
        return Err(SyntheticAcceptanceError::MissingAsset(PAYLOAD_NAME));
    }

    Ok(supported)
}

// Consume validated asset streams/frames, enforce `MAX_ASSET_BYTES`, verify exact
// authored fixture bytes, and return an owned acceptance token.
fn accept_owned(
    supported: SupportedIdentity,
    assets: impl Iterator<Item = Result<(&'static str, Vec<u8>), OwnedSyntheticAcceptanceError>>,
) -> Result<OwnedSyntheticAcceptance, OwnedSyntheticAcceptanceError> {
    let (mut manifest, mut payload) = (Vec::new(), Vec::new());
    for asset in assets {
        let (name, bytes) = asset?;
        if bytes.len() > MAX_ASSET_BYTES {
            return Err(SyntheticAcceptanceError::AssetTooLarge {
                name,
                found: bytes.len(),
                maximum: MAX_ASSET_BYTES,
            }
            .into());
        }
        match name {
            MANIFEST_NAME => manifest = bytes,
            PAYLOAD_NAME => payload = bytes,
            _ => unreachable!("names checked by preflight"),
        }
    }
    validate_asset_bytes(&manifest, &payload)?;
    Ok(OwnedSyntheticAcceptance {
        _identity: supported,
        manifest,
        payload,
    })
}

/// Validates supported identity and exactly the two authored synthetic assets.
///
/// The fixture consists of `fixture/manifest.bin` with the bytes
/// `oot-synthetic-fixture-v1\n` and `fixture/payload.bin` with the eight
/// bytes `4f 4f 54 00 01 7f 80 ff`. Names are compared as exact labels.
///
/// Count, name length, and byte length bounds are checked before asset-name or
/// content comparisons. The returned token borrows the caller's original
/// immutable slices. This is synthetic fixture acceptance only; it says
/// nothing about game metadata, filesystem extraction, or a real installation.
pub fn validate_synthetic_fixture<'a>(
    identity: &CopyIdentity,
    assets: &[NamedAsset<'a>],
) -> Result<SyntheticAcceptance<'a>, SyntheticAcceptanceError> {
    if assets.len() > MAX_ASSET_COUNT {
        return Err(SyntheticAcceptanceError::TooManyAssets {
            found: assets.len(),
            maximum: MAX_ASSET_COUNT,
        });
    }
    for asset in assets {
        if asset.name.len() > MAX_ASSET_NAME_BYTES {
            return Err(SyntheticAcceptanceError::AssetNameTooLong {
                found: asset.name.len(),
                maximum: MAX_ASSET_NAME_BYTES,
            });
        }
        if asset.bytes.len() > MAX_ASSET_BYTES {
            return Err(SyntheticAcceptanceError::AssetTooLarge {
                name: known_asset_name(asset.name),
                found: asset.bytes.len(),
                maximum: MAX_ASSET_BYTES,
            });
        }
    }

    let supported =
        validate_identity(identity).map_err(SyntheticAcceptanceError::UnsupportedIdentity)?;
    let (mut manifest, mut payload): (Option<&'a [u8]>, Option<&'a [u8]>) = (None, None);
    for asset in assets {
        match asset.name {
            MANIFEST_NAME => {
                if manifest.replace(asset.bytes).is_some() {
                    return Err(SyntheticAcceptanceError::DuplicateAsset(MANIFEST_NAME));
                }
            }
            PAYLOAD_NAME => {
                if payload.replace(asset.bytes).is_some() {
                    return Err(SyntheticAcceptanceError::DuplicateAsset(PAYLOAD_NAME));
                }
            }
            _ => return Err(SyntheticAcceptanceError::UnknownAsset),
        }
    }

    let manifest = manifest.ok_or(SyntheticAcceptanceError::MissingAsset(MANIFEST_NAME))?;
    let payload = payload.ok_or(SyntheticAcceptanceError::MissingAsset(PAYLOAD_NAME))?;
    validate_asset_bytes(manifest, payload)?;
    Ok(SyntheticAcceptance {
        _identity: supported,
        manifest,
        payload,
    })
}

// Check that decoded/read bytes match the fixed authored fixture manifest and payload.
fn validate_asset_bytes(manifest: &[u8], payload: &[u8]) -> Result<(), SyntheticAcceptanceError> {
    if manifest != MANIFEST_BYTES {
        return Err(SyntheticAcceptanceError::CorruptAsset(MANIFEST_NAME));
    }
    if payload != PAYLOAD_BYTES {
        return Err(SyntheticAcceptanceError::CorruptAsset(PAYLOAD_NAME));
    }
    Ok(())
}

// Read at most `MAX_ASSET_BYTES + 1` bytes from `reader` so oversized inputs fail boundedly.
fn read_bounded<R: io::Read>(reader: R) -> io::Result<Vec<u8>> {
    let mut limited = io::Read::take(reader, (MAX_ASSET_BYTES + 1) as u64);
    let mut bytes = Vec::new();
    io::Read::read_to_end(&mut limited, &mut bytes)?;
    Ok(bytes)
}

// Map a validated asset name to its static label for error diagnostics.
fn known_asset_name(name: &str) -> &'static str {
    match name {
        MANIFEST_NAME => MANIFEST_NAME,
        PAYLOAD_NAME => PAYLOAD_NAME,
        _ => "<unknown>",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruzstd::encoding::{compress_to_vec, CompressionLevel};
    use std::io::{Cursor, Read};
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicUsize, Ordering},
    };

    fn fixture_dir() -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "oot-synthetic-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("fixture")).unwrap();
        fs::write(path.join("fixture/manifest.bin"), MANIFEST_BYTES).unwrap();
        fs::write(path.join("fixture/payload.bin"), PAYLOAD_BYTES).unwrap();
        path
    }

    fn good_identity() -> CopyIdentity {
        identity("0400486024DEC000", "v131072", "e0f3ccfa")
    }

    #[test]
    fn loads_authored_directory_into_owned_snapshot() {
        let root = fixture_dir();
        let accepted = read_synthetic_fixture_directory(&good_identity(), &root).unwrap();
        assert_eq!(accepted.manifest(), MANIFEST_BYTES);
        assert_eq!(accepted.payload(), PAYLOAD_BYTES);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rejects_wrong_identity_before_directory_io() {
        let absent = std::env::temp_dir().join("oot-this-fixture-does-not-exist");
        let wrong = identity("0400486024DEC001", "v131072", "e0f3ccfa");
        assert!(matches!(
            read_synthetic_fixture_directory(&wrong, &absent),
            Err(FixtureDirectoryError::Identity(_))
        ));
    }

    #[test]
    fn rejects_missing_nonregular_and_oversized_fixed_files() {
        let root = fixture_dir();
        fs::remove_file(root.join("fixture/payload.bin")).unwrap();
        assert!(matches!(
            read_synthetic_fixture_directory(&good_identity(), &root),
            Err(FixtureDirectoryError::Io { .. })
        ));
        fs::create_dir(root.join("fixture/payload.bin")).unwrap();
        assert!(matches!(
            read_synthetic_fixture_directory(&good_identity(), &root),
            Err(FixtureDirectoryError::InvalidPath { .. })
        ));
        fs::remove_dir(root.join("fixture/payload.bin")).unwrap();
        fs::write(
            root.join("fixture/payload.bin"),
            vec![0; MAX_ASSET_BYTES + 20],
        )
        .unwrap();
        assert!(
            matches!(read_synthetic_fixture_directory(&good_identity(), &root), Err(FixtureDirectoryError::Acceptance(OwnedSyntheticAcceptanceError::Validation(SyntheticAcceptanceError::AssetTooLarge { found, .. }))) if found == MAX_ASSET_BYTES + 1)
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn rejects_linked_fixed_input() {
        use std::os::unix::fs::symlink;
        let root = fixture_dir();
        let real = root.join("fixture/payload.real");
        fs::rename(root.join("fixture/payload.bin"), &real).unwrap();
        symlink(&real, root.join("fixture/payload.bin")).unwrap();
        assert!(matches!(
            read_synthetic_fixture_directory(&good_identity(), &root),
            Err(FixtureDirectoryError::InvalidPath { .. })
        ));
        fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn rejects_linked_root_with_trailing_dot() {
        use std::os::unix::fs::symlink;

        let root = fixture_dir();
        let link = root.join("root-link");
        symlink(&root, &link).unwrap();
        let result = read_synthetic_fixture_directory(&good_identity(), &link.join("."));
        fs::remove_file(link).unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(matches!(
            result,
            Err(FixtureDirectoryError::InvalidPath { .. })
        ));
    }

    #[cfg(windows)]
    #[test]
    fn rejects_junction_at_fixed_fixture_component() {
        let root = fixture_dir();
        let real = root.join("real");
        let junction = root.join("fixture");
        fs::rename(&junction, &real).unwrap();
        let output = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&junction)
            .arg(&real)
            .output()
            .unwrap();
        assert!(output.status.success(), "mklink /J failed: {output:?}");
        let result = read_synthetic_fixture_directory(&good_identity(), &root);
        fs::remove_dir(&junction).unwrap();
        fs::remove_dir_all(root).unwrap();
        assert!(matches!(
            result,
            Err(FixtureDirectoryError::InvalidPath { .. })
        ));
    }

    #[cfg(windows)]
    #[test]
    fn rejects_ambiguous_windows_components_before_io() {
        for raw in [
            r"\\?\C:\base\child/../fixture-root",
            r"\\?\C:\base\D:fixture-root",
            r"\\?\C:\base\fixture-root\.",
        ] {
            assert!(matches!(
                read_synthetic_fixture_directory(&good_identity(), Path::new(raw)),
                Err(FixtureDirectoryError::InvalidPath { .. })
            ));
        }
    }

    fn identity(program: &str, version: &str, build: &str) -> CopyIdentity {
        CopyIdentity::new(program, version, build).unwrap()
    }

    fn fixture<'a>() -> [NamedAsset<'a>; 2] {
        [
            NamedAsset::new(MANIFEST_NAME, MANIFEST_BYTES),
            NamedAsset::new(PAYLOAD_NAME, PAYLOAD_BYTES),
        ]
    }

    fn compressed_fixture() -> [Vec<u8>; 2] {
        [
            compress_to_vec(MANIFEST_BYTES, CompressionLevel::Fastest),
            compress_to_vec(PAYLOAD_BYTES, CompressionLevel::Fastest),
        ]
    }

    fn compressed_assets(frames: &[Vec<u8>; 2]) -> [CompressedNamedAsset<'_>; 2] {
        [
            CompressedNamedAsset::new(MANIFEST_NAME, &frames[0]),
            CompressedNamedAsset::new(PAYLOAD_NAME, &frames[1]),
        ]
    }

    #[test]
    fn decodes_and_accepts_compressed_authored_fixture_into_owned_snapshot() {
        let frames = compressed_fixture();
        let assets = compressed_assets(&frames);
        let accepted = read_compressed_synthetic_fixture(
            &identity("0400486024DEC000", "v131072", "e0f3ccfa"),
            &assets,
        )
        .unwrap();
        assert_eq!(accepted.manifest(), MANIFEST_BYTES);
        assert_eq!(accepted.payload(), PAYLOAD_BYTES);
    }

    #[test]
    fn rejects_invalid_compressed_descriptors_before_decoding() {
        let id = identity("0400486024DEC000", "v131072", "e0f3ccfa");
        let bad = [CompressedNamedAsset::new("unknown", &[1, 2, 3])];
        assert!(matches!(
            read_compressed_synthetic_fixture(&id, &bad),
            Err(OwnedSyntheticAcceptanceError::Validation(
                SyntheticAcceptanceError::UnknownAsset
            ))
        ));
        let wrong = identity("0400486024DEC001", "v131072", "e0f3ccfa");
        let frames = compressed_fixture();
        let assets = compressed_assets(&frames);
        assert!(matches!(
            read_compressed_synthetic_fixture(&wrong, &assets),
            Err(OwnedSyntheticAcceptanceError::Validation(
                SyntheticAcceptanceError::UnsupportedIdentity(_)
            ))
        ));
    }

    #[test]
    fn compressed_fixture_limits_can_only_tighten() {
        let id = identity("0400486024DEC000", "v131072", "e0f3ccfa");
        let frames = compressed_fixture();
        let mut assets = compressed_assets(&frames);
        let tighter = DecodeLimits {
            compressed_bytes: frames[0].len() - 1,
            ..SYNTHETIC_LIMITS
        };
        let error =
            read_compressed_synthetic_fixture_with_limits(&id, &assets, tighter).unwrap_err();
        assert_eq!(
            std::error::Error::source(&error).unwrap().to_string(),
            "compressed frame exceeds configured limit"
        );

        // Repack the small manifest as a raw block with a 256 KiB window.
        let mut wide_frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0, 0x40];
        wide_frame.extend([(MANIFEST_BYTES.len() as u8) << 3 | 1, 0, 0]);
        wide_frame.extend_from_slice(MANIFEST_BYTES);
        assets[0] = CompressedNamedAsset::new(MANIFEST_NAME, &wide_frame);
        let looser = DecodeLimits {
            compressed_bytes: usize::MAX,
            window_bytes: u64::MAX,
            output_bytes: usize::MAX,
        };
        assert!(decode_frame(&wide_frame, looser).is_ok());
        assert!(matches!(
            read_compressed_synthetic_fixture_with_limits(&id, &assets, looser),
            Err(OwnedSyntheticAcceptanceError::Decode {
                name: MANIFEST_NAME,
                ..
            })
        ));
    }

    #[test]
    fn rejects_malformed_oversize_and_wrong_decoded_bytes() {
        let id = identity("0400486024DEC000", "v131072", "e0f3ccfa");
        let frames = compressed_fixture();
        let mut assets = compressed_assets(&frames);
        assets[0] = CompressedNamedAsset::new(MANIFEST_NAME, &[0; 65 * 1024]);
        assert!(matches!(
            read_compressed_synthetic_fixture(&id, &assets),
            Err(OwnedSyntheticAcceptanceError::Decode {
                name: MANIFEST_NAME,
                ..
            })
        ));

        let bad_frame = [
            0x28, 0xb5, 0x2f, 0xfd, 0x20, 3, 0x19, 0, 0, b'x', b'y', b'z',
        ];
        assets[0] = CompressedNamedAsset::new(MANIFEST_NAME, &bad_frame);
        assert!(matches!(
            read_compressed_synthetic_fixture(&id, &assets),
            Err(OwnedSyntheticAcceptanceError::Validation(
                SyntheticAcceptanceError::CorruptAsset(MANIFEST_NAME)
            ))
        ));

        assets[0] = CompressedNamedAsset::new(MANIFEST_NAME, &[0, 1, 2]);
        assert!(matches!(
            read_compressed_synthetic_fixture(&id, &assets),
            Err(OwnedSyntheticAcceptanceError::Decode {
                name: MANIFEST_NAME,
                ..
            })
        ));
    }

    #[test]
    fn accepts_exact_fixture_and_returns_borrowed_bytes() {
        let assets = fixture();
        let accepted = validate_synthetic_fixture(
            &identity("0400486024DEC000", "v131072", "e0f3ccfa"),
            &assets,
        )
        .unwrap();
        assert_eq!(accepted.manifest(), assets[0].bytes());
        assert_eq!(accepted.payload(), assets[1].bytes());
        assert!(std::ptr::eq(
            accepted.manifest().as_ptr(),
            assets[0].bytes().as_ptr()
        ));
        assert_eq!(accepted.asset(MANIFEST_NAME), Some(assets[0].bytes()));
        assert_eq!(accepted.asset("unknown"), None);
    }

    #[test]
    fn token_outlives_temporary_descriptor_array() {
        let accepted = {
            let descriptors = fixture();
            validate_synthetic_fixture(
                &identity("0400486024DEC000", "v131072", "e0f3ccfa"),
                &descriptors,
            )
            .unwrap()
        };
        assert_eq!(accepted.manifest(), MANIFEST_BYTES);
        assert_eq!(accepted.payload(), PAYLOAD_BYTES);
    }

    #[test]
    fn rejects_wrong_identity() {
        let assets = fixture();
        let error = validate_synthetic_fixture(
            &identity("0400486024DEC001", "v131072", "e0f3ccfa"),
            &assets,
        )
        .unwrap_err();
        assert!(matches!(
            error,
            SyntheticAcceptanceError::UnsupportedIdentity(_)
        ));
    }

    #[test]
    fn rejects_missing_unknown_duplicate_oversized_and_corrupt_assets() {
        let id = identity("0400486024DEC000", "v131072", "e0f3ccfa");
        let both = fixture();
        assert!(matches!(
            validate_synthetic_fixture(&id, &both[..1]),
            Err(SyntheticAcceptanceError::MissingAsset(PAYLOAD_NAME))
        ));

        let unknown = [both[0], NamedAsset::new("extra", b"x")];
        assert_eq!(
            validate_synthetic_fixture(&id, &unknown).unwrap_err(),
            SyntheticAcceptanceError::UnknownAsset
        );

        let duplicate = [both[0], both[0]];
        assert_eq!(
            validate_synthetic_fixture(&id, &duplicate).unwrap_err(),
            SyntheticAcceptanceError::DuplicateAsset(MANIFEST_NAME)
        );

        let oversized = [
            both[0],
            NamedAsset::new(PAYLOAD_NAME, &[0; MAX_ASSET_BYTES + 1]),
        ];
        assert!(matches!(
            validate_synthetic_fixture(&id, &oversized),
            Err(SyntheticAcceptanceError::AssetTooLarge { .. })
        ));

        let corrupt = [both[0], NamedAsset::new(PAYLOAD_NAME, b"changed!")];
        assert_eq!(
            validate_synthetic_fixture(&id, &corrupt).unwrap_err(),
            SyntheticAcceptanceError::CorruptAsset(PAYLOAD_NAME)
        );
    }

    #[test]
    fn rejects_count_and_name_bounds_before_asset_scanning() {
        let id = identity("0400486024DEC000", "v131072", "e0f3ccfa");
        let over_count = [
            NamedAsset::new("bad", &[]),
            NamedAsset::new("bad", &[]),
            NamedAsset::new("bad", &[]),
        ];
        assert!(matches!(
            validate_synthetic_fixture(&id, &over_count),
            Err(SyntheticAcceptanceError::TooManyAssets { .. })
        ));
        let over_name = [NamedAsset::new("abcdefghijklmnopqrstuvwxyz1234567", &[])];
        assert!(matches!(
            validate_synthetic_fixture(&id, &over_name),
            Err(SyntheticAcceptanceError::AssetNameTooLong { .. })
        ));
    }

    #[test]
    fn reads_bounded_streams_into_owned_snapshot() {
        let id = identity("0400486024DEC000", "v131072", "e0f3ccfa");
        let mut manifest_source = Cursor::new(MANIFEST_BYTES.to_vec());
        let mut payload_source = Cursor::new(PAYLOAD_BYTES.to_vec());
        let accepted = {
            let mut readers = [
                NamedAssetReader::new(MANIFEST_NAME, &mut manifest_source),
                NamedAssetReader::new(PAYLOAD_NAME, &mut payload_source),
            ];
            read_synthetic_fixture(&id, &mut readers).unwrap()
        };

        manifest_source.get_mut().fill(0);
        payload_source.get_mut().fill(0);
        assert_eq!(accepted.manifest(), MANIFEST_BYTES);
        assert_eq!(accepted.payload(), PAYLOAD_BYTES);
        assert_eq!(accepted.asset(MANIFEST_NAME), Some(MANIFEST_BYTES));
        assert_eq!(accepted.asset(PAYLOAD_NAME), Some(PAYLOAD_BYTES));
        assert_eq!(accepted.asset("unknown"), None);
    }

    #[test]
    fn rejects_truncated_and_oversized_streams() {
        let id = identity("0400486024DEC000", "v131072", "e0f3ccfa");
        let mut short_manifest = Cursor::new(&MANIFEST_BYTES[..MANIFEST_BYTES.len() - 1]);
        let mut payload = Cursor::new(PAYLOAD_BYTES);
        let mut truncated = [
            NamedAssetReader::new(MANIFEST_NAME, &mut short_manifest),
            NamedAssetReader::new(PAYLOAD_NAME, &mut payload),
        ];
        assert!(matches!(
            read_synthetic_fixture(&id, &mut truncated),
            Err(OwnedSyntheticAcceptanceError::Validation(
                SyntheticAcceptanceError::CorruptAsset(MANIFEST_NAME)
            ))
        ));

        struct PanicReader;
        impl Read for PanicReader {
            fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
                panic!("later asset should not be read after oversized input")
            }
        }

        let mut oversized_manifest = Cursor::new(vec![0; MAX_ASSET_BYTES + 100]);
        let mut payload = PanicReader;
        let mut oversized = [
            NamedAssetReader::new(MANIFEST_NAME, &mut oversized_manifest),
            NamedAssetReader::new(PAYLOAD_NAME, &mut payload),
        ];
        assert!(matches!(
            read_synthetic_fixture(&id, &mut oversized),
            Err(OwnedSyntheticAcceptanceError::Validation(
                SyntheticAcceptanceError::AssetTooLarge {
                    name: MANIFEST_NAME,
                    found,
                    maximum
                }
            )) if found == MAX_ASSET_BYTES + 1 && maximum == MAX_ASSET_BYTES
        ));
        assert_eq!(oversized_manifest.position(), (MAX_ASSET_BYTES + 1) as u64);
    }

    #[test]
    fn rejects_invalid_descriptors_and_identity_before_reading() {
        struct PanicReader;
        impl Read for PanicReader {
            fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
                panic!("invalid input should be rejected before reading")
            }
        }

        let id = identity("0400486024DEC000", "v131072", "e0f3ccfa");
        let mut missing_reader = PanicReader;
        let mut missing = [NamedAssetReader::new(MANIFEST_NAME, &mut missing_reader)];
        assert!(matches!(
            read_synthetic_fixture(&id, &mut missing),
            Err(OwnedSyntheticAcceptanceError::Validation(
                SyntheticAcceptanceError::MissingAsset(PAYLOAD_NAME)
            ))
        ));

        let mut count_reader_a = PanicReader;
        let mut count_reader_b = PanicReader;
        let mut count_reader_c = PanicReader;
        let mut over_count = [
            NamedAssetReader::new("one", &mut count_reader_a),
            NamedAssetReader::new("two", &mut count_reader_b),
            NamedAssetReader::new("three", &mut count_reader_c),
        ];
        assert!(matches!(
            read_synthetic_fixture(&id, &mut over_count),
            Err(OwnedSyntheticAcceptanceError::Validation(
                SyntheticAcceptanceError::TooManyAssets { .. }
            ))
        ));

        let mut name_reader = PanicReader;
        let mut long_name = [NamedAssetReader::new(
            "abcdefghijklmnopqrstuvwxyz123456789",
            &mut name_reader,
        )];
        assert!(matches!(
            read_synthetic_fixture(&id, &mut long_name),
            Err(OwnedSyntheticAcceptanceError::Validation(
                SyntheticAcceptanceError::AssetNameTooLong { .. }
            ))
        ));

        let mut duplicate_manifest = PanicReader;
        let mut duplicate_other = PanicReader;
        let mut duplicate = [
            NamedAssetReader::new(MANIFEST_NAME, &mut duplicate_manifest),
            NamedAssetReader::new(MANIFEST_NAME, &mut duplicate_other),
        ];
        assert!(matches!(
            read_synthetic_fixture(&id, &mut duplicate),
            Err(OwnedSyntheticAcceptanceError::Validation(
                SyntheticAcceptanceError::DuplicateAsset(MANIFEST_NAME)
            ))
        ));

        let wrong_id = identity("0400486024DEC001", "v131072", "e0f3ccfa");
        let mut wrong_manifest = PanicReader;
        let mut wrong_payload = PanicReader;
        let mut both = [
            NamedAssetReader::new(MANIFEST_NAME, &mut wrong_manifest),
            NamedAssetReader::new(PAYLOAD_NAME, &mut wrong_payload),
        ];
        assert!(matches!(
            read_synthetic_fixture(&wrong_id, &mut both),
            Err(OwnedSyntheticAcceptanceError::Validation(
                SyntheticAcceptanceError::UnsupportedIdentity(_)
            ))
        ));
    }

    #[test]
    fn reports_stream_io_errors() {
        struct FailingReader;
        impl Read for FailingReader {
            fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::other("synthetic read failure"))
            }
        }

        let id = identity("0400486024DEC000", "v131072", "e0f3ccfa");
        let mut failing = FailingReader;
        let mut payload = Cursor::new(PAYLOAD_BYTES);
        let mut readers = [
            NamedAssetReader::new(MANIFEST_NAME, &mut failing),
            NamedAssetReader::new(PAYLOAD_NAME, &mut payload),
        ];
        let error = read_synthetic_fixture(&id, &mut readers).unwrap_err();
        assert!(matches!(
            error,
            OwnedSyntheticAcceptanceError::Io {
                name: MANIFEST_NAME,
                ..
            }
        ));
        assert_eq!(
            std::error::Error::source(&error).unwrap().to_string(),
            "synthetic read failure"
        );
    }
}
