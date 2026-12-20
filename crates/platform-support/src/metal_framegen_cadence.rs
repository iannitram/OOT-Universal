// SPDX-License-Identifier: MIT
//! 120 Hz display-link frame-generation cadence learner, blend-weight schedule,
//! and `(k - 1)`-tick presentation timestamp back-shift state machine.
//!
//! Adapted from `RedSolos/ocarina` @ `80d92a13282b07a49d2592119c0135dcdfdc4334`
//! (cherry-picked from `PrashantJi02/Blond-Peter-Pan-nxnative-improvent` `342c94ed`,
//! `MIT`, `crates/platform-support/licenses/nxnative-MIT.txt`).
//!
//! When `DM_FRAMEGEN` is enabled on a 120 Hz display link (`DM_PRESENT_LINK=2`),
//! a game that presents at a settled cadence `k` (`2` = 60 fps, `3` = 40 fps,
//! `4` = 30 fps) emits `k - 1` blended intermediate frames with weights `j / k`
//! (`j = 1..k`) followed by the held real frame on the `k`-th tick. Real frames
//! land `k - 1` ticks later; their recorded `presented_time` is shifted back by
//! `-(k - 1) * tick_ns` so on-screen frame-interval statistics stay invariant.
//! Generated frames never consume tickets or increment real present counters.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Number of recent arrival gaps kept in the cadence estimator ring window.
pub const FG_WIN: usize = 16;
/// Minimum arrival samples required before a cadence can be considered settled.
pub const FG_MIN_SAMPLES: usize = 12;
/// Minimum percentage of samples within `±1` tick of the lower median.
pub const FG_SETTLED_PERCENT: usize = 85;
/// Maximum arrival gap stored inside the cadence window (in 120 Hz ticks).
pub const FG_MAX_WINDOW_GAP: i32 = 12;
/// Raw arrival gap threshold that triggers a stall back-off (200 ms at 120 Hz).
pub const FG_STALL_GAP_TICKS: i32 = 24;
/// Duration of a single 120 Hz display-link tick in seconds.
pub const FG_TICK_S: f64 = 1.0 / 120.0;
/// Duration of a single 120 Hz display-link tick in nanoseconds (rounded).
pub const FG_TICK_NS: i64 = 8_333_333;
/// Required settled duration before the very first engagement in a process.
pub const FG_WARM_FIRST_S: f64 = 10.0;
/// Base settled duration before subsequent re-engagements.
pub const FG_WARM_AGAIN_S: f64 = 0.5;
/// Upper cap on back-off wait duration after repeated short engagements.
pub const FG_WARM_CAP_S: f64 = 10.0;
/// Number of real frames required before a back-off wait resets to [`FG_WARM_AGAIN_S`].
pub const FG_GOOD_RUN_FRAMES: u64 = 300;
/// Per-tick display-link generation work budget in seconds (5 ms).
pub const FG_COST_LIMIT_S: f64 = 0.005;
/// Minimum hold duration before a slow cadence change triggers a shift.
pub const FG_SLOW_SHIFT_S: f64 = 1.0;
/// Consecutive off-rhythm frames that trigger a fast cadence shift.
pub const FG_FAST_SHIFT_COUNT: u32 = 2;
/// Consecutive over-budget ticks that trigger a load watchdog back-off.
pub const FG_SLOW_TICK_LIMIT: u32 = 3;
/// Performance-regression measurement window length in seconds.
pub const FG_PERF_WINDOW_S: f64 = 3.0;
/// Ratio above baseline mean frame time that triggers a regression back-off.
pub const FG_PERF_REGRESSION_RATIO: f64 = 1.12;
/// Required `DM_PRESENT_LINK` mode value for the 120 Hz display link.
pub const DM_PRESENT_LINK_120HZ: u32 = 2;

/// Parsed configuration for frame generation on the 120 Hz display link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FramegenConfig {
    /// Whether `DM_FRAMEGEN` is enabled (set and not equal to `"0"`).
    pub enabled: bool,
    /// Present link mode (`DM_PRESENT_LINK`); must equal `2` (120 Hz).
    pub present_link_mode: u32,
    /// Maximum cadence multiplier `k` (`DM_FRAMEGEN_MAXK`), clamped to `2..=4`.
    pub max_k: i32,
}

