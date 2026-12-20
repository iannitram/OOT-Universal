// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
// Copyright (c) 2026 seedds
// Adapted from seedds/nxnative dm/gfx/tools/dmsh_mtlcache.py,
// dm/ios/tools/ios_metal.py, dm/tools/vol_space.py, and dm/mac/pack_app.py at
// 6304ee3c50f92b400dc1fc8dd4e2c35950b70c69. See licenses/nxnative-MIT.txt.
//! Deterministic Apple Metal compiler flags, SHA-256 cache-key canonicalizer,
//! scratch filesystem & 2 GiB free-space verifier, and symlinkless `.app`
//! bundle layout auditor.
//!
//! ## Remaining / Implementation Guide (`U07`, `U13`, `M12`, `M13`, `M16`)
//! - **Implemented today:** Pure-Rust deterministic `metal -c` flag generation, host-path-free
//!   SHA-256 `MetalCacheKey` canonicalization, validated `U07` Metal runtime environment
//!   assembly ([`MetalRuntimeConfig`] / [`build_metal_runtime_env`]), 2 GiB APFS scratch-volume
//!   assessment, and symlinkless macOS `.app` bundle auditing (`nxnative`).
//! - **Missing:**
//!   1. **Native Rust Metal backend execution (`U07`, `M12`):** Implement the live Metal
//!      renderer crate/module (SPIR-V -> MSL / `.air` / `.metallib` translation & pipeline
//!      caching keyed by `MetalCacheKey`, command buffer encoding, resource hazard tracking,
//!      and `CAMetalLayer` presentation for macOS).
//!   2. **MetalFX upscaling integration (`U13`, `M13`):** Wire `MTLFXSpatialScaler` /
//!      `MTLFXTemporalScaler` into the Apple Metal render graph behind the `U13` upscaler
//!      settings contract.
//!   3. **Hardware acceptance (`M16`):** Prove first frame and 60 FPS presentation on
//!      Apple Silicon macOS (no Rosetta).
//! - **Invariants to preserve:** `R28`/`M10` (reject all forbidden ROM/key/save extensions
//!   and scrub `InstalledDir:`/`Target:` from cache keys), `#![forbid(unsafe_code)]` in this
//!   planning/auditing module (isolate Objective-C/Metal FFI in a dedicated backend crate).

use std::collections::BTreeSet;
use std::fmt;
use std::path::{Component, Path, PathBuf};

/// Format tag hashed into every Metal compiled-library cache identity.
pub const METAL_CACHE_FORMAT_TAG: &str = "oot_mtlcache_v1";

/// Deterministic core Metal compiler flags adapted from `nxnative`.
pub const DETERMINISTIC_METAL_FLAGS: [&str; 4] = [
    "-O1",
    "-fmetal-math-mode=relaxed",
    "-fpreserve-invariance",
    "-fwrapv",
];

/// Minimum scratch free-space floor (`2 GiB` = `2,147,483,648` bytes).
pub const MIN_SCRATCH_FREE_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Maximum directory entries visited during a macOS `.app` bundle audit.
pub const MAX_MACOS_BUNDLE_ENTRIES: usize = 4_096;

/// Maximum directory depth visited during a macOS `.app` bundle audit.
pub const MAX_MACOS_BUNDLE_DEPTH: usize = 12;

/// Required directories inside a portable symlinkless macOS `.app` bundle.
pub const REQUIRED_MACOS_BUNDLE_DIRS: [&str; 3] = [
    "Contents/MacOS",
    "Contents/Frameworks",
    "Contents/Resources",
];

/// Required metadata plist inside a portable symlinkless macOS `.app` bundle.
pub const REQUIRED_MACOS_INFO_PLIST: &str = "Contents/Info.plist";

/// Forbidden game container, ROM, key, or user-save extensions.
const FORBIDDEN_EXTS: [&str; 14] = [
    "nsp", "nsz", "xci", "xcz", "nca", "nro", "nso", "nacp", "npdm", "tik", "cert", "keys", "key",
    "sav",
];

/// Forbidden exact lowercase filenames barred from macOS `.app` bundles.
const FORBIDDEN_FILES: [&str; 7] = [
    "prod.keys",
    "title.keys",
    "dev.keys",
    "console.keys",
    "romfs.img",
    "romfs.bin",
    "firmware.zip",
];

/// Apple GPU family identifier folded into Metal shader cache keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum AppleGpuFamily {
    /// Apple GPU Family 7 (M1 baseline).
    Apple7,
    /// Apple GPU Family 8 (M2).
    Apple8,
    /// Apple GPU Family 9 (M3 / M4 and newer).
    Apple9,
}

impl AppleGpuFamily {
    /// Canonical lowercase identifier embedded in deterministic cache keys.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Apple7 => "apple7",
            Self::Apple8 => "apple8",
            Self::Apple9 => "apple9",
        }
    }
}

/// Target Apple SDK and deployment floor for Metal compilation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppleMetalTarget {
    /// macOS SDK (`macosx`) with `-mmacosx-version-min=<min_version>`.
    MacOs {
        /// Minimum macOS deployment target.
        min_version: String,
        /// Target Apple GPU family.
        gpu_family: AppleGpuFamily,
    },
}

impl AppleMetalTarget {
    /// Returns the Xcode `-sdk` name for this target.
    pub fn sdk_name(&self) -> &'static str {
        match self {
            Self::MacOs { .. } => "macosx",
        }
    }

    /// Returns the target Apple GPU family.
    pub fn gpu_family(&self) -> AppleGpuFamily {
        match self {
            Self::MacOs { gpu_family, .. } => *gpu_family,
        }
    }

    /// Builds the deterministic `metal -c` flag vector for this target.
    pub fn compile_flags(&self) -> Vec<String> {
        let Self::MacOs { min_version, .. } = self;
        vec![
            "-c".to_owned(),
            DETERMINISTIC_METAL_FLAGS[0].to_owned(),
            format!("-mmacosx-version-min={min_version}"),
            DETERMINISTIC_METAL_FLAGS[1].to_owned(),
            DETERMINISTIC_METAL_FLAGS[2].to_owned(),
            DETERMINISTIC_METAL_FLAGS[3].to_owned(),
        ]
    }
}

