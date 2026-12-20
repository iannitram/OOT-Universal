// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted from MagicBeanDev/Longshot commit bda37021b27156a4d1815ca3be342aacd6788919
// (PR #4025, `gpu/vk/linux_pressure.h`, author `charleszard`).

//! Standalone Linux UMA `/proc/meminfo` memory pressure monitor and hysteresis policy.
//!
//! Pure-Rust parser and state machine with zero host OS dependencies so unit tests
//! run deterministically on all platforms.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fmt;

/// Default available-memory reserve (1536 MiB) below which pressure enters
/// [`PressureLevel::Moderate`].
pub const DEFAULT_AVAIL_RESERVE_BYTES: u64 = 1536 * 1024 * 1024;

/// Default critical available-memory threshold (768 MiB) below which pressure
/// enters [`PressureLevel::Critical`].
pub const CRITICAL_AVAIL_BYTES: u64 = 768 * 1024 * 1024;

/// Default hysteresis margin (256 MiB) required above a threshold before
/// stepping down a pressure level.
pub const CLEAR_MARGIN_BYTES: u64 = 256 * 1024 * 1024;

/// Default transient pool cap (48 MiB) applied under [`PressureLevel::Moderate`].
pub const MODERATE_POOL_CAP_BYTES: u64 = 48 * 1024 * 1024;

/// Snapshot of memory counters parsed from Linux `/proc/meminfo` (all values in bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemInfoSnapshot {
    /// Total usable physical RAM (`MemTotal`), if present.
    pub mem_total_bytes: Option<u64>,
    /// Estimate of memory available for starting new workloads (`MemAvailable`).
    pub mem_available_bytes: u64,
    /// Total swap space (`SwapTotal`), if present.
    pub swap_total_bytes: Option<u64>,
    /// Unused swap space (`SwapFree`), if present.
    pub swap_free_bytes: Option<u64>,
    /// Virtual memory commit limit (`CommitLimit`), if present.
    pub commit_limit_bytes: Option<u64>,
    /// Currently committed virtual memory (`Committed_AS`), if present.
    pub committed_as_bytes: Option<u64>,
}

/// Errors returned when parsing `/proc/meminfo` contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinuxPressureError {
    /// Required `MemAvailable` line was missing from `/proc/meminfo`.
    MissingMemAvailable,
    /// A recognized `/proc/meminfo` line had an unparseable or non-KiB numeric value.
    InvalidCounterValue {
        /// Key name (e.g., `MemAvailable`).
        key: &'static str,
    },
    /// A numeric KiB counter overflowed `u64` when converted to bytes.
    CounterOverflow {
        /// Key name (e.g., `MemTotal`).
        key: &'static str,
    },
}

impl fmt::Display for LinuxPressureError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingMemAvailable => {
                f.write_str("Linux /proc/meminfo is missing required MemAvailable entry")
            }
            Self::InvalidCounterValue { key } => {
                write!(f, "Linux /proc/meminfo has invalid value for {key}")
            }
            Self::CounterOverflow { key } => {
                write!(
                    f,
                    "Linux /proc/meminfo value overflowed u64 bytes for {key}"
                )
            }
        }
    }
}

impl std::error::Error for LinuxPressureError {}

/// Parses Linux `/proc/meminfo` text into a [`MemInfoSnapshot`].
///
/// Counter values in KiB are converted to bytes (`kib * 1024`). Missing
/// `SwapTotal`, `SwapFree`, `CommitLimit`, `Committed_AS`, or `MemTotal` lines
/// are tolerated; a missing `MemAvailable` line returns
/// [`LinuxPressureError::MissingMemAvailable`].
pub fn parse_meminfo(contents: &str) -> Result<MemInfoSnapshot, LinuxPressureError> {
    let mut mem_total_bytes = None;
    let mut mem_available_bytes = None;
    let mut swap_total_bytes = None;
    let mut swap_free_bytes = None;
    let mut commit_limit_bytes = None;
    let mut committed_as_bytes = None;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        let Some((raw_key, rest)) = line.split_once(':') else {
            continue;
        };
        let key = raw_key.trim();
        let target = match key {
            "MemTotal" => ("MemTotal", &mut mem_total_bytes),
            "MemAvailable" => ("MemAvailable", &mut mem_available_bytes),
            "SwapTotal" => ("SwapTotal", &mut swap_total_bytes),
            "SwapFree" => ("SwapFree", &mut swap_free_bytes),
            "CommitLimit" => ("CommitLimit", &mut commit_limit_bytes),
            "Committed_AS" => ("Committed_AS", &mut committed_as_bytes),
            _ => continue,
        };

        let mut parts = rest.split_whitespace();
        let Some(num_str) = parts.next() else {
            return Err(LinuxPressureError::InvalidCounterValue { key: target.0 });
        };
        let value = num_str
            .parse::<u64>()
            .map_err(|_| LinuxPressureError::InvalidCounterValue { key: target.0 })?;

        let bytes = match parts.next() {
            Some(unit) if unit.eq_ignore_ascii_case("kB") => value
                .checked_mul(1024)
                .ok_or(LinuxPressureError::CounterOverflow { key: target.0 })?,
            None => value
                .checked_mul(1024)
                .ok_or(LinuxPressureError::CounterOverflow { key: target.0 })?,
            Some(_) => return Err(LinuxPressureError::InvalidCounterValue { key: target.0 }),
        };

        *target.1 = Some(bytes);
    }

    let mem_available_bytes = mem_available_bytes.ok_or(LinuxPressureError::MissingMemAvailable)?;
    Ok(MemInfoSnapshot {
        mem_total_bytes,
        mem_available_bytes,
        swap_total_bytes,
        swap_free_bytes,
        commit_limit_bytes,
        committed_as_bytes,
    })
}

