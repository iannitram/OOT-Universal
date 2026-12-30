// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Owner-side 3D Side-by-Side (SBS) game video conversion planner and runtime automatic
//! 2D/3D SBS video asset swapper.
//!
//! Enforces `R28` and `M10`:
//! - Contains zero hardcoded game filenames or game data.
//! - Validates output roots through [`crate::output_guard::OutputGuard`] so converted
//!   assets can never land inside a git checkout, game folder, data root, or synced folder.
//! - Refuses symlinks, Windows reparse points, `..` traversal, control characters, and
//!   leading-dash filenames (preventing `ffmpeg` option injection).
//! - Emits deterministic non-shell `ffmpeg` argv vectors (never shell command strings).
//! - Redacts host home/filesystem paths in all formatted error diagnostics via
//!   [`crate::redact_host_paths`].

use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::output_guard::{
    host_git, normalize_abs_in, GitRun, OutputGuard, OutputGuardError, OutputGuardOs,
};
use crate::redact_host_paths;
use crate::stereo_sbs::{
    ResolvedStereoMode, FULL_SBS_HEIGHT, FULL_SBS_WIDTH, HALF_SBS_HEIGHT, HALF_SBS_WIDTH,
};

/// Minimum allowed libx264 Constant Rate Factor (`crf`).
pub const MIN_SBS_VIDEO_CRF: u8 = 14;

/// Maximum allowed libx264 Constant Rate Factor (`crf`).
pub const MAX_SBS_VIDEO_CRF: u8 = 32;

/// Default libx264 Constant Rate Factor (`crf`).
pub const DEFAULT_SBS_VIDEO_CRF: u8 = 18;

/// Minimum allowed stereo depth disparity strength (`0.0`).
pub const MIN_SBS_DEPTH_STRENGTH: f32 = 0.0;

/// Maximum allowed stereo depth disparity strength (`1.0`).
pub const MAX_SBS_DEPTH_STRENGTH: f32 = 1.0;

/// Default stereo depth disparity strength (`0.35`).
pub const DEFAULT_SBS_DEPTH_STRENGTH: f32 = 0.35;

/// Minimum allowed stereo convergence offset (`-1.0`).
pub const MIN_SBS_CONVERGENCE: f32 = -1.0;

/// Maximum allowed stereo convergence offset (`1.0`).
pub const MAX_SBS_CONVERGENCE: f32 = 1.0;

/// Minimum allowed explicit target FPS override (`24`).
pub const MIN_SBS_TARGET_FPS: u32 = 24;

/// Maximum allowed explicit target FPS override (`120`).
pub const MAX_SBS_TARGET_FPS: u32 = 120;

/// Maximum canonical relative path byte length accepted for video asset entries.
pub const MAX_VIDEO_REL_PATH_BYTES: usize = 256;

/// Relative subdirectory prefix for Full SBS (`3840x1080`) converted video variants.
pub const FULL_SBS_SUBDIR: &str = "sbs3d/full";

/// Relative subdirectory prefix for Half SBS (`1920x1080`) converted video variants.
pub const HALF_SBS_SUBDIR: &str = "sbs3d/half";

/// Allowed lowercase video file extensions for canonical owner-supplied video assets.
pub const ALLOWED_VIDEO_EXTENSIONS: [&str; 6] = ["mp4", "mkv", "webm", "mov", "ivf", "bik"];

/// Video asset presentation variant.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum SbsVideoVariant {
    /// Original 2D video asset.
    #[default]
    Standard2D,
    /// Full Side-by-Side 3D (`3840x1080`) converted video variant (desktop XREAL).
    FullSbs3D,
    /// Half Side-by-Side 3D (`1920x1080`) converted video variant (Android XREAL).
    HalfSbs3D,
}

impl SbsVideoVariant {
    /// Returns the target `(width, height)` for 3D SBS variants, or `None` for [`Self::Standard2D`].
    #[must_use]
    pub const fn target_dimensions(self) -> Option<(u32, u32)> {
        match self {
            Self::Standard2D => None,
            Self::FullSbs3D => Some((FULL_SBS_WIDTH, FULL_SBS_HEIGHT)),
            Self::HalfSbs3D => Some((HALF_SBS_WIDTH, HALF_SBS_HEIGHT)),
        }
    }

    /// Returns the canonical lowercase subdirectory prefix for 3D variants, or `None` for 2D.
    #[must_use]
    pub const fn subdir_prefix(self) -> Option<&'static str> {
        match self {
            Self::Standard2D => None,
            Self::FullSbs3D => Some(FULL_SBS_SUBDIR),
            Self::HalfSbs3D => Some(HALF_SBS_SUBDIR),
        }
    }
}

/// Parameters governing deterministic owner-side 2D-to-3D SBS video conversion planning.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SbsVideoConversionParams {
    /// Target SBS variant (`FullSbs3D` or `HalfSbs3D`; `Standard2D` is rejected).
    pub variant: SbsVideoVariant,
    /// Finite stereo depth disparity strength in `0.0..=1.0`.
    pub depth_strength: f32,
    /// Finite stereo convergence shift in `-1.0..=1.0`.
    pub convergence: f32,
    /// Video quality CRF in `14..=32` (lower = higher bitrate/quality).
    pub crf: u8,
    /// Optional explicit output framerate cap (`24..=120`).
    pub target_fps: Option<u32>,
}

