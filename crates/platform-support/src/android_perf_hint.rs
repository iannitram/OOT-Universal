// SPDX-License-Identifier: MIT
//! Android ADPF performance-hint thread selection and target-duration helpers.
//!
//! Adapted from `iannitram/universal-libs` `v0.4.0`
//! (`b9766eba18fad132cf24f34225b66f62abd141dc`),
//! `crates/android/src/perf.rs`
//! (commit `1a74d0237568b46afbb250d78b856e2802a4acc1`, lineage
//! `iannitram/ACNH-Universal` @ `b7cc8f74405e32454a227ebd36d80239091b688a`,
//! MIT).
//!
//! Copyright (c) 2026 iannitram and universal-libs contributors

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::collections::{HashMap, HashSet};

use crate::android_placement::stat_field;

/// Default maximum number of thread IDs tracked in one ADPF hint session.
pub const MAX_TIDS: usize = 8;

/// Default interval between `/proc/<pid>/task/*/stat` scans, in nanoseconds.
pub const SCAN_NS: u64 = 2_000_000_000;

/// Default fraction of one CPU core's ticks required to consider a thread busy.
pub const BUSY_SHARE: f64 = 0.10;

/// Default number of consecutive quiet scans before an unpinned thread is evicted.
pub const QUIET_SCANS: u32 = 3;

/// Standard Android `USER_HZ` (`sysconf(_SC_CLK_TCK)`) tick rate.
pub const ANDROID_CLK_TCK: u64 = 100;

/// Configuration for [`ThreadScan`] busy-thread tracking.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Config {
    /// Maximum number of thread IDs included in a session.
    pub max_tids: usize,
    /// Minimum elapsed time between scans, in nanoseconds.
    pub scan_ns: u64,
    /// Minimum share of one core's ticks required to treat a thread as busy.
    pub busy_share: f64,
    /// Consecutive quiet scans before an unpinned thread is removed.
    pub quiet_scans: u32,
    /// Kernel clock ticks per second (`CLK_TCK`).
    pub clk_tck: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_tids: MAX_TIDS,
            scan_ns: SCAN_NS,
            busy_share: BUSY_SHARE,
            quiet_scans: QUIET_SCANS,
            clk_tck: ANDROID_CLK_TCK,
        }
    }
}

/// Parses `utime + stime` (fields 14 and 15) from a Linux `/proc/<tid>/stat` line.
///
/// Uses checked addition so malformed/overflowing values return `None`.
pub fn parse_stat_ticks(stat: &str) -> Option<u64> {
    let utime: u64 = stat_field(stat, 14)?.parse().ok()?;
    let stime: u64 = stat_field(stat, 15)?.parse().ok()?;
    utime.checked_add(stime)
}

/// Computes the expected single-core tick count over `elapsed_ns` at `ticks_per_sec`.
pub fn ticks_per_scan(elapsed_ns: u64, ticks_per_sec: u64) -> u64 {
    let ticks = u128::from(elapsed_ns) * u128::from(ticks_per_sec) / 1_000_000_000;
    u64::try_from(ticks).unwrap_or(u64::MAX)
}

/// Computes per-thread saturating tick deltas between `previous` and `snapshot`.
///
/// Threads absent from `previous` are skipped until the next scan establishes a baseline.
pub fn tick_deltas(previous: &HashMap<i32, u64>, snapshot: &[(i32, u64)]) -> Vec<(i32, u64)> {
    snapshot
        .iter()
        .filter_map(|&(tid, now)| {
            previous
                .get(&tid)
                .map(|&was| (tid, now.saturating_sub(was)))
        })
        .collect()
}

/// Computes an ADPF session target work duration in nanoseconds.
///
/// - When `period_ns <= 0`, falls back to `1_000_000_000 / fallback_fps` (or `0`
///   if `fallback_fps == 0`).
/// - When `share` is `None`, returns `period_ns`.
/// - When `share` is `Some(s)`, returns `0` for non-finite or non-positive `s`,
///   otherwise `(period_ns as f64 * s) as i64`.
pub fn session_target_ns(period_ns: i64, share: Option<f64>, fallback_fps: u32) -> i64 {
    if period_ns <= 0 {
        return if fallback_fps == 0 {
            0
        } else {
            1_000_000_000 / i64::from(fallback_fps)
        };
    }
    match share {
        None => period_ns,
        Some(share) => {
            if !share.is_finite() || share <= 0.0 {
                0
            } else {
                let raw = period_ns as f64 * share;
                if !raw.is_finite() || raw <= 0.0 {
                    0
                } else {
                    raw.min(i64::MAX as f64) as i64
                }
            }
        }
    }
}