/// Canonicalized Metal shader cache identity and SHA-256 hex digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetalCacheKey {
    /// Canonical host-independent descriptor text before hashing.
    pub canonical_record: String,
    /// Lowercase 64-character SHA-256 hex digest of `canonical_record`.
    pub sha256_hex: String,
}

/// Strips host-specific `InstalledDir:` and `Target:` lines from `metal --version` output.
pub fn scrub_metal_toolchain_version(raw_version_text: &str) -> String {
    raw_version_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("InstalledDir:") && !l.starts_with("Target:"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Computes a deterministic [`MetalCacheKey`] over toolchain version, target OS/GPU, and flags.
pub fn canonicalize_metal_cache_key(
    raw_toolchain_version: &str,
    sdk_version: &str,
    sdk_build: &str,
    target: &AppleMetalTarget,
    extra_flags: &[&str],
) -> MetalCacheKey {
    let mut flags = target.compile_flags();
    for &extra in extra_flags {
        let t = extra.trim();
        if !t.is_empty() && !flags.iter().any(|f| f == t) {
            flags.push(t.to_owned());
        }
    }
    let canonical_record = format!(
        "format={METAL_CACHE_FORMAT_TAG}\nsdk={}\nsdk_version={}\nsdk_build={}\ngpu={}\nflags={}\ntoolchain={}",
        target.sdk_name(),
        sdk_version.trim(),
        sdk_build.trim(),
        target.gpu_family().as_str(),
        flags.join(" "),
        scrub_metal_toolchain_version(raw_toolchain_version),
    );
    let sha256_hex = hex_encode_lower(&sha256_bytes(canonical_record.as_bytes()));
    MetalCacheKey {
        canonical_record,
        sha256_hex,
    }
}

/// Environment variable naming the active Apple Metal renderer backend (`U07`).
pub const ENV_METAL_BACKEND: &str = "OOT_METAL_BACKEND";

/// Environment variable pointing to the validated Metal shader/pipeline cache directory (`U07`).
pub const ENV_METAL_CACHE_DIR: &str = "OOT_METAL_CACHE_DIR";

/// Environment variable carrying the 64-hex deterministic [`MetalCacheKey`] digest (`U07`).
pub const ENV_METAL_CACHE_KEY: &str = "OOT_METAL_CACHE_KEY";

/// Environment variable carrying deterministic `metal -c` compile flags (`U07`).
pub const ENV_METAL_COMPILE_FLAGS: &str = "OOT_METAL_COMPILE_FLAGS";

/// Apple Metal HUD toggle forced off (`0`) for deterministic frame pacing.
pub const ENV_MTL_HUD_ENABLED: &str = "MTL_HUD_ENABLED";

/// Apple Metal API validation wrapper switch emitted only when `validation_layer` is enabled.
pub const ENV_METAL_DEVICE_WRAPPER_TYPE: &str = "METAL_DEVICE_WRAPPER_TYPE";

/// Default Apple Metal backend identifier exported via [`ENV_METAL_BACKEND`].
pub const DEFAULT_METAL_BACKEND_NAME: &str = "metal";

/// Maximum byte length accepted for [`MetalRuntimeConfig::cache_dir`].
pub const MAX_METAL_ENV_PATH_BYTES: usize = 4096;

/// Path-free validation failure returned by [`build_metal_runtime_env`] (`M10`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetalEnvError {
    /// Backend name was empty, overly long, or contained unsupported characters.
    InvalidBackendName,
    /// Cache directory was relative, exceeded path bounds, or contained traversal/control bytes.
    InvalidCacheDir,
    /// Cache key was not 64 lowercase hexadecimal ASCII characters.
    InvalidCacheKey,
    /// Derived compile flags were empty or contained control characters.
    InvalidCompileFlags,
}

impl fmt::Display for MetalEnvError {
    /// Formats a strictly host-path-free diagnostic (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBackendName => {
                f.write_str("Metal backend name must be a non-empty ASCII token")
            }
            Self::InvalidCacheDir => f.write_str(
                "Metal cache directory must be an absolute UTF-8 path without traversal or control bytes",
            ),
            Self::InvalidCacheKey => {
                f.write_str("Metal cache key must be 64 lowercase hexadecimal characters")
            }
            Self::InvalidCompileFlags => {
                f.write_str("Metal compile flags must be non-empty printable ASCII")
            }
        }
    }
}

impl std::error::Error for MetalEnvError {}

/// Validated runtime environment inputs for launching an Apple Metal (`U07`) build.
///
/// Physical Apple Silicon presentation and shader warmup remain gated on `M16`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetalRuntimeConfig {
    /// Metal backend identifier exported via [`ENV_METAL_BACKEND`] (for example, `"metal"`).
    pub backend_name: String,
    /// Absolute, traversal-free cache directory exported via [`ENV_METAL_CACHE_DIR`].
    pub cache_dir: PathBuf,
    /// Lowercase 64-hex [`MetalCacheKey`] digest exported via [`ENV_METAL_CACHE_KEY`].
    pub cache_key: String,
    /// Target Apple SDK and GPU family used to derive deterministic `metal -c` compile flags.
    pub target: AppleMetalTarget,
    /// When `true`, enables Metal API validation (`METAL_DEVICE_WRAPPER_TYPE=1`).
    pub validation_layer: bool,
}

impl MetalRuntimeConfig {
    /// Constructs a [`MetalRuntimeConfig`] with `validation_layer` disabled by default.
    pub fn new(
        backend_name: impl Into<String>,
        cache_dir: PathBuf,
        cache_key: impl Into<String>,
        target: AppleMetalTarget,
    ) -> Self {
        Self {
            backend_name: backend_name.into(),
            cache_dir,
            cache_key: cache_key.into(),
            target,
            validation_layer: false,
        }
    }

    /// Enables or disables the Metal API validation layer (`METAL_DEVICE_WRAPPER_TYPE=1`).
    pub const fn with_validation_layer(mut self, enabled: bool) -> Self {
        self.validation_layer = enabled;
        self
    }
}