impl Default for FramegenConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            present_link_mode: DM_PRESENT_LINK_120HZ,
            max_k: 4,
        }
    }
}

impl FramegenConfig {
    /// Parses `DM_FRAMEGEN`, `DM_PRESENT_LINK`, and `DM_FRAMEGEN_MAXK` strings.
    pub fn from_env_values(
        framegen: Option<&str>,
        present_link: Option<&str>,
        max_k_raw: Option<&str>,
    ) -> Self {
        let enabled = framegen.is_some_and(|v| !v.is_empty() && v != "0");
        let present_link_mode = present_link
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(0);
        let parsed_k = max_k_raw.and_then(|v| v.parse::<i32>().ok()).unwrap_or(4);
        Self {
            enabled,
            present_link_mode,
            max_k: parsed_k.clamp(2, 4),
        }
    }

    /// Returns `true` when frame generation is enabled and running on the 120 Hz link.
    pub const fn mode_ok(&self) -> bool {
        self.enabled && self.present_link_mode == DM_PRESENT_LINK_120HZ
    }
}

/// Reason why frame generation stepped out of its engaged state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisengageReason {
    /// The display-link mode is no longer 120 Hz (`DM_PRESENT_LINK != 2`).
    LinkModeChanged,
    /// A loading stall or scene change (`raw_gap >= 24` ticks).
    Stall,
    /// Two consecutive arrival gaps fell outside `[k - 1, k + 1]`.
    CadenceMovedFast,
    /// A different settled cadence persisted for at least `1.0 s`.
    CadenceMovedSlow,
    /// The rolling window no longer holds a settled cadence.
    CadenceBroke,
    /// Mean frame time regressed by more than 12% over a `3.0 s` window.
    FrameRateFell,
    /// The GPU was still busy with the previous generated frame.
    GpuStillBusy,
    /// Three consecutive ticks exceeded the `5 ms` generation budget.
    OverTimeBudget,
    /// Copy or blend failed before consuming the drawable.
    CopyOrBlendFailed,
    /// Suspend or drain dropped the held frame unseen.
    Suspended,
}

/// Outcome of processing a single tick inside the display-link state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickAction {
    /// Show a blended frame with `weight` (`j / k`) without consuming a ticket.
    ShowBlend {
        /// Numerator `j` (`1..k`).
        step: i32,
        /// Denominator `k` (`2..=4`).
        cadence_k: i32,
        /// Milliparts representation (`((step as f64) / (cadence_k as f64))`).
        ticks_remaining_after: i32,
    },
    /// Show the held real frame with its `(k - 1)`-tick presentation back-shift.
    ShowHeldReal {
        /// Adjustment in nanoseconds to add to `presented_time` (`<= 0`).
        pres_adj_ns: i64,
    },
    /// Show the incoming real frame directly with zero back-shift.
    ShowRealDirect,
    /// Drop the held frame because it was held too far past its plan.
    DropStaleHeld,
}

/// Pure-`std` state machine mirroring `nvn_mtl.m`'s `DM_FRAMEGEN` stage-1 controller.
#[derive(Debug, Clone)]
pub struct FramegenCadence {
    config: FramegenConfig,
    win: [u8; FG_WIN],
    win_i: usize,
    win_n: usize,
    k_est: i32,
    stable_since_s: f64,
    engaged: bool,
    warmed_once: bool,
    k: i32,
    again_s: f64,
    slow_ticks: u32,
    run_frames: u64,
    off_rhythm: u32,
    base_s: f64,
    eng_t0_s: f64,
    eng_n: u64,
    have_held: bool,
    held_take_tick_ns: i64,
    plan_k: i32,
    plan_left: i32,
    last_slot: Option<usize>,
    last_reason: Option<DisengageReason>,
    generated_presents: u64,
    real_presents: u64,
}

impl FramegenCadence {
    /// Creates a new cadence controller for the given [`FramegenConfig`].
    pub fn new(config: FramegenConfig) -> Self {
        Self {
            config: FramegenConfig {
                max_k: config.max_k.clamp(2, 4),
                ..config
            },
            win: [0; FG_WIN],
            win_i: 0,
            win_n: 0,
            k_est: 0,
            stable_since_s: 0.0,
            engaged: false,
            warmed_once: false,
            k: 0,
            again_s: 0.0,
            slow_ticks: 0,
            run_frames: 0,
            off_rhythm: 0,
            base_s: 0.0,
            eng_t0_s: 0.0,
            eng_n: 0,
            have_held: false,
            held_take_tick_ns: 0,
            plan_k: 0,
            plan_left: 0,
            last_slot: None,
            last_reason: None,
            generated_presents: 0,
            real_presents: 0,
        }
    }

