// SPDX-License-Identifier: MIT
// Adapted from:
//   - iannitram/universal-libs (commit b9766eba18fad132cf24f34225b66f62abd141dc)
//     Copyright (c) 2026 universal-libs contributors
//     Files: crates/universal-core/src/pacing/frame_cap.rs,
//            crates/universal-core/src/pacing/vblank.rs,
//            crates/universal-core/src/pacing/slow_presents.rs
//! Swapchain present-mode selection, target FPS cadence, and frame deadline/jitter helpers.
//!
//! All arithmetic is checked or saturating and expressed in integer nanoseconds so callers can
//! schedule frame pacing deterministically across Linux, Windows, macOS, Android, and iOS.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Number of nanoseconds in one second.
pub const NS_PER_SECOND: u64 = 1_000_000_000;
/// Default threshold (in milliseconds) after which a present is classified as slow.
pub const DEFAULT_SLOW_PRESENT_MS: u64 = 100;

/// Vulkan/WSI swapchain presentation modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PresentMode {
    /// Unsynchronized immediate presentation (lowest latency, may tear).
    Immediate,
    /// Single-entry replace queue synchronized to vblank (low latency, no tearing).
    Mailbox,
    /// Strict FIFO queue synchronized to vblank (guaranteed available, tear-free).
    Fifo,
    /// Relaxed FIFO that tears if a frame arrives past vblank.
    FifoRelaxed,
}

/// Policy preference for selecting a swapchain [`PresentMode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PacingPreference {
    /// Strictly tear-free, preferring [`PresentMode::Fifo`].
    VsyncStrict,
    /// Low-latency tear-free when supported (`Mailbox`), else `Fifo`.
    LowLatencyTearFree,
    /// Lowest latency (`Immediate`), falling back to `Mailbox`, `FifoRelaxed`, then `Fifo`.
    LowestLatency,
    /// Smooth vblank with late-frame tear allowance (`FifoRelaxed`), else `Fifo`.
    RelaxedVsync,
}

/// Selects the best supported [`PresentMode`] for the requested [`PacingPreference`].
///
/// Always falls back to [`PresentMode::Fifo`] if no preferred mode is listed or if `supported`
/// is empty.
#[must_use]
pub fn select_present_mode(supported: &[PresentMode], preference: PacingPreference) -> PresentMode {
    let order: &[PresentMode] = match preference {
        PacingPreference::VsyncStrict => &[PresentMode::Fifo],
        PacingPreference::LowLatencyTearFree => &[PresentMode::Mailbox, PresentMode::Fifo],
        PacingPreference::LowestLatency => &[
            PresentMode::Immediate,
            PresentMode::Mailbox,
            PresentMode::FifoRelaxed,
            PresentMode::Fifo,
        ],
        PacingPreference::RelaxedVsync => &[PresentMode::FifoRelaxed, PresentMode::Fifo],
    };

    for candidate in order {
        if supported.contains(candidate) {
            return *candidate;
        }
    }
    PresentMode::Fifo
}

/// Converts a target FPS into a frame interval in nanoseconds.
///
/// Returns `None` if `target_fps == 0`.
#[must_use]
pub const fn frame_interval_ns(target_fps: u32) -> Option<u64> {
    if target_fps == 0 {
        return None;
    }
    Some(NS_PER_SECOND / target_fps as u64)
}

/// Outcome of evaluating a frame's completion time against its target deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameDeadline {
    /// Target timestamp for the end of this frame (nanoseconds).
    pub deadline_ns: u64,
    /// Remaining sleep budget before the deadline (`0` when late).
    pub sleep_ns: u64,
    /// Amount by which the frame missed its deadline (`0` when on time).
    pub late_ns: u64,
    /// Next frame's deadline after advancing by one interval (re-anchored when late).
    pub next_deadline_ns: u64,
}

/// Fixed-interval frame-cap pacer using monotonic nanosecond timestamps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FramePacer {
    interval_ns: u64,
    next_deadline_ns: Option<u64>,
    max_catchup_frames: u32,
}