/// Validates [`MetalRuntimeConfig`] and builds the sorted `(KEY, VALUE)` Metal `U07` runtime
/// environment vector.
///
/// Always exports `MTL_HUD_ENABLED=0` and omits `METAL_DEVICE_WRAPPER_TYPE` unless
/// `config.validation_layer` is `true`. Errors never echo host filesystem paths (`M10`).
pub fn build_metal_runtime_env(
    config: &MetalRuntimeConfig,
) -> Result<Vec<(String, String)>, MetalEnvError> {
    if !is_valid_backend_name(&config.backend_name) {
        return Err(MetalEnvError::InvalidBackendName);
    }
    let cache_dir = validate_metal_cache_dir(&config.cache_dir)?;
    if !is_lower_hex_64(&config.cache_key) {
        return Err(MetalEnvError::InvalidCacheKey);
    }
    let compile_flags = config.target.compile_flags().join(" ");
    if compile_flags.is_empty()
        || !compile_flags
            .bytes()
            .all(|b| b.is_ascii() && !b.is_ascii_control())
    {
        return Err(MetalEnvError::InvalidCompileFlags);
    }

    let mut env = vec![
        (ENV_MTL_HUD_ENABLED.to_owned(), "0".to_owned()),
        (ENV_METAL_BACKEND.to_owned(), config.backend_name.clone()),
        (ENV_METAL_CACHE_DIR.to_owned(), cache_dir),
        (ENV_METAL_CACHE_KEY.to_owned(), config.cache_key.clone()),
        (ENV_METAL_COMPILE_FLAGS.to_owned(), compile_flags),
    ];
    if config.validation_layer {
        env.push((ENV_METAL_DEVICE_WRAPPER_TYPE.to_owned(), "1".to_owned()));
    }
    env.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(env)
}

/// Validates that `name` is a bounded ASCII backend identifier without path separators or spaces.
fn is_valid_backend_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// Validates that `dir` is an absolute, bounded UTF-8 path free of `..` traversal and control bytes.
fn validate_metal_cache_dir(dir: &Path) -> Result<String, MetalEnvError> {
    let raw_bytes = dir.as_os_str().as_encoded_bytes();
    if raw_bytes.is_empty()
        || raw_bytes.len() > MAX_METAL_ENV_PATH_BYTES
        || raw_bytes.iter().any(|b| matches!(b, 0 | b'\r' | b'\n'))
    {
        return Err(MetalEnvError::InvalidCacheDir);
    }
    let text = dir.to_str().ok_or(MetalEnvError::InvalidCacheDir)?;
    if !dir.is_absolute()
        || text.starts_with('~')
        || text.contains('\0')
        || text.chars().any(char::is_control)
    {
        return Err(MetalEnvError::InvalidCacheDir);
    }
    if dir.components().any(|c| {
        matches!(c, Component::ParentDir)
            || matches!(c, Component::Normal(s) if s == ".." || s.to_str().is_some_and(|v| v.contains("..")))
    }) {
        return Err(MetalEnvError::InvalidCacheDir);
    }
    if text.split(['/', '\\']).any(|segment| segment == "..") {
        return Err(MetalEnvError::InvalidCacheDir);
    }
    Ok(text.to_owned())
}

/// Returns `true` when `value` is exactly 64 lowercase hexadecimal ASCII characters.
fn is_lower_hex_64(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Classification of a volume's filesystem for Metal/packaging scratch suitability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScratchFilesystemClass {
    /// Local Apple File System (`apfs`).
    FastLocalApfs,
    /// Non-APFS local POSIX filesystem (`hfs` / `hfs+`).
    LocalPosixOther,
    /// FAT/exFAT (`exfat`, `msdos`, `fat32`) or network share (`smbfs`, `nfs`, `webdav`).
    SlowOrUnreliableScratch,
    /// Empty or unrecognized filesystem type string.
    Unknown,
}

/// Action recommended for a candidate Metal / app-packaging scratch directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScratchVolumeDecision {
    /// Fast local storage meeting the 2 GiB free-space floor.
    UseInPlace,
    /// Redirect scratch to a local APFS temporary folder.
    RedirectScratchToLocalApfs,
    /// Volume lacks the required 2 GiB free-space floor.
    InsufficientFreeSpace {
        /// Effective available bytes.
        available_bytes: u64,
        /// Required floor in bytes ([`MIN_SCRATCH_FREE_BYTES`]).
        required_bytes: u64,
    },
}

/// Complete scratch volume assessment combining filesystem class and 2 GiB space check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScratchVolumeAssessment {
    /// Classified filesystem kind.
    pub filesystem_class: ScratchFilesystemClass,
    /// Effective writable bytes (`max(raw_free_bytes, important_usage_bytes)`).
    pub effective_free_bytes: u64,
    /// Whether `effective_free_bytes >= MIN_SCRATCH_FREE_BYTES`.
    pub meets_two_gib_floor: bool,
    /// Whether scratch work should be redirected away from this volume.
    pub requires_redirect: bool,
    /// Recommended orchestration decision.
    pub decision: ScratchVolumeDecision,
}

/// Classifies a `statfs64.f_fstypename` string.
pub fn classify_scratch_filesystem(fstype: &str) -> ScratchFilesystemClass {
    match fstype
        .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace())
        .to_ascii_lowercase()
        .as_str()
    {
        "apfs" => ScratchFilesystemClass::FastLocalApfs,
        "hfs" | "hfs+" => ScratchFilesystemClass::LocalPosixOther,
        "exfat" | "msdos" | "fat" | "fat16" | "fat32" | "vfat" | "ntfs" | "smbfs" | "smb"
        | "cifs" | "nfs" | "webdav" | "afpfs" | "fusefs" => {
            ScratchFilesystemClass::SlowOrUnreliableScratch
        }
        _ => ScratchFilesystemClass::Unknown,
    }
}

/// Evaluates a candidate scratch volume's filesystem type and free space against the 2 GiB floor.
pub fn evaluate_scratch_volume(
    fstype: &str,
    raw_free_bytes: u64,
    important_usage_bytes: Option<u64>,
) -> ScratchVolumeAssessment {
    let filesystem_class = classify_scratch_filesystem(fstype);
    let effective_free_bytes =
        important_usage_bytes.map_or(raw_free_bytes, |i| raw_free_bytes.max(i));
    let meets_two_gib_floor = effective_free_bytes >= MIN_SCRATCH_FREE_BYTES;
    let requires_redirect = matches!(
        filesystem_class,
        ScratchFilesystemClass::SlowOrUnreliableScratch | ScratchFilesystemClass::Unknown
    );
    let decision = if requires_redirect {
        ScratchVolumeDecision::RedirectScratchToLocalApfs
    } else if !meets_two_gib_floor {
        ScratchVolumeDecision::InsufficientFreeSpace {
            available_bytes: effective_free_bytes,
            required_bytes: MIN_SCRATCH_FREE_BYTES,
        }
    } else {
        ScratchVolumeDecision::UseInPlace
    };
    ScratchVolumeAssessment {
        filesystem_class,
        effective_free_bytes,
        meets_two_gib_floor,
        requires_redirect,
        decision,
    }
}

