//! Base-neutral cache key for synthetic staged builds.
//!
//! The key is a SHA-256 digest over a domain tag and length-prefixed fields.
//! It covers the key schema version, the artifact record format version, the
//! fixture identifier, every staged fixture file (fixed relative name and
//! exact bytes), the target triple, the compiler identity, the fixed compiler
//! options and the ABI version. The inputs take no host path: the compiler
//! path, output root and staging directory never reach the key.
//!
//! This module only calculates keys. It does not look up, reuse or skip
//! builds, and it does not change the published `artifact.manifest`.

use sha2::{Digest, Sha256};

/// Version of the cache key encoding. Bump it when the encoding changes.
pub const CACHE_KEY_SCHEMA_VERSION: u32 = 1;

/// Format version written to and accepted from `artifact.manifest`.
pub const ARTIFACT_RECORD_FORMAT_VERSION: u32 = 1;

/// Fixed compiler options, in invocation order. The staged build passes these
/// before the source name, so the key and the real invocation share one list.
pub const COMPILER_OPTIONS: &[&str] = &["-std=c11", "-Wall", "-Wextra", "-Werror", "-O2"];

/// Version of the production cache key encoding. Bump it when the encoding changes.
pub const PRODUCTION_CACHE_KEY_SCHEMA_VERSION: u32 = 1;

/// Pinned ProjectReLink v0.7.9.2 commit SHA-1.
pub const PROJECT_RELINK_PIN_SHA: &str = "16cba0845075868d211c63674156fa37401d852e";

const DOMAIN_TAG: &[u8] = b"oot-build-probe.cache-key";
const PRODUCTION_DOMAIN_TAG: &[u8] = b"oot-build.production-cache-key";

/// A 32-byte cache key. `Display` writes lowercase hex.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct CacheKey([u8; 32]);

impl CacheKey {
    /// Construct a `CacheKey` from raw SHA-256 digest bytes.
    pub(crate) fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Return the raw 32-byte SHA-256 cache key digest.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl std::fmt::Display for CacheKey {
    // Format the cache key as 64 lowercase hexadecimal characters.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&crate::encode_hex(&self.0))
    }
}

impl std::fmt::Debug for CacheKey {
    // Format a compact debug view displaying the lowercase hex digest.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CacheKey({self})")
    }
}

/// The input field that failed validation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheKeyField {
    FixtureId,
    Files,
    FileName,
    Target,
    CompilerIdentity,
    Options,
    Option,
    RelinkPin,
    PatchSeriesDigest,
    CpuBaseline,
    ProductionKey,
}

/// Validation failure for cache key inputs. Values are not echoed, so an
/// error message never repeats a host path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheKeyError {
    Empty(CacheKeyField),
    InvalidCharacter(CacheKeyField),
    PathLike(CacheKeyField),
    DuplicateFileName,
}

impl std::fmt::Display for CacheKeyError {
    // Format the invalid field name without echoing raw input values or host paths.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Empty(field) => write!(f, "cache key field {field:?} is empty"),
            Self::InvalidCharacter(field) => {
                write!(f, "cache key field {field:?} has an unsupported character")
            }
            Self::PathLike(field) => {
                write!(f, "cache key field {field:?} looks like a host path")
            }
            Self::DuplicateFileName => write!(f, "cache key fixture file names repeat"),
        }
    }
}

impl std::error::Error for CacheKeyError {}

/// A staged fixture file: a fixed relative name and its exact bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FixtureFile<'a> {
    pub name: &'a str,
    pub bytes: &'a [u8],
}

/// The exact fixture set that one staged build writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedFixture<'a> {
    pub fixture_id: &'static str,
    /// Relative name of the C source passed to the compiler.
    pub source_name: &'static str,
    /// Every staged file, in write order. The source comes first.
    pub files: Vec<FixtureFile<'a>>,
}

/// Return the fixture files the staged build writes for the plain path
/// (`None`) or the snapshot path. The build writes exactly this set, so a key
/// computed from it covers what gets staged.
pub fn staged_fixture(
    snapshot: Option<&oot_copy::synthetic::OwnedSyntheticAcceptance>,
) -> StagedFixture<'_> {
    match snapshot {
        None => StagedFixture {
            fixture_id: crate::SYNTHETIC_FIXTURE_ID,
            source_name: "fixture.c",
            files: vec![FixtureFile {
                name: "fixture.c",
                bytes: crate::FIXTURE.as_bytes(),
            }],
        },
        Some(snapshot) => StagedFixture {
            fixture_id: crate::SNAPSHOT_FIXTURE_ID,
            source_name: "snapshot.c",
            files: vec![
                FixtureFile {
                    name: "snapshot.c",
                    bytes: crate::SNAPSHOT_FIXTURE.as_bytes(),
                },
                FixtureFile {
                    name: "fixture/manifest.bin",
                    bytes: snapshot.manifest(),
                },
                FixtureFile {
                    name: "fixture/payload.bin",
                    bytes: snapshot.payload(),
                },
            ],
        },
    }
}

/// A validated compiler identity: one version line with no host path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CompilerIdentity(String);

impl CompilerIdentity {
    /// Validate a compiler identity line.
    ///
    /// The line must be printable ASCII. A token (split on whitespace,
    /// parentheses, `=` and `,`) is rejected as path-like if it contains a
    /// backslash, starts with `/`, `~`, `./` or `../`, starts with a drive
    /// letter such as `C:`, or is a `file:` URL. A `/` inside a token is
    /// allowed, so the
    /// `(https://github.com/llvm/llvm-project <sha>)` part of a Clang version
    /// line is kept: it identifies the compiler build.
    pub fn new(line: &str) -> Result<Self, CacheKeyError> {
        validate_identity_text(line, CacheKeyField::CompilerIdentity)?;
        Ok(Self(line.to_owned()))
    }

    /// Build an identity from `cc --version` output. Only the trimmed first
    /// line is kept. Later lines such as `Target:`, `Thread model:` and
    /// `InstalledDir:` are dropped because they can carry host paths.
    pub fn from_version_output(output: &str) -> Result<Self, CacheKeyError> {
        Self::new(output.lines().next().unwrap_or("").trim())
    }

    /// Return the validated compiler identity string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A validated target triple using only `[A-Za-z0-9._-]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct TargetTriple(String);

impl TargetTriple {
    /// Validate a target triple token, rejecting empty strings and unsafe characters.
    pub fn new(triple: &str) -> Result<Self, CacheKeyError> {
        validate_token(triple, CacheKeyField::Target)?;
        Ok(Self(triple.to_owned()))
    }

