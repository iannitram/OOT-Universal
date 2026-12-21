// SPDX-License-Identifier: MIT
//! Cross-platform-compiled Windows timing helpers: QPC tick conversion,
//! wait/spin-sleep split thresholds, vblank lookup staleness checks, and
//! EcoQoS / background power-throttling suppression descriptors.
//!
//! Zero Win32 FFI and zero `unsafe`: compiled unconditionally on all targets.
//!
//! Adapted from `iannitram/universal-libs` commits
//! `3b52cf8ee1042862d30210016441cfd4258321d7` and
//! `37d70d33315fb87366830254307a64bbe146e2a2` (MIT);
//! lineage `iannitram/ACNH-Universal` `crates/runtime/src/platform/windows.rs`
//! @ `b7cc8f74405e32454a227ebd36d80239091b688a`.
//!
//! Upstream copyrights:
//! - Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
//! - Copyright (c) 2026 ACNHRecomp contributors
//! - Copyright (c) 2026 iannitram
//!
//! License text: `crates/platform-support/licenses/universal-libs-MIT.txt`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

const NS_PER_S: u64 = 1_000_000_000;

/// Converts a raw Windows `QueryPerformanceCounter` reading (`counter`) and
/// frequency (`frequency` ticks/second) into nanoseconds using overflow-safe
/// `u128` remainder scaling.
///
/// Returns `0` when `counter < 0` or `frequency <= 0`, and saturates to
/// [`u64::MAX`] on overflow.
pub fn counter_to_ns(counter: i64, frequency: i64) -> u64 {
    if counter < 0 || frequency <= 0 {
        return 0;
    }
    let q = counter as u64;
    let f = frequency as u64;
    let rest = (u128::from(q % f) * u128::from(NS_PER_S) / u128::from(f)) as u64;
    (q / f).saturating_mul(NS_PER_S).saturating_add(rest)
}

/// Computes elapsed nanoseconds between two QPC samples, returning `0` when
/// `frequency <= 0`, either sample is negative, or the clock moved backward
/// (`now_counter < prev_counter`).
pub fn elapsed_ns(prev_counter: i64, now_counter: i64, frequency: i64) -> u64 {
    if frequency <= 0 || prev_counter < 0 || now_counter <= prev_counter {
        return 0;
    }
    let delta = (now_counter as u64).saturating_sub(prev_counter as u64);
    if delta > i64::MAX as u64 {
        let f = frequency as u64;
        let rest = (u128::from(delta % f) * u128::from(NS_PER_S) / u128::from(f)) as u64;
        (delta / f).saturating_mul(NS_PER_S).saturating_add(rest)
    } else {
        counter_to_ns(delta as i64, frequency)
    }
}

/// Threshold (in nanoseconds) below which a wait spins directly instead of
/// arming a high-resolution OS timer.
pub const SLEEP_SPIN_ONLY_NS: i64 = 600_000;
/// Spin tail (in nanoseconds) subtracted from a sleep duration before arming
/// the OS wait timer so wakeup jitter is absorbed by spinning.
pub const SLEEP_SPIN_TAIL_NS: i64 = 500_000;

/// Returns the OS timer duration to sleep for a requested wait of `ns`, or
/// `None` if the wait is short enough (`<= SLEEP_SPIN_ONLY_NS`) to spin only.
pub fn sleep_timer_ns(ns: i64) -> Option<i64> {
    if ns > SLEEP_SPIN_ONLY_NS {
        Some(ns.saturating_sub(SLEEP_SPIN_TAIL_NS))
    } else {
        None
    }
}

/// Maximum age (in nanoseconds) of a cached DXGI output handle before a fresh
/// vblank lookup is required (2 seconds).
pub const VBLANK_LOOKUP_MAX_AGE_NS: u64 = 2_000_000_000;

/// Returns `true` when the caller should re-query the active display output for
/// vblank timing.
pub fn vblank_lookup_needed(
    has_output: bool,
    age_ns: u64,
    generation: u64,
    display_generation: u64,
) -> bool {
    !has_output || age_ns > VBLANK_LOOKUP_MAX_AGE_NS || generation != display_generation
}

/// Win32 `PROCESS_POWER_THROTTLING_CURRENT_VERSION`.
pub const PROCESS_POWER_THROTTLING_CURRENT_VERSION: u32 = 1;
/// Win32 `PROCESS_POWER_THROTTLING_EXECUTION_SPEED` control flag.
pub const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: u32 = 1;
/// Win32 `PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION` control flag.
pub const PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION: u32 = 4;

/// Mirror of Win32 `PROCESS_POWER_THROTTLING_STATE` for suppressing EcoQoS and
/// timer-resolution throttling during frame presentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerThrottling {
    /// Structure version (`PROCESS_POWER_THROTTLING_CURRENT_VERSION`).
    pub version: u32,
    /// Bitmask of throttling mechanisms controlled by this state update.
    pub control_mask: u32,
    /// Enabled state bits (`0` disables the mechanisms listed in `control_mask`).
    pub state_mask: u32,
}

/// Returns the default [`PowerThrottling`] descriptor that disables both
/// execution-speed throttling (EcoQoS) and background timer-resolution clamping.
pub fn power_throttling_state() -> PowerThrottling {
    PowerThrottling {
        version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        control_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        state_mask: 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_to_ns_handles_zero_negative_and_overflow() {
        assert_eq!(counter_to_ns(0, 10_000_000), 0);
        assert_eq!(counter_to_ns(-5, 10_000_000), 0);
        assert_eq!(counter_to_ns(10, 0), 0);
        assert_eq!(counter_to_ns(10, -1), 0);
        assert_eq!(counter_to_ns(10_000_000, 10_000_000), 1_000_000_000);
        assert_eq!(counter_to_ns(i64::MAX, 1), u64::MAX);
    }

    #[test]
    fn elapsed_ns_ignores_backward_ticks() {
        assert_eq!(elapsed_ns(500, 400, 10_000_000), 0);
        assert_eq!(elapsed_ns(100, 100, 10_000_000), 0);
        assert_eq!(elapsed_ns(100, 100_100, 10_000_000), 10_000_000);
    }

    #[test]
    fn sleep_timer_and_vblank_lookup_policies() {
        assert_eq!(sleep_timer_ns(0), None);
        assert_eq!(sleep_timer_ns(SLEEP_SPIN_ONLY_NS), None);
        assert_eq!(
            sleep_timer_ns(SLEEP_SPIN_ONLY_NS + 1),
            Some(SLEEP_SPIN_ONLY_NS + 1 - SLEEP_SPIN_TAIL_NS)
        );
        assert!(vblank_lookup_needed(false, 0, 1, 1));
        assert!(vblank_lookup_needed(
            true,
            VBLANK_LOOKUP_MAX_AGE_NS + 1,
            1,
            1
        ));
        assert!(vblank_lookup_needed(true, 0, 1, 2));
        assert!(!vblank_lookup_needed(true, VBLANK_LOOKUP_MAX_AGE_NS, 2, 2));
    }

    #[test]
    fn power_throttling_disables_ecoqos_and_timer_clamping() {
        let pt = power_throttling_state();
        assert_eq!(pt.version, PROCESS_POWER_THROTTLING_CURRENT_VERSION);
        assert_eq!(
            pt.control_mask,
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
                | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION
        );
        assert_eq!(pt.state_mask, 0);
    }
}
