// SPDX-License-Identifier: MIT
//! Display vblank tick pacer and refresh-rate period estimator.
//!
//! Adapted from `iannitram/universal-libs` commits
//! `3b52cf8ee1042862d30210016441cfd4258321d7` and
//! `37d70d33315fb87366830254307a64bbe146e2a2` (MIT);
//! lineage `iannitram/ACNH-Universal` `crates/runtime/src/services/vblank_rate.rs`
//! @ `b7cc8f74405e32454a227ebd36d80239091b688a`;
//! upstream `Nycolazs/ACNHRecomp` `runtime/src/vblank_rate.h` @ `575dec56` (MIT).
//!
//! Upstream copyrights:
//! - Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
//! - Copyright (c) 2026 ACNHRecomp contributors
//! - Copyright (c) 2026 iannitram
//!
//! License text: `crates/platform-support/licenses/universal-libs-MIT.txt`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Target tick period for a 60 Hz presentation cadence, in nanoseconds.
pub const TICK_60_NS: f64 = 16_666_667.0;
/// Target tick period for a 30 Hz presentation cadence, in nanoseconds.
pub const TICK_30_NS: f64 = 33_333_333.0;
/// Shortest supported display vblank period (240 Hz), in nanoseconds.
pub const FASTEST_VBLANK_NS: f64 = TICK_60_NS / 4.0;

/// Computes the integer number of display vblanks per game tick.
///
/// Returns `0` if `period` or `tick` is non-positive, non-finite, outside the
/// supported `[1, round(tick / FASTEST_VBLANK_NS)]` range, or deviates by more
/// than 3% from an integer multiple.
pub fn vblanks_per_tick(period: f64, tick: f64) -> i32 {
    if period <= 0.0 || tick <= 0.0 || !period.is_finite() || !tick.is_finite() {
        return 0;
    }
    let most = (tick / FASTEST_VBLANK_NS).round();
    if !most.is_finite() || most < 1.0 {
        return 0;
    }
    let ratio = tick / period;
    if !ratio.is_finite() {
        return 0;
    }
    let k = ratio.round();
    if !(1.0..=most).contains(&k) || (ratio - k).abs() > 0.03 * k {
        0
    } else {
        k as i32
    }
}

/// Divides incoming display vblanks into fixed-cadence game ticks while smoothing
/// the observed display period with an exponential moving average.
#[derive(Debug, Clone)]
pub struct VblankTicks {
    measured: f64,
    period: f64,
    per_tick: i32,
    prev: u64,
    n: u64,
}

impl VblankTicks {
    /// Creates a new vblank tick divider.
    ///
    /// Non-positive or non-finite `period` values are clamped to `0.0` so
    /// [`tick_period`](Self::tick_period) safely reports `0` and smoothing is
    /// skipped until a valid period is provided.
    pub fn new(period: f64, per_tick: i32, last: u64) -> Self {
        let safe_period = if period.is_finite() && period > 0.0 {
            period
        } else {
            0.0
        };
        Self {
            measured: safe_period,
            period: safe_period,
            per_tick,
            prev: last,
            n: 0,
        }
    }

    /// Records a display vblank at monotonic timestamp `now` (nanoseconds).
    ///
    /// Returns `true` when this vblank completes a game tick boundary.
    /// Backward timestamps (`now < prev`) are treated as a zero-delta reset
    /// without corrupting the smoothed period estimate.
    pub fn vblank(&mut self, now: u64) -> bool {
        if now >= self.prev {
            let d = (now - self.prev) as f64;
            if self.measured > 0.0
                && d.is_finite()
                && d > 0.5 * self.measured
                && d < 1.5 * self.measured
            {
                let next = self.period * 0.99 + d * 0.01;
                if next.is_finite() && next > 0.0 {
                    self.period = next;
                }
            }
        }
        self.prev = now;
        self.n = self.n.wrapping_add(1);
        self.per_tick > 0 && self.n.is_multiple_of(self.per_tick as u64)
    }

    /// Returns the smoothed duration of a single game tick in nanoseconds, or
    /// `0` if unconfigured or invalid.
    pub fn tick_period(&self) -> u64 {
        if self.per_tick <= 0 || self.period <= 0.0 || !self.period.is_finite() {
            return 0;
        }
        let product = self.period * self.per_tick as f64;
        if !product.is_finite() || product <= 0.0 {
            return 0;
        }
        if product >= u64::MAX as f64 {
            u64::MAX
        } else {
            product as u64
        }
    }

    /// Returns the current smoothed display vblank period in nanoseconds.
    pub fn period_ns(&self) -> f64 {
        self.period
    }
}

/// Estimates the true display refresh period from 30-sample vblank bursts,
/// rejecting dropped callbacks using the median interval.
#[derive(Debug, Clone)]
pub struct VblankMeasure {
    reported: f64,
    before: f64,
    period: f64,
    times: [f64; Self::TIMES],
    prev: u64,
    n: usize,
    as_before: i32,
}

impl VblankMeasure {
    /// Number of vblank deltas collected per measurement window.
    pub const TIMES: usize = 30;