impl Default for SbsVideoConversionParams {
    /// Defaults to Full SBS 3D with balanced depth (`0.35`), neutral convergence (`0.0`), and CRF `18`.
    fn default() -> Self {
        Self {
            variant: SbsVideoVariant::FullSbs3D,
            depth_strength: DEFAULT_SBS_DEPTH_STRENGTH,
            convergence: 0.0,
            crf: DEFAULT_SBS_VIDEO_CRF,
            target_fps: None,
        }
    }
}

/// Planned deterministic non-shell `ffmpeg` conversion job for one video asset.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SbsVideoJob {
    /// Canonical forward-slash relative path of the source 2D asset.
    pub source_rel: String,
    /// Canonical forward-slash relative path of the planned 3D SBS output asset.
    pub output_rel: String,
    /// Absolute validated source file path beneath `input_root`.
    pub input_path: PathBuf,
    /// Absolute validated output file path beneath `output_root`.
    pub output_path: PathBuf,
    /// Target SBS variant (`FullSbs3D` or `HalfSbs3D`).
    pub variant: SbsVideoVariant,
    /// Target output width in pixels (`3840` or `1920`).
    pub output_width: u32,
    /// Target output height in pixels (`1080`).
    pub output_height: u32,
    /// Deterministic non-shell `ffmpeg` argv vector (`argv[0] == "ffmpeg"`).
    pub ffmpeg_argv: Vec<String>,
}

/// Errors returned by SBS video conversion planning or asset swap validation.
///
/// Both [`fmt::Display`] and [`fmt::Debug`] outputs redact host home/filesystem paths via
/// [`crate::redact_host_paths`] (`M10`).
#[derive(Clone, Eq, PartialEq)]
pub enum SbsVideoError {
    /// Conversion target variant cannot be `Standard2D`.
    InvalidTargetVariant,
    /// Depth strength was NaN, infinite, or outside `0.0..=1.0`.
    DepthOutOfRange,
    /// Convergence was NaN, infinite, or outside `-1.0..=1.0`.
    ConvergenceOutOfRange,
    /// CRF value was outside `14..=32`.
    CrfOutOfRange(u8),
    /// Target FPS override was outside `24..=120`.
    TargetFpsOutOfRange(u32),
    /// Input or output root was empty, relative, contained traversal/control bytes, or was a symlink.
    InvalidRoot {
        /// Which root failed (`"input_root"` or `"output_root"`).
        role: &'static str,
        /// Redacted path or diagnostic reason.
        detail: String,
    },
    /// Output root overlapped or resided inside `input_root`.
    OverlappingRoots,
    /// Output root failed [`OutputGuard`] policy (for example, inside a git checkout).
    OutputGuard(String),
    /// A relative video asset path was empty, non-canonical, traversed upward, had a leading dash, or used an unsupported extension.
    InvalidRelativeAssetPath(String),
    /// Input file path is a symlink/reparse point or not UTF-8 representable for `ffmpeg` argv.
    UnsafeFilePath(String),
    /// Duplicate canonical relative asset path supplied in the same batch.
    DuplicateAsset(String),
}

impl fmt::Display for SbsVideoError {
    /// Formats a plain-language, host-path-redacted error diagnostic (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTargetVariant => {
                f.write_str("SBS video conversion requires FullSbs3D or HalfSbs3D target variant")
            }
            Self::DepthOutOfRange => write!(
                f,
                "SBS video depth_strength must be finite and within {MIN_SBS_DEPTH_STRENGTH}..={MAX_SBS_DEPTH_STRENGTH}"
            ),
            Self::ConvergenceOutOfRange => write!(
                f,
                "SBS video convergence must be finite and within {MIN_SBS_CONVERGENCE}..={MAX_SBS_CONVERGENCE}"
            ),
            Self::CrfOutOfRange(crf) => write!(
                f,
                "SBS video CRF {crf} is outside supported range {MIN_SBS_VIDEO_CRF}..={MAX_SBS_VIDEO_CRF}"
            ),
            Self::TargetFpsOutOfRange(fps) => write!(
                f,
                "SBS video target_fps {fps} is outside supported range {MIN_SBS_TARGET_FPS}..={MAX_SBS_TARGET_FPS}"
            ),
            Self::InvalidRoot { role, detail } => {
                write!(f, "invalid {role}: {}", redact_host_paths(detail))
            }
            Self::OverlappingRoots => {
                f.write_str("output_root must not equal or reside inside input_root")
            }
            Self::OutputGuard(detail) => {
                write!(
                    f,
                    "output_root rejected by output guard: {}",
                    redact_host_paths(detail)
                )
            }
            Self::InvalidRelativeAssetPath(reason) => {
                write!(
                    f,
                    "invalid canonical relative video path: {}",
                    redact_host_paths(reason)
                )
            }
            Self::UnsafeFilePath(detail) => {
                write!(f, "unsafe video file path: {}", redact_host_paths(detail))
            }
            Self::DuplicateAsset(rel) => {
                write!(
                    f,
                    "duplicate video asset path in conversion plan: {}",
                    redact_host_paths(rel)
                )
            }
        }
    }
}