    /// Build a target from `cc -dumpmachine` output (trimmed first line).
    pub fn from_dumpmachine_output(output: &str) -> Result<Self, CacheKeyError> {
        Self::new(output.lines().next().unwrap_or("").trim())
    }

    /// Return the validated target triple string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A validated CPU baseline token using only `[A-Za-z0-9._-]`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CpuBaseline(String);

impl CpuBaseline {
    /// Validate a CPU baseline identifier, rejecting host paths and invalid characters.
    pub fn new(baseline: &str) -> Result<Self, CacheKeyError> {
        validate_path_free_token(baseline, CacheKeyField::CpuBaseline)?;
        Ok(Self(baseline.to_owned()))
    }

    /// Return the validated CPU baseline token string.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A 32-byte production cache key. `Display` writes lowercase hex.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProductionCacheKey([u8; 32]);

/// Optional upscaling build mode folded into C10 [`ProductionCacheKey`] inputs (`U13`).
///
/// Defaults to [`UpscalingBuildOption::Disabled`], preserving existing cache keys
/// unchanged until an explicit upscaler build hook is enabled.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum UpscalingBuildOption {
    #[default]
    Disabled,
    /// AMD FSR-Vulkan native upscaler build hook (Linux / Windows / Android).
    FsrVulkan,
    /// Apple MetalFX native upscaler build hook (macOS Apple Silicon).
    MetalFx,
}

impl UpscalingBuildOption {
    /// Maps an optional [`oot_contracts::UpscalerCapability`] to its build cache option.
    pub const fn from_capability(capability: Option<oot_contracts::UpscalerCapability>) -> Self {
        match capability {
            None => Self::Disabled,
            Some(oot_contracts::UpscalerCapability::FsrVulkan) => Self::FsrVulkan,
            Some(
                oot_contracts::UpscalerCapability::MetalFxSpatial
                | oot_contracts::UpscalerCapability::MetalFxTemporal,
            ) => Self::MetalFx,
        }
    }

    /// Returns the path-free cache key option token folded into `build_options`, if enabled.
    pub const fn cache_key_token(self) -> Option<&'static str> {
        match self {
            Self::Disabled => None,
            Self::FsrVulkan => Some("OOT_UPSCALER=fsr-vulkan"),
            Self::MetalFx => Some("OOT_UPSCALER=metalfx"),
        }
    }

    /// Returns the scrubbed worker build environment flag for this upscaler mode, if enabled.
    pub const fn worker_env_flag(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Disabled => None,
            Self::FsrVulkan => Some(("RX_VK_FSR_ENABLE", "1")),
            Self::MetalFx => Some(("OOT_METALFX_BUILD", "1")),
        }
    }
}

impl ProductionCacheKey {
    /// Compute a production cache key from validated inputs.
    pub fn compute(inputs: &ProductionCacheKeyInputs<'_>) -> Result<Self, CacheKeyError> {
        compute_production_cache_key(inputs)
    }

    /// Compute a production cache key incorporating an optional U13 upscaler capability
    /// without leaking host paths. Passing `None` yields the exact same key as [`Self::compute`].
    pub fn compute_with_upscaling(
        inputs: &ProductionCacheKeyInputs<'_>,
        upscaling: Option<oot_contracts::UpscalerCapability>,
    ) -> Result<Self, CacheKeyError> {
        inputs.compute_with_upscaling(UpscalingBuildOption::from_capability(upscaling))
    }

    /// Wrap raw 32-byte SHA-256 digest bytes as a `ProductionCacheKey`.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Parse a 64-character lowercase hexadecimal production cache key.
    pub fn from_hex(hex: &str) -> Result<Self, CacheKeyError> {
        validate_lower_hex(hex, 64, CacheKeyField::ProductionKey)?;
        let bytes = crate::decode_hex_32(hex).ok_or(CacheKeyError::InvalidCharacter(
            CacheKeyField::ProductionKey,
        ))?;
        Ok(Self(bytes))
    }

    /// Return the raw 32-byte production cache key digest.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Encode the production cache key as 64 lowercase hexadecimal characters.
    pub fn to_hex(&self) -> String {
        crate::encode_hex(&self.0)
    }
}

impl std::fmt::Display for ProductionCacheKey {
    // Format the production cache key as 64 lowercase hexadecimal characters.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl std::fmt::Debug for ProductionCacheKey {
    // Format a compact debug view displaying the lowercase hex digest.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ProductionCacheKey({self})")
    }
}

/// All inputs to one production build cache key. No field holds a host path.
#[derive(Debug, Clone)]
pub struct ProductionCacheKeyInputs<'a> {
    pub accepted_copy_digest: [u8; 32],
    pub relink_pin: &'a str,
    pub patch_series_digest: &'a str,
    pub compiler: &'a CompilerIdentity,
    pub target: &'a TargetTriple,
    pub cpu_baseline: &'a CpuBaseline,
    pub build_options: &'a [&'a str],
}

impl ProductionCacheKeyInputs<'_> {
    /// Computes the deterministic C10 [`ProductionCacheKey`] with an optional [`UpscalingBuildOption`].
    ///
    /// [`UpscalingBuildOption::Disabled`] preserves the exact baseline key; enabling FSR-Vulkan
    /// or MetalFX appends a validated, path-free option token so cache keys invalidate cleanly.
    pub fn compute_with_upscaling(
        &self,
        upscaling: UpscalingBuildOption,
    ) -> Result<ProductionCacheKey, CacheKeyError> {
        let Some(token) = upscaling.cache_key_token() else {
            return compute_production_cache_key(self);
        };
        let mut options = Vec::with_capacity(self.build_options.len() + 1);
        options.extend_from_slice(self.build_options);
        options.push(token);
        let extended = ProductionCacheKeyInputs {
            accepted_copy_digest: self.accepted_copy_digest,
            relink_pin: self.relink_pin,
            patch_series_digest: self.patch_series_digest,
            compiler: self.compiler,
            target: self.target,
            cpu_baseline: self.cpu_baseline,
            build_options: &options,
        };
        compute_production_cache_key(&extended)
    }
}

/// Compute the deterministic production cache key with the current schema version.
pub fn compute_production_cache_key(
    inputs: &ProductionCacheKeyInputs<'_>,
) -> Result<ProductionCacheKey, CacheKeyError> {
    compute_production_with_schema(PRODUCTION_CACHE_KEY_SCHEMA_VERSION, inputs)
}

