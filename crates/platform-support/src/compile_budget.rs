// SPDX-License-Identifier: MIT
//! Memory-bounded compile/recomp job planner and Android SDK/keystore helpers.
//!
//! Adapted from `iannitram/universal-libs` commit
//! `ac5ebddf2aeca7b3f6c97aab997cc1179ec525ee` (MIT);
//! lineage `iannitram/ACNH-Universal` `crates/recomp/src/driver.rs` and
//! `tools/build_android.sh` @ `b7cc8f74405e32454a227ebd36d80239091b688a`.
//!
//! Upstream copyrights:
//! - Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
//! - Copyright (c) 2026 ACNHRecomp contributors
//! - Copyright (c) 2026 iannitram
//!
//! License text: `crates/platform-support/licenses/universal-libs-MIT.txt`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fmt;
use std::path::PathBuf;

/// Default Android signing keystore filename.
pub const KEYSTORE_FILE: &str = "android.keystore";
/// Pinned Android NDK version expected for native builds.
pub const NDK_VERSION: &str = "28.2.13676358";
/// Pinned Android SDK Build-Tools version.
pub const BUILD_TOOLS: &str = "35.0.0";
/// Target Android compile/platform API level.
pub const PLATFORM_API: u32 = 35;
/// Minimum supported Android API level.
pub const MIN_API: u32 = 29;

/// Estimated RAM footprint per C/C++ compile worker, in MiB.
pub const MB_PER_COMPILE_JOB: usize = 700;
/// Estimated RAM footprint per recompilation worker, in MiB.
pub const MB_PER_RECOMP_JOB: usize = 300;
/// Headroom reserved for the OS and parent process, in MiB.
pub const MB_RESERVED: usize = 1000;

/// Errors produced by compile-budget parsing or keystore path validation (`M10`-safe).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompileBudgetError {
    /// Provided slug was empty, started with `-`, or contained disallowed characters.
    InvalidSlug,
    /// Required environment key for keystore path resolution was missing or empty.
    MissingConfigDir,
    /// `/proc/meminfo` text did not contain a valid `MemAvailable:` or `MemFree:` line.
    InvalidMeminfo,
}

impl fmt::Display for CompileBudgetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSlug => f.write_str("invalid keystore slug"),
            Self::MissingConfigDir => f.write_str("missing config directory variable"),
            Self::InvalidMeminfo => f.write_str("meminfo missing usable memory entry"),
        }
    }
}

impl std::error::Error for CompileBudgetError {}

/// Computes how many build jobs to run: bounded by `cores` and available RAM
/// at `per_job_mb` each after leaving [`MB_RESERVED`] MiB free, always at least `1`.
///
/// A `per_job_mb` value of `0` disables the memory limit.
pub fn compile_jobs(cores: usize, avail_mb: usize, per_job_mb: usize) -> usize {
    let fit = avail_mb
        .saturating_sub(MB_RESERVED)
        .checked_div(per_job_mb)
        .unwrap_or(usize::MAX);
    cores.min(fit).max(1)
}

/// Parses free memory in MiB from `/proc/meminfo` text (`MemAvailable:`, with
/// `MemFree:` fallback for Git Bash / MSYS2 where `MemAvailable:` is absent).
pub fn mem_available_mb(meminfo: &str) -> Option<usize> {
    let parse_line = |prefix: &str| {
        meminfo
            .lines()
            .find_map(|line| line.strip_prefix(prefix))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()
            .map(|kb| usize::try_from(kb / 1024).unwrap_or(usize::MAX))
    };
    parse_line("MemAvailable:").or_else(|| parse_line("MemFree:"))
}

/// Strict variant of [`mem_available_mb`] returning [`CompileBudgetError::InvalidMeminfo`]
/// when no valid entry is present.
pub fn parse_mem_available_mb(meminfo: &str) -> Result<usize, CompileBudgetError> {
    mem_available_mb(meminfo).ok_or(CompileBudgetError::InvalidMeminfo)
}

/// Computes usable build memory on macOS in MiB: half of `hw.memsize` bytes.
pub fn usable_memory_mb(memsize_bytes: u64) -> usize {
    usize::try_from(memsize_bytes / (2 << 20)).unwrap_or(usize::MAX)
}

/// Desktop OS selector for Android signing keystore path resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BuildHostOs {
    /// Linux host (`${XDG_CONFIG_HOME:-$HOME/.config}`).
    Linux,
    /// macOS host (`$HOME/Library/Application Support`).
    Mac,
    /// Windows host (`%APPDATA%`).
    Windows,
}