impl FramePacer {
    /// Creates a new [`FramePacer`] targeting `target_fps`.
    ///
    /// Returns `None` when `target_fps == 0`.
    #[must_use]
    pub const fn from_fps(target_fps: u32) -> Option<Self> {
        let Some(interval_ns) = frame_interval_ns(target_fps) else {
            return None;
        };
        Some(Self {
            interval_ns,
            next_deadline_ns: None,
            max_catchup_frames: 1,
        })
    }

    /// Creates a new [`FramePacer`] with an explicit nanosecond interval.
    ///
    /// Returns `None` when `interval_ns == 0`.
    #[must_use]
    pub const fn from_interval_ns(interval_ns: u64) -> Option<Self> {
        if interval_ns == 0 {
            return None;
        }
        Some(Self {
            interval_ns,
            next_deadline_ns: None,
            max_catchup_frames: 1,
        })
    }

    /// Returns the configured frame interval in nanoseconds.
    #[must_use]
    pub const fn interval_ns(&self) -> u64 {
        self.interval_ns
    }

    /// Resets the cadence anchor so the next call re-baselines against `now_ns`.
    pub fn reset(&mut self) {
        self.next_deadline_ns = None;
    }

    /// Computes sleep/late time for a frame completing at `now_ns` and advances the deadline.
    ///
    /// If the frame is further behind than `max_catchup_frames * interval_ns`, the deadline
    /// re-anchors to `now_ns + interval_ns` to avoid a burst of catch-up frames after stalls.
    pub fn tick(&mut self, now_ns: u64) -> FrameDeadline {
        let deadline_ns = match self.next_deadline_ns {
            Some(d) => d,
            None => now_ns.saturating_add(self.interval_ns),
        };

        let (sleep_ns, late_ns, next_deadline_ns) = if now_ns <= deadline_ns {
            (
                deadline_ns - now_ns,
                0,
                deadline_ns.saturating_add(self.interval_ns),
            )
        } else {
            let late = now_ns - deadline_ns;
            let catchup_limit = self
                .interval_ns
                .saturating_mul(u64::from(self.max_catchup_frames));
            let next = if late > catchup_limit {
                now_ns.saturating_add(self.interval_ns)
            } else {
                deadline_ns.saturating_add(self.interval_ns)
            };
            (0, late, next)
        };

        self.next_deadline_ns = Some(next_deadline_ns);
        FrameDeadline {
            deadline_ns,
            sleep_ns,
            late_ns,
            next_deadline_ns,
        }
    }
}

/// Computes the signed jitter (`actual_ns - target_ns`) without overflow.
#[must_use]
pub const fn jitter_ns(actual_ns: u64, target_ns: u64) -> i128 {
    actual_ns as i128 - target_ns as i128
}

/// Rolling counter for slow swapchain presents (e.g., shader compilation or driver stalls).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlowPresentTracker {
    threshold_ns: u64,
    total_presents: u64,
    slow_presents: u64,
    max_present_ns: u64,
}

impl SlowPresentTracker {
    /// Creates a new tracker flagging presents strictly slower than `threshold_ns`.
    #[must_use]
    pub const fn new(threshold_ns: u64) -> Self {
        Self {
            threshold_ns,
            total_presents: 0,
            slow_presents: 0,
            max_present_ns: 0,
        }
    }

    /// Creates a tracker using [`DEFAULT_SLOW_PRESENT_MS`].
    #[must_use]
    pub const fn with_default_threshold() -> Self {
        Self::new(DEFAULT_SLOW_PRESENT_MS.saturating_mul(1_000_000))
    }

    /// Records a single present duration in nanoseconds; returns `true` if flagged slow.
    pub fn record(&mut self, duration_ns: u64) -> bool {
        self.total_presents = self.total_presents.saturating_add(1);
        if duration_ns > self.max_present_ns {
            self.max_present_ns = duration_ns;
        }
        let slow = duration_ns > self.threshold_ns;
        if slow {
            self.slow_presents = self.slow_presents.saturating_add(1);
        }
        slow
    }