/// Evaluated Linux UMA memory pressure level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum PressureLevel {
    /// Headroom is healthy; no throttling or pool cap required.
    #[default]
    Normal,
    /// Available memory is below `avail_reserve_bytes`; cap transient allocations.
    Moderate,
    /// Available memory is below `critical_avail_bytes`; shed optional caches immediately.
    Critical,
}

/// Configurable thresholds and hysteresis margin for [`LinuxPressureMonitor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PressurePolicy {
    /// Available memory threshold (bytes) below which [`PressureLevel::Moderate`] triggers.
    pub avail_reserve_bytes: u64,
    /// Available memory threshold (bytes) below which [`PressureLevel::Critical`] triggers.
    pub critical_avail_bytes: u64,
    /// Hysteresis margin (bytes) required above a threshold before stepping down.
    pub clear_margin_bytes: u64,
    /// Recommended transient pool cap (bytes) while in [`PressureLevel::Moderate`].
    pub moderate_pool_cap_bytes: u64,
}

impl Default for PressurePolicy {
    fn default() -> Self {
        Self {
            avail_reserve_bytes: DEFAULT_AVAIL_RESERVE_BYTES,
            critical_avail_bytes: CRITICAL_AVAIL_BYTES,
            clear_margin_bytes: CLEAR_MARGIN_BYTES,
            moderate_pool_cap_bytes: MODERATE_POOL_CAP_BYTES,
        }
    }
}

/// Actionable decision returned by [`LinuxPressureMonitor::evaluate`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PressureDecision {
    /// New pressure level after applying hysteresis.
    pub level: PressureLevel,
    /// Recommended transient pool cap in bytes, if any (`None` when [`PressureLevel::Normal`]).
    pub transient_pool_cap_bytes: Option<u64>,
    /// Whether callers should actively trim/shed cached allocations.
    pub shed_caches: bool,
}

/// Stateful hysteresis evaluator for Linux UMA memory pressure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinuxPressureMonitor {
    policy: PressurePolicy,
    level: PressureLevel,
}

impl Default for LinuxPressureMonitor {
    fn default() -> Self {
        Self::new(PressurePolicy::default())
    }
}

impl LinuxPressureMonitor {
    /// Creates a new monitor initialized to [`PressureLevel::Normal`].
    #[must_use]
    pub fn new(policy: PressurePolicy) -> Self {
        Self {
            policy,
            level: PressureLevel::Normal,
        }
    }

    /// Returns the current pressure level.
    #[must_use]
    pub fn level(&self) -> PressureLevel {
        self.level
    }

    /// Returns the active [`PressurePolicy`].
    #[must_use]
    pub fn policy(&self) -> PressurePolicy {
        self.policy
    }