/// Encoding, in order (each field length-prefixed as u64 LE; u32 as 4-byte LE):
///
/// production domain tag, schema version, accepted copy digest, relink pin SHA,
/// patch series digest, compiler identity, target triple, CPU baseline,
/// build option count, build option*.
pub(crate) fn compute_production_with_schema(
    schema_version: u32,
    inputs: &ProductionCacheKeyInputs<'_>,
) -> Result<ProductionCacheKey, CacheKeyError> {
    // Re-validate every path-neutral input before hashing so host paths can never
    // leak into the production cache key even via direct struct construction.
    validate_lower_hex(inputs.relink_pin, 40, CacheKeyField::RelinkPin)?;
    validate_lower_hex(
        inputs.patch_series_digest,
        64,
        CacheKeyField::PatchSeriesDigest,
    )?;
    validate_identity_text(inputs.compiler.as_str(), CacheKeyField::CompilerIdentity)?;
    validate_path_free_token(inputs.target.as_str(), CacheKeyField::Target)?;
    validate_path_free_token(inputs.cpu_baseline.as_str(), CacheKeyField::CpuBaseline)?;
    for option in inputs.build_options {
        validate_option(option)?;
    }

    // Hash domain tag and length-prefixed fields in fixed canonical order.
    let mut hasher = Sha256::new();
    put_field(&mut hasher, PRODUCTION_DOMAIN_TAG);
    put_field(&mut hasher, &schema_version.to_le_bytes());
    put_field(&mut hasher, &inputs.accepted_copy_digest);
    put_field(&mut hasher, inputs.relink_pin.as_bytes());
    put_field(&mut hasher, inputs.patch_series_digest.as_bytes());
    put_field(&mut hasher, inputs.compiler.as_str().as_bytes());
    put_field(&mut hasher, inputs.target.as_str().as_bytes());
    put_field(&mut hasher, inputs.cpu_baseline.as_str().as_bytes());
    put_count(&mut hasher, inputs.build_options.len());
    for option in inputs.build_options {
        put_field(&mut hasher, option.as_bytes());
    }
    Ok(ProductionCacheKey(hasher.finalize().into()))
}

/// All inputs to one cache key. No field holds a host path.
#[derive(Debug, Clone)]
pub struct CacheKeyInputs<'a> {
    pub fixture_id: &'a str,
    pub files: &'a [FixtureFile<'a>],
    pub target: &'a TargetTriple,
    pub compiler: &'a CompilerIdentity,
    pub options: &'a [&'a str],
    pub abi_version: u32,
}

/// Compute the cache key with the current schema and record format versions.
pub fn compute_cache_key(inputs: &CacheKeyInputs<'_>) -> Result<CacheKey, CacheKeyError> {
    compute_with_versions(
        CACHE_KEY_SCHEMA_VERSION,
        ARTIFACT_RECORD_FORMAT_VERSION,
        inputs,
    )
}

/// Encoding, in order. Every field is a u64 little-endian byte length followed
/// by the bytes; integers are 4-byte little-endian values; each list is
/// preceded by its u64 little-endian element count:
///
/// domain tag, schema version, record format version, fixture id,
/// file count, (file name, file bytes)*, target, compiler identity,
/// option count, option*, ABI version.
pub(crate) fn compute_with_versions(
    schema_version: u32,
    record_format_version: u32,
    inputs: &CacheKeyInputs<'_>,
) -> Result<CacheKey, CacheKeyError> {
    validate_token(inputs.fixture_id, CacheKeyField::FixtureId)?;
    if inputs.files.is_empty() {
        return Err(CacheKeyError::Empty(CacheKeyField::Files));
    }
    for (index, file) in inputs.files.iter().enumerate() {
        validate_file_name(file.name)?;
        if inputs.files[..index]
            .iter()
            .any(|earlier| earlier.name == file.name)
        {
            return Err(CacheKeyError::DuplicateFileName);
        }
    }
    // Typed values are already valid; re-check in case of future constructors.
    validate_token(inputs.target.as_str(), CacheKeyField::Target)?;
    validate_identity_text(inputs.compiler.as_str(), CacheKeyField::CompilerIdentity)?;
    if inputs.options.is_empty() {
        return Err(CacheKeyError::Empty(CacheKeyField::Options));
    }
    for option in inputs.options {
        validate_option(option)?;
    }

    // Feed length-prefixed fields in canonical schema order so field boundaries
    // cannot collide across variable-length inputs.
    let mut hasher = Sha256::new();
    put_field(&mut hasher, DOMAIN_TAG);
    put_field(&mut hasher, &schema_version.to_le_bytes());
    put_field(&mut hasher, &record_format_version.to_le_bytes());
    put_field(&mut hasher, inputs.fixture_id.as_bytes());
    put_count(&mut hasher, inputs.files.len());
    for file in inputs.files {
        put_field(&mut hasher, file.name.as_bytes());
        put_field(&mut hasher, file.bytes);
    }
    put_field(&mut hasher, inputs.target.as_str().as_bytes());
    put_field(&mut hasher, inputs.compiler.as_str().as_bytes());
    put_count(&mut hasher, inputs.options.len());
    for option in inputs.options {
        put_field(&mut hasher, option.as_bytes());
    }
    put_field(&mut hasher, &inputs.abi_version.to_le_bytes());
    Ok(CacheKey(hasher.finalize().into()))
}

// Write a 64-bit little-endian element or byte count into `hasher`.
fn put_count(hasher: &mut Sha256, count: usize) {
    hasher.update((count as u64).to_le_bytes());
}

// Write a length-prefixed byte slice into `hasher`.
fn put_field(hasher: &mut Sha256, bytes: &[u8]) {
    put_count(hasher, bytes.len());
    hasher.update(bytes);
}

// Return true if `byte` belongs to the path-free token alphabet `[A-Za-z0-9._-]`.
fn is_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')
}

/// Identifiers and target triples: non-empty `[A-Za-z0-9._-]`.
fn validate_token(value: &str, field: CacheKeyField) -> Result<(), CacheKeyError> {
    if value.is_empty() {
        return Err(CacheKeyError::Empty(field));
    }
    if !value.bytes().all(is_token_byte) {
        return Err(CacheKeyError::InvalidCharacter(field));
    }
    Ok(())
}

/// Token that explicitly distinguishes host paths before checking `[A-Za-z0-9._-]`.
fn validate_path_free_token(value: &str, field: CacheKeyField) -> Result<(), CacheKeyError> {
    if value.is_empty() {
        return Err(CacheKeyError::Empty(field));
    }
    if looks_like_host_path(value) || value.bytes().any(|byte| matches!(byte, b'/' | b':' | b'~')) {
        return Err(CacheKeyError::PathLike(field));
    }
    if !value.bytes().all(is_token_byte) {
        return Err(CacheKeyError::InvalidCharacter(field));
    }
    Ok(())
}