impl fmt::Debug for SbsVideoError {
    /// Formats a host-path-redacted debug representation (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTargetVariant => f.write_str("InvalidTargetVariant"),
            Self::DepthOutOfRange => f.write_str("DepthOutOfRange"),
            Self::ConvergenceOutOfRange => f.write_str("ConvergenceOutOfRange"),
            Self::CrfOutOfRange(crf) => f.debug_tuple("CrfOutOfRange").field(crf).finish(),
            Self::TargetFpsOutOfRange(fps) => {
                f.debug_tuple("TargetFpsOutOfRange").field(fps).finish()
            }
            Self::InvalidRoot { role, detail } => f
                .debug_struct("InvalidRoot")
                .field("role", role)
                .field("detail", &redact_host_paths(detail))
                .finish(),
            Self::OverlappingRoots => f.write_str("OverlappingRoots"),
            Self::OutputGuard(detail) => f
                .debug_tuple("OutputGuard")
                .field(&redact_host_paths(detail))
                .finish(),
            Self::InvalidRelativeAssetPath(reason) => f
                .debug_tuple("InvalidRelativeAssetPath")
                .field(&redact_host_paths(reason))
                .finish(),
            Self::UnsafeFilePath(detail) => f
                .debug_tuple("UnsafeFilePath")
                .field(&redact_host_paths(detail))
                .finish(),
            Self::DuplicateAsset(rel) => f
                .debug_tuple("DuplicateAsset")
                .field(&redact_host_paths(rel))
                .finish(),
        }
    }
}

impl std::error::Error for SbsVideoError {}

/// Returns `true` when `stem` (case-insensitively) matches a reserved Win32 DOS device name.
fn is_reserved_windows_device_stem(stem: &str) -> bool {
    let lower = stem.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "con"
            | "prn"
            | "aux"
            | "nul"
            | "com1"
            | "com2"
            | "com3"
            | "com4"
            | "com5"
            | "com6"
            | "com7"
            | "com8"
            | "com9"
            | "lpt1"
            | "lpt2"
            | "lpt3"
            | "lpt4"
            | "lpt5"
            | "lpt6"
            | "lpt7"
            | "lpt8"
            | "lpt9"
    )
}

/// Validates and canonicalizes a relative video asset path (forward slashes, no traversal,
/// no leading `-`, no control chars, no reserved Windows device names, allowed video extension).
pub fn validate_canonical_video_rel_path(raw: &str) -> Result<String, SbsVideoError> {
    if raw.is_empty() || raw.len() > MAX_VIDEO_REL_PATH_BYTES {
        return Err(SbsVideoError::InvalidRelativeAssetPath(
            "path is empty or exceeds maximum length".to_owned(),
        ));
    }
    if raw.bytes().any(|b| b == 0 || b.is_ascii_control()) {
        return Err(SbsVideoError::InvalidRelativeAssetPath(
            "path contains control or NUL bytes".to_owned(),
        ));
    }
    if raw.contains('\\') || raw.starts_with('/') || raw.contains(':') {
        return Err(SbsVideoError::InvalidRelativeAssetPath(
            "path must be a relative forward-slash path without drive letters or backslashes"
                .to_owned(),
        ));
    }
    if raw.starts_with('-') {
        return Err(SbsVideoError::InvalidRelativeAssetPath(
            "path must not start with `-`".to_owned(),
        ));
    }

    let mut segments = Vec::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." {
            return Err(SbsVideoError::InvalidRelativeAssetPath(
                "path must not contain empty, `.`, or `..` segments".to_owned(),
            ));
        }
        if seg.starts_with('-') || seg.ends_with(['.', ' ']) {
            return Err(SbsVideoError::InvalidRelativeAssetPath(
                "path segment has forbidden leading `-` or trailing dot/space".to_owned(),
            ));
        }
        if !seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        {
            return Err(SbsVideoError::InvalidRelativeAssetPath(
                "path segments must contain only ASCII alphanumerics, `_`, `-`, or `.`".to_owned(),
            ));
        }
        let dev_stem = seg.split('.').next().unwrap_or(seg);
        if is_reserved_windows_device_stem(dev_stem) {
            return Err(SbsVideoError::InvalidRelativeAssetPath(
                "path segment uses a reserved Windows device name".to_owned(),
            ));
        }
        segments.push(seg);
    }

    let file_name = segments.last().copied().unwrap_or("");
    let Some((stem, ext)) = file_name.rsplit_once('.') else {
        return Err(SbsVideoError::InvalidRelativeAssetPath(
            "video asset filename must include an extension".to_owned(),
        ));
    };
    if stem.is_empty() {
        return Err(SbsVideoError::InvalidRelativeAssetPath(
            "video asset filename must have a non-empty stem".to_owned(),
        ));
    }
    let ext_lower = ext.to_ascii_lowercase();
    if !ALLOWED_VIDEO_EXTENSIONS.contains(&ext_lower.as_str()) {
        return Err(SbsVideoError::InvalidRelativeAssetPath(format!(
            "unsupported video extension `.{ext_lower}`"
        )));
    }

    Ok(segments.join("/"))
}