/// Resolves `<config>/<slug>-universal/android.keystore` (or `<SLUG>_ANDROID_KEYSTORE`
/// override) hermetically from caller-supplied environment lookups.
pub fn android_keystore_path<'a, F>(os: BuildHostOs, slug: &str, mut lookup: F) -> Option<PathBuf>
where
    F: FnMut(&str) -> Option<&'a str>,
{
    let slug = slug.trim();
    if slug.is_empty()
        || !slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || slug.starts_with('-')
    {
        return None;
    }
    let override_var = format!(
        "{}_ANDROID_KEYSTORE",
        slug.to_ascii_uppercase().replace('-', "_")
    );
    if let Some(explicit) = lookup(&override_var).filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(explicit));
    }
    let folder = format!("{slug}-universal");
    match os {
        BuildHostOs::Linux => {
            let config_dir = if let Some(xdg) = lookup("XDG_CONFIG_HOME").filter(|v| !v.is_empty())
            {
                PathBuf::from(xdg)
            } else {
                PathBuf::from(lookup("HOME").filter(|v| !v.is_empty())?).join(".config")
            };
            Some(config_dir.join(folder).join(KEYSTORE_FILE))
        }
        BuildHostOs::Mac => {
            let config_dir = PathBuf::from(lookup("HOME").filter(|v| !v.is_empty())?)
                .join("Library")
                .join("Application Support");
            Some(config_dir.join(folder).join(KEYSTORE_FILE))
        }
        BuildHostOs::Windows => {
            let appdata = lookup("APPDATA").filter(|v| !v.is_empty())?;
            let base = appdata.trim_end_matches(['\\', '/']);
            Some(PathBuf::from(format!("{base}\\{folder}\\{KEYSTORE_FILE}")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compile_jobs_bounds_by_cores_memory_and_floor() {
        assert_eq!(compile_jobs(0, 8192, MB_PER_COMPILE_JOB), 1);
        assert_eq!(compile_jobs(16, 500, MB_PER_COMPILE_JOB), 1);
        assert_eq!(compile_jobs(16, 3800, MB_PER_COMPILE_JOB), 4);
        assert_eq!(compile_jobs(4, 32_768, MB_PER_COMPILE_JOB), 4);
        assert_eq!(compile_jobs(8, 2500, MB_PER_RECOMP_JOB), 5);
        assert_eq!(compile_jobs(8, 0, 0), 8);
    }

    #[test]
    fn mem_available_mb_prefers_memavailable_then_memfree() {
        let linux = "MemTotal: 16384000 kB\nMemFree: 2048000 kB\nMemAvailable: 8192000 kB\n";
        assert_eq!(mem_available_mb(linux), Some(8000));
        let msys2 = "MemTotal: 16384000 kB\nMemFree: 4096000 kB\n";
        assert_eq!(mem_available_mb(msys2), Some(4000));
        assert_eq!(mem_available_mb("Bogus: value\n"), None);
        assert_eq!(
            parse_mem_available_mb("Bogus"),
            Err(CompileBudgetError::InvalidMeminfo)
        );
    }

    #[test]
    fn usable_memory_mb_halves_macos_memsize() {
        assert_eq!(usable_memory_mb(16 * (1 << 30)), 8192);
        assert_eq!(usable_memory_mb(0), 0);
    }

    #[test]
    fn android_keystore_path_resolves_hermetically() {
        assert_eq!(
            android_keystore_path(BuildHostOs::Linux, "oot", |k| match k {
                "XDG_CONFIG_HOME" => Some("/cfg"),
                _ => None,
            }),
            Some(PathBuf::from("/cfg/oot-universal/android.keystore"))
        );
        assert_eq!(
            android_keystore_path(BuildHostOs::Linux, "oot", |k| match k {
                "HOME" => Some("/home/builder"),
                _ => None,
            }),
            Some(PathBuf::from(
                "/home/builder/.config/oot-universal/android.keystore"
            ))
        );
        assert_eq!(
            android_keystore_path(BuildHostOs::Mac, "oot", |k| match k {
                "HOME" => Some("/Users/builder"),
                _ => None,
            }),
            Some(PathBuf::from(
                "/Users/builder/Library/Application Support/oot-universal/android.keystore"
            ))
        );
        assert_eq!(
            android_keystore_path(BuildHostOs::Windows, "oot", |k| match k {
                "APPDATA" => Some("C:\\AppData"),
                _ => None,
            }),
            Some(PathBuf::from(
                "C:\\AppData\\oot-universal\\android.keystore"
            ))
        );
        assert_eq!(
            android_keystore_path(BuildHostOs::Linux, "oot", |k| match k {
                "OOT_ANDROID_KEYSTORE" => Some("/override/key.store"),
                _ => None,
            }),
            Some(PathBuf::from("/override/key.store"))
        );
        assert_eq!(
            android_keystore_path(BuildHostOs::Linux, "-bad", |_| None),
            None
        );
        assert_eq!(
            android_keystore_path(BuildHostOs::Linux, "", |_| None),
            None
        );
    }
}