    /// Returns whether frame generation is currently engaged.
    pub const fn is_engaged(&self) -> bool {
        self.engaged
    }

    /// Returns the currently engaged cadence `k` (`0` when disengaged).
    pub const fn active_k(&self) -> i32 {
        if self.engaged {
            self.k
        } else {
            0
        }
    }

    /// Returns the estimator's current settled cadence (`0` when unsettled).
    pub const fn estimated_k(&self) -> i32 {
        self.k_est
    }

    /// Returns the current re-engagement wait duration in seconds.
    pub fn next_warmup_wait_s(&self) -> f64 {
        if !self.warmed_once {
            FG_WARM_FIRST_S
        } else if self.again_s > 0.0 {
            self.again_s
        } else {
            FG_WARM_AGAIN_S
        }
    }

    /// Returns the most recent disengage reason, if any.
    pub const fn last_reason(&self) -> Option<DisengageReason> {
        self.last_reason
    }

    /// Returns the total number of generated (blended) presents emitted.
    pub const fn generated_presents(&self) -> u64 {
        self.generated_presents
    }

    /// Returns the total number of real game presents emitted.
    pub const fn real_presents(&self) -> u64 {
        self.real_presents
    }

    /// Returns whether a real frame is currently held for an active plan.
    pub const fn has_held_frame(&self) -> bool {
        self.have_held
    }

    /// Returns the normalized blend weight `j / k` for step `j` of a `k`-tick cadence.
    pub fn blend_weight(step: i32, cadence_k: i32) -> f32 {
        debug_assert!(cadence_k >= 2 && step >= 1 && step < cadence_k);
        step as f32 / cadence_k as f32
    }

    /// Returns the full sequence of blend weights `[1/k, 2/k, ..., (k-1)/k]` for `cadence_k`.
    pub fn blend_schedule(cadence_k: i32) -> Vec<f32> {
        if !(2..=4).contains(&cadence_k) {
            return Vec::new();
        }
        (1..cadence_k)
            .map(|j| Self::blend_weight(j, cadence_k))
            .collect()
    }

    /// Returns the `(k - 1)`-tick presentation timestamp back-shift in nanoseconds.
    pub const fn back_shift_ns(cadence_k: i32) -> i64 {
        if cadence_k <= 1 {
            0
        } else {
            -((cadence_k - 1) as i64) * FG_TICK_NS
        }
    }

    /// Applies the `(k - 1)`-tick back-shift to a raw `presented_time` in nanoseconds.
    pub const fn adjust_presented_time_ns(raw_presented_ns: i64, cadence_k: i32) -> i64 {
        raw_presented_ns.saturating_add(Self::back_shift_ns(cadence_k))
    }

    /// Computes the arithmetic mean of the active arrival gap window.
    pub fn window_mean(&self) -> f64 {
        if self.win_n == 0 {
            return 0.0;
        }
        let sum: u32 = self
            .win
            .iter()
            .take(self.win_n)
            .map(|&v| u32::from(v))
            .sum();
        f64::from(sum) / self.win_n as f64
    }

    fn leave(&mut self, reason: Option<DisengageReason>) {
        self.engaged = false;
        self.run_frames = 0;
        self.off_rhythm = 0;
        self.slow_ticks = 0;
        self.eng_t0_s = 0.0;
        self.eng_n = 0;
        self.last_slot = None;
        if self.have_held {
            self.plan_left = 1;
        }
        self.win_n = 0;
        self.win_i = 0;
        self.k_est = 0;
        self.stable_since_s = 0.0;
        if reason.is_some() {
            self.last_reason = reason;
        }
    }

    fn backoff(&mut self, reason: DisengageReason) {
        if self.engaged {
            let base = if self.again_s > 0.0 {
                self.again_s
            } else {
                FG_WARM_AGAIN_S
            };
            let next_wait = if self.run_frames < FG_GOOD_RUN_FRAMES {
                (base * 2.0).min(FG_WARM_CAP_S)
            } else {
                FG_WARM_AGAIN_S
            };
            self.again_s = next_wait;
        }
        self.leave(Some(reason));
    }

