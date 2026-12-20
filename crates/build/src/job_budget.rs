// SPDX-License-Identifier: GPL-3.0-only
//! Memory-bounded worker planning for `nx2/build.py` and `nx2/make_game.py`.
//!
//! Uses the same constants and formula as `oot_platform_support::compile_budget`
//! (`MB_PER_COMPILE_JOB = 700`, `MB_PER_RECOMP_JOB = 300`, `MB_RESERVED = 1000`,
//! `hw.memsize / 2` on macOS, `MemAvailable:` / `MemFree:` on Linux/MSYS2)
//! without modifying `crates/build/Cargo.toml` or `Cargo.lock`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Estimated RAM footprint per C/C++ compile worker, in MiB.
pub const MB_PER_COMPILE_JOB: usize = 700;
/// Estimated RAM footprint per recompilation worker, in MiB.
pub const MB_PER_RECOMP_JOB: usize = 300;
/// Headroom reserved for the OS and parent process, in MiB.
pub const MB_RESERVED: usize = 1000;

/// Caller-supplied host memory reading for job-budget planning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemorySource<'a> {
    /// Linux or MSYS2 `/proc/meminfo` file contents.
    LinuxMeminfo(&'a str),
    /// macOS `hw.memsize` in bytes (halved to compute usable build memory).
    MacosMemsizeBytes(u64),
    /// Windows available physical memory in MiB.
    WindowsAvailableMb(usize),
    /// Android available memory in MiB paired with an explicit thermal/UI worker cap.
    AndroidAvailableMb {
        /// Available memory in MiB.
        available_mb: usize,
        /// Optional upper cap from thermal/battery throttling (`0` ignored).
        worker_cap: usize,
    },
}

/// Planned worker counts for the `nx2/build.py` and `nx2/make_game.py` invocations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildJobPlan {
    /// Worker count (`--jobs N`) for compile-heavy steps (`nx2/build.py`).
    pub compile_jobs: usize,
    /// Worker count (`--jobs N`) for recompilation steps (`nx2/make_game.py`).
    pub recomp_jobs: usize,
    /// Effective available memory budget in MiB used to compute the plan.
    pub available_mb: usize,
}

/// Computes bounded worker counts from `cores`, `avail_mb`, and `per_job_mb`.
/// Always returns at least `1`; `per_job_mb == 0` disables the memory limit.
pub fn bounded_jobs(cores: usize, avail_mb: usize, per_job_mb: usize) -> usize {
    let fit = avail_mb
        .saturating_sub(MB_RESERVED)
        .checked_div(per_job_mb)
        .unwrap_or(usize::MAX);
    cores.min(fit).max(1)
}

/// Parses free memory in MiB from `/proc/meminfo` text (`MemAvailable:`, or
/// `MemFree:` fallback when `MemAvailable:` is absent).
pub fn parse_meminfo_available_mb(meminfo: &str) -> Option<usize> {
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

/// Plans `--jobs` worker counts for `nx2/build.py` (compile budget) and
/// `nx2/make_game.py` (recomp budget) from caller-supplied CPU cores and memory.
pub fn plan_build_jobs(cores: usize, source: MemorySource<'_>) -> BuildJobPlan {
    let (available_mb, cap) = match source {
        MemorySource::LinuxMeminfo(text) => (parse_meminfo_available_mb(text).unwrap_or(0), None),
        MemorySource::MacosMemsizeBytes(bytes) => (
            usize::try_from(bytes / (2 << 20)).unwrap_or(usize::MAX),
            None,
        ),
        MemorySource::WindowsAvailableMb(mb) => (mb, None),
        MemorySource::AndroidAvailableMb {
            available_mb,
            worker_cap,
        } => (available_mb, (worker_cap > 0).then_some(worker_cap)),
    };
    let effective_cores = cap.map_or(cores, |limit| cores.min(limit));
    let compile_jobs = bounded_jobs(effective_cores, available_mb, MB_PER_COMPILE_JOB);
    let recomp_jobs = bounded_jobs(effective_cores, available_mb, MB_PER_RECOMP_JOB);
    BuildJobPlan {
        compile_jobs,
        recomp_jobs,
        available_mb,
    }
}

/// Returns the `--jobs N` CLI arguments for `nx2/build.py`.
pub fn build_py_job_args(plan: BuildJobPlan) -> [String; 2] {
    ["--jobs".to_owned(), plan.compile_jobs.to_string()]
}

/// Returns the `--jobs N` CLI arguments for `nx2/make_game.py`.
pub fn make_game_py_job_args(plan: BuildJobPlan) -> [String; 2] {
    ["--jobs".to_owned(), plan.recomp_jobs.to_string()]
}