/// Exact-length lowercase hexadecimal digest, rejecting host paths and non-hex text.
fn validate_lower_hex(
    value: &str,
    expected_len: usize,
    field: CacheKeyField,
) -> Result<(), CacheKeyError> {
    if value.is_empty() {
        return Err(CacheKeyError::Empty(field));
    }
    if looks_like_host_path(value) || value.bytes().any(|byte| matches!(byte, b'/' | b':' | b'~')) {
        return Err(CacheKeyError::PathLike(field));
    }
    if value.len() != expected_len
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(CacheKeyError::InvalidCharacter(field));
    }
    Ok(())
}

/// Relative fixture names: `/`-separated segments of `[A-Za-z0-9._-]`, with
/// no empty, `.` or `..` segment and no leading `/`.
fn validate_file_name(name: &str) -> Result<(), CacheKeyError> {
    let field = CacheKeyField::FileName;
    if name.is_empty() {
        return Err(CacheKeyError::Empty(field));
    }
    if looks_like_host_path(name) {
        return Err(CacheKeyError::PathLike(field));
    }
    if !name.bytes().all(|byte| is_token_byte(byte) || byte == b'/') {
        return Err(CacheKeyError::InvalidCharacter(field));
    }
    if name
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(CacheKeyError::PathLike(field));
    }
    Ok(())
}

/// Options: `[A-Za-z0-9._=+,-]` only. Without `/`, `:`, `\` or `~` an option
/// cannot carry a path, even after a prefix such as `-I` or `--sysroot=`.
fn validate_option(option: &str) -> Result<(), CacheKeyError> {
    let field = CacheKeyField::Option;
    if option.is_empty() {
        return Err(CacheKeyError::Empty(field));
    }
    if looks_like_host_path(option)
        || option
            .bytes()
            .any(|byte| matches!(byte, b'/' | b':' | b'~'))
    {
        return Err(CacheKeyError::PathLike(field));
    }
    if !option
        .bytes()
        .all(|byte| is_token_byte(byte) || matches!(byte, b'=' | b'+' | b','))
    {
        return Err(CacheKeyError::InvalidCharacter(field));
    }
    Ok(())
}

/// Free text such as a compiler version line: printable ASCII, with no
/// path-like token.
fn validate_identity_text(text: &str, field: CacheKeyField) -> Result<(), CacheKeyError> {
    if text.trim().is_empty() {
        return Err(CacheKeyError::Empty(field));
    }
    if text.contains('\\') {
        return Err(CacheKeyError::PathLike(field));
    }
    if !text
        .bytes()
        .all(|byte| byte == b' ' || byte.is_ascii_graphic())
    {
        return Err(CacheKeyError::InvalidCharacter(field));
    }
    // Split on `=` and `,` too, so `--prefix=/usr` or `x,C:/y` is caught.
    if text
        .split(|c: char| c.is_ascii_whitespace() || matches!(c, '(' | ')' | '=' | ','))
        .any(|token| looks_like_host_path(token) || is_file_url(token))
    {
        return Err(CacheKeyError::PathLike(field));
    }
    Ok(())
}

/// A `file:` URL names a host path.
fn is_file_url(token: &str) -> bool {
    token
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("file:"))
}