impl Config {
    /// Selects pinned threads followed by the busiest unpinned threads meeting
    /// `self.busy_share * ticks_per_scan`, capped at `self.max_tids`.
    pub fn pick_threads(
        &self,
        pinned: &[i32],
        deltas: &[(i32, u64)],
        ticks_per_scan: u64,
    ) -> Vec<i32> {
        let mut out: Vec<i32> = pinned.iter().copied().take(self.max_tids).collect();
        if !self.busy_share.is_finite() {
            return out;
        }
        let floor = self.busy_share.clamp(0.0, 1.0) * ticks_per_scan as f64;
        let mut busy: Vec<(i32, u64)> = deltas
            .iter()
            .copied()
            .filter(|&(tid, d)| !pinned.contains(&tid) && d as f64 >= floor)
            .collect();
        busy.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        for (tid, _) in busy {
            if out.len() >= self.max_tids {
                break;
            }
            out.push(tid);
        }
        out
    }

    /// Reconciles the currently tracked thread list with the latest `busy` and
    /// `alive` thread sets using `self.quiet_scans` hysteresis.
    pub fn settle_threads(
        &self,
        pinned: &[i32],
        current: &[i32],
        busy: &[i32],
        alive: &HashSet<i32>,
        mut quiet: HashMap<i32, u32>,
    ) -> (Vec<i32>, HashMap<i32, u32>) {
        let mut out: Vec<i32> = pinned.iter().copied().take(self.max_tids).collect();
        for &t in current {
            if out.contains(&t) || !alive.contains(&t) {
                continue;
            }
            let q = if busy.contains(&t) {
                0
            } else {
                quiet.get(&t).copied().unwrap_or(0).saturating_add(1)
            };
            if q < self.quiet_scans && out.len() < self.max_tids {
                out.push(t);
                quiet.insert(t, q);
            } else {
                quiet.remove(&t);
            }
        }
        for &t in busy {
            if out.len() >= self.max_tids {
                break;
            }
            if !out.contains(&t) {
                out.push(t);
                quiet.insert(t, 0);
            }
        }
        quiet.retain(|t, _| out.contains(t));
        (out, quiet)
    }
}

/// Stateful scanner that maintains the active thread ID list for an ADPF hint session.
#[derive(Debug, Clone, Default)]
pub struct ThreadScan {
    config: Config,
    pinned: Vec<i32>,
    tids: Vec<i32>,
    ticks: HashMap<i32, u64>,
    quiet: HashMap<i32, u32>,
    scan_at: Option<u64>,
}

impl ThreadScan {
    /// Creates a new scanner using `config`.
    pub fn new(config: Config) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    /// Returns the active scanner [`Config`].
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// Returns the currently tracked thread IDs.
    pub fn tids(&self) -> &[i32] {
        &self.tids
    }

    /// Returns the pinned thread IDs that are never evicted when quiet.
    pub fn pinned(&self) -> &[i32] {
        &self.pinned
    }

    /// Pins `tid` so it remains in the session regardless of tick deltas.
    ///
    /// Returns `true` if `tid` was newly added to `tids()`.
    pub fn pin(&mut self, tid: i32) -> bool {
        if self.pinned.len() >= self.config.max_tids || self.pinned.contains(&tid) {
            return false;
        }
        self.pinned.push(tid);
        if self.tids.contains(&tid) {
            return false;
        }
        self.tids.push(tid);
        self.tids.truncate(self.config.max_tids);
        true
    }

    /// Returns `true` if enough time has elapsed since the previous scan.
    pub fn due(&self, now_ns: u64) -> bool {
        match self.scan_at {
            None => true,
            Some(at) => now_ns.saturating_sub(at) >= self.config.scan_ns,
        }
    }