/// Computes the deterministic canonical relative path for `variant` from a validated 2D `base_2d_rel`.
///
/// Rejects `base_2d_rel` inputs that are already nested under `sbs3d/` and validates the resulting
/// candidate variant path against all canonical length and segment bounds.
pub fn variant_relative_path(
    base_2d_rel: &str,
    variant: SbsVideoVariant,
) -> Result<String, SbsVideoError> {
    let canonical = validate_canonical_video_rel_path(base_2d_rel)?;
    if canonical
        .split('/')
        .next()
        .is_some_and(|first| first.eq_ignore_ascii_case("sbs3d"))
    {
        return Err(SbsVideoError::InvalidRelativeAssetPath(
            "base 2D video path must not already reside under `sbs3d/`".to_owned(),
        ));
    }
    match variant.subdir_prefix() {
        None => Ok(canonical),
        Some(prefix) => {
            let candidate = format!("{prefix}/{canonical}");
            validate_canonical_video_rel_path(&candidate)
        }
    }
}

/// Returns `true` when `meta` represents a symlink or Windows reparse point.
fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if crate::windows_paths::has_win32_reparse_attribute(meta.file_attributes()) {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Validates an absolute root path (`input_root` or `output_root`), refusing relative paths,
/// bare filesystem roots, device namespaces, control bytes, `..` traversal, trailing dots/spaces,
/// and symlinks/reparse points along existing ancestors.
fn validate_root_path(root: &Path, role: &'static str) -> Result<(), SbsVideoError> {
    let raw_bytes = root.as_os_str().as_encoded_bytes();
    if raw_bytes.is_empty() {
        return Err(SbsVideoError::InvalidRoot {
            role,
            detail: "path must not be empty".to_owned(),
        });
    }
    if raw_bytes.iter().any(|&b| b == 0 || b.is_ascii_control()) {
        return Err(SbsVideoError::InvalidRoot {
            role,
            detail: "path contains control or NUL bytes".to_owned(),
        });
    }
    if !root.is_absolute() {
        return Err(SbsVideoError::InvalidRoot {
            role,
            detail: "path must be absolute".to_owned(),
        });
    }
    if root.components().any(|c| {
        matches!(c, Component::ParentDir | Component::CurDir)
            || matches!(c, Component::Normal(seg) if seg == ".." || seg == ".")
    }) {
        return Err(SbsVideoError::InvalidRoot {
            role,
            detail: "path must not contain `.` or `..` traversal".to_owned(),
        });
    }

    let mut has_normal_segment = false;
    for comp in root.components() {
        match comp {
            Component::Prefix(prefix) => {
                if matches!(prefix.kind(), std::path::Prefix::DeviceNS(_)) {
                    return Err(SbsVideoError::InvalidRoot {
                        role,
                        detail: "Windows device namespace prefixes are not allowed".to_owned(),
                    });
                }
            }
            Component::Normal(seg) => {
                has_normal_segment = true;
                let seg_bytes = seg.as_encoded_bytes();
                if matches!(seg_bytes.last(), Some(b'.' | b' ')) {
                    return Err(SbsVideoError::InvalidRoot {
                        role,
                        detail: "path segment must not end with trailing dot or space".to_owned(),
                    });
                }
            }
            _ => {}
        }
    }
    if !has_normal_segment {
        return Err(SbsVideoError::InvalidRoot {
            role,
            detail: "path must name a directory below the filesystem root".to_owned(),
        });
    }

    // Walk existing path components and refuse symlinks or Windows reparse points.
    let mut cursor = PathBuf::new();
    for comp in root.components() {
        match comp {
            Component::Prefix(prefix) => {
                cursor.push(prefix.as_os_str());
                continue;
            }
            Component::RootDir => {
                cursor.push(comp.as_os_str());
                continue;
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(SbsVideoError::InvalidRoot {
                    role,
                    detail: "path must not contain `..` traversal".to_owned(),
                });
            }
            Component::Normal(seg) => cursor.push(seg),
        }
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) {
                    return Err(SbsVideoError::InvalidRoot {
                        role,
                        detail: format!(
                            "symlink or reparse point refused at {}",
                            redact_host_paths(&cursor.to_string_lossy())
                        ),
                    });
                }
                if !meta.is_dir() {
                    return Err(SbsVideoError::InvalidRoot {
                        role,
                        detail: format!(
                            "existing non-directory entry at {}",
                            redact_host_paths(&cursor.to_string_lossy())
                        ),
                    });
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => break,
            Err(err) => {
                return Err(SbsVideoError::InvalidRoot {
                    role,
                    detail: format!("metadata check failed ({})", err.kind()),
                });
            }
        }
    }
    Ok(())
}