    fn shift(&mut self, reason: DisengageReason) {
        self.leave(Some(reason));
    }

    fn eval_cadence(&mut self, now_s: f64) {
        if self.win_n < FG_MIN_SAMPLES {
            self.k_est = 0;
            self.stable_since_s = 0.0;
            return;
        }
        let n = self.win_n;
        let mut sorted = [0u8; FG_WIN];
        sorted[..n].copy_from_slice(&self.win[..n]);
        sorted[..n].sort_unstable();
        let med = i32::from(sorted[(n - 1) / 2]);
        let near = sorted[..n]
            .iter()
            .filter(|&&v| {
                let x = i32::from(v);
                x + 1 >= med && x <= med + 1
            })
            .count();
        let mut kc = med;
        let mean = self.window_mean();
        if mean < f64::from(med) - 0.25 {
            kc = (mean + 0.25) as i32;
        }
        let settled = near * 100 >= n * FG_SETTLED_PERCENT && kc >= 2 && kc <= self.config.max_k;
        let k = if settled { kc } else { 0 };
        if k != 0 && k == self.k_est {
            return;
        }
        self.k_est = k;
        self.stable_since_s = if k != 0 { now_s } else { 0.0 };
    }

    /// Feeds one game arrival gap (in 120 Hz ticks) into the cadence estimator.
    pub fn note_arrival(&mut self, raw_gap_ticks: i32, now_s: f64) {
        let clamped = raw_gap_ticks.clamp(0, FG_MAX_WINDOW_GAP);
        self.win[self.win_i] = clamped as u8;
        self.win_i = (self.win_i + 1) % FG_WIN;
        if self.win_n < FG_WIN {
            self.win_n += 1;
        }
        self.eval_cadence(now_s);
        if !self.engaged {
            return;
        }
        if raw_gap_ticks >= FG_STALL_GAP_TICKS {
            self.backoff(DisengageReason::Stall);
            return;
        }
        if clamped + 1 < self.k || clamped > self.k + 1 {
            self.off_rhythm += 1;
            if self.off_rhythm >= FG_FAST_SHIFT_COUNT {
                self.shift(DisengageReason::CadenceMovedFast);
                return;
            }
        } else {
            self.off_rhythm = 0;
        }
        if self.k_est == 0 {
            self.backoff(DisengageReason::CadenceBroke);
            return;
        }
        if self.k_est != self.k {
            if now_s - self.stable_since_s >= FG_SLOW_SHIFT_S {
                self.shift(DisengageReason::CadenceMovedSlow);
            }
            return;
        }
        if self.eng_t0_s == 0.0 {
            self.eng_t0_s = now_s;
            self.eng_n = 0;
        } else {
            self.eng_n += 1;
            let elapsed = now_s - self.eng_t0_s;
            if elapsed >= FG_PERF_WINDOW_S {
                let per_frame = elapsed / self.eng_n as f64;
                if self.base_s > 0.0 && per_frame > self.base_s * FG_PERF_REGRESSION_RATIO {
                    self.backoff(DisengageReason::FrameRateFell);
                    return;
                }
                self.eng_t0_s = now_s;
                self.eng_n = 0;
            }
        }
    }

    /// Evaluates the load watchdog after a tick's generation work.
    pub fn watch_load(&mut self, work_duration_s: f64, gpu_late: bool) {
        if gpu_late {
            self.backoff(DisengageReason::GpuStillBusy);
            return;
        }
        if work_duration_s > FG_COST_LIMIT_S {
            self.slow_ticks += 1;
            if self.slow_ticks >= FG_SLOW_TICK_LIMIT {
                self.backoff(DisengageReason::OverTimeBudget);
            }
        } else {
            self.slow_ticks = 0;
        }
    }

    /// Updates `DM_PRESENT_LINK` mode dynamically and disengages if it leaves 120 Hz.
    pub fn set_present_link_mode(&mut self, mode: u32) {
        self.config.present_link_mode = mode;
        if self.config.enabled && !self.config.mode_ok() {
            self.backoff(DisengageReason::LinkModeChanged);
        }
    }