    /// Creates a new refresh-period estimator given the OS-reported refresh rate
    /// (`reported_hz`) and the previously locked period (`period_before` in ns).
    pub fn new(reported_hz: i32, period_before: f64) -> Self {
        let safe_before = if period_before.is_finite() && period_before > 0.0 {
            period_before
        } else {
            0.0
        };
        Self {
            reported: if reported_hz > 0 {
                1e9 / reported_hz as f64
            } else {
                0.0
            },
            before: safe_before,
            period: 0.0,
            times: [0.0; Self::TIMES],
            prev: 0,
            n: 0,
            as_before: 0,
        }
    }

    /// Feeds a monotonic vblank timestamp `now` (nanoseconds).
    ///
    /// Returns `true` once a 30-sample window settles within 2.5% of the
    /// reported period or matches the prior period across four consecutive windows.
    /// Backward timestamps (`now < prev`) reset the baseline without recording
    /// a bogus zero delta.
    pub fn vblank(&mut self, now: u64) -> bool {
        if self.prev != 0 {
            if now < self.prev {
                self.prev = now;
                return false;
            }
            let delta = (now - self.prev) as f64;
            if let Some(slot) = self.times.get_mut(self.n) {
                *slot = delta;
                self.n += 1;
            }
        }
        self.prev = now;
        if self.n < Self::TIMES {
            return false;
        }
        self.n = 0;
        let mut sorted = self.times;
        sorted.sort_by(f64::total_cmp);
        let median = sorted[Self::TIMES / 2];
        if !median.is_finite() || median <= 0.0 {
            return false;
        }
        let mut sum = 0.0;
        let mut vblanks: i64 = 0;
        for t in self.times {
            sum += t;
            let count = (t / median).min(1e6).round() as i64;
            vblanks = vblanks.saturating_add(count);
        }
        if !sum.is_finite() || sum <= 0.0 || vblanks <= 0 {
            return false;
        }
        let est = sum / vblanks as f64;
        if !est.is_finite() || est <= 0.0 {
            return false;
        }
        self.period = est;
        self.as_before = if self.same(self.before) {
            self.as_before.saturating_add(1)
        } else {
            0
        };
        self.same(self.reported) || self.as_before == 4
    }

    /// Returns the most recently computed display period in nanoseconds (`0.0` if unset).
    pub fn period(&self) -> f64 {
        self.period
    }

    fn same(&self, period: f64) -> bool {
        period > 0.0
            && period.is_finite()
            && self.period > 0.0
            && self.period.is_finite()
            && (self.period / period - 1.0).abs() <= 0.025
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vblanks_per_tick_rejects_invalid_and_matches_standard_rates() {
        assert_eq!(vblanks_per_tick(TICK_60_NS, TICK_60_NS), 1);
        assert_eq!(vblanks_per_tick(TICK_60_NS / 2.0, TICK_60_NS), 2);
        assert_eq!(vblanks_per_tick(TICK_60_NS / 4.0, TICK_60_NS), 4);
        assert_eq!(vblanks_per_tick(TICK_60_NS / 5.0, TICK_60_NS), 0);
        assert_eq!(vblanks_per_tick(0.0, TICK_60_NS), 0);
        assert_eq!(vblanks_per_tick(-1.0, TICK_60_NS), 0);
        assert_eq!(vblanks_per_tick(f64::NAN, TICK_60_NS), 0);
        assert_eq!(vblanks_per_tick(TICK_60_NS, f64::INFINITY), 0);
    }

    #[test]
    fn vblank_ticks_handles_backward_clock_and_smoothing() {
        let mut ticks = VblankTicks::new(TICK_60_NS, 2, 100_000_000);
        assert!(!ticks.vblank(116_666_667));
        assert!(ticks.vblank(133_333_334));
        let before = ticks.period_ns();
        // Backward timestamp must not corrupt period.
        assert!(!ticks.vblank(10_000_000));
        assert_eq!(ticks.period_ns(), before);
        assert!(ticks.tick_period() > 0);
    }

    #[test]
    fn vblank_ticks_guards_overflow_and_zero_per_tick() {
        let saturate = VblankTicks::new(u64::MAX as f64, 2, 0);
        assert_eq!(saturate.tick_period(), u64::MAX);
        let inf_product = VblankTicks::new(f64::MAX, 2, 0);
        assert_eq!(inf_product.tick_period(), 0);
        let disabled = VblankTicks::new(TICK_60_NS, 0, 0);
        assert_eq!(disabled.tick_period(), 0);
        let nan = VblankTicks::new(f64::NAN, 2, 0);
        assert_eq!(nan.tick_period(), 0);
    }

    #[test]
    fn vblank_measure_locks_to_reported_rate() {
        let period = 16_666_667u64;
        let mut m = VblankMeasure::new(60, 0.0);
        let mut locked = false;
        for i in 0..=VblankMeasure::TIMES {
            locked = m.vblank(1_000_000_000 + i as u64 * period);
        }
        assert!(locked);
        assert!((m.period() - period as f64).abs() < 1000.0);
    }
}
