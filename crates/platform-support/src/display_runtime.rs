// SPDX-License-Identifier: MIT
// Adapted from iannitram/universal-libs crates/universal-core/src/display.rs
// @ b9766eba18fad132cf24f34225b66f62abd141dc (commit 92a97e4bfe1665f303c503754be9b3a87b7456c2)
// Copyright (c) 2026 iannitram and universal-libs contributors
//! The run-time half of the display rule: when to act on a display change, how far to drop the
//! render height when frames miss their budget, and when the swapchain must be rebuilt.
//!
//! Every device is treated as a window of `W x H` pixels at density `D` that can change at any
//! time. Folding, unfolding, rotating, split-screen, a dragged divider, a moved window and a new
//! monitor all arrive as a new size, density or rotation.
//!
//! - [`Debounce`]: settles a burst of display events after [`DEBOUNCE`] of quiet time, and
//!   never later than [`DEBOUNCE_MAX_WAIT`] after the first event so continuous drags still land
//!   inside [`RESIZE_DEADLINE`].
//! - [`DynamicResolution`]: steps the internal height down one rung of [`STEPS`] after frames
//!   miss their budget for [`STEP_DOWN_AFTER`], and climbs back up after [`STEP_UP_AFTER`] with
//!   room to spare. Never above the target height, never below [`MIN_HEIGHT`] (unless the target
//!   itself is lower).
//! - [`needs_rebuild`] and [`natural_extent`]: checks whether the surface's size or rotation no
//!   longer matches the swapchain (also checked every [`EXTENT_BACKSTOP`] as a backstop).
//!
//! Pure and `std`-only: time comes in as a [`Duration`] from any monotonic start.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::time::Duration;

/// How long a display must stay unchanged before a port acts on it.
pub const DEBOUNCE: Duration = Duration::from_millis(100);

/// The longest a burst of display events is held, even if it never goes quiet.
pub const DEBOUNCE_MAX_WAIT: Duration = Duration::from_millis(500);

/// How often to compare the surface's size and rotation against the swapchain when nothing
/// reported a change.
pub const EXTENT_BACKSTOP: Duration = Duration::from_secs(1);

/// Deadline by which the new render size must be in use after a window, density, fold or display
/// change.
pub const RESIZE_DEADLINE: Duration = Duration::from_secs(1);

/// The render heights dynamic resolution steps through, highest first.
pub const STEPS: [u32; 4] = [1080, 900, 720, 540];

/// The lowest rung: dynamic resolution never drops below this (unless the target itself is lower).
pub const MIN_HEIGHT: u32 = 540;

/// Frames over budget for this long step the height down one rung.
pub const STEP_DOWN_AFTER: Duration = Duration::from_millis(2500);

/// Frames with room to spare for this long step the height up one rung.
pub const STEP_UP_AFTER: Duration = Duration::from_secs(10);

/// A gap this long between two frames (a pause, a load, the app in the background) restarts
/// the timing instead of counting as a slow stretch; a frame this long is not counted at all.
pub const FRAME_GAP: Duration = Duration::from_secs(1);

/// Over budget means the smoothed frame time is above this share of the budget, in percent.
const OVER_PERCENT: u128 = 105;

/// Room to spare means the frame time, scaled up to the next rung's pixel count, still fits in
/// this share of the budget, in percent.
const ROOM_PERCENT: u128 = 85;

/// Holds the latest of a burst of values until the burst settles.
///
/// Push every display event as it comes and poll once a frame. `poll` returns the newest value
/// once nothing new arrived for the quiet time, or once the burst is [`DEBOUNCE_MAX_WAIT`] old.
#[derive(Debug, Clone)]
pub struct Debounce<T> {
    pending: Option<T>,
    first: Duration,
    last: Duration,
    quiet: Duration,
    max_wait: Duration,
}