/// Strips Windows `\\?\` / `\\?\UNC\` extended-length verbatim prefixes for clean `ffmpeg` argv paths.
fn strip_windows_verbatim_path(path: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(raw) = path.to_str() {
            if let Some(rest) = raw.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{rest}"));
            }
            if let Some(rest) = raw.strip_prefix(r"\\?\") {
                return PathBuf::from(rest);
            }
        }
    }
    path.to_path_buf()
}

/// Joins a validated canonical forward-slash `rel` path under `root`, walking every existing
/// intermediate parent directory and leaf file to refuse symlinks, Win32 reparse points,
/// non-directory intermediate entries, non-file leaf entries, and non-`NotFound` I/O failures.
fn resolve_verified_asset_path_under_root(
    root: &Path,
    rel: &str,
    role: &'static str,
) -> Result<PathBuf, SbsVideoError> {
    let parts: Vec<&str> = rel.split('/').collect();
    let mut full_path = root.to_path_buf();
    for seg in &parts {
        full_path.push(seg);
    }

    let mut cursor = root.to_path_buf();
    let mut parent_exists = true;
    if parts.len() > 1 {
        for dir_seg in &parts[..parts.len() - 1] {
            cursor.push(dir_seg);
            match fs::symlink_metadata(&cursor) {
                Ok(meta) => {
                    if is_symlink_or_reparse(&meta) {
                        return Err(SbsVideoError::UnsafeFilePath(format!(
                            "{role} intermediate directory at {} must not be a symlink or reparse point",
                            redact_host_paths(&cursor.to_string_lossy())
                        )));
                    }
                    if !meta.is_dir() {
                        return Err(SbsVideoError::UnsafeFilePath(format!(
                            "{role} intermediate entry at {} must be a directory",
                            redact_host_paths(&cursor.to_string_lossy())
                        )));
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    parent_exists = false;
                    break;
                }
                Err(err) => {
                    return Err(SbsVideoError::UnsafeFilePath(format!(
                        "{role} intermediate metadata check failed ({})",
                        err.kind()
                    )));
                }
            }
        }
    }

    if parent_exists {
        match fs::symlink_metadata(&full_path) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) || !meta.is_file() {
                    return Err(SbsVideoError::UnsafeFilePath(format!(
                        "{role} asset at {} must be a regular non-symlink file",
                        redact_host_paths(&full_path.to_string_lossy())
                    )));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(SbsVideoError::UnsafeFilePath(format!(
                    "{role} asset metadata check failed ({})",
                    err.kind()
                )));
            }
        }
    }

    Ok(strip_windows_verbatim_path(&full_path))
}

/// Returns `true` when `input_path` and `output_path` refer to the same path or underlying file.
fn paths_alias_same_file(input_path: &Path, output_path: &Path, fold_case: bool) -> bool {
    if is_same_or_under(output_path, input_path, fold_case)
        || is_same_or_under(input_path, output_path, fold_case)
    {
        return true;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let (Ok(in_meta), Ok(out_meta)) = (
            fs::symlink_metadata(input_path),
            fs::symlink_metadata(output_path),
        ) {
            if in_meta.dev() == out_meta.dev() && in_meta.ino() == out_meta.ino() {
                return true;
            }
        }
    }
    if let (Ok(in_canon), Ok(out_canon)) =
        (fs::canonicalize(input_path), fs::canonicalize(output_path))
    {
        if is_same_or_under(&out_canon, &in_canon, fold_case)
            && is_same_or_under(&in_canon, &out_canon, fold_case)
        {
            return true;
        }
    }
    false
}

/// Returns `true` if `candidate` equals or lies inside `root` (folding case on case-insensitive OSes).
fn is_same_or_under(candidate: &Path, root: &Path, fold_case: bool) -> bool {
    let normalize = |p: &Path| -> Vec<String> {
        let raw = p.to_string_lossy();
        let stripped = raw
            .strip_prefix(r"\\?\UNC\")
            .map(|r| format!(r"\\{r}"))
            .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_owned))
            .unwrap_or_else(|| raw.into_owned());
        stripped
            .replace('\\', "/")
            .split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .map(|s| {
                if fold_case {
                    s.to_ascii_lowercase()
                } else {
                    s.to_owned()
                }
            })
            .collect()
    };
    let c = normalize(candidate);
    let r = normalize(root);
    !r.is_empty() && c.len() >= r.len() && c[..r.len()] == r[..]
}

/// Validates conversion parameters (`variant`, `depth_strength`, `convergence`, `crf`, `target_fps`).
fn validate_params(params: &SbsVideoConversionParams) -> Result<(u32, u32), SbsVideoError> {
    let Some((width, height)) = params.variant.target_dimensions() else {
        return Err(SbsVideoError::InvalidTargetVariant);
    };
    if !params.depth_strength.is_finite()
        || !(MIN_SBS_DEPTH_STRENGTH..=MAX_SBS_DEPTH_STRENGTH).contains(&params.depth_strength)
    {
        return Err(SbsVideoError::DepthOutOfRange);
    }
    if !params.convergence.is_finite()
        || !(MIN_SBS_CONVERGENCE..=MAX_SBS_CONVERGENCE).contains(&params.convergence)
    {
        return Err(SbsVideoError::ConvergenceOutOfRange);
    }
    if !(MIN_SBS_VIDEO_CRF..=MAX_SBS_VIDEO_CRF).contains(&params.crf) {
        return Err(SbsVideoError::CrfOutOfRange(params.crf));
    }
    if let Some(fps) = params.target_fps {
        if !(MIN_SBS_TARGET_FPS..=MAX_SBS_TARGET_FPS).contains(&fps) {
            return Err(SbsVideoError::TargetFpsOutOfRange(fps));
        }
    }
    Ok((width, height))
}

