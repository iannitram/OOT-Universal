#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Android on-device compiler sandbox bounds and W^X / process-isolation policy (`Wave 37`).
//!
//! Enforces strict safety invariants for any on-device compiler invocation on Android:
//! - Executable toolchain binaries must live inside the app's read-only code directory
//!   (never in writable cache/data/external storage — W^X compliance).
//! - Work/output directories must be isolated under the app's private staging directory.
//! - Memory, wall-clock timeout, and parallelism caps prevent OOM kills on handhelds.
//! - No game-data/external-storage ambient paths or untrusted `LD_PRELOAD` overrides.

use std::fmt;

/// Maximum default parallel compile jobs allowed on an Android device.
pub const MAX_ANDROID_COMPILER_JOBS: u32 = 4;

/// Maximum default compiler wall-clock timeout in seconds (10 minutes).
pub const MAX_ANDROID_COMPILER_TIMEOUT_SECS: u64 = 600;

/// Maximum default memory budget in bytes for an on-device compile step (2 GiB).
pub const MAX_ANDROID_COMPILER_MEMORY_BYTES: u64 = 2 * 1024 * 1024 * 1024;

/// Input configuration validated against Android compiler sandbox bounds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidCompilerSpec {
    /// Path to the compiler binary (must be under `read_only_bin_root`).
    pub binary_path: String,
    /// App read-only executable root (e.g. `nativeLibraryDir`).
    pub read_only_bin_root: String,
    /// Writable scratch directory for compiler intermediates.
    pub scratch_dir: String,
    /// Allowed private app data root containing `scratch_dir`.
    pub private_data_root: String,
    /// Requested parallelism.
    pub jobs: u32,
    /// Requested wall-clock timeout in seconds.
    pub timeout_secs: u64,
    /// Requested memory budget in bytes.
    pub memory_budget_bytes: u64,
    /// Optional environment variable pairs forwarded to the compiler.
    pub env: Vec<(String, String)>,
}

/// Violation detected by [`validate_android_compiler_spec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompilerBoundsError {
    /// Executable path traverses or escapes `read_only_bin_root` (W^X violation).
    WxViolation(&'static str),
    /// Scratch directory traverses or escapes `private_data_root`.
    IsolationViolation(&'static str),
    /// Jobs, timeout, or memory limit exceeds safe Android bounds.
    ResourceLimitExceeded(&'static str),
    /// Forbidden environment variable (e.g. `LD_PRELOAD` or `LD_LIBRARY_PATH`).
    ForbiddenEnv(&'static str),
}

impl fmt::Display for CompilerBoundsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WxViolation(msg) => write!(f, "W^X violation: {msg}"),
            Self::IsolationViolation(msg) => write!(f, "isolation violation: {msg}"),
            Self::ResourceLimitExceeded(msg) => write!(f, "resource limit exceeded: {msg}"),
            Self::ForbiddenEnv(msg) => write!(f, "forbidden environment variable: {msg}"),
        }
    }
}

impl std::error::Error for CompilerBoundsError {}

fn parse_posix_abs_segments(path: &str) -> Option<Vec<&str>> {
    if !path.starts_with('/')
        || path.contains('\\')
        || path.bytes().any(|b| matches!(b, 0 | b'\r' | b'\n'))
    {
        return None;
    }
    let mut segs = Vec::new();
    for seg in path.split('/').skip(1) {
        if seg.is_empty() {
            continue;
        }
        if seg == "." || seg == ".." {
            return None;
        }
        segs.push(seg);
    }
    if segs.is_empty() {
        return None;
    }
    Some(segs)
}

fn is_strict_subpath(child: &str, parent: &str) -> bool {
    let (Some(child_segs), Some(parent_segs)) = (
        parse_posix_abs_segments(child),
        parse_posix_abs_segments(parent),
    ) else {
        return false;
    };
    child_segs.len() > parent_segs.len() && child_segs[..parent_segs.len()] == parent_segs[..]
}

fn is_writable_shared_storage(path: &str) -> bool {
    let Some(segs) = parse_posix_abs_segments(path) else {
        return false;
    };
    let lower: Vec<String> = segs.iter().map(|s| s.to_ascii_lowercase()).collect();
    let prefixes: &[&[&str]] = &[
        &["sdcard"],
        &["storage", "emulated"],
        &["mnt", "sdcard"],
        &["data", "local", "tmp"],
    ];
    prefixes.iter().any(|prefix| {
        lower.len() >= prefix.len()
            && lower
                .iter()
                .zip(prefix.iter())
                .all(|(a, b)| a.as_str() == *b)
    })
}

/// Validates an [`AndroidCompilerSpec`] fail-closed against W^X, isolation, resource, and env bounds.
pub fn validate_android_compiler_spec(
    spec: &AndroidCompilerSpec,
) -> Result<(), CompilerBoundsError> {
    if is_writable_shared_storage(&spec.binary_path) {
        return Err(CompilerBoundsError::WxViolation(
            "compiler binary must not reside on writable shared storage",
        ));
    }
    if !is_strict_subpath(&spec.binary_path, &spec.read_only_bin_root) {
        return Err(CompilerBoundsError::WxViolation(
            "compiler binary must live inside read_only_bin_root",
        ));
    }
    if is_writable_shared_storage(&spec.scratch_dir) {
        return Err(CompilerBoundsError::IsolationViolation(
            "scratch directory must not reside on writable shared storage",
        ));
    }
    if !is_strict_subpath(&spec.scratch_dir, &spec.private_data_root) {
        return Err(CompilerBoundsError::IsolationViolation(
            "scratch directory must live inside private_data_root",
        ));
    }
    if spec.jobs == 0 || spec.jobs > MAX_ANDROID_COMPILER_JOBS {
        return Err(CompilerBoundsError::ResourceLimitExceeded(
            "jobs must be within 1..=MAX_ANDROID_COMPILER_JOBS",
        ));
    }
    if spec.timeout_secs == 0 || spec.timeout_secs > MAX_ANDROID_COMPILER_TIMEOUT_SECS {
        return Err(CompilerBoundsError::ResourceLimitExceeded(
            "timeout_secs must be within 1..=MAX_ANDROID_COMPILER_TIMEOUT_SECS",
        ));
    }
    if spec.memory_budget_bytes == 0 || spec.memory_budget_bytes > MAX_ANDROID_COMPILER_MEMORY_BYTES
    {
        return Err(CompilerBoundsError::ResourceLimitExceeded(
            "memory_budget_bytes must be within 1..=MAX_ANDROID_COMPILER_MEMORY_BYTES",
        ));
    }
    for (key, _) in &spec.env {
        if key.starts_with("LD_") || key.starts_with("DYLD_") {
            return Err(CompilerBoundsError::ForbiddenEnv(
                "dynamic loader injection variables are forbidden",
            ));
        }
    }
    Ok(())
}