impl<T> Default for Debounce<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Debounce<T> {
    /// A debounce with [`DEBOUNCE`] quiet time and [`DEBOUNCE_MAX_WAIT`].
    #[must_use]
    pub const fn new() -> Self {
        Self::with_times(DEBOUNCE, DEBOUNCE_MAX_WAIT)
    }

    /// A debounce with its own quiet time and longest hold.
    #[must_use]
    pub const fn with_times(quiet: Duration, max_wait: Duration) -> Self {
        Self {
            pending: None,
            first: Duration::ZERO,
            last: Duration::ZERO,
            quiet,
            max_wait,
        }
    }

    /// Record a new value seen at `now`. It replaces any value still waiting.
    pub fn push(&mut self, value: T, now: Duration) {
        if self.pending.is_none() {
            self.first = now;
            self.last = now;
        } else {
            self.first = self.first.min(now);
            self.last = self.last.max(now);
        }
        self.pending = Some(value);
    }

    /// The settled value, once: `Some` when the burst has gone quiet or waited long enough.
    pub fn poll(&mut self, now: Duration) -> Option<T> {
        let due = self.next_due()?;
        if now >= due {
            self.pending.take()
        } else {
            None
        }
    }

    /// Whether a value is waiting.
    #[must_use]
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// When the waiting value will be handed out, for a loop that sleeps between events.
    #[must_use]
    pub fn next_due(&self) -> Option<Duration> {
        self.pending.as_ref()?;
        Some(
            self.last
                .saturating_add(self.quiet)
                .min(self.first.saturating_add(self.max_wait)),
        )
    }
}

/// Steps the internal render height down when frames keep missing their budget, and back up
/// slowly when there is room.
///
/// Feed it each frame's **work time** (CPU and GPU busy time for the frame), not the time
/// between presents: with vsync on, the present interval sits at the budget even when there is
/// room, so it would step down but never back up. A port with only present intervals steps
/// down on them and calls [`DynamicResolution::reset`] when the display changes.
#[derive(Debug, Clone)]
pub struct DynamicResolution {
    target: u32,
    fps: u32,
    height: u32,
    budget_ns: u64,
    smoothed_ns: Option<u64>,
    last_frame: Option<Duration>,
    over_since: Option<Duration>,
    room_since: Option<Duration>,
}

impl DynamicResolution {
    /// Start at the class target height, with a frame budget of `1 / fps`.
    #[must_use]
    pub fn new(target_height: u32, fps: u32) -> Self {
        let target = target_height.max(1);
        let fps = fps.max(1);
        Self {
            target,
            fps,
            height: target,
            budget_ns: 1_000_000_000 / u64::from(fps),
            smoothed_ns: None,
            last_frame: None,
            over_since: None,
            room_since: None,
        }
    }

    /// The height to render at now.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The class target height: the ceiling.
    #[must_use]
    pub fn target_height(&self) -> u32 {
        self.target
    }

    /// The frame budget, `1 / fps`.
    #[must_use]
    pub fn budget(&self) -> Duration {
        Duration::from_nanos(self.budget_ns)
    }

    /// Back to the target height with fresh timing (a new window, a new class).
    pub fn reset(&mut self) {
        *self = Self::new(self.target, self.fps);
    }