/// Builds a deterministic non-shell `ffmpeg` argv vector for one SBS conversion job.
fn build_ffmpeg_argv(
    input_path: &Path,
    output_path: &Path,
    params: &SbsVideoConversionParams,
    out_width: u32,
    out_height: u32,
) -> Result<Vec<String>, SbsVideoError> {
    let input_str = input_path
        .to_str()
        .ok_or_else(|| SbsVideoError::UnsafeFilePath("input path is not valid UTF-8".to_owned()))?;
    let output_str = output_path.to_str().ok_or_else(|| {
        SbsVideoError::UnsafeFilePath("output path is not valid UTF-8".to_owned())
    })?;
    if input_str.starts_with('-') || output_str.starts_with('-') {
        return Err(SbsVideoError::UnsafeFilePath(
            "input and output paths must not start with `-`".to_owned(),
        ));
    }

    let eye_width = out_width / 2;
    // Deterministic horizontal disparity offset in pixels derived from bounded depth & convergence.
    let max_shift_px: i32 = if params.variant == SbsVideoVariant::FullSbs3D {
        24
    } else {
        12
    };
    let disparity_px =
        ((params.depth_strength * max_shift_px as f32).round() as i32).clamp(0, max_shift_px);
    let convergence_px = ((params.convergence * (max_shift_px / 2) as f32).round() as i32)
        .clamp(-(max_shift_px / 2), max_shift_px / 2);
    let total_shift_px = (disparity_px + convergence_px).clamp(-max_shift_px, max_shift_px);
    let abs_shift = total_shift_px.unsigned_abs();
    let pad_w = eye_width + abs_shift;
    let (left_crop_x, right_crop_x) = if total_shift_px >= 0 {
        (0u32, abs_shift)
    } else {
        (abs_shift, 0u32)
    };

    // Deterministic side-by-side filtergraph scaling per-eye streams and stacking horizontally.
    let mut filter = format!(
        "[0:v]scale={eye_width}:{out_height}:flags=lanczos,split=2[vl][vr];\
         [vl]pad={pad_w}:{out_height}:{left_crop_x}:0:black,crop={eye_width}:{out_height}:0:0[le];\
         [vr]pad={pad_w}:{out_height}:{right_crop_x}:0:black,crop={eye_width}:{out_height}:0:0[re];\
         [le][re]hstack=inputs=2"
    );
    if let Some(fps) = params.target_fps {
        filter.push_str(&format!(",fps={fps}"));
    }
    filter.push_str("[vout]");

    let stereo_tag = match params.variant {
        SbsVideoVariant::FullSbs3D | SbsVideoVariant::HalfSbs3D => "side_by_side_left_first",
        SbsVideoVariant::Standard2D => return Err(SbsVideoError::InvalidTargetVariant),
    };

    Ok(vec![
        "ffmpeg".to_owned(),
        "-nostdin".to_owned(),
        "-hide_banner".to_owned(),
        "-y".to_owned(),
        "-i".to_owned(),
        input_str.to_owned(),
        "-filter_complex".to_owned(),
        filter,
        "-map".to_owned(),
        "[vout]".to_owned(),
        "-map".to_owned(),
        "0:a?".to_owned(),
        "-c:v".to_owned(),
        "libx264".to_owned(),
        "-crf".to_owned(),
        params.crf.to_string(),
        "-pix_fmt".to_owned(),
        "yuv420p".to_owned(),
        "-metadata:s:v:0".to_owned(),
        format!("stereo_mode={stereo_tag}"),
        "-c:a".to_owned(),
        "copy".to_owned(),
        "-movflags".to_owned(),
        "+faststart".to_owned(),
        output_str.to_owned(),
    ])
}

