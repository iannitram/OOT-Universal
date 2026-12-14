// SPDX-License-Identifier: MIT
// Adapted from BananaNative's CpuCores.shaderWorkers at
// 8b0084c16646e80d8bf6c3b25759522a5b98f879.
// See licenses/banananative-MIT.txt for the retained copyright and permission notice.

//! Opt-in CPU-topology budgeting before the Android battery/thermal pack policy.
//!
//! The peer's relative-clock classification and unknown-clock fallback are
//! reused. Its four-worker shader-table memory cap is deliberately not reused:
//! this crate has no evidence that the same memory cost applies to its callers.
//! This module reads no sysfs files and changes no affinity or scheduler state.

use crate::android_pack::{AndroidPackReadings, PackDecision};
use std::fmt;

/// Bounds both the available count and the number of supplied CPU readings.
/// This is an input/work budget, not a prediction of Android hardware topology.
pub const MAX_CPU_READINGS: usize = 256;

/// A caller-supplied maximum clock for one available logical CPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuClock {
    /// Index in the caller's available-CPU set, from zero to available minus one.
    pub cpu_index: usize,
    /// Maximum frequency in kHz. Missing or zero values are unknown.
    /// The caller owns collection and hardware plausibility checks.
    pub max_khz: Option<u64>,
}

/// Validation failure for caller-supplied Android CPU topology readings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuTopologyError {
    /// Available logical CPU count was zero or exceeded [`MAX_CPU_READINGS`].
    InvalidAvailableCount,
    /// Supplied readings exceeded `available_cores`.
    TooManyReadings,
    /// A reading's `cpu_index` was `>= available_cores`.
    CpuIndexOutOfRange,
    /// Two readings named the same `cpu_index`.
    DuplicateCpuIndex,
}

impl fmt::Display for CpuTopologyError {
    /// Formats a path-free CPU-topology validation error message.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidAvailableCount => "available CPU count must be between 1 and 256",
            Self::TooManyReadings => "CPU readings exceed the available CPU count",
            Self::CpuIndexOutOfRange => "CPU index is outside the available CPU set",
            Self::DuplicateCpuIndex => "CPU index occurs more than once",
        })
    }
}

impl std::error::Error for CpuTopologyError {}

/// Selects the known cores clocked at least 75% as high as the fastest core.
///
/// When any positive frequency is known, missing/zero readings are excluded
/// rather than assumed fast. With no positive readings, the peer's fallback
/// reserves two available cores, while retaining a minimum of one worker.
/// Equal frequencies describe different CPUs and are allowed; duplicate CPU
/// indices are rejected. No data beyond the supplied readings is inferred.
///
/// All `u64` clock values are handled without overflow. A bad high outlier can
/// reduce the selected count, so callers must still validate their telemetry;
/// it cannot raise this result above the known available-core count.
pub fn cpu_worker_limit(
    available_cores: usize,
    clocks: &[CpuClock],
) -> Result<usize, CpuTopologyError> {
    if !(1..=MAX_CPU_READINGS).contains(&available_cores) {
        return Err(CpuTopologyError::InvalidAvailableCount);
    }
    if clocks.len() > available_cores {
        return Err(CpuTopologyError::TooManyReadings);
    }
    let mut seen = [false; MAX_CPU_READINGS];
    let mut highest = 0;
    for clock in clocks {
        if clock.cpu_index >= available_cores {
            return Err(CpuTopologyError::CpuIndexOutOfRange);
        }
        if seen[clock.cpu_index] {
            return Err(CpuTopologyError::DuplicateCpuIndex);
        }
        seen[clock.cpu_index] = true;
        highest = highest.max(clock.max_khz.unwrap_or(0));
    }
    if highest == 0 {
        return Ok(available_cores.saturating_sub(2).max(1));
    }
    // ceil(3 * highest / 4), without overflowing even at u64::MAX.
    let threshold = highest - highest / 4;
    Ok(clocks
        .iter()
        .filter(|clock| clock.max_khz.is_some_and(|khz| khz >= threshold))
        .count())
}

impl AndroidPackReadings {
    /// Bounds an opt-in caller's requested workers before battery/thermal policy.
    ///
    /// The legacy [`Self::decide`] API is unchanged. This result is permission
    /// for a next step, not a running scheduler, a compilation result, or a
    /// performance guarantee. Callers must refresh observations at step boundaries.
    pub fn decide_with_cpu_topology(
        self,
        requested_workers: usize,
        available_cores: usize,
        clocks: &[CpuClock],
    ) -> Result<PackDecision, CpuTopologyError> {
        let limit = cpu_worker_limit(available_cores, clocks)?;
        Ok(self.decide(requested_workers.max(1).min(limit)))
    }
}