    /// Returns total recorded presents.
    #[must_use]
    pub const fn total_presents(&self) -> u64 {
        self.total_presents
    }

    /// Returns count of presents exceeding the slow threshold.
    #[must_use]
    pub const fn slow_presents(&self) -> u64 {
        self.slow_presents
    }

    /// Returns the worst single present duration seen so far (nanoseconds).
    #[must_use]
    pub const fn max_present_ns(&self) -> u64 {
        self.max_present_ns
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn present_mode_selection_respects_preference_and_fallbacks() {
        let all = [
            PresentMode::Fifo,
            PresentMode::FifoRelaxed,
            PresentMode::Mailbox,
            PresentMode::Immediate,
        ];
        assert_eq!(
            select_present_mode(&all, PacingPreference::VsyncStrict),
            PresentMode::Fifo
        );
        assert_eq!(
            select_present_mode(&all, PacingPreference::LowLatencyTearFree),
            PresentMode::Mailbox
        );
        assert_eq!(
            select_present_mode(&all, PacingPreference::LowestLatency),
            PresentMode::Immediate
        );
        assert_eq!(
            select_present_mode(&all, PacingPreference::RelaxedVsync),
            PresentMode::FifoRelaxed
        );

        let fifo_only = [PresentMode::Fifo];
        assert_eq!(
            select_present_mode(&fifo_only, PacingPreference::LowLatencyTearFree),
            PresentMode::Fifo
        );
        assert_eq!(
            select_present_mode(&[], PacingPreference::LowestLatency),
            PresentMode::Fifo
        );
    }

    #[test]
    fn frame_interval_handles_zero_and_standard_rates() {
        assert_eq!(frame_interval_ns(0), None);
        assert_eq!(frame_interval_ns(60), Some(16_666_666));
        assert_eq!(frame_interval_ns(120), Some(8_333_333));
        assert_eq!(frame_interval_ns(30), Some(33_333_333));
    }

    #[test]
    fn pacer_computes_sleep_late_and_stall_reanchor() {
        assert_eq!(FramePacer::from_fps(0), None);
        let mut pacer = FramePacer::from_interval_ns(10_000_000).expect("non-zero interval");

        // First tick anchors at now + interval = 10ms.
        let t1 = pacer.tick(0);
        assert_eq!(t1.deadline_ns, 10_000_000);
        assert_eq!(t1.sleep_ns, 10_000_000);
        assert_eq!(t1.late_ns, 0);
        assert_eq!(t1.next_deadline_ns, 20_000_000);

        // Slightly late frame within 1x catchup window keeps steady deadline progression.
        let t2 = pacer.tick(22_000_000);
        assert_eq!(t2.deadline_ns, 20_000_000);
        assert_eq!(t2.sleep_ns, 0);
        assert_eq!(t2.late_ns, 2_000_000);
        assert_eq!(t2.next_deadline_ns, 30_000_000);

        // Large stall (> max_catchup_frames * interval) re-anchors to now + interval.
        let t3 = pacer.tick(100_000_000);
        assert_eq!(t3.sleep_ns, 0);
        assert_eq!(t3.late_ns, 70_000_000);
        assert_eq!(t3.next_deadline_ns, 110_000_000);
    }

    #[test]
    fn jitter_and_slow_present_tracker_work() {
        assert_eq!(jitter_ns(16_700_000, 16_666_666), 33_334);
        assert_eq!(jitter_ns(16_000_000, 16_666_666), -666_666);

        let mut tracker = SlowPresentTracker::with_default_threshold();
        assert!(!tracker.record(16_000_000));
        assert!(!tracker.record(100_000_000));
        assert!(tracker.record(125_000_000));
        assert_eq!(tracker.total_presents(), 3);
        assert_eq!(tracker.slow_presents(), 1);
        assert_eq!(tracker.max_present_ns(), 125_000_000);
    }
}