/// A backslash, NUL, CR or LF anywhere, or a leading `/`, `~`, `./`, `../`
/// or drive letter (`C:`).
fn looks_like_host_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes
        .iter()
        .any(|byte| matches!(byte, b'\\' | 0 | b'\r' | b'\n'))
        || value.starts_with('/')
        || value.starts_with('~')
        || value.starts_with("./")
        || value.starts_with("../")
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_TARGET: &str = "x86_64-pc-windows-msvc";
    const SAMPLE_COMPILER: &str = "clang version 19.1.0";
    const SAMPLE_ABI: u32 = 1;

    fn target() -> TargetTriple {
        TargetTriple::new(SAMPLE_TARGET).unwrap()
    }

    fn compiler() -> CompilerIdentity {
        CompilerIdentity::new(SAMPLE_COMPILER).unwrap()
    }

    fn key_for(files: &[FixtureFile<'_>]) -> CacheKey {
        key_with(files, &target(), &compiler(), COMPILER_OPTIONS, SAMPLE_ABI)
    }

    fn key_with(
        files: &[FixtureFile<'_>],
        target: &TargetTriple,
        compiler: &CompilerIdentity,
        options: &[&str],
        abi_version: u32,
    ) -> CacheKey {
        compute_cache_key(&CacheKeyInputs {
            fixture_id: crate::SYNTHETIC_FIXTURE_ID,
            files,
            target,
            compiler,
            options,
            abi_version,
        })
        .unwrap()
    }

    fn owned_snapshot() -> oot_copy::synthetic::OwnedSyntheticAcceptance {
        use oot_copy::synthetic::{read_synthetic_fixture, NamedAssetReader};
        let identity = oot_contracts::CopyIdentity::new("0400486024DEC000", "v131072", "e0f3ccfa")
            .expect("supported identity syntax");
        let mut manifest: &[u8] = b"oot-synthetic-fixture-v1\n";
        let mut payload: &[u8] = &[0x4f, 0x4f, 0x54, 0, 1, 0x7f, 0x80, 0xff];
        let mut assets = [
            NamedAssetReader::new("fixture/manifest.bin", &mut manifest),
            NamedAssetReader::new("fixture/payload.bin", &mut payload),
        ];
        read_synthetic_fixture(&identity, &mut assets).expect("authored snapshot fixture")
    }

    #[test]
    fn identical_inputs_give_identical_keys() {
        // The inputs hold no compiler path, output root or staging directory,
        // so separately built inputs on any host give the same key.
        let first_bytes = crate::FIXTURE.as_bytes().to_vec();
        let second_bytes = crate::FIXTURE.as_bytes().to_vec();
        let first = [FixtureFile {
            name: "fixture.c",
            bytes: &first_bytes,
        }];
        let second = [FixtureFile {
            name: "fixture.c",
            bytes: &second_bytes,
        }];
        assert_eq!(key_for(&first), key_for(&first));
        assert_eq!(key_for(&first), key_for(&second));
    }

    #[test]
    fn fixture_changes_change_the_key() {
        let base = key_for(&staged_fixture(None).files);
        let mut flipped = crate::FIXTURE.as_bytes().to_vec();
        flipped[0] ^= 1;
        assert_ne!(
            base,
            key_for(&[FixtureFile {
                name: "fixture.c",
                bytes: &flipped,
            }])
        );
        assert_ne!(
            base,
            key_for(&[FixtureFile {
                name: "renamed.c",
                bytes: crate::FIXTURE.as_bytes(),
            }])
        );
        let added = [
            FixtureFile {
                name: "fixture.c",
                bytes: crate::FIXTURE.as_bytes(),
            },
            FixtureFile {
                name: "fixture/extra.bin",
                bytes: b"",
            },
        ];
        assert_ne!(base, key_for(&added));
        let snapshot = owned_snapshot();
        let full = staged_fixture(Some(&snapshot)).files;
        assert_ne!(key_for(&full), key_for(&full[..2]));
    }

    #[test]
    fn identity_target_options_and_abi_change_the_key() {
        let files = staged_fixture(None).files;
        let base = key_for(&files);
        let other_target = TargetTriple::new("aarch64-linux-android").unwrap();
        assert_ne!(
            base,
            key_with(
                &files,
                &other_target,
                &compiler(),
                COMPILER_OPTIONS,
                SAMPLE_ABI
            )
        );
        let other_compiler = CompilerIdentity::new("clang version 19.1.1").unwrap();
        assert_ne!(
            base,
            key_with(
                &files,
                &target(),
                &other_compiler,
                COMPILER_OPTIONS,
                SAMPLE_ABI
            )
        );
        for index in 0..COMPILER_OPTIONS.len() {
            let mut options = COMPILER_OPTIONS.to_vec();
            let changed = format!("{}x", options[index]);
            options[index] = &changed;
            assert_ne!(
                base,
                key_with(&files, &target(), &compiler(), &options, SAMPLE_ABI)
            );
        }
        let mut reordered = COMPILER_OPTIONS.to_vec();
        reordered.swap(0, 1);
        assert_ne!(
            base,
            key_with(&files, &target(), &compiler(), &reordered, SAMPLE_ABI)
        );
        assert_ne!(
            base,
            key_with(
                &files,
                &target(),
                &compiler(),
                &COMPILER_OPTIONS[..4],
                SAMPLE_ABI
            )
        );
        assert_ne!(
            base,
            key_with(&files, &target(), &compiler(), COMPILER_OPTIONS, 2)
        );
    }

    #[test]
    fn schema_and_record_versions_change_the_key() {
        let files = staged_fixture(None).files;
        let (target, compiler) = (target(), compiler());
        let inputs = CacheKeyInputs {
            fixture_id: crate::SYNTHETIC_FIXTURE_ID,
            files: &files,
            target: &target,
            compiler: &compiler,
            options: COMPILER_OPTIONS,
            abi_version: SAMPLE_ABI,
        };
        let base = compute_cache_key(&inputs).unwrap();
        assert_eq!(
            base,
            compute_with_versions(
                CACHE_KEY_SCHEMA_VERSION,
                ARTIFACT_RECORD_FORMAT_VERSION,
                &inputs
            )
            .unwrap()
        );
        assert_ne!(
            base,
            compute_with_versions(2, ARTIFACT_RECORD_FORMAT_VERSION, &inputs).unwrap()
        );
        assert_ne!(
            base,
            compute_with_versions(CACHE_KEY_SCHEMA_VERSION, 2, &inputs).unwrap()
        );
        let mut other_id = inputs.clone();
        other_id.fixture_id = crate::SNAPSHOT_FIXTURE_ID;
        assert_ne!(base, compute_cache_key(&other_id).unwrap());
    }

    #[test]
    fn field_boundaries_are_unambiguous() {
        // Move one byte from a file name into its bytes.
        let a = [FixtureFile {
            name: "ab",
            bytes: b"c",
        }];
        let b = [FixtureFile {
            name: "a",
            bytes: b"bc",
        }];
        assert_ne!(key_for(&a), key_for(&b));
        // Move one byte between adjacent files.
        let a = [
            FixtureFile {
                name: "one",
                bytes: b"xy",
            },
            FixtureFile {
                name: "two",
                bytes: b"z",
            },
        ];
        let b = [
            FixtureFile {
                name: "one",
                bytes: b"x",
            },
            FixtureFile {
                name: "two",
                bytes: b"yz",
            },
        ];
        assert_ne!(key_for(&a), key_for(&b));
        // Move one byte between adjacent options.
        let files = staged_fixture(None).files;
        assert_ne!(
            key_with(&files, &target(), &compiler(), &["-ab", "-c"], SAMPLE_ABI),
            key_with(&files, &target(), &compiler(), &["-a", "b-c"], SAMPLE_ABI)
        );
        // Move one byte between the target and the compiler identity.
        assert_ne!(
            key_with(
                &files,
                &TargetTriple::new("x86_64a").unwrap(),
                &CompilerIdentity::new("b").unwrap(),
                COMPILER_OPTIONS,
                SAMPLE_ABI
            ),
            key_with(
                &files,
                &TargetTriple::new("x86_64").unwrap(),
                &CompilerIdentity::new("ab").unwrap(),
                COMPILER_OPTIONS,
                SAMPLE_ABI
            )
        );
    }

    #[test]
    fn golden_key_for_bundled_synthetic_fixture() {
        assert!(
            !crate::FIXTURE.contains('\r'),
            "fixtures/synthetic.c must be checked out with LF line endings"
        );
        let key = key_for(&staged_fixture(None).files);
        // Independently reproducible: SHA-256 over the documented encoding.
        assert_eq!(
            key.to_string(),
            "cefbbb5eec915f54c4ce2c369a1687ccb9c717a1e4c552e350bfb696e2f8f398"
        );
        assert_eq!(key.to_string().len(), 64);
    }

    #[test]
    fn staged_fixture_matches_what_the_build_writes() {
        let plain = staged_fixture(None);
        assert_eq!(plain.fixture_id, crate::SYNTHETIC_FIXTURE_ID);
        assert_eq!(plain.source_name, "fixture.c");
        assert_eq!(
            plain.files,
            [FixtureFile {
                name: "fixture.c",
                bytes: crate::FIXTURE.as_bytes()
            }]
        );
        let snapshot = owned_snapshot();
        let staged = staged_fixture(Some(&snapshot));
        assert_eq!(staged.fixture_id, crate::SNAPSHOT_FIXTURE_ID);
        assert_eq!(staged.source_name, "snapshot.c");
        let names: Vec<_> = staged.files.iter().map(|file| file.name).collect();
        assert_eq!(
            names,
            ["snapshot.c", "fixture/manifest.bin", "fixture/payload.bin"]
        );
        assert_eq!(staged.files[1].bytes, snapshot.manifest());
        assert_eq!(staged.files[2].bytes, snapshot.payload());
        // The compiled source is the first keyed file, so its name is keyed.
        for fixture in [&plain, &staged] {
            assert_eq!(fixture.files[0].name, fixture.source_name);
        }
    }

    #[test]
    fn host_paths_are_rejected() {
        for target in ["", "C:\\cc", "/usr/bin", "x86_64 linux", "x86_64/linux"] {
            assert!(TargetTriple::new(target).is_err(), "{target:?}");
        }
        for line in [
            "",
            "   ",
            "clang C:\\LLVM\\bin",
            "clang version 19 /usr/bin/clang",
            "clang (C:/LLVM/bin)",
            "clang ~/bin/clang",
            "clang ../bin/clang",
            "clang\tversion",
            "clang version 19\u{e9}",
            "clang \\\\server\\share",
            "clang //server/share",
            "clang C:foo",
            "clang version 19 (prefix=/opt/llvm)",
            "clang version 19 (built,C:/llvm)",
            "clang version 19 (file:///opt/llvm abc123)",
            "clang version 19 (FILE://host/llvm abc123)",
        ] {
            assert!(CompilerIdentity::new(line).is_err(), "{line:?}");
        }
        assert_eq!(
            CompilerIdentity::new("cc D:\\tools"),
            Err(CacheKeyError::PathLike(CacheKeyField::CompilerIdentity))
        );
        let (target, compiler) = (target(), compiler());
        let check = |name: &str, options: &[&str]| {
            compute_cache_key(&CacheKeyInputs {
                fixture_id: crate::SYNTHETIC_FIXTURE_ID,
                files: &[FixtureFile { name, bytes: b"x" }],
                target: &target,
                compiler: &compiler,
                options,
                abi_version: SAMPLE_ABI,
            })
        };
        for name in [
            "/fixture.c",
            "C:fixture.c",
            "c:/fixture.c",
            "fixture\\a.c",
            "../fixture.c",
            "fixture/../a.c",
            "fixture//a.c",
            "./fixture.c",
            "fixture/",
            "fixture\0.c",
            "fixture\n.c",
            "fixture\r.c",
        ] {
            assert!(
                matches!(
                    check(name, COMPILER_OPTIONS),
                    Err(CacheKeyError::PathLike(CacheKeyField::FileName))
                ),
                "{name:?}"
            );
        }
        assert_eq!(
            check("", COMPILER_OPTIONS),
            Err(CacheKeyError::Empty(CacheKeyField::FileName))
        );
        assert_eq!(
            check("fixture a.c", COMPILER_OPTIONS),
            Err(CacheKeyError::InvalidCharacter(CacheKeyField::FileName))
        );
        assert!(check("fixture/manifest.bin", COMPILER_OPTIONS).is_ok());
        for option in [
            "-IC:\\inc",
            "/O2",
            "C:/inc",
            "-I /usr",
            "",
            "-I/usr/include",
            "-IC:/inc",
            "--sysroot=/opt/sdk",
            "-I~/inc",
            "-I\\\\server\\inc",
        ] {
            assert!(check("fixture.c", &[option]).is_err(), "{option:?}");
        }
        assert!(check(
            "fixture.c",
            &["-march=armv8-a+crc", "-DX=1", "-Wl,--gc-sections"]
        )
        .is_ok());
        assert_eq!(
            check("fixture.c", &[]),
            Err(CacheKeyError::Empty(CacheKeyField::Options))
        );
        let duplicate = compute_cache_key(&CacheKeyInputs {
            fixture_id: crate::SYNTHETIC_FIXTURE_ID,
            files: &[
                FixtureFile {
                    name: "a.c",
                    bytes: b"1",
                },
                FixtureFile {
                    name: "a.c",
                    bytes: b"2",
                },
            ],
            target: &target,
            compiler: &compiler,
            options: COMPILER_OPTIONS,
            abi_version: SAMPLE_ABI,
        });
        assert_eq!(duplicate, Err(CacheKeyError::DuplicateFileName));
        let no_files = compute_cache_key(&CacheKeyInputs {
            fixture_id: crate::SYNTHETIC_FIXTURE_ID,
            files: &[],
            target: &target,
            compiler: &compiler,
            options: COMPILER_OPTIONS,
            abi_version: SAMPLE_ABI,
        });
        assert_eq!(no_files, Err(CacheKeyError::Empty(CacheKeyField::Files)));
        let bad_id = compute_cache_key(&CacheKeyInputs {
            fixture_id: "C:\\id",
            files: &staged_fixture(None).files,
            target: &target,
            compiler: &compiler,
            options: COMPILER_OPTIONS,
            abi_version: SAMPLE_ABI,
        });
        assert_eq!(
            bad_id,
            Err(CacheKeyError::InvalidCharacter(CacheKeyField::FixtureId))
        );
    }

    #[test]
    fn version_output_keeps_only_the_first_line() {
        let windows = "clang version 19.1.0 (https://github.com/llvm/llvm-project.git abc123)\r\n\
                       Target: x86_64-pc-windows-msvc\r\n\
                       Thread model: posix\r\n\
                       InstalledDir: C:\\Program Files\\LLVM\\bin\r\n";
        assert_eq!(
            CompilerIdentity::from_version_output(windows)
                .unwrap()
                .as_str(),
            "clang version 19.1.0 (https://github.com/llvm/llvm-project.git abc123)"
        );
        let unix = "clang version 23.1.5\nTarget: x86_64-unknown-linux-gnu\n\
                    Thread model: posix\nInstalledDir: /usr/bin\n";
        assert_eq!(
            CompilerIdentity::from_version_output(unix)
                .unwrap()
                .as_str(),
            "clang version 23.1.5"
        );
        for line in [
            "gcc (Ubuntu 13.2.0-23ubuntu4) 13.2.0\nCopyright (C) 2023\n",
            "Apple clang version 15.0.0 (clang-1500.3.9.4)\n",
            "clang version 23.1.5 (https://github.com/llvm/llvm-project 0123456789abcdef0123456789abcdef01234567)\n",
            "gcc.exe (Rev2, Built by MSYS2 project) 13.2.0\n",
            "Ubuntu clang version 18.1.3 (1ubuntu1)\n",
        ] {
            assert!(
                CompilerIdentity::from_version_output(line).is_ok(),
                "{line:?}"
            );
        }
        assert!(CompilerIdentity::from_version_output("").is_err());
        assert!(CompilerIdentity::from_version_output("\nclang version 19\n").is_err());
        assert_eq!(
            TargetTriple::from_dumpmachine_output("x86_64-pc-windows-msvc\r\n")
                .unwrap()
                .as_str(),
            "x86_64-pc-windows-msvc"
        );
    }

    #[test]
    fn display_is_lowercase_hex() {
        let key = CacheKey([0xab; 32]);
        assert_eq!(key.to_string(), "ab".repeat(32));
        assert_eq!(format!("{key:?}"), format!("CacheKey({})", "ab".repeat(32)));
        assert_eq!(key.as_bytes(), &[0xab; 32]);
    }

    const SAMPLE_PATCH_SERIES_DIGEST: &str =
        "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    const SAMPLE_ACCEPTED_DIGEST: [u8; 32] = [0x42; 32];
    const SAMPLE_BUILD_OPTIONS: &[&str] = &["RX_RELEASE=1", "-O2", "-march=x86-64-v3"];

    fn sample_cpu() -> CpuBaseline {
        CpuBaseline::new("x86-64-v3").unwrap()
    }

    fn sample_production_key() -> ProductionCacheKey {
        let target = TargetTriple::new("x86_64-unknown-linux-gnu").unwrap();
        let compiler = CompilerIdentity::new(
            "clang version 22.1.8 (https://github.com/llvm/llvm-project abc)",
        )
        .unwrap();
        let cpu = sample_cpu();
        ProductionCacheKey::compute(&ProductionCacheKeyInputs {
            accepted_copy_digest: SAMPLE_ACCEPTED_DIGEST,
            relink_pin: PROJECT_RELINK_PIN_SHA,
            patch_series_digest: SAMPLE_PATCH_SERIES_DIGEST,
            compiler: &compiler,
            target: &target,
            cpu_baseline: &cpu,
            build_options: SAMPLE_BUILD_OPTIONS,
        })
        .unwrap()
    }

    #[test]
    fn production_identical_inputs_give_identical_keys_and_lowercase_hex() {
        let a = sample_production_key();
        let b = sample_production_key();
        assert_eq!(a, b);
        let hex = a.to_string();
        assert_eq!(hex.len(), 64);
        assert_eq!(a.to_hex(), hex);
        assert!(hex
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
        assert_eq!(format!("{a:?}"), format!("ProductionCacheKey({hex})"));
    }

    #[test]
    fn production_every_input_field_changes_the_key() {
        let target = TargetTriple::new("x86_64-unknown-linux-gnu").unwrap();
        let compiler = CompilerIdentity::new(
            "clang version 22.1.8 (https://github.com/llvm/llvm-project abc)",
        )
        .unwrap();
        let cpu = sample_cpu();
        let base_inputs = ProductionCacheKeyInputs {
            accepted_copy_digest: SAMPLE_ACCEPTED_DIGEST,
            relink_pin: PROJECT_RELINK_PIN_SHA,
            patch_series_digest: SAMPLE_PATCH_SERIES_DIGEST,
            compiler: &compiler,
            target: &target,
            cpu_baseline: &cpu,
            build_options: SAMPLE_BUILD_OPTIONS,
        };
        let base = compute_production_cache_key(&base_inputs).unwrap();

        let mut changed_copy = base_inputs.clone();
        changed_copy.accepted_copy_digest[0] ^= 1;
        assert_ne!(base, compute_production_cache_key(&changed_copy).unwrap());

        let mut changed_pin = base_inputs.clone();
        changed_pin.relink_pin = "0000000000000000000000000000000000000000";
        assert_ne!(base, compute_production_cache_key(&changed_pin).unwrap());

        let mut changed_patch = base_inputs.clone();
        changed_patch.patch_series_digest =
            "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
        assert_ne!(base, compute_production_cache_key(&changed_patch).unwrap());

        let other_compiler = CompilerIdentity::new("clang version 22.1.9").unwrap();
        let mut changed_compiler = base_inputs.clone();
        changed_compiler.compiler = &other_compiler;
        assert_ne!(
            base,
            compute_production_cache_key(&changed_compiler).unwrap()
        );

        let other_target = TargetTriple::new("aarch64-linux-android").unwrap();
        let mut changed_target = base_inputs.clone();
        changed_target.target = &other_target;
        assert_ne!(base, compute_production_cache_key(&changed_target).unwrap());

        let other_cpu = CpuBaseline::new("armv8-a").unwrap();
        let mut changed_cpu = base_inputs.clone();
        changed_cpu.cpu_baseline = &other_cpu;
        assert_ne!(base, compute_production_cache_key(&changed_cpu).unwrap());

        let mut changed_opts = base_inputs.clone();
        changed_opts.build_options = &["RX_RELEASE=1", "-O3", "-march=x86-64-v3"];
        assert_ne!(base, compute_production_cache_key(&changed_opts).unwrap());

        let mut reordered_opts = base_inputs.clone();
        reordered_opts.build_options = &["-O2", "RX_RELEASE=1", "-march=x86-64-v3"];
        assert_ne!(base, compute_production_cache_key(&reordered_opts).unwrap());

        let mut empty_opts = base_inputs.clone();
        empty_opts.build_options = &[];
        assert_ne!(base, compute_production_cache_key(&empty_opts).unwrap());

        assert_ne!(
            base,
            compute_production_with_schema(2, &base_inputs).unwrap()
        );
    }

    #[test]
    fn production_field_boundaries_are_unambiguous() {
        let compiler = CompilerIdentity::new("clang").unwrap();
        let make = |target: &str, cpu: &str, opts: &[&str]| {
            let t = TargetTriple::new(target).unwrap();
            let c = CpuBaseline::new(cpu).unwrap();
            compute_production_cache_key(&ProductionCacheKeyInputs {
                accepted_copy_digest: SAMPLE_ACCEPTED_DIGEST,
                relink_pin: PROJECT_RELINK_PIN_SHA,
                patch_series_digest: SAMPLE_PATCH_SERIES_DIGEST,
                compiler: &compiler,
                target: &t,
                cpu_baseline: &c,
                build_options: opts,
            })
            .unwrap()
        };
        assert_ne!(
            make("x86_64a", "v3", &["-ab", "-c"]),
            make("x86_64", "av3", &["-ab", "-c"])
        );
        assert_ne!(
            make("x86_64", "v3", &["-ab", "-c"]),
            make("x86_64", "v3", &["-a", "b-c"])
        );
    }

    #[test]
    fn production_host_paths_and_invalid_inputs_are_rejected() {
        for bad_cpu in [
            "/usr/bin", "C:\\cpu", "../avx2", "~/avx2", "avx2/foo", "avx2:foo",
        ] {
            assert_eq!(
                CpuBaseline::new(bad_cpu),
                Err(CacheKeyError::PathLike(CacheKeyField::CpuBaseline)),
                "{bad_cpu:?}"
            );
        }
        assert_eq!(
            CpuBaseline::new(""),
            Err(CacheKeyError::Empty(CacheKeyField::CpuBaseline))
        );
        assert_eq!(
            CpuBaseline::new("avx2 v3"),
            Err(CacheKeyError::InvalidCharacter(CacheKeyField::CpuBaseline))
        );

        let target = TargetTriple::new("x86_64-unknown-linux-gnu").unwrap();
        let compiler = CompilerIdentity::new("clang version 22.1.8").unwrap();
        let cpu = sample_cpu();
        let base = ProductionCacheKeyInputs {
            accepted_copy_digest: SAMPLE_ACCEPTED_DIGEST,
            relink_pin: PROJECT_RELINK_PIN_SHA,
            patch_series_digest: SAMPLE_PATCH_SERIES_DIGEST,
            compiler: &compiler,
            target: &target,
            cpu_baseline: &cpu,
            build_options: SAMPLE_BUILD_OPTIONS,
        };

        for bad_pin in [
            "/tmp/pin",
            "C:\\pin",
            "~/pin",
            "../pin",
            "16cba0845075868d211c63674156fa37401d852e/x",
        ] {
            let mut inputs = base.clone();
            inputs.relink_pin = bad_pin;
            assert_eq!(
                compute_production_cache_key(&inputs),
                Err(CacheKeyError::PathLike(CacheKeyField::RelinkPin))
            );
        }
        for bad_hex_pin in [
            "16cba0845075868d211c63674156fa37401d852",
            "16CBA0845075868D211C63674156FA37401D852E",
            "zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
        ] {
            let mut inputs = base.clone();
            inputs.relink_pin = bad_hex_pin;
            assert_eq!(
                compute_production_cache_key(&inputs),
                Err(CacheKeyError::InvalidCharacter(CacheKeyField::RelinkPin))
            );
        }

        let mut bad_series = base.clone();
        bad_series.patch_series_digest = "/etc/passwd";
        assert_eq!(
            compute_production_cache_key(&bad_series),
            Err(CacheKeyError::PathLike(CacheKeyField::PatchSeriesDigest))
        );

        let mut bad_opt = base.clone();
        bad_opt.build_options = &["-I/usr/include"];
        assert_eq!(
            compute_production_cache_key(&bad_opt),
            Err(CacheKeyError::PathLike(CacheKeyField::Option))
        );
    }

    #[test]
    fn golden_production_cache_key() {
        let mut expected = Sha256::new();
        let push = |h: &mut Sha256, bytes: &[u8]| {
            h.update((bytes.len() as u64).to_le_bytes());
            h.update(bytes);
        };
        push(&mut expected, b"oot-build.production-cache-key");
        push(&mut expected, &1u32.to_le_bytes());
        push(&mut expected, &SAMPLE_ACCEPTED_DIGEST);
        push(&mut expected, b"16cba0845075868d211c63674156fa37401d852e");
        push(&mut expected, SAMPLE_PATCH_SERIES_DIGEST.as_bytes());
        push(
            &mut expected,
            b"clang version 22.1.8 (https://github.com/llvm/llvm-project abc)",
        );
        push(&mut expected, b"x86_64-unknown-linux-gnu");
        push(&mut expected, b"x86-64-v3");
        expected.update((3u64).to_le_bytes());
        push(&mut expected, b"RX_RELEASE=1");
        push(&mut expected, b"-O2");
        push(&mut expected, b"-march=x86-64-v3");
        let expected_hex = crate::encode_hex(&expected.finalize());

        let key = sample_production_key();
        assert_eq!(key.to_string(), expected_hex);
        assert_eq!(
            key.to_string(),
            "3d4fa480c831f426b396b410cd198cb363d3adf8334c25a069c2dbf4dd224cdf"
        );
    }

    #[test]
    fn production_key_hex_round_trips_and_rejects_invalid() {
        let key = sample_production_key();
        let hex = key.to_hex();
        assert_eq!(ProductionCacheKey::from_hex(&hex).unwrap(), key);
        assert_eq!(
            ProductionCacheKey::from_hex(&hex.to_uppercase()),
            Err(CacheKeyError::InvalidCharacter(
                CacheKeyField::ProductionKey
            ))
        );
        assert_eq!(
            ProductionCacheKey::from_hex(""),
            Err(CacheKeyError::Empty(CacheKeyField::ProductionKey))
        );
        assert_eq!(
            ProductionCacheKey::from_hex("/etc/passwd"),
            Err(CacheKeyError::PathLike(CacheKeyField::ProductionKey))
        );
    }

    #[test]
    fn upscaling_build_option_invalidates_production_cache_key_without_host_paths() {
        let target = TargetTriple::new("x86_64-unknown-linux-gnu").unwrap();
        let compiler = CompilerIdentity::new(
            "clang version 22.1.8 (https://github.com/llvm/llvm-project abc)",
        )
        .unwrap();
        let cpu = sample_cpu();
        let inputs = ProductionCacheKeyInputs {
            accepted_copy_digest: SAMPLE_ACCEPTED_DIGEST,
            relink_pin: PROJECT_RELINK_PIN_SHA,
            patch_series_digest: SAMPLE_PATCH_SERIES_DIGEST,
            compiler: &compiler,
            target: &target,
            cpu_baseline: &cpu,
            build_options: SAMPLE_BUILD_OPTIONS,
        };

        let baseline = compute_production_cache_key(&inputs).unwrap();
        let disabled = inputs
            .compute_with_upscaling(UpscalingBuildOption::default())
            .unwrap();
        assert_eq!(disabled, baseline);

        let fsr = inputs
            .compute_with_upscaling(UpscalingBuildOption::FsrVulkan)
            .unwrap();
        let metalfx = inputs
            .compute_with_upscaling(UpscalingBuildOption::MetalFx)
            .unwrap();
        assert_ne!(fsr, baseline);
        assert_ne!(metalfx, baseline);
        assert_ne!(fsr, metalfx);

        assert_eq!(
            ProductionCacheKey::compute_with_upscaling(
                &inputs,
                Some(oot_contracts::UpscalerCapability::FsrVulkan),
            )
            .unwrap(),
            fsr
        );
        assert_eq!(
            ProductionCacheKey::compute_with_upscaling(
                &inputs,
                Some(oot_contracts::UpscalerCapability::MetalFxSpatial),
            )
            .unwrap(),
            metalfx
        );
    }
}