    /// Advances the scanner using a new `(tid, total_ticks)` snapshot.
    ///
    /// Returns `Some(new_tids)` only when the scan is due, a previous baseline
    /// exists, the resulting set is non-empty, and the set of tracked TIDs changed.
    pub fn rescan(&mut self, now_ns: u64, snapshot: &[(i32, u64)]) -> Option<Vec<i32>> {
        if self.scan_at.is_some_and(|at| now_ns < at) {
            self.scan_at = Some(now_ns);
            self.ticks = snapshot.iter().copied().collect();
            return None;
        }
        if !self.due(now_ns) {
            return None;
        }
        let elapsed = self.scan_at.map(|at| now_ns.saturating_sub(at));
        self.scan_at = Some(now_ns);
        let deltas = tick_deltas(&self.ticks, snapshot);
        self.ticks = snapshot.iter().copied().collect();
        let elapsed = elapsed?;
        let per_scan = ticks_per_scan(elapsed, self.config.clk_tck);
        let busy = self.config.pick_threads(&self.pinned, &deltas, per_scan);
        let alive: HashSet<i32> = self.ticks.keys().copied().collect();
        let (tids, quiet) = self.config.settle_threads(
            &self.pinned,
            &self.tids,
            &busy,
            &alive,
            std::mem::take(&mut self.quiet),
        );
        self.quiet = quiet;
        let (mut a, mut b) = (tids.clone(), self.tids.clone());
        a.sort_unstable();
        b.sort_unstable();
        if a == b || tids.is_empty() {
            return None;
        }
        self.tids = tids.clone();
        Some(tids)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_stat_ticks_sums_utime_and_stime() {
        let mut fields = vec!["0"; 20];
        fields[0] = "99";
        fields[1] = "(worker (bg))";
        fields[13] = "120";
        fields[14] = "35";
        let stat = fields.join(" ");
        assert_eq!(parse_stat_ticks(&stat), Some(155));

        fields[14] = "18446744073709551615";
        let overflow_stat = fields.join(" ");
        assert_eq!(parse_stat_ticks(&overflow_stat), None);
    }

    #[test]
    fn session_target_ns_handles_fallback_and_bad_shares() {
        assert_eq!(session_target_ns(16_666_666, None, 60), 16_666_666);
        assert_eq!(session_target_ns(16_000_000, Some(0.5), 60), 8_000_000);
        assert_eq!(session_target_ns(16_000_000, Some(f64::NAN), 60), 0);
        assert_eq!(session_target_ns(16_000_000, Some(-0.2), 60), 0);
        assert_eq!(session_target_ns(0, Some(0.5), 60), 16_666_666);
        assert_eq!(session_target_ns(-1, None, 0), 0);
    }

    #[test]
    fn thread_scan_tracks_busy_threads_and_evicts_after_quiet_scans() {
        let mut scan = ThreadScan::new(Config {
            max_tids: 3,
            scan_ns: 2_000_000_000,
            busy_share: 0.10,
            quiet_scans: 2,
            clk_tck: 100,
        });
        assert!(scan.pin(10));
        assert!(!scan.pin(10));
        assert_eq!(scan.pinned(), &[10]);

        // First rescan only seeds the baseline.
        assert_eq!(scan.rescan(0, &[(10, 0), (20, 0), (30, 0)]), None);
        // Not due yet.
        assert_eq!(
            scan.rescan(1_000_000_000, &[(10, 50), (20, 50), (30, 1)]),
            None
        );
        // Due: thread 20 is busy (50 ticks >= 20), thread 30 is quiet (1 tick < 20).
        let updated = scan.rescan(2_000_000_000, &[(10, 50), (20, 50), (30, 1)]);
        assert_eq!(updated, Some(vec![10, 20]));

        // First quiet scan keeps thread 20 due to hysteresis.
        assert_eq!(
            scan.rescan(4_000_000_000, &[(10, 100), (20, 50), (30, 1)]),
            None
        );
        // Second quiet scan evicts thread 20, leaving pinned thread 10.
        assert_eq!(
            scan.rescan(6_000_000_000, &[(10, 150), (20, 50), (30, 1)]),
            Some(vec![10])
        );
    }

    #[test]
    fn edge_cases_handle_zero_limits_bad_floats_and_backward_clock() {
        assert_eq!(session_target_ns(i64::MAX, Some(1e30), 60), i64::MAX);
        assert_eq!(ticks_per_scan(2_000_000_000, 0), 0);

        let zero_cfg = Config {
            max_tids: 0,
            ..Config::default()
        };
        assert!(zero_cfg.pick_threads(&[1], &[(2, 100)], 10).is_empty());

        let nan_cfg = Config {
            busy_share: f64::NAN,
            ..Config::default()
        };
        assert_eq!(nan_cfg.pick_threads(&[1], &[(2, 100)], 10), vec![1]);

        let neg_cfg = Config {
            busy_share: -0.5,
            ..Config::default()
        };
        assert_eq!(neg_cfg.pick_threads(&[1], &[(2, 0)], 10), vec![1, 2]);

        let high_cfg = Config {
            busy_share: 5.0,
            ..Config::default()
        };
        assert_eq!(
            high_cfg.pick_threads(&[1], &[(2, 9), (3, 10)], 10),
            vec![1, 3]
        );

        let mut scan = ThreadScan::new(Config {
            max_tids: 2,
            scan_ns: 2_000_000_000,
            busy_share: 0.10,
            quiet_scans: 2,
            clk_tck: 100,
        });
        assert_eq!(scan.rescan(10_000_000_000, &[(1, 100)]), None);
        // Backward clock jump cleanly re-baselines instead of wedging forever.
        assert_eq!(scan.rescan(1_000_000_000, &[(1, 100), (2, 0)]), None);
        assert_eq!(
            scan.rescan(3_000_000_000, &[(1, 100), (2, 50)]),
            Some(vec![2])
        );
    }
}