    /// Record one frame that took `frame_ns` of work, finished at `now`. Returns the new height
    /// when it changes.
    pub fn on_frame(&mut self, frame_ns: u64, now: Duration) -> Option<u32> {
        let moved_backward = self.last_frame.is_some_and(|t| now < t);
        let gap = self.last_frame.map(|t| now.saturating_sub(t));
        self.last_frame = Some(now);
        if moved_backward || gap.is_some_and(|g| g >= FRAME_GAP) {
            self.over_since = None;
            self.room_since = None;
        }
        if frame_ns == 0 || frame_ns >= FRAME_GAP.as_nanos() as u64 {
            return None;
        }
        // Smooth over about eight frames, so one spike can't hold the average up for long.
        let smoothed = match self.smoothed_ns {
            Some(s) => s - s / 8 + frame_ns / 8,
            None => frame_ns,
        };
        self.smoothed_ns = Some(smoothed);

        let budget = u128::from(self.budget_ns);
        if u128::from(smoothed) * 100 > budget * OVER_PERCENT {
            self.room_since = None;
            let since = *self.over_since.get_or_insert(now);
            if now.saturating_sub(since) >= STEP_DOWN_AFTER {
                self.over_since = None;
                if let Some(lower) = self.rung_below() {
                    self.height = lower;
                    return Some(lower);
                }
            }
            return None;
        }
        self.over_since = None;

        let Some(higher) = self.rung_above() else {
            self.room_since = None;
            return None;
        };
        // Would this frame still fit at the next rung? Work grows with the pixel count.
        let (cur, next) = (u128::from(self.height), u128::from(higher));
        if u128::from(smoothed) * next * next * 100 <= budget * cur * cur * ROOM_PERCENT {
            let since = *self.room_since.get_or_insert(now);
            if now.saturating_sub(since) >= STEP_UP_AFTER {
                self.room_since = None;
                self.height = higher;
                return Some(higher);
            }
        } else {
            self.room_since = None;
        }
        None
    }

    fn floor(&self) -> u32 {
        MIN_HEIGHT.min(self.target)
    }

    fn rung_below(&self) -> Option<u32> {
        let floor = self.floor();
        STEPS
            .iter()
            .copied()
            .find(|&s| s < self.height && s >= floor)
    }

    fn rung_above(&self) -> Option<u32> {
        if self.height >= self.target {
            return None;
        }
        Some(
            STEPS
                .iter()
                .rev()
                .copied()
                .find(|&s| s > self.height && s < self.target)
                .unwrap_or(self.target),
        )
    }
}

/// The surface size in the display's natural orientation: width and height swapped for a
/// 90 or 270 degree rotation. With pre-rotation (the swapchain's pre-transform set to the
/// surface's current transform, as Android's Vulkan guide asks), the swapchain is made at this
/// size.
#[must_use]
pub fn natural_extent(width: u32, height: u32, rotation_deg: u32) -> (u32, u32) {
    if rotation_deg % 180 == 90 {
        (height, width)
    } else {
        (width, height)
    }
}

/// The rotation in degrees for a Vulkan surface transform bit (`VkSurfaceTransformFlagBitsKHR`):
/// identity 0, 90, 180, 270. `None` for the mirrored and inherit bits, which a port does not
/// pre-rotate for.
#[must_use]
pub fn transform_rotation(bits: u32) -> Option<u32> {
    match bits {
        0x1 => Some(0),
        0x2 => Some(90),
        0x4 => Some(180),
        0x8 => Some(270),
        _ => None,
    }
}

/// The surface extent meaning "the swapchain decides" (Vulkan's `0xFFFFFFFF` current extent).
pub const EXTENT_FROM_SWAPCHAIN: (u32, u32) = (u32::MAX, u32::MAX);