    /// Evaluates a new [`MemInfoSnapshot`], updates internal state with hysteresis,
    /// and returns the resulting [`PressureDecision`].
    pub fn evaluate(&mut self, snapshot: &MemInfoSnapshot) -> PressureDecision {
        let avail = snapshot.mem_available_bytes;
        let critical_clear = self
            .policy
            .critical_avail_bytes
            .saturating_add(self.policy.clear_margin_bytes);
        let moderate_clear = self
            .policy
            .avail_reserve_bytes
            .saturating_add(self.policy.clear_margin_bytes);

        self.level = match self.level {
            PressureLevel::Normal => {
                if avail < self.policy.critical_avail_bytes {
                    PressureLevel::Critical
                } else if avail < self.policy.avail_reserve_bytes {
                    PressureLevel::Moderate
                } else {
                    PressureLevel::Normal
                }
            }
            PressureLevel::Moderate => {
                if avail < self.policy.critical_avail_bytes {
                    PressureLevel::Critical
                } else if avail >= moderate_clear {
                    PressureLevel::Normal
                } else {
                    PressureLevel::Moderate
                }
            }
            PressureLevel::Critical => {
                if avail >= moderate_clear {
                    PressureLevel::Normal
                } else if avail >= critical_clear {
                    PressureLevel::Moderate
                } else {
                    PressureLevel::Critical
                }
            }
        };

        let (transient_pool_cap_bytes, shed_caches) = match self.level {
            PressureLevel::Normal => (None, false),
            PressureLevel::Moderate => (Some(self.policy.moderate_pool_cap_bytes), false),
            PressureLevel::Critical => (Some(self.policy.moderate_pool_cap_bytes), true),
        };

        PressureDecision {
            level: self.level,
            transient_pool_cap_bytes,
            shed_caches,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_MEMINFO: &str = "\
MemTotal:       16384000 kB
MemFree:         2048000 kB
MemAvailable:    4096000 kB
SwapTotal:       8192000 kB
SwapFree:        8000000 kB
CommitLimit:    16384000 kB
Committed_AS:    6144000 kB
";

    #[test]
    fn parse_meminfo_extracts_all_counters_in_bytes() {
        let snap = parse_meminfo(SAMPLE_MEMINFO).expect("valid meminfo");
        assert_eq!(snap.mem_total_bytes, Some(16_384_000 * 1024));
        assert_eq!(snap.mem_available_bytes, 4_096_000 * 1024);
        assert_eq!(snap.swap_total_bytes, Some(8_192_000 * 1024));
        assert_eq!(snap.swap_free_bytes, Some(8_000_000 * 1024));
        assert_eq!(snap.commit_limit_bytes, Some(16_384_000 * 1024));
        assert_eq!(snap.committed_as_bytes, Some(6_144_000 * 1024));
    }

    #[test]
    fn parse_meminfo_tolerates_missing_swap_and_commit_lines() {
        let snap = parse_meminfo("MemAvailable: 2048000 kB\n").expect("minimal meminfo");
        assert_eq!(snap.mem_available_bytes, 2_048_000 * 1024);
        assert_eq!(snap.mem_total_bytes, None);
        assert_eq!(snap.swap_total_bytes, None);
        assert_eq!(snap.swap_free_bytes, None);
        assert_eq!(snap.commit_limit_bytes, None);
        assert_eq!(snap.committed_as_bytes, None);
    }

    #[test]
    fn parse_meminfo_errors_when_mem_available_missing_or_invalid() {
        assert_eq!(
            parse_meminfo("MemTotal: 16384000 kB\n"),
            Err(LinuxPressureError::MissingMemAvailable)
        );
        assert_eq!(
            parse_meminfo("MemAvailable: nope kB\n"),
            Err(LinuxPressureError::InvalidCounterValue {
                key: "MemAvailable"
            })
        );
        assert_eq!(
            parse_meminfo("MemAvailable: 1024 MB\n"),
            Err(LinuxPressureError::InvalidCounterValue {
                key: "MemAvailable"
            })
        );
    }

    #[test]
    fn monitor_applies_hysteresis_transitions() {
        let mut monitor = LinuxPressureMonitor::default();
        let mib = 1024 * 1024;
        let snap = |avail_mib: u64| MemInfoSnapshot {
            mem_available_bytes: avail_mib * mib,
            ..Default::default()
        };

        // Healthy -> Normal
        let d = monitor.evaluate(&snap(2048));
        assert_eq!(d.level, PressureLevel::Normal);
        assert_eq!(d.transient_pool_cap_bytes, None);
        assert!(!d.shed_caches);

        // Below 1536 MiB -> Moderate
        let d = monitor.evaluate(&snap(1500));
        assert_eq!(d.level, PressureLevel::Moderate);
        assert_eq!(d.transient_pool_cap_bytes, Some(MODERATE_POOL_CAP_BYTES));
        assert!(!d.shed_caches);

        // Above 1536 MiB but below 1536 + 256 = 1792 MiB -> stays Moderate
        let d = monitor.evaluate(&snap(1791));
        assert_eq!(d.level, PressureLevel::Moderate);

        // At 1792 MiB -> clears back to Normal
        let d = monitor.evaluate(&snap(1792));
        assert_eq!(d.level, PressureLevel::Normal);

        // Below 768 MiB -> Critical
        let d = monitor.evaluate(&snap(700));
        assert_eq!(d.level, PressureLevel::Critical);
        assert!(d.shed_caches);

        // Above 768 MiB but below 768 + 256 = 1024 MiB -> stays Critical
        let d = monitor.evaluate(&snap(1023));
        assert_eq!(d.level, PressureLevel::Critical);
        assert!(d.shed_caches);

        // At 1024 MiB -> steps down to Moderate
        let d = monitor.evaluate(&snap(1024));
        assert_eq!(d.level, PressureLevel::Moderate);
        assert!(!d.shed_caches);

        // Jump straight to Critical then all the way above 1792 MiB -> Normal
        assert_eq!(monitor.evaluate(&snap(500)).level, PressureLevel::Critical);
        assert_eq!(monitor.evaluate(&snap(2048)).level, PressureLevel::Normal);
    }
}