/// Plans deterministic owner-side 3D SBS video conversion jobs using an explicit [`OutputGuard`]
/// and git probe callback (enabling deterministic unit tests without mutating host state).
pub fn plan_sbs_video_conversion_with_guard<S: AsRef<str>>(
    input_root: &Path,
    output_root: &Path,
    relative_assets: &[S],
    params: &SbsVideoConversionParams,
    guard: &OutputGuard,
    git_run: GitRun<'_>,
) -> Result<Vec<SbsVideoJob>, SbsVideoError> {
    let (out_width, out_height) = validate_params(params)?;
    validate_root_path(input_root, "input_root")?;
    validate_root_path(output_root, "output_root")?;

    let checked_output_root =
        guard
            .check_out_location(output_root, git_run)
            .map_err(|err: OutputGuardError| {
                SbsVideoError::OutputGuard(redact_host_paths(&err.to_string()))
            })?;

    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let normalized_input_root =
        normalize_abs_in(input_root, &cwd).unwrap_or_else(|_| input_root.to_path_buf());
    let fold_case = OutputGuardOs::current().case_insensitive();
    if is_same_or_under(&checked_output_root, &normalized_input_root, fold_case)
        || is_same_or_under(&normalized_input_root, &checked_output_root, fold_case)
    {
        return Err(SbsVideoError::OverlappingRoots);
    }

    let mut seen_ci = std::collections::BTreeSet::new();
    let mut jobs = Vec::with_capacity(relative_assets.len());

    for raw_rel in relative_assets {
        let source_rel = validate_canonical_video_rel_path(raw_rel.as_ref())?;
        if !seen_ci.insert(source_rel.to_ascii_lowercase()) {
            return Err(SbsVideoError::DuplicateAsset(source_rel));
        }
        let output_rel = variant_relative_path(&source_rel, params.variant)?;

        let input_path =
            resolve_verified_asset_path_under_root(&normalized_input_root, &source_rel, "input")?;
        let output_path =
            resolve_verified_asset_path_under_root(&checked_output_root, &output_rel, "output")?;
        if paths_alias_same_file(&input_path, &output_path, fold_case) {
            return Err(SbsVideoError::UnsafeFilePath(
                "input and output video paths must not alias the same file".to_owned(),
            ));
        }

        let ffmpeg_argv =
            build_ffmpeg_argv(&input_path, &output_path, params, out_width, out_height)?;
        jobs.push(SbsVideoJob {
            source_rel,
            output_rel,
            input_path,
            output_path,
            variant: params.variant,
            output_width: out_width,
            output_height: out_height,
            ffmpeg_argv,
        });
    }

    Ok(jobs)
}

/// Resolves the default application data root best-effort so [`plan_sbs_video_conversion`]
/// prevents outputs from landing inside the app's own data directory.
fn default_host_app_data_root() -> Option<PathBuf> {
    let os = crate::app_dirs::AppOs::current()?;
    let ids = crate::app_dirs::AppIds::new("oot")
        .ok()?
        .with_mac_folder("OOT-Universal")
        .ok()?
        .with_data_dir_var("OOT_DATA_DIR");
    let vars =
        crate::app_dirs::Vars::from_lookup(os, ids.data_dir_var(), |k| std::env::var(k).ok())
            .ok()?;
    Some(crate::app_dirs::AppDirs::for_os(os, &ids, &vars).data)
}

/// Plans deterministic owner-side 3D SBS video conversion jobs using the host environment's
/// default [`OutputGuard`] and [`host_git`] repository check (`R28` / `M10`).
pub fn plan_sbs_video_conversion<S: AsRef<str>>(
    input_root: &Path,
    output_root: &Path,
    relative_assets: &[S],
    params: &SbsVideoConversionParams,
) -> Result<Vec<SbsVideoJob>, SbsVideoError> {
    let guard = OutputGuard::from_lookup(
        OutputGuardOs::current(),
        Some(input_root.to_path_buf()),
        default_host_app_data_root(),
        Vec::new(),
        |key| std::env::var(key).ok(),
    );
    let mut git_probe = host_git;
    plan_sbs_video_conversion_with_guard(
        input_root,
        output_root,
        relative_assets,
        params,
        &guard,
        &mut git_probe,
    )
}

/// Presence and integrity verification status for one converted 3D SBS video variant.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct VideoVariantStatus {
    /// Whether the converted variant file exists on disk.
    pub present: bool,
    /// Whether the converted variant passed integrity/hash verification.
    pub verified: bool,
}

impl VideoVariantStatus {
    /// Variant is absent on disk.
    pub const ABSENT: Self = Self {
        present: false,
        verified: false,
    };

    /// Variant is present on disk and verified intact.
    pub const VERIFIED: Self = Self {
        present: true,
        verified: true,
    };

    /// Variant is present on disk but failed integrity verification (corrupt or truncated).
    pub const CORRUPT: Self = Self {
        present: true,
        verified: false,
    };

    /// Classifies an observed on-disk variant file, treating zero-byte (`size_bytes == 0`) or
    /// unverified files as [`Self::CORRUPT`] so truncated outputs never swap over `Standard2D`.
    #[must_use]
    pub const fn from_disk_check(present: bool, size_bytes: u64, integrity_verified: bool) -> Self {
        if !present {
            Self::ABSENT
        } else if size_bytes == 0 || !integrity_verified {
            Self::CORRUPT
        } else {
            Self::VERIFIED
        }
    }
}