/// Whether the swapchain must be rebuilt: the surface's current size or rotation no longer
/// matches the one the swapchain was made for.
#[must_use]
pub fn needs_rebuild(
    surface_extent: (u32, u32),
    swap_extent: (u32, u32),
    surface_rotation: u32,
    swap_rotation: u32,
) -> bool {
    let rotated = surface_rotation % 360 != swap_rotation % 360;
    if surface_extent == EXTENT_FROM_SWAPCHAIN {
        return rotated;
    }
    let (w, h) = surface_extent;
    if w == 0 || h == 0 {
        return false;
    }
    rotated || natural_extent(w, h, surface_rotation) != swap_extent
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn deadlines_fit_inside_the_must() {
        const {
            assert!(DEBOUNCE.as_nanos() < DEBOUNCE_MAX_WAIT.as_nanos());
            assert!(DEBOUNCE_MAX_WAIT.as_nanos() < RESIZE_DEADLINE.as_nanos());
            assert!(EXTENT_BACKSTOP.as_nanos() <= RESIZE_DEADLINE.as_nanos());
        }
    }

    #[test]
    fn a_burst_settles_once_on_the_newest_value() {
        let mut d = Debounce::new();
        assert_eq!(d.poll(ms(0)), None);
        d.push((1080, 2092), ms(0));
        d.push((1840, 2208), ms(30));
        d.push((2208, 1840), ms(60));
        assert_eq!(d.poll(ms(100)), None, "still inside the quiet time");
        assert_eq!(d.next_due(), Some(ms(160)));
        assert_eq!(d.poll(ms(160)), Some((2208, 1840)));
        assert_eq!(d.poll(ms(400)), None, "handed out once");
        assert!(!d.is_pending());
    }

    #[test]
    fn a_burst_that_never_goes_quiet_still_lands_in_time() {
        let mut d = Debounce::new();
        let mut got = None;
        for i in 0..40u64 {
            d.push(1000 + i as u32, ms(i * 50));
            if let Some(v) = d.poll(ms(i * 50)) {
                got = Some((v, i * 50));
                break;
            }
        }
        let (v, at) = got.expect("settled during the drag");
        assert_eq!(at, 500);
        assert_eq!(v, 1010);
        assert!(ms(at) < RESIZE_DEADLINE);
    }

    #[test]
    fn a_new_burst_starts_its_own_clock() {
        let mut d = Debounce::new();
        d.push(1, ms(0));
        assert_eq!(d.poll(ms(100)), Some(1));
        d.push(2, ms(1000));
        assert_eq!(d.poll(ms(1050)), None);
        assert_eq!(d.poll(ms(1100)), Some(2));
    }

    fn run(
        dr: &mut DynamicResolution,
        frame: Duration,
        from: Duration,
        secs: u64,
    ) -> (Vec<(Duration, u32)>, Duration) {
        let step = dr.budget().max(frame);
        let mut now = from;
        let mut changes = Vec::new();
        while now < from + Duration::from_secs(secs) {
            now += step;
            if let Some(h) = dr.on_frame(frame.as_nanos() as u64, now) {
                changes.push((now, h));
            }
        }
        (changes, now)
    }

    #[test]
    fn steps_down_after_a_sustained_miss_not_one_spike() {
        let mut dr = DynamicResolution::new(1080, 60);
        assert_eq!(dr.height(), 1080);
        let (c, now) = run(&mut dr, ms(12), Duration::ZERO, 3);
        assert!(c.is_empty());
        assert_eq!(dr.on_frame(200_000_000, now + ms(200)), None);
        let (c, now) = run(&mut dr, ms(12), now + ms(200), 5);
        assert!(c.is_empty(), "one spike is not a slow device: {c:?}");
        assert_eq!(dr.height(), 1080);

        let (c, _) = run(&mut dr, ms(20), now, 3);
        assert_eq!(c.len(), 1, "{c:?}");
        let (at, h) = c[0];
        assert_eq!(h, 900);
        let waited = at - now;
        assert!(
            waited >= ms(2500) && waited < ms(2800),
            "stepped after {waited:?}"
        );
    }

    #[test]
    fn keeps_stepping_down_to_540_and_no_lower() {
        let mut dr = DynamicResolution::new(1080, 60);
        let (c, _) = run(&mut dr, ms(40), Duration::ZERO, 20);
        let heights: Vec<u32> = c.iter().map(|&(_, h)| h).collect();
        assert_eq!(heights, vec![900, 720, 540]);
        assert_eq!(dr.height(), MIN_HEIGHT);
        assert!(c[1].0 - c[0].0 >= STEP_DOWN_AFTER);
    }

    #[test]
    fn climbs_back_slowly_and_never_past_the_target() {
        let mut dr = DynamicResolution::new(1080, 60);
        let (_, now) = run(&mut dr, ms(40), Duration::ZERO, 20);
        assert_eq!(dr.height(), 540);
        let (c, now) = run(&mut dr, ms(4), now, 9);
        assert!(c.is_empty(), "no climb before {STEP_UP_AFTER:?}: {c:?}");
        let (c, _) = run(&mut dr, ms(4), now, 40);
        let heights: Vec<u32> = c.iter().map(|&(_, h)| h).collect();
        assert_eq!(heights, vec![720, 900, 1080]);
        for pair in c.windows(2) {
            assert!(pair[1].0 - pair[0].0 >= STEP_UP_AFTER);
        }
        assert_eq!(dr.height(), dr.target_height());
    }

    #[test]
    fn no_climb_when_the_next_rung_would_miss() {
        let mut dr = DynamicResolution::new(1080, 60);
        let (_, now) = run(&mut dr, ms(40), Duration::ZERO, 20);
        assert_eq!(dr.height(), 540);
        let (c, _) = run(&mut dr, ms(10), now, 60);
        assert!(c.is_empty(), "{c:?}");
        assert_eq!(dr.height(), 540);
    }

    #[test]
    fn thirty_and_sixty_fps_have_their_own_budgets() {
        let mut sixty = DynamicResolution::new(1080, 60);
        let mut thirty = DynamicResolution::new(720, 30);
        assert_eq!(thirty.budget(), Duration::from_nanos(33_333_333));
        let (c60, _) = run(&mut sixty, ms(25), Duration::ZERO, 4);
        let (c30, _) = run(&mut thirty, ms(25), Duration::ZERO, 4);
        assert_eq!(c60.first().map(|c| c.1), Some(900));
        assert!(c30.is_empty(), "{c30:?}");
        let (c, _) = run(&mut thirty, ms(45), Duration::ZERO, 20);
        let heights: Vec<u32> = c.iter().map(|&(_, h)| h).collect();
        assert_eq!(heights, vec![540]);
    }

    #[test]
    fn an_odd_target_is_the_ceiling_and_low_targets_stay_put() {
        let mut dr = DynamicResolution::new(800, 60);
        let (c, now) = run(&mut dr, ms(40), Duration::ZERO, 20);
        let heights: Vec<u32> = c.iter().map(|&(_, h)| h).collect();
        assert_eq!(heights, vec![720, 540]);
        let (c, _) = run(&mut dr, ms(2), now, 40);
        let heights: Vec<u32> = c.iter().map(|&(_, h)| h).collect();
        assert_eq!(heights, vec![720, 800]);

        let mut low = DynamicResolution::new(480, 30);
        let (c, _) = run(&mut low, ms(80), Duration::ZERO, 20);
        assert!(c.is_empty());
        assert_eq!(low.height(), 480);
    }

    #[test]
    fn a_pause_restarts_the_clock() {
        let mut dr = DynamicResolution::new(1080, 60);
        let (_, now) = run(&mut dr, ms(20), Duration::ZERO, 2);
        let back = now + Duration::from_secs(30);
        assert_eq!(dr.on_frame(20_000_000, back), None);
        let (c, _) = run(&mut dr, ms(20), back, 2);
        assert!(c.is_empty(), "the pause did not count as a slow stretch");
        dr.reset();
        assert_eq!(
            (dr.height(), dr.budget()),
            (1080, Duration::from_nanos(16_666_666))
        );
    }

    #[test]
    fn natural_extent_swaps_for_quarter_turns() {
        assert_eq!(natural_extent(2400, 1080, 0), (2400, 1080));
        assert_eq!(natural_extent(2400, 1080, 90), (1080, 2400));
        assert_eq!(natural_extent(2400, 1080, 180), (2400, 1080));
        assert_eq!(natural_extent(2400, 1080, 270), (1080, 2400));
        assert_eq!(natural_extent(2400, 1080, 450), (1080, 2400));
    }

    #[test]
    fn transform_bits_read_as_degrees() {
        assert_eq!(transform_rotation(0x1), Some(0));
        assert_eq!(transform_rotation(0x2), Some(90));
        assert_eq!(transform_rotation(0x4), Some(180));
        assert_eq!(transform_rotation(0x8), Some(270));
        assert_eq!(transform_rotation(0x10), None);
        assert_eq!(transform_rotation(0x100), None);
    }

    #[test]
    fn cover_to_inner_with_the_same_rotation_rebuilds() {
        let swap = natural_extent(1080, 2092, 0);
        assert!(!needs_rebuild((1080, 2092), swap, 0, 0));
        assert!(needs_rebuild((1840, 2208), swap, 0, 0));
    }

    #[test]
    fn a_quarter_turn_matches_its_swapped_extent() {
        let swap = natural_extent(2400, 1080, 90);
        assert_eq!(swap, (1080, 2400));
        assert!(!needs_rebuild((2400, 1080), swap, 90, 90));
        assert!(needs_rebuild((2400, 1080), swap, 270, 90));
        assert!(needs_rebuild((1080, 2400), swap, 0, 90));
        assert!(!needs_rebuild((2400, 1080), swap, 450, 90));
    }

    #[test]
    fn zero_and_swapchain_chosen_extents() {
        assert!(!needs_rebuild((0, 0), (1920, 1080), 0, 0));
        assert!(!needs_rebuild(EXTENT_FROM_SWAPCHAIN, (1920, 1080), 0, 0));
        assert!(needs_rebuild(EXTENT_FROM_SWAPCHAIN, (1920, 1080), 90, 0));
    }

    #[test]
    fn debounce_default_and_custom_times_and_zero_inputs() {
        let mut d: Debounce<u32> = Debounce::default();
        assert!(!d.is_pending());
        assert_eq!(d.next_due(), None);
        d.push(42, ms(10));
        assert!(d.is_pending());
        assert_eq!(d.poll(ms(110)), Some(42));

        let mut custom = Debounce::with_times(ms(20), ms(50));
        custom.push(1, ms(0));
        custom.push(2, ms(15));
        assert_eq!(custom.next_due(), Some(ms(35)));
        assert_eq!(custom.poll(ms(34)), None);
        assert_eq!(custom.poll(ms(35)), Some(2));

        let mut dr = DynamicResolution::new(0, 0);
        assert_eq!(dr.target_height(), 1);
        assert_eq!(dr.on_frame(0, ms(16)), None);
        assert_eq!(dr.on_frame(FRAME_GAP.as_nanos() as u64, ms(32)), None);
    }

    #[test]
    fn debounce_saturates_on_duration_max_and_clamps_backward_clock() {
        let mut d = Debounce::with_times(Duration::from_secs(10), Duration::from_secs(30));
        d.push(1, Duration::MAX - Duration::from_secs(1));
        assert_eq!(d.next_due(), Some(Duration::MAX));
        assert_eq!(d.poll(Duration::MAX), Some(1));

        let mut d2 = Debounce::new();
        d2.push(10, ms(500));
        d2.push(20, ms(400)); // backward clock jump
        assert_eq!(d2.next_due(), Some(ms(600)));
        assert_eq!(d2.poll(ms(550)), None);
        assert_eq!(d2.poll(ms(600)), Some(20));
    }

    #[test]
    fn dynamic_resolution_resets_timers_on_backward_clock() {
        let mut dr = DynamicResolution::new(1080, 60);
        let (_, now) = run(&mut dr, ms(20), ms(1000), 2);
        // Jump backward to ms(500); should clear over_since and not step down immediately.
        assert_eq!(dr.on_frame(20_000_000, ms(500)), None);
        assert!(now > ms(500));
        let (c, _) = run(&mut dr, ms(20), ms(500), 2);
        assert!(c.is_empty());
        assert_eq!(dr.height(), 1080);
    }
}