/// Kind of filesystem entry observed inside a macOS `.app` bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacBundleEntryKind {
    /// Regular file.
    RegularFile,
    /// Directory.
    Directory,
    /// Symbolic link.
    Symlink,
    /// Special FIFO, socket, or device node.
    Other,
}

/// One relative entry observation inside a macOS `.app` bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacBundleEntry {
    /// Path relative to the `.app` bundle root (`/`-separated).
    pub relative_path: String,
    /// Kind of filesystem entry observed.
    pub kind: MacBundleEntryKind,
    /// Size in bytes (`0` for directories).
    pub size_bytes: u64,
}

impl MacBundleEntry {
    /// Constructs a regular file bundle observation.
    pub fn regular_file(relative_path: impl Into<String>, size_bytes: u64) -> Self {
        Self {
            relative_path: relative_path.into(),
            kind: MacBundleEntryKind::RegularFile,
            size_bytes,
        }
    }

    /// Constructs a directory bundle observation.
    pub fn directory(relative_path: impl Into<String>) -> Self {
        Self {
            relative_path: relative_path.into(),
            kind: MacBundleEntryKind::Directory,
            size_bytes: 0,
        }
    }

    /// Constructs a symbolic-link bundle observation.
    pub fn symlink(relative_path: impl Into<String>) -> Self {
        Self {
            relative_path: relative_path.into(),
            kind: MacBundleEntryKind::Symlink,
            size_bytes: 0,
        }
    }
}

/// Audit violation detected in a candidate macOS `.app` bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MacBundleViolation {
    /// Bundle exceeded entry or depth bounds.
    TooManyEntries,
    /// Relative entry path was empty, rooted, or traversing.
    InvalidPath(String),
    /// Required bundle directory is missing.
    MissingRequiredDirectory(String),
    /// `Contents/Info.plist` is missing or empty.
    MissingOrInvalidInfoPlist,
    /// `Contents/MacOS` contained no non-empty regular executable binary.
    MissingMainExecutable,
    /// Symbolic link found inside the bundle.
    SymlinkPresent(String),
    /// Non-regular special file found inside the bundle.
    SpecialFilePresent(String),
    /// AppleDouble `._*` sidecar or `.DS_Store` detritus found.
    FinderOrAppleDoubleDetritus(String),
    /// Forbidden game dump, ROM, key, or save file found.
    ForbiddenGameOrKeyFile(String),
}

impl fmt::Display for MacBundleViolation {
    /// Formats a human-readable diagnostic for a macOS `.app` bundle violation.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyEntries => f.write_str("bundle exceeds entry bound"),
            Self::InvalidPath(p) => write!(f, "invalid bundle path `{p}`"),
            Self::MissingRequiredDirectory(d) => write!(f, "missing directory `{d}`"),
            Self::MissingOrInvalidInfoPlist => f.write_str("missing/empty Contents/Info.plist"),
            Self::MissingMainExecutable => f.write_str("missing executable in Contents/MacOS"),
            Self::SymlinkPresent(p) => write!(f, "forbidden symlink `{p}`"),
            Self::SpecialFilePresent(p) => write!(f, "forbidden special file `{p}`"),
            Self::FinderOrAppleDoubleDetritus(p) => write!(f, "detritus file `{p}`"),
            Self::ForbiddenGameOrKeyFile(p) => write!(f, "forbidden game/key file `{p}`"),
        }
    }
}

/// Audit report returned by [`audit_macos_app_bundle_entries`] and [`audit_macos_app_bundle_dir`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacBundleAuditReport {
    /// All violations found in deterministic order.
    pub violations: Vec<MacBundleViolation>,
    /// Number of regular files verified.
    pub regular_file_count: usize,
}

impl MacBundleAuditReport {
    /// Returns `true` when the `.app` bundle layout passed with zero violations.
    pub fn passes(&self) -> bool {
        self.violations.is_empty()
    }
}

/// Audits observed relative entries of a macOS `.app` bundle for symlinkless portable sealing.
pub fn audit_macos_app_bundle_entries(entries: &[MacBundleEntry]) -> MacBundleAuditReport {
    if entries.len() > MAX_MACOS_BUNDLE_ENTRIES {
        return MacBundleAuditReport {
            violations: vec![MacBundleViolation::TooManyEntries],
            regular_file_count: 0,
        };
    }
    let mut violations = Vec::new();
    let mut dirs = BTreeSet::new();
    let mut has_plist = false;
    let mut has_exe = false;
    let mut regular_file_count = 0usize;

    for entry in entries {
        let Some(p) = norm_bundle_path(&entry.relative_path) else {
            violations.push(MacBundleViolation::InvalidPath(entry.relative_path.clone()));
            continue;
        };
        let base = p.rsplit('/').next().unwrap_or(&p);
        if base == ".DS_Store" || base.starts_with("._") {
            violations.push(MacBundleViolation::FinderOrAppleDoubleDetritus(p.clone()));
        }
        if is_forbidden_game_or_key(&p) {
            violations.push(MacBundleViolation::ForbiddenGameOrKeyFile(p.clone()));
        }
        match entry.kind {
            MacBundleEntryKind::Symlink => violations.push(MacBundleViolation::SymlinkPresent(p)),
            MacBundleEntryKind::Other => violations.push(MacBundleViolation::SpecialFilePresent(p)),
            MacBundleEntryKind::Directory => {
                dirs.insert(p);
            }
            MacBundleEntryKind::RegularFile => {
                regular_file_count += 1;
                if p == REQUIRED_MACOS_INFO_PLIST && entry.size_bytes > 0 {
                    has_plist = true;
                }
                if p.strip_prefix("Contents/MacOS/").is_some_and(|e| {
                    !e.is_empty() && !e.contains('/') && !e.starts_with('.') && entry.size_bytes > 0
                }) {
                    has_exe = true;
                }
            }
        }
    }
    for &req in &REQUIRED_MACOS_BUNDLE_DIRS {
        if !dirs.contains(req) {
            violations.push(MacBundleViolation::MissingRequiredDirectory(req.to_owned()));
        }
    }
    if !has_plist {
        violations.push(MacBundleViolation::MissingOrInvalidInfoPlist);
    }
    if !has_exe {
        violations.push(MacBundleViolation::MissingMainExecutable);
    }
    MacBundleAuditReport {
        violations,
        regular_file_count,
    }
}