/// Probes converted Full SBS and Half SBS video variants on disk under `converted_root` for a
/// validated 2D `base_2d_rel`, refusing symlinks/reparse points and classifying zero-byte or
/// unverified files as [`VideoVariantStatus::CORRUPT`].
pub fn probe_video_variants_on_disk(
    converted_root: &Path,
    base_2d_rel: &str,
    full_integrity_ok: bool,
    half_integrity_ok: bool,
) -> Result<AvailableVideoVariants, SbsVideoError> {
    validate_root_path(converted_root, "output_root")?;
    let probe_one = |variant: SbsVideoVariant,
                     integrity_ok: bool|
     -> Result<VideoVariantStatus, SbsVideoError> {
        let rel = variant_relative_path(base_2d_rel, variant)?;
        let path = resolve_verified_asset_path_under_root(converted_root, &rel, "variant")?;
        match fs::symlink_metadata(&path) {
            Ok(meta) => {
                if is_symlink_or_reparse(&meta) || !meta.is_file() {
                    return Err(SbsVideoError::UnsafeFilePath(format!(
                        "variant asset at {} must be a regular non-symlink file",
                        redact_host_paths(&path.to_string_lossy())
                    )));
                }
                Ok(VideoVariantStatus::from_disk_check(
                    true,
                    meta.len(),
                    integrity_ok,
                ))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                Ok(VideoVariantStatus::ABSENT)
            }
            Err(err) => Err(SbsVideoError::UnsafeFilePath(format!(
                "variant asset metadata check failed ({})",
                err.kind()
            ))),
        }
    };
    Ok(AvailableVideoVariants {
        full_sbs: probe_one(SbsVideoVariant::FullSbs3D, full_integrity_ok)?,
        half_sbs: probe_one(SbsVideoVariant::HalfSbs3D, half_integrity_ok)?,
    })
}

/// Availability table of converted 3D SBS variants for a single 2D base video asset.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct AvailableVideoVariants {
    /// Status of the Full SBS (`3840x1080`) converted variant.
    pub full_sbs: VideoVariantStatus,
    /// Status of the Half SBS (`1920x1080`) converted variant.
    pub half_sbs: VideoVariantStatus,
}

/// Reason [`select_video_asset_for_display`] fell back to the 2D base video asset.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum VideoSwapFallbackReason {
    /// Active display mode is 2D (`ResolvedStereoMode::Off2D`).
    StereoInactive,
    /// Runtime automatic 2D/3D video swapping is disabled in settings.
    AutoSwapDisabled,
    /// Matching converted 3D SBS variant is absent on disk.
    VariantAbsent,
    /// Matching converted 3D SBS variant is present but unverified/corrupt.
    VariantCorruptOrUnverified,
}

/// Result of [`select_video_asset_for_display`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct VideoSwapDecision {
    /// Variant selected for playback (`Standard2D`, `FullSbs3D`, or `HalfSbs3D`).
    pub selected_variant: SbsVideoVariant,
    /// Canonical relative path of the selected video asset.
    pub selected_rel_path: String,
    /// `true` when playback swapped to a verified 3D SBS variant.
    pub swapped_to_3d: bool,
    /// Present when playback remained on `Standard2D`.
    pub fallback_reason: Option<VideoSwapFallbackReason>,
}

/// Selects the matching 2D or 3D SBS video asset for the active display mode.
///
/// - When `resolved_stereo_mode` is `FullSbs` (desktop XREAL) or `HalfSbs` (Android XREAL),
///   `auto_swap_enabled` is `true`, and the matching converted variant is both `present` and
///   `verified`, swaps automatically to that 3D SBS variant.
/// - Otherwise falls back deterministically to `Standard2D` with a structured
///   [`VideoSwapFallbackReason`].
pub fn select_video_asset_for_display(
    base_2d_rel: &str,
    resolved_stereo_mode: ResolvedStereoMode,
    auto_swap_enabled: bool,
    available_variants: AvailableVideoVariants,
) -> Result<VideoSwapDecision, SbsVideoError> {
    let canonical_2d = variant_relative_path(base_2d_rel, SbsVideoVariant::Standard2D)?;

    if !auto_swap_enabled {
        return Ok(VideoSwapDecision {
            selected_variant: SbsVideoVariant::Standard2D,
            selected_rel_path: canonical_2d,
            swapped_to_3d: false,
            fallback_reason: Some(VideoSwapFallbackReason::AutoSwapDisabled),
        });
    }

    let (target_variant, status) = match resolved_stereo_mode {
        ResolvedStereoMode::Off2D => {
            return Ok(VideoSwapDecision {
                selected_variant: SbsVideoVariant::Standard2D,
                selected_rel_path: canonical_2d,
                swapped_to_3d: false,
                fallback_reason: Some(VideoSwapFallbackReason::StereoInactive),
            });
        }
        ResolvedStereoMode::FullSbs => (SbsVideoVariant::FullSbs3D, available_variants.full_sbs),
        ResolvedStereoMode::HalfSbs => (SbsVideoVariant::HalfSbs3D, available_variants.half_sbs),
    };

    if status.present && status.verified {
        let swapped_rel = variant_relative_path(&canonical_2d, target_variant)?;
        return Ok(VideoSwapDecision {
            selected_variant: target_variant,
            selected_rel_path: swapped_rel,
            swapped_to_3d: true,
            fallback_reason: None,
        });
    }

    let reason = if status.present {
        VideoSwapFallbackReason::VariantCorruptOrUnverified
    } else {
        VideoSwapFallbackReason::VariantAbsent
    };
    Ok(VideoSwapDecision {
        selected_variant: SbsVideoVariant::Standard2D,
        selected_rel_path: canonical_2d,
        swapped_to_3d: false,
        fallback_reason: Some(reason),
    })
}