    /// Resets the history chain on a failed copy or blend before drawable consumption.
    pub fn notify_copy_or_blend_failed(&mut self) {
        self.last_slot = None;
        self.last_reason = Some(DisengageReason::CopyOrBlendFailed);
        if self.have_held {
            self.plan_left = 1;
        }
    }

    /// Drops any held frame on app suspend / queue drain.
    pub fn drop_held_for_suspend(&mut self) -> bool {
        if !self.have_held {
            return false;
        }
        self.have_held = false;
        self.plan_left = 0;
        self.last_slot = None;
        self.last_reason = Some(DisengageReason::Suspended);
        true
    }

    /// Handles a display-link tick while a real frame is held for an active plan.
    pub fn on_held_tick(&mut self, target_tick_ns: i64) -> Option<TickAction> {
        if !self.have_held {
            return None;
        }
        if self.plan_left > 1 && self.engaged && self.last_slot.is_some() {
            let fk = self.plan_k;
            let fj = fk - self.plan_left + 1;
            self.plan_left -= 1;
            self.generated_presents += 1;
            return Some(TickAction::ShowBlend {
                step: fj,
                cadence_k: fk,
                ticks_remaining_after: self.plan_left,
            });
        }
        let adj = self.held_take_tick_ns.saturating_sub(target_tick_ns);
        let max_stale = -FG_TICK_NS * i64::from(self.plan_k + 4);
        self.have_held = false;
        self.plan_left = 0;
        if adj < max_stale {
            self.last_slot = None;
            return Some(TickAction::DropStaleHeld);
        }
        self.real_presents += 1;
        Some(TickAction::ShowHeldReal { pres_adj_ns: adj })
    }