/// Walks a macOS `.app` directory on disk using `symlink_metadata` (never following symlinks).
pub fn audit_macos_app_bundle_dir(app_dir: &Path) -> Result<MacBundleAuditReport, std::io::Error> {
    if std::fs::symlink_metadata(app_dir)?.file_type().is_symlink() {
        return Ok(MacBundleAuditReport {
            violations: vec![MacBundleViolation::SymlinkPresent(
                app_dir.display().to_string(),
            )],
            regular_file_count: 0,
        });
    }
    let mut entries = Vec::new();
    let mut overflow = false;
    walk_bundle(app_dir, "", 0, &mut entries, &mut overflow)?;
    if overflow {
        return Ok(MacBundleAuditReport {
            violations: vec![MacBundleViolation::TooManyEntries],
            regular_file_count: 0,
        });
    }
    Ok(audit_macos_app_bundle_entries(&entries))
}

/// Recursively collects unfollowed entries under `dir`.
fn walk_bundle(
    dir: &Path,
    prefix: &str,
    depth: usize,
    out: &mut Vec<MacBundleEntry>,
    overflow: &mut bool,
) -> Result<(), std::io::Error> {
    if depth > MAX_MACOS_BUNDLE_DEPTH {
        *overflow = true;
        return Ok(());
    }
    let mut children: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    children.sort_by_key(|e| e.file_name());
    for child in children {
        if out.len() >= MAX_MACOS_BUNDLE_ENTRIES {
            *overflow = true;
            return Ok(());
        }
        let name = child.file_name().to_string_lossy().into_owned();
        let rel = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}/{name}")
        };
        let meta = std::fs::symlink_metadata(child.path())?;
        let ft = meta.file_type();
        if ft.is_symlink() {
            out.push(MacBundleEntry::symlink(rel));
        } else if ft.is_dir() {
            out.push(MacBundleEntry::directory(rel.clone()));
            walk_bundle(&child.path(), &rel, depth + 1, out, overflow)?;
        } else if ft.is_file() {
            out.push(MacBundleEntry::regular_file(rel, meta.len()));
        } else {
            out.push(MacBundleEntry {
                relative_path: rel,
                kind: MacBundleEntryKind::Other,
                size_bytes: 0,
            });
        }
    }
    Ok(())
}

/// Validates a relative bundle path (`/`-separated, no `.` or `..`).
fn norm_bundle_path(raw: &str) -> Option<String> {
    if raw.is_empty()
        || raw.starts_with('/')
        || raw.ends_with('/')
        || raw.contains('\\')
        || raw.chars().any(char::is_control)
    {
        return None;
    }
    let parts: Vec<&str> = raw.split('/').collect();
    parts
        .iter()
        .all(|s| !matches!(*s, "" | "." | ".."))
        .then(|| parts.join("/"))
}

/// Checks whether `path` names forbidden game containers, ROMs, keys, or saves.
fn is_forbidden_game_or_key(path: &str) -> bool {
    let low = path.to_ascii_lowercase();
    if low
        .split('/')
        .any(|s| matches!(s, "romfs" | "exefs" | "keys" | "firmware"))
    {
        return true;
    }
    let base = low.rsplit('/').next().unwrap_or(&low);
    FORBIDDEN_FILES.contains(&base)
        || base
            .rsplit_once('.')
            .is_some_and(|(_, ext)| FORBIDDEN_EXTS.contains(&ext))
}

/// FIPS 180-4 round constants for pure-Rust SHA-256.
const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Computes the 32-byte FIPS 180-4 SHA-256 digest of `data`.
fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let mut state = [
        0x6a09e667u32,
        0xbb67ae85,
        0x3c6ef372,
        0xa54ff53a,
        0x510e527f,
        0x9b05688c,
        0x1f83d9ab,
        0x5be0cd19,
    ];
    let (blocks, rem) = data.as_chunks::<64>();
    for b in blocks {
        sha256_compress(&mut state, b);
    }
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let total = if rem.len() < 56 { 64 } else { 128 };
    tail[total - 8..total].copy_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    for b in tail[..total].as_chunks::<64>().0 {
        sha256_compress(&mut state, b);
    }
    let mut out = [0u8; 32];
    for (i, word) in state.into_iter().enumerate() {
        out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

/// Compresses one 64-byte block into `state`.
fn sha256_compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
        w[i] = u32::from_be_bytes(*chunk);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }
    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let t1 = h
            .wrapping_add(s1)
            .wrapping_add((e & f) ^ ((!e) & g))
            .wrapping_add(SHA256_K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
        (h, g, f, e, d, c, b, a) = (g, f, e, d.wrapping_add(t1), c, b, a, t1.wrapping_add(t2));
    }
    for (st, v) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
        *st = st.wrapping_add(v);
    }
}

/// Encodes raw bytes as lowercase hexadecimal characters.
fn hex_encode_lower(bytes: &[u8]) -> String {
    /// Lowercase hexadecimal ASCII digit table.
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_nist_test_vectors() {
        assert_eq!(
            hex_encode_lower(&sha256_bytes(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex_encode_lower(&sha256_bytes(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}

/// Outcome of attempting the MSL `discard_late` fragment-kill defer rewrite.
///
/// Adapted from `seedds/nxnative` (`dmsh_rewrite.py`, commit
/// `b8b5b5f3282b1684e81481ea444b1daf2cee7b0b`, MIT,
/// `Copyright (c) 2026 seedds`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscardLateOutcome {
    /// Rewritten MSL source (identical to input when `moved_discards == 0`).
    pub source: String,
    /// Number of interior `discard_fragment();` statements deferred.
    pub moved_discards: usize,
}

/// Defers interior `discard_fragment();` calls in a single-exit `main0_out main0(...)`
/// fragment shader to a single trailing `if (dm_late) { discard_fragment(); return out; }`.
///
/// Leaves shaders unchanged (`moved_discards == 0`) when any safety guard fails:
/// - No `discard_fragment();`, already uses `dm_late`, or uses `goto`.
/// - `main0` does not return `main0_out`, or has more than one `return`.
/// - Writes memory (non-`const` `device` buffer, `access::write`/`access::read_write`
///   texture, or non-`dm_pool_mark` atomic store).
/// - Uses subgroup/quad-vote/helper-lane queries (`simd_*`, `simd_is_helper_thread`,
///   `quad_all`/`quad_any`/`quad_ballot`/`quad_is_`/`quad_vote`, `spvSubgroup*`).
/// - No `out.` write after the first discard, or a discard already immediately
///   precedes `return out;`.
/// - `return out;` sits under an unbraced control-flow statement.
pub fn rewrite_discard_late(msl: &str) -> DiscardLateOutcome {
    if !msl.contains("discard_fragment();") {
        return unchanged(msl);
    }
    let Some((head, end)) = find_main0_body(msl) else {
        return unchanged(msl);
    };
    let body = match msl.get(head..end) {
        Some(s) => s,
        None => return unchanged(msl),
    };
    let masked_body = strip_comments_preserve_newlines(body);
    let masked_full = strip_comments_preserve_newlines(msl);

    if contains_word(&masked_body, "goto") || contains_word(&masked_body, "dm_late") {
        return unchanged(msl);
    }
    if has_unsafe_lane_query(&masked_full) || writes_memory(&masked_full) {
        return unchanged(msl);
    }

    let raw_lines: Vec<&str> = body.split_inclusive('\n').collect();
    let masked_lines: Vec<&str> = masked_body.split_inclusive('\n').collect();
    if raw_lines.len() != masked_lines.len() {
        return unchanged(msl);
    }

    let decl = masked_lines
        .iter()
        .position(|l| l.trim_end_matches(['\r', '\n', ' ', '\t']) == "    main0_out out = {};");
    let Some(decl) = decl else {
        return unchanged(msl);
    };

    let mut calls = Vec::new();
    for (idx, line) in masked_lines.iter().enumerate() {
        if line.contains("discard_fragment") {
            if line.trim() != "discard_fragment();" {
                return unchanged(msl);
            }
            calls.push(idx);
        }
    }
    let Some(&first_call) = calls.first() else {
        return unchanged(msl);
    };
    if first_call < decl {
        return unchanged(msl);
    }
    let has_out_after = masked_lines
        .get(first_call..)
        .is_some_and(|tail| tail.iter().any(|l| l.contains("out.")));
    if !has_out_after {
        return unchanged(msl);
    }
    for &c in &calls {
        let next_nonempty = masked_lines
            .get(c + 1..)
            .and_then(|s| s.iter().map(|l| l.trim()).find(|t| !t.is_empty()));
        if next_nonempty == Some("return out;") {
            return unchanged(msl);
        }
    }

    let rets: Vec<usize> = masked_lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| contains_word(l, "return").then_some(i))
        .collect();
    if rets.len() != 1 {
        return unchanged(msl);
    }
    let ret_idx = rets[0];
    if masked_lines.get(ret_idx).map(|l| l.trim()) != Some("return out;") {
        return unchanged(msl);
    }

    let mut insert = ret_idx;
    let mut prev = ret_idx.checked_sub(1);
    while let Some(p) = prev {
        if !masked_lines.get(p).is_some_and(|l| l.trim().is_empty()) {
            break;
        }
        prev = p.checked_sub(1);
    }
    if let Some(p) = prev {
        if masked_lines.get(p).map(|l| l.trim()) == Some("dm_blend0(out, dm_blend);") {
            insert = p;
            prev = p.checked_sub(1);
            while let Some(q) = prev {
                if !masked_lines.get(q).is_some_and(|l| l.trim().is_empty()) {
                    break;
                }
                prev = q.checked_sub(1);
            }
        }
    }
    let Some(prev_idx) = prev else {
        return unchanged(msl);
    };
    let prev_trimmed = masked_lines
        .get(prev_idx)
        .map(|l| l.trim())
        .unwrap_or_default();
    if !prev_trimmed.ends_with([';', '{', '}', ':']) {
        return unchanged(msl);
    }

    let ret_raw = raw_lines.get(ret_idx).copied().unwrap_or_default();
    let ind_len = ret_raw.len().saturating_sub(ret_raw.trim_start().len());
    let ind = ret_raw.get(..ind_len).unwrap_or_default();

    let mut rebuilt_body = String::with_capacity(body.len() + 128);
    for (i, line) in raw_lines.iter().enumerate() {
        if i == insert {
            rebuilt_body.push_str(&format!(
                "{ind}if (dm_late)\n{ind}{{\n{ind}    discard_fragment();\n{ind}    return out;\n{ind}}}\n"
            ));
        }
        if calls.contains(&i) {
            rebuilt_body.push_str(&line.replacen("discard_fragment();", "dm_late = true;", 1));
        } else {
            rebuilt_body.push_str(line);
        }
        if i == decl {
            rebuilt_body.push_str("    bool dm_late = false;\n");
        }
    }

    let mut out = String::with_capacity(msl.len() + 128);
    if let Some(prefix) = msl.get(..head) {
        out.push_str(prefix);
    }
    out.push_str(&rebuilt_body);
    if let Some(suffix) = msl.get(end..) {
        out.push_str(suffix);
    }
    DiscardLateOutcome {
        source: out,
        moved_discards: calls.len(),
    }
}

fn unchanged(msl: &str) -> DiscardLateOutcome {
    DiscardLateOutcome {
        source: msl.to_owned(),
        moved_discards: 0,
    }
}

fn find_main0_body(msl: &str) -> Option<(usize, usize)> {
    let marker = "fragment main0_out main0(";
    let start = msl.find(marker)?;
    let open_brace = msl.get(start..)?.find('{')? + start;
    let bytes = msl.as_bytes();
    let mut depth = 0usize;
    for i in open_brace..bytes.len() {
        match bytes.get(i).copied() {
            Some(b'{') => depth = depth.saturating_add(1),
            Some(b'}') => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some((open_brace + 1, i + 1));
                }
            }
            _ => {}
        }
    }
    None
}

fn strip_comments_preserve_newlines(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes.get(i) == Some(&b'/') && bytes.get(i + 1) == Some(&b'/') {
            out.push_str("  ");
            i += 2;
            while i < bytes.len() && bytes.get(i) != Some(&b'\n') {
                out.push(' ');
                i += 1;
            }
        } else if bytes.get(i) == Some(&b'/') && bytes.get(i + 1) == Some(&b'*') {
            out.push_str("  ");
            i += 2;
            while i < bytes.len() {
                if bytes.get(i) == Some(&b'*') && bytes.get(i + 1) == Some(&b'/') {
                    out.push_str("  ");
                    i += 2;
                    break;
                }
                if bytes.get(i) == Some(&b'\n') {
                    out.push('\n');
                } else {
                    out.push(' ');
                }
                i += 1;
            }
        } else if let Some(ch) = src.get(i..).and_then(|s| s.chars().next()) {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn is_ident_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn contains_word(haystack: &str, needle: &str) -> bool {
    let mut from = 0usize;
    while let Some(rel) = haystack.get(from..).and_then(|s| s.find(needle)) {
        let start = from + rel;
        let end = start + needle.len();
        let left_ok = start == 0
            || haystack
                .as_bytes()
                .get(start - 1)
                .is_none_or(|&b| !is_ident_char(b));
        let right_ok = haystack
            .as_bytes()
            .get(end)
            .is_none_or(|&b| !is_ident_char(b));
        if left_ok && right_ok {
            return true;
        }
        from = end;
    }
    false
}

fn has_unsafe_lane_query(code: &str) -> bool {
    code.contains("simd_")
        || code.contains("spvSubgroup")
        || code.contains("quad_all(")
        || code.contains("quad_any(")
        || code.contains("quad_ballot(")
        || code.contains("quad_is_")
        || code.contains("quad_vote")
}

fn writes_memory(code: &str) -> bool {
    if code.contains("access::write") || code.contains("access::read_write") {
        return true;
    }
    if code.contains(".write(") || code.contains(".atomic_") {
        return true;
    }
    // Strip dm_pool_mark helper body before checking atomic_* calls.
    let without_pool_mark = strip_dm_pool_mark(code);
    if without_pool_mark.contains("atomic_") {
        return true;
    }
    // Check for non-const `device` pointers/references.
    let mut from = 0usize;
    while let Some(rel) = without_pool_mark.get(from..).and_then(|s| s.find("device")) {
        let start = from + rel;
        let end = start + "device".len();
        let left_ok = start == 0
            || without_pool_mark
                .as_bytes()
                .get(start - 1)
                .is_none_or(|&b| !is_ident_char(b));
        let right_ok = without_pool_mark
            .as_bytes()
            .get(end)
            .is_none_or(|&b| !is_ident_char(b));
        if left_ok && right_ok {
            let before = without_pool_mark
                .get(..start)
                .unwrap_or_default()
                .trim_end();
            let after = without_pool_mark
                .get(end..)
                .unwrap_or_default()
                .trim_start();
            let is_const_before = before.ends_with("const")
                && before
                    .as_bytes()
                    .get(before.len().saturating_sub(6))
                    .is_none_or(|&b| !is_ident_char(b));
            let is_const_after = after.starts_with("const")
                && after.as_bytes().get(5).is_none_or(|&b| !is_ident_char(b));
            if !is_const_before && !is_const_after {
                return true;
            }
        }
        from = end;
    }
    false
}

fn strip_dm_pool_mark(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    let mut rest = code;
    while let Some(pos) = rest.find("dm_pool_mark(") {
        let line_start = rest
            .get(..pos)
            .and_then(|s| s.rfind('\n'))
            .map(|p| p + 1)
            .unwrap_or(0);
        if let Some(prefix) = rest.get(..line_start) {
            out.push_str(prefix);
        }
        let body_open = rest.get(pos..).and_then(|s| s.find('{')).map(|p| pos + p);
        let Some(open) = body_open else {
            out.push_str(rest.get(line_start..).unwrap_or_default());
            return out;
        };
        let mut depth = 0usize;
        let mut end = rest.len();
        for i in open..rest.len() {
            match rest.as_bytes().get(i).copied() {
                Some(b'{') => depth = depth.saturating_add(1),
                Some(b'}') => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        end = (i + 1).min(rest.len());
                        break;
                    }
                }
                _ => {}
            }
        }
        rest = rest.get(end..).unwrap_or_default();
    }
    out.push_str(rest);
    out
}

/// Filenames (relative to `pso_archive/`) scheduled for removal when a Metal
/// binary pipeline archive file is refused by the OS (e.g., after a macOS major
/// version upgrade).
///
/// Adapted from `RedSolos/ocarina` (`nvn_mtl.m`, commit
/// `dd45d89768dbed6df98a32f0d48ec2b0a09a54fc`, MIT,
/// `Copyright (c) 2026 seedds`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefusedArchiveCleanupPlan {
    /// Archive filenames (e.g. `p00009.mtl4a`) refused by Metal.
    pub refused_archives: Vec<String>,
    /// All relative filenames to delete (refused archives, their `.keys`
    /// companion indexes, and `prebuilt.tsv` if any refused archive is a
    /// prebuild file starting with `'p'`).
    pub files_to_remove: Vec<String>,
    /// Whether `prebuilt.tsv` must be removed so prebuild runs again.
    pub invalidates_prebuild_stamp: bool,
}

/// Computes which relative filenames inside `pso_archive/` must be removed when
/// the given archive filenames are refused/unusable by Metal.
///
/// Non-prebuild refused archives remove only `<name>` and `<stem>.keys`. Any
/// refused prebuild archive (`p*.mtl4a`) additionally removes `prebuilt.tsv`.
pub fn plan_refused_archive_cleanup(refused_names: &[&str]) -> RefusedArchiveCleanupPlan {
    let mut refused_archives = Vec::new();
    let mut files_to_remove = Vec::new();
    let mut invalidates_prebuild_stamp = false;

    for &name in refused_names {
        if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
            continue;
        }
        refused_archives.push(name.to_owned());
        files_to_remove.push(name.to_owned());
        let stem = name.strip_suffix(".mtl4a").unwrap_or(name);
        files_to_remove.push(format!("{stem}.keys"));
        if name.starts_with('p') {
            invalidates_prebuild_stamp = true;
        }
    }
    if invalidates_prebuild_stamp {
        files_to_remove.push("prebuilt.tsv".to_owned());
    }

    RefusedArchiveCleanupPlan {
        refused_archives,
        files_to_remove,
        invalidates_prebuild_stamp,
    }
}