    /// Handles a display-link tick that takes a new real frame from the queue.
    pub fn on_take_tick(
        &mut self,
        ticks_since_last_take: i32,
        now_s: f64,
        target_tick_ns: i64,
        copy_succeeded: bool,
    ) -> TickAction {
        if self.config.enabled && !self.config.mode_ok() {
            self.backoff(DisengageReason::LinkModeChanged);
        }
        if self.config.mode_ok()
            && !self.engaged
            && self.k_est >= 2
            && self.stable_since_s > 0.0
            && ticks_since_last_take >= self.k_est
            && ticks_since_last_take <= self.k_est + 1
        {
            let need_s = self.next_warmup_wait_s();
            if now_s - self.stable_since_s >= need_s {
                self.engaged = true;
                self.warmed_once = true;
                self.k = self.k_est;
                self.run_frames = 0;
                self.off_rhythm = 0;
                self.eng_t0_s = 0.0;
                self.base_s = self.window_mean() * FG_TICK_S;
            }
        }
        if self.engaged && (ticks_since_last_take < self.k || ticks_since_last_take > self.k + 1) {
            self.last_slot = None;
            self.real_presents += 1;
            return TickAction::ShowRealDirect;
        }
        if self.engaged {
            self.run_frames += 1;
            if !copy_succeeded {
                self.notify_copy_or_blend_failed();
                self.real_presents += 1;
                return TickAction::ShowRealDirect;
            }
            let seeded = self.last_slot.is_none();
            let next_slot = match self.last_slot {
                None => 0,
                Some(s) => s ^ 1,
            };
            self.last_slot = Some(next_slot);
            if !seeded {
                self.have_held = true;
                self.held_take_tick_ns = target_tick_ns;
                self.plan_k = self.k;
                self.plan_left = self.k - 1;
                self.generated_presents += 1;
                return TickAction::ShowBlend {
                    step: 1,
                    cadence_k: self.k,
                    ticks_remaining_after: self.plan_left,
                };
            }
        }
        self.real_presents += 1;
        TickAction::ShowRealDirect
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settle(ctrl: &mut FramegenCadence, gap: i32, start_s: f64) -> f64 {
        let mut t = start_s;
        for _ in 0..FG_WIN {
            ctrl.note_arrival(gap, t);
            t += f64::from(gap) * FG_TICK_S;
        }
        t
    }

    fn engage_at(gap: i32, max_k: i32) -> (FramegenCadence, f64) {
        let cfg = FramegenConfig {
            enabled: true,
            present_link_mode: DM_PRESENT_LINK_120HZ,
            max_k,
        };
        let mut ctrl = FramegenCadence::new(cfg);
        let t = settle(&mut ctrl, gap, 1.0);
        assert_eq!(ctrl.estimated_k(), gap.min(max_k));
        // Before 10s warmup completes, stays disengaged.
        assert_eq!(
            ctrl.on_take_tick(gap, t + 5.0, 0, true),
            TickAction::ShowRealDirect
        );
        assert!(!ctrl.is_engaged());
        // After 10s warmup completes, engages and seeds history slot 0.
        let now = t + FG_WARM_FIRST_S + 0.1;
        assert_eq!(
            ctrl.on_take_tick(gap, now, 1_000_000_000, true),
            TickAction::ShowRealDirect
        );
        assert!(ctrl.is_engaged());
        assert_eq!(ctrl.active_k(), gap);
        (ctrl, now)
    }

    #[test]
    fn env_config_parses_defaults_and_clamps_max_k() {
        let off = FramegenConfig::from_env_values(None, Some("2"), None);
        assert!(!off.enabled);
        assert!(!off.mode_ok());

        let zero = FramegenConfig::from_env_values(Some("0"), Some("2"), None);
        assert!(!zero.enabled);

        let low = FramegenConfig::from_env_values(Some("1"), Some("2"), Some("1"));
        assert!(low.mode_ok());
        assert_eq!(low.max_k, 2);

        let high = FramegenConfig::from_env_values(Some("1"), Some("2"), Some("9"));
        assert_eq!(high.max_k, 4);

        let wrong_link = FramegenConfig::from_env_values(Some("1"), Some("1"), Some("4"));
        assert!(!wrong_link.mode_ok());
    }

    #[test]
    fn blend_schedules_match_60_40_and_30_fps() {
        assert_eq!(FramegenCadence::blend_schedule(2), vec![0.5]);
        let s3 = FramegenCadence::blend_schedule(3);
        assert_eq!(s3.len(), 2);
        assert!((s3[0] - 1.0 / 3.0).abs() < 1e-6);
        assert!((s3[1] - 2.0 / 3.0).abs() < 1e-6);
        assert_eq!(FramegenCadence::blend_schedule(4), vec![0.25, 0.5, 0.75]);
    }

    #[test]
    fn cadence_plans_and_back_shift_for_60_40_30_fps() {
        for k in [2, 3, 4] {
            let (mut ctrl, now) = engage_at(k, 4);
            let take_ts = 2_000_000_000_i64;
            let first = ctrl.on_take_tick(k, now + 0.05, take_ts, true);
            assert_eq!(
                first,
                TickAction::ShowBlend {
                    step: 1,
                    cadence_k: k,
                    ticks_remaining_after: k - 1,
                }
            );
            for step in 2..k {
                let tick_ts = take_ts + i64::from(step - 1) * FG_TICK_NS;
                assert_eq!(
                    ctrl.on_held_tick(tick_ts),
                    Some(TickAction::ShowBlend {
                        step,
                        cadence_k: k,
                        ticks_remaining_after: k - step,
                    })
                );
            }
            let real_ts = take_ts + i64::from(k - 1) * FG_TICK_NS;
            let held = ctrl.on_held_tick(real_ts);
            assert_eq!(
                held,
                Some(TickAction::ShowHeldReal {
                    pres_adj_ns: FramegenCadence::back_shift_ns(k),
                })
            );
            // Adjusted presented time matches the original take timestamp.
            assert_eq!(
                FramegenCadence::adjust_presented_time_ns(real_ts, k),
                take_ts
            );
            // Generated frames did not bump real_presents.
            assert_eq!(ctrl.generated_presents(), (k - 1) as u64);
            assert_eq!(ctrl.real_presents(), 3);
        }
    }

    #[test]
    fn max_k_caps_eligible_cadence() {
        let mut ctrl = FramegenCadence::new(FramegenConfig {
            enabled: true,
            present_link_mode: DM_PRESENT_LINK_120HZ,
            max_k: 2,
        });
        settle(&mut ctrl, 4, 1.0);
        assert_eq!(ctrl.estimated_k(), 0);
        settle(&mut ctrl, 2, 2.0);
        assert_eq!(ctrl.estimated_k(), 2);
    }

    #[test]
    fn unsettled_swinging_cadence_never_engages() {
        let mut ctrl = FramegenCadence::new(FramegenConfig::default());
        for i in 0..20 {
            ctrl.note_arrival(if i % 2 == 0 { 2 } else { 5 }, i as f64 * 0.02);
        }
        assert_eq!(ctrl.estimated_k(), 0);
    }

    #[test]
    fn fast_snap_from_60_to_30_pauses_immediately() {
        let (mut ctrl, now) = engage_at(2, 4);
        ctrl.note_arrival(4, now + 0.03);
        assert!(ctrl.is_engaged());
        ctrl.note_arrival(4, now + 0.06);
        assert!(!ctrl.is_engaged());
        assert_eq!(ctrl.last_reason(), Some(DisengageReason::CadenceMovedFast));
        // Shift does not inflate the re-engagement wait.
        assert_eq!(ctrl.next_warmup_wait_s(), FG_WARM_AGAIN_S);
    }

    #[test]
    fn stall_backs_off_and_doubles_wait() {
        let (mut ctrl, now) = engage_at(2, 4);
        ctrl.note_arrival(FG_STALL_GAP_TICKS, now + 0.25);
        assert!(!ctrl.is_engaged());
        assert_eq!(ctrl.last_reason(), Some(DisengageReason::Stall));
        assert_eq!(ctrl.next_warmup_wait_s(), FG_WARM_AGAIN_S * 2.0);
    }

    #[test]
    fn load_watchdog_and_copy_failure_reset_cleanly() {
        let (mut ctrl, now) = engage_at(3, 4);
        // Copy failure presents direct and clears history chain.
        assert_eq!(
            ctrl.on_take_tick(3, now + 0.03, 100, false),
            TickAction::ShowRealDirect
        );
        assert_eq!(ctrl.last_reason(), Some(DisengageReason::CopyOrBlendFailed));

        // Three over-budget ticks trigger OverTimeBudget back-off.
        ctrl.watch_load(FG_COST_LIMIT_S + 0.001, false);
        ctrl.watch_load(FG_COST_LIMIT_S + 0.001, false);
        assert!(ctrl.is_engaged());
        ctrl.watch_load(FG_COST_LIMIT_S + 0.001, false);
        assert!(!ctrl.is_engaged());
        assert_eq!(ctrl.last_reason(), Some(DisengageReason::OverTimeBudget));
    }

    #[test]
    fn stale_held_frame_is_dropped() {
        let (mut ctrl, now) = engage_at(2, 4);
        let take_ts = 1_000_000_000_i64;
        let _ = ctrl.on_take_tick(2, now + 0.02, take_ts, true);
        let far_future = take_ts + FG_TICK_NS * 20;
        assert_eq!(
            ctrl.on_held_tick(far_future),
            Some(TickAction::DropStaleHeld)
        );
        assert!(!ctrl.has_held_frame());
    }

    #[test]
    fn timestamp_saturation_max_k_bounds_and_oscillation() {
        assert_eq!(
            FramegenCadence::adjust_presented_time_ns(i64::MIN, 4),
            i64::MIN
        );
        assert_eq!(
            FramegenCadence::adjust_presented_time_ns(1000, 4),
            1000 - 3 * FG_TICK_NS
        );
        for raw_max_k in ["0", "1", "-5", "99"] {
            let cfg = FramegenConfig::from_env_values(Some("1"), Some("2"), Some(raw_max_k));
            assert!((2..=4).contains(&cfg.max_k));
        }

        // Rapid 2 -> 4 -> 2 oscillation disengages via fast shift without bumping real presents on blends.
        let (mut ctrl, now) = engage_at(2, 4);
        let before_real = ctrl.real_presents();
        let before_gen = ctrl.generated_presents();
        let _ = ctrl.on_take_tick(2, now + 0.02, 2_000_000_000, true);
        assert_eq!(ctrl.generated_presents(), before_gen + 1);
        assert_eq!(ctrl.real_presents(), before_real);
        ctrl.note_arrival(4, now + 0.06);
        ctrl.note_arrival(4, now + 0.10);
        assert!(!ctrl.is_engaged());
        assert_eq!(ctrl.last_reason(), Some(DisengageReason::CadenceMovedFast));
        ctrl.note_arrival(2, now + 0.12);
        assert!(!ctrl.is_engaged());
    }
}