/// Executes a [`RefusedArchiveCleanupPlan`] inside `archive_dir`, removing any
/// listed files that exist and ignoring `NotFound`.
///
/// Returns the number of files deleted without exposing raw host paths in errors.
pub fn apply_refused_archive_cleanup(
    archive_dir: &std::path::Path,
    plan: &RefusedArchiveCleanupPlan,
) -> std::io::Result<usize> {
    let mut removed = 0usize;
    for rel in &plan.files_to_remove {
        let target = archive_dir.join(rel);
        match std::fs::remove_file(&target) {
            Ok(()) => removed = removed.saturating_add(1),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(std::io::Error::new(
                    e.kind(),
                    format!("failed to remove refused archive artifact {rel}"),
                ));
            }
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod wave18_tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    const BASIC_DISCARD_MSL: &str = r#"
struct main0_out { float4 col [[color(0)]]; };
fragment main0_out main0(constant float4& c [[buffer(0)]])
{
    main0_out out = {};
    if (c.x < 0.0)
    {
        discard_fragment();
    }
    out.col = c;
    return out;
}
"#;

    #[test]
    fn discard_late_rewrites_single_exit_and_is_idempotent() {
        let first = rewrite_discard_late(BASIC_DISCARD_MSL);
        assert_eq!(first.moved_discards, 1);
        assert!(first.source.contains("bool dm_late = false;"));
        assert!(first.source.contains("dm_late = true;"));
        assert!(first.source.contains(
            "if (dm_late)\n    {\n        discard_fragment();\n        return out;\n    }\n"
        ));

        let second = rewrite_discard_late(&first.source);
        assert_eq!(second.moved_discards, 0);
        assert_eq!(second.source, first.source);
    }

    #[test]
    fn discard_late_places_check_before_dm_blend0() {
        let msl = r#"
struct main0_out { float4 col [[color(0)]]; };
fragment main0_out main0(constant float4& c [[buffer(0)]], constant uint& dm_blend [[buffer(1)]])
{
    main0_out out = {};
    if (c.x < 0.0)
    {
        discard_fragment();
    }
    out.col = c;
    dm_blend0(out, dm_blend);

    return out;
}
"#;
        let res = rewrite_discard_late(msl);
        assert_eq!(res.moved_discards, 1);
        let late_pos = res.source.find("if (dm_late)").expect("dm_late block");
        let blend_pos = res.source.find("dm_blend0(out, dm_blend);").expect("blend");
        assert!(late_pos < blend_pos);
    }

    #[test]
    fn discard_late_skips_unsafe_patterns() {
        // Writable device buffer
        let writable = BASIC_DISCARD_MSL.replace(
            "constant float4& c [[buffer(0)]]",
            "device float4* c [[buffer(0)]]",
        );
        assert_eq!(rewrite_discard_late(&writable).moved_discards, 0);

        // Read-only const device buffer IS allowed
        let readonly = BASIC_DISCARD_MSL.replace(
            "constant float4& c [[buffer(0)]]",
            "const device float4* c [[buffer(0)]]",
        );
        assert_eq!(rewrite_discard_late(&readonly).moved_discards, 1);

        // Subgroup / helper-lane query
        let lane = BASIC_DISCARD_MSL.replace(
            "out.col = c;",
            "out.col = simd_is_helper_thread() ? float4(0) : c;",
        );
        assert_eq!(rewrite_discard_late(&lane).moved_discards, 0);

        // Access::write texture
        let tex_write = BASIC_DISCARD_MSL.replace(
            "constant float4& c [[buffer(0)]]",
            "texture2d<float, access::write> t [[texture(0)]]",
        );
        assert_eq!(rewrite_discard_late(&tex_write).moved_discards, 0);

        // Non-POOL_MARK atomic store
        let atom = BASIC_DISCARD_MSL.replace(
            "out.col = c;",
            "atomic_fetch_add_explicit(0, 1u, memory_order_relaxed);\n    out.col = c;",
        );
        assert_eq!(rewrite_discard_late(&atom).moved_discards, 0);

        // Multiple returns
        let multi_ret = BASIC_DISCARD_MSL.replace(
            "    if (c.x < 0.0)\n    {\n        discard_fragment();\n    }",
            "    if (c.x < 0.0)\n    {\n        discard_fragment();\n        return out;\n    }",
        );
        assert_eq!(rewrite_discard_late(&multi_ret).moved_discards, 0);

        // Unbraced if before return
        let unbraced = r#"
struct main0_out { float4 col [[color(0)]]; };
fragment main0_out main0(constant float4& c [[buffer(0)]])
{
    main0_out out = {};
    if (c.x < 0.0)
    {
        discard_fragment();
    }
    out.col = c;
    if (c.y > 0.0)
        return out;
}
"#;
        assert_eq!(rewrite_discard_late(unbraced).moved_discards, 0);
    }

    #[test]
    fn refused_archive_cleanup_removes_companion_keys_and_prebuilt_stamp() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("oot_pso_refused_{}_{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        for f in [
            "p00009.mtl4a",
            "p00009.keys",
            "p00010.mtl4a",
            "p00010.keys",
            "prebuilt.tsv",
        ] {
            std::fs::write(dir.join(f), b"stub").expect("write");
        }

        let plan = plan_refused_archive_cleanup(&["p00009.mtl4a"]);
        assert!(plan.invalidates_prebuild_stamp);
        assert_eq!(
            plan.files_to_remove,
            vec!["p00009.mtl4a", "p00009.keys", "prebuilt.tsv"]
        );

        let removed = apply_refused_archive_cleanup(&dir, &plan).expect("cleanup");
        assert_eq!(removed, 3);
        assert!(!dir.join("p00009.mtl4a").exists());
        assert!(!dir.join("p00009.keys").exists());
        assert!(!dir.join("prebuilt.tsv").exists());
        assert!(dir.join("p00010.mtl4a").exists());
        assert!(dir.join("p00010.keys").exists());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
