//! Gamepad-to-[`Nav`] adapter powered by `gilrs` 0.11.2 (E9).
//!
//! All button and analog-stick mapping, deadzone hysteresis, debounce, and
//! directional repeat logic live in pure types ([`GamepadMapper`]) that operate
//! on synthetic [`gilrs::EventType`] or [`GamepadInput`] values without
//! requiring physical controller hardware.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gilrs::{Axis, Button, EventType, Gilrs};
use oot_contracts::continue_session::State as SessionState;
use oot_launcher::{pad_kind, Nav, PadKind, PadLayout};

/// Maximum number of raw `gilrs` events drained in a single [`GamepadPoller::poll`] call.
pub const MAX_EVENTS_PER_POLL: usize = 64;

/// Maximum number of queued `gilrs` events drained and discarded per poll while paused.
pub const MAX_DRAINED_WHILE_PAUSED: usize = 1024;

/// Maximum number of distinct gamepad IDs tracked concurrently by [`GamepadMapper`].
const MAX_TRACKED_DEVICES: usize = 16;

/// Maps a standard gamepad button to [`Nav`] under positional South=Confirm / East=Back rules.
pub const fn map_button_to_nav(button: Button) -> Option<Nav> {
    map_button_to_nav_for_pad(button, PadKind::Xbox, PadLayout::Xbox)
}

/// Maps a standard gamepad button by physical position for `kind` and confirm `layout`.
///
/// Under [`PadLayout::Auto`] and [`PadLayout::Xbox`], Xbox (`A`), PlayStation/PS5 (`Cross`),
/// Steam Deck (`A`), and Generic pads all confirm on physical `Button::South` and cancel on
/// `Button::East`. On a Nintendo Switch pad, [`PadLayout::Auto`] / [`PadLayout::Console`] puts
/// Confirm on physical `Button::East` (`A`) and Back on `Button::South` (`B`), while
/// [`PadLayout::Xbox`] uses positional `Button::South` (`B`) to confirm.
pub const fn map_button_to_nav_for_pad(
    button: Button,
    kind: PadKind,
    layout: PadLayout,
) -> Option<Nav> {
    let south_confirms = layout.xbox_confirm(kind);
    match button {
        Button::DPadUp => Some(Nav::Up),
        Button::DPadDown => Some(Nav::Down),
        Button::DPadLeft => Some(Nav::Left),
        Button::DPadRight => Some(Nav::Right),
        Button::South => Some(if south_confirms {
            Nav::Confirm
        } else {
            Nav::Back
        }),
        Button::East => Some(if south_confirms {
            Nav::Back
        } else {
            Nav::Confirm
        }),
        Button::Start => Some(Nav::Menu),
        Button::RightTrigger => Some(Nav::PageNext),
        Button::LeftTrigger => Some(Nav::PagePrev),
        _ => None,
    }
}

/// Returns `true` when `nav` is one of the four directional navigation inputs.
const fn is_directional(nav: Nav) -> bool {
    matches!(nav, Nav::Up | Nav::Down | Nav::Left | Nav::Right)
}

/// Pure input signal extracted from [`gilrs::EventType`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GamepadInput {
    ButtonDown(Button),
    ButtonUp(Button),
    Axis(Axis, f32),
    Disconnected,
}

impl GamepadInput {
    /// Converts a [`gilrs::EventType`] into a mappable input signal.
    pub fn from_event(event: &EventType) -> Option<Self> {
        match *event {
            EventType::ButtonPressed(button, _) => Some(Self::ButtonDown(button)),
            EventType::ButtonReleased(button, _) => Some(Self::ButtonUp(button)),
            EventType::AxisChanged(axis, value, _) => Some(Self::Axis(axis, value)),
            EventType::Disconnected => Some(Self::Disconnected),
            EventType::ButtonRepeated(..)
            | EventType::ButtonChanged(..)
            | EventType::Connected
            | EventType::Dropped
            | EventType::ForceFeedbackEffectCompleted
            | _ => None,
        }
    }
}

/// Configuration for analog-stick deadzone, button debounce, and hold repeat.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GamepadConfig {
    /// Minimum axis magnitude (`0.0..=1.0`) required to activate a direction.
    pub activate_threshold: f32,
    /// Axis magnitude (`0.0..=1.0`) below which an active direction releases.
    pub release_threshold: f32,
    /// Minimum elapsed time between repeated activations of the same [`Nav`].
    pub debounce: Duration,
    /// Delay before a held directional input begins auto-repeating.
    pub repeat_delay: Duration,
    /// Interval between subsequent directional auto-repeat emissions.
    pub repeat_interval: Duration,
}

impl Default for GamepadConfig {
    /// Returns the default analog deadzone, debounce, and auto-repeat timings.
    fn default() -> Self {
        Self {
            activate_threshold: 0.55,
            release_threshold: 0.35,
            debounce: Duration::from_millis(40),
            repeat_delay: Duration::from_millis(380),
            repeat_interval: Duration::from_millis(120),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct AxisPairState {
    x: f32,
    y: f32,
    active: Option<Nav>,
}

impl Default for AxisPairState {
    /// Returns a centered axis pair with no active direction.
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            active: None,
        }
    }
}

impl AxisPairState {
    /// Updates the `x` or `y` axis reading and applies deadzone hysteresis.
    ///
    /// Ignores non-finite values, holds any active direction until its component
    /// drops below `cfg.release_threshold`, and only emits a new [`Nav`] when a
    /// direction crosses `cfg.activate_threshold`.
    fn update(&mut self, is_x: bool, value: f32, cfg: GamepadConfig) -> Option<Nav> {
        if !value.is_finite() {
            return None;
        }
        // Normalize raw hardware readings into [-1.0, 1.0] before hysteresis checks.
        let clamped = value.clamp(-1.0, 1.0);
        if is_x {
            self.x = clamped;
        } else {
            self.y = clamped;
        }

        if let Some(current) = self.active {
            let component = match current {
                Nav::Left => -self.x,
                Nav::Right => self.x,
                Nav::Up => self.y,
                Nav::Down => -self.y,
                _ => 0.0,
            };
            if component >= cfg.release_threshold {
                return None;
            }
            self.active = None;
        }

        // Select the strongest axis once neither component holds the active state.
        let candidate = pick_dominant_direction(self.x, self.y, cfg.activate_threshold);
        self.active = candidate;
        candidate
    }
}

/// Resolves the dominant cardinal direction from `(x, y)` if either axis meets `threshold`.
///
/// Ties on magnitude resolve horizontally (`Left`/`Right`) to avoid diagonal jitter.
fn pick_dominant_direction(x: f32, y: f32, threshold: f32) -> Option<Nav> {
    let abs_x = x.abs();
    let abs_y = y.abs();
    if abs_x < threshold && abs_y < threshold {
        return None;
    }
    if abs_x >= abs_y {
        if x < 0.0 {
            Some(Nav::Left)
        } else {
            Some(Nav::Right)
        }
    } else if y > 0.0 {
        Some(Nav::Up)
    } else {
        Some(Nav::Down)
    }
}

#[derive(Clone, Copy, Debug)]
struct HeldRepeat {
    nav: Nav,
    next_at: Duration,
}

#[derive(Debug)]
struct DeviceState {
    kind: PadKind,
    pressed_buttons: Vec<Button>,
    last_released: Vec<(Button, Duration)>,
    last_emitted: Vec<(Nav, Duration)>,
    left_stick: AxisPairState,
    axis_dpad: AxisPairState,
    held_dpad: Option<HeldRepeat>,
    held_stick: Option<HeldRepeat>,
}

impl Default for DeviceState {
    fn default() -> Self {
        Self {
            kind: PadKind::Xbox,
            pressed_buttons: Vec::new(),
            last_released: Vec::new(),
            last_emitted: Vec::new(),
            left_stick: AxisPairState::default(),
            axis_dpad: AxisPairState::default(),
            held_dpad: None,
            held_stick: None,
        }
    }
}

impl DeviceState {
    /// Returns `true` when this device has no held buttons, active axes, or pending repeats.
    fn is_idle(&self) -> bool {
        self.pressed_buttons.is_empty()
            && self.left_stick.active.is_none()
            && self.axis_dpad.active.is_none()
            && self.held_dpad.is_none()
            && self.held_stick.is_none()
    }

    /// Returns the most recent still-held D-pad direction (button or axis) for repeat fallback.
    fn fallback_dpad_direction(&self) -> Option<Nav> {
        self.pressed_buttons
            .iter()
            .rev()
            .find_map(|&b| map_button_to_nav(b).filter(|&n| is_directional(n)))
            .or(self.axis_dpad.active)
    }

    /// Records a button press, arms directional repeat if applicable, and enforces release debounce.
    fn on_button_down(
        &mut self,
        button: Button,
        now: Duration,
        cfg: GamepadConfig,
        layout: PadLayout,
    ) -> Option<Nav> {
        if self.pressed_buttons.contains(&button) {
            return None;
        }
        if let Some((_, released_at)) = self.last_released.iter().find(|(b, _)| *b == button) {
            if now.saturating_sub(*released_at) < cfg.debounce {
                return None;
            }
        }
        self.pressed_buttons.push(button);

        let nav = map_button_to_nav_for_pad(button, self.kind, layout)?;
        if is_directional(nav) {
            self.held_dpad = Some(HeldRepeat {
                nav,
                next_at: now.saturating_add(cfg.repeat_delay),
            });
        }
        self.emit_debounced(nav, now, cfg.debounce)
    }

    /// Releases a button, records its release timestamp for debounce, and updates held D-pad repeat.
    fn on_button_up(&mut self, button: Button, now: Duration, cfg: GamepadConfig) {
        let was_pressed = self.pressed_buttons.contains(&button);
        self.pressed_buttons.retain(|&b| b != button);
        if was_pressed {
            if let Some((_, prev)) = self.last_released.iter_mut().find(|(b, _)| *b == button) {
                *prev = now;
            } else {
                self.last_released.push((button, now));
            }
        }
        if let Some(nav) = map_button_to_nav(button) {
            if is_directional(nav) && self.held_dpad.is_some_and(|held| held.nav == nav) {
                self.held_dpad = self.fallback_dpad_direction().map(|dir| HeldRepeat {
                    nav: dir,
                    next_at: now.saturating_add(cfg.repeat_delay),
                });
            }
        }
    }

    /// Handles a left-stick or axis-D-pad change, updating repeat timers and returning debounced [`Nav`].
    fn on_axis(
        &mut self,
        axis: Axis,
        value: f32,
        now: Duration,
        cfg: GamepadConfig,
    ) -> Option<Nav> {
        let (is_stick, is_x) = match axis {
            Axis::LeftStickX => (true, true),
            Axis::LeftStickY => (true, false),
            Axis::DPadX => (false, true),
            Axis::DPadY => (false, false),
            _ => return None,
        };

        let activated = if is_stick {
            let prev = self.left_stick.active;
            let nav = self.left_stick.update(is_x, value, cfg);
            let next = self.left_stick.active;
            if next != prev {
                self.held_stick = next.map(|dir| HeldRepeat {
                    nav: dir,
                    next_at: now.saturating_add(cfg.repeat_delay),
                });
            }
            nav
        } else {
            let prev = self.axis_dpad.active;
            let nav = self.axis_dpad.update(is_x, value, cfg);
            let next = self.axis_dpad.active;
            if next != prev {
                if let Some(dir) = next {
                    self.held_dpad = Some(HeldRepeat {
                        nav: dir,
                        next_at: now.saturating_add(cfg.repeat_delay),
                    });
                } else if self.held_dpad.is_some_and(|held| Some(held.nav) == prev) {
                    self.held_dpad = self.fallback_dpad_direction().map(|dir| HeldRepeat {
                        nav: dir,
                        next_at: now.saturating_add(cfg.repeat_delay),
                    });
                }
            }
            nav
        }?;

        self.emit_debounced(activated, now, cfg.debounce)
    }

    /// Emits a due directional auto-repeat at `now` (prioritizing D-pad over left stick) and reschedules it.
    fn tick(&mut self, now: Duration, cfg: GamepadConfig) -> Option<Nav> {
        if let Some(repeat) = &mut self.held_dpad {
            if now >= repeat.next_at {
                repeat.next_at = now.saturating_add(cfg.repeat_interval);
                return Some(repeat.nav);
            }
            return None;
        }
        if let Some(repeat) = &mut self.held_stick {
            if now >= repeat.next_at {
                repeat.next_at = now.saturating_add(cfg.repeat_interval);
                return Some(repeat.nav);
            }
        }
        None
    }

    /// Emits `nav` unless the same input was already emitted within `debounce`.
    fn emit_debounced(&mut self, nav: Nav, now: Duration, debounce: Duration) -> Option<Nav> {
        if let Some((_, prev)) = self.last_emitted.iter_mut().find(|(n, _)| *n == nav) {
            if now.saturating_sub(*prev) < debounce {
                return None;
            }
            *prev = now;
            return Some(nav);
        }
        self.last_emitted.push((nav, now));
        Some(nav)
    }
}

/// Pure, deterministic gamepad state machine mapping controller inputs to [`Nav`],
/// keyed per gamepad device ID so disconnected or idle controllers never
/// clobber active inputs on another controller.
#[derive(Debug)]
pub struct GamepadMapper {
    config: GamepadConfig,
    layout: PadLayout,
    active_kind: PadKind,
    devices: Vec<(usize, DeviceState)>,
}

impl GamepadMapper {
    /// Creates a new mapper with `config` and positional [`PadLayout::Auto`] layout.
    pub fn new(config: GamepadConfig) -> Self {
        Self {
            config,
            layout: PadLayout::Auto,
            active_kind: PadKind::Xbox,
            devices: Vec::new(),
        }
    }

    /// Updates the confirm-button layout policy (`Auto`, `Xbox`, or `Console`).
    pub fn set_layout(&mut self, layout: PadLayout) {
        self.layout = layout;
    }

    /// Returns the confirm-button layout policy currently applied by this mapper.
    pub const fn layout(&self) -> PadLayout {
        self.layout
    }

    /// Registers or updates the hardware [`PadKind`] of `device_id` from `(vendor, product, name)`.
    pub fn register_device_kind(
        &mut self,
        device_id: usize,
        vendor: Option<u16>,
        product: Option<u16>,
        name: &str,
    ) -> PadKind {
        let kind = pad_kind(vendor, product, name);
        if let Some(state) = self.device_state_mut(device_id) {
            state.kind = kind;
        }
        if self.devices.len() == 1 {
            self.active_kind = kind;
        }
        kind
    }

    /// Returns the [`PadKind`] of the most recently used controller (defaulting to [`PadKind::Xbox`]).
    pub const fn active_pad_kind(&self) -> PadKind {
        self.active_kind
    }

    /// Returns the adaptive launcher prompt bar text for the active controller and [`PadLayout`].
    pub const fn active_prompt_hint(&self) -> &'static str {
        self.active_kind.launcher_prompt_hint(self.layout)
    }

    /// Processes a raw [`gilrs::EventType`] for default device `0` at timestamp `now`.
    pub fn handle_event(&mut self, event: &EventType, now: Duration) -> Option<Nav> {
        self.handle_event_for_device(0, event, now)
    }

    /// Processes a raw [`gilrs::EventType`] for `device_id` at timestamp `now`.
    pub fn handle_event_for_device(
        &mut self,
        device_id: usize,
        event: &EventType,
        now: Duration,
    ) -> Option<Nav> {
        let input = GamepadInput::from_event(event)?;
        self.handle_input_for_device(device_id, input, now)
    }

    /// Processes a normalized [`GamepadInput`] for default device `0` at timestamp `now`.
    pub fn handle_input(&mut self, input: GamepadInput, now: Duration) -> Option<Nav> {
        self.handle_input_for_device(0, input, now)
    }

    /// Processes a normalized [`GamepadInput`] for `device_id` at timestamp `now`.
    pub fn handle_input_for_device(
        &mut self,
        device_id: usize,
        input: GamepadInput,
        now: Duration,
    ) -> Option<Nav> {
        if matches!(input, GamepadInput::Disconnected) {
            self.devices.retain(|(id, _)| *id != device_id);
            return None;
        }
        let cfg = self.config;
        let layout = self.layout;
        let state = self.device_state_mut(device_id)?;
        let dev_kind = state.kind;
        let out = match input {
            GamepadInput::ButtonDown(button) => state.on_button_down(button, now, cfg, layout),
            GamepadInput::ButtonUp(button) => {
                state.on_button_up(button, now, cfg);
                None
            }
            GamepadInput::Axis(axis, value) => state.on_axis(axis, value, now, cfg),
            GamepadInput::Disconnected => None,
        };
        if out.is_some() {
            self.active_kind = dev_kind;
        }
        out
    }

    /// Advances repeat timers to `now`, returning the next due directional [`Nav`] if any.
    pub fn tick(&mut self, now: Duration) -> Option<Nav> {
        let cfg = self.config;
        for (_, state) in &mut self.devices {
            if let Some(nav) = state.tick(now, cfg) {
                return Some(nav);
            }
        }
        None
    }

    /// Advances repeat timers for all tracked devices once at `now`, pushing due
    /// repeats into `out`.
    pub fn tick_all(&mut self, now: Duration, out: &mut Vec<Nav>) {
        let cfg = self.config;
        for (_, state) in &mut self.devices {
            if let Some(nav) = state.tick(now, cfg) {
                out.push(nav);
            }
        }
    }

    /// Drains up to [`MAX_EVENTS_PER_POLL`] events from `next_event` and advances
    /// repeat timers once for `now`.
    pub fn poll_events<F>(&mut self, now: Duration, mut next_event: F) -> Vec<Nav>
    where
        F: FnMut() -> Option<(usize, EventType)>,
    {
        let mut out = Vec::new();
        for _ in 0..MAX_EVENTS_PER_POLL {
            let Some((device_id, event)) = next_event() else {
                break;
            };
            if let Some(nav) = self.handle_event_for_device(device_id, &event, now) {
                out.push(nav);
            }
        }
        self.tick_all(now, &mut out);
        out
    }

    /// Clears all tracked devices, held buttons, axis states, and repeat timers.
    pub fn reset(&mut self) {
        self.devices.clear();
    }

    /// Returns mutable state for `device_id`, evicting an idle slot if the device cap is reached.
    ///
    /// Returns `None` if `MAX_TRACKED_DEVICES` slots are all actively held.
    fn device_state_mut(&mut self, device_id: usize) -> Option<&mut DeviceState> {
        if let Some(idx) = self.devices.iter().position(|(id, _)| *id == device_id) {
            return Some(&mut self.devices[idx].1);
        }
        if self.devices.len() >= MAX_TRACKED_DEVICES {
            let idle_idx = self.devices.iter().position(|(_, s)| s.is_idle())?;
            self.devices.remove(idle_idx);
        }
        self.devices.push((device_id, DeviceState::default()));
        self.devices.last_mut().map(|(_, s)| s)
    }
}

/// Live `gilrs` controller poller backed by [`GamepadMapper`].
///
/// Degrades cleanly to a no-op if `Gilrs::new()` is unavailable on the host.
pub struct GamepadPoller {
    gilrs: Option<Gilrs>,
    mapper: GamepadMapper,
    paused: Arc<AtomicBool>,
    was_paused: bool,
}

impl GamepadPoller {
    /// Initializes `gilrs` if possible, falling back to inert polling if unavailable.
    pub fn try_new(config: GamepadConfig) -> Self {
        Self::with_pause_flag(config, Arc::new(AtomicBool::new(false)))
    }

    /// Initializes `gilrs` with a shared atomic pause flag (e.g. paused while a game session runs).
    pub fn with_pause_flag(config: GamepadConfig, paused: Arc<AtomicBool>) -> Self {
        Self {
            gilrs: Gilrs::new().ok(),
            mapper: GamepadMapper::new(config),
            paused,
            was_paused: false,
        }
    }

    /// Returns a handle to the shared atomic pause flag.
    pub fn pause_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.paused)
    }

    /// Returns true when polling should be paused (external flag or active `SessionState::Running`).
    pub fn is_paused(&self, session: SessionState) -> bool {
        self.paused.load(Ordering::Acquire) || matches!(session, SessionState::Running { .. })
    }

    /// Polls up to [`MAX_EVENTS_PER_POLL`] pending gamepad events and advances
    /// repeat timers for `now`.
    pub fn poll(&mut self, now: Duration) -> Vec<Nav> {
        self.poll_for_session(SessionState::Idle, now)
    }

    /// Drains up to [`MAX_DRAINED_WHILE_PAUSED`] queued `gilrs` hardware events,
    /// resets held/repeat state, and clears the `was_paused` transition marker.
    pub fn drain_pending(&mut self) {
        self.was_paused = false;
        self.mapper.reset();
        if let Some(gilrs) = self.gilrs.as_mut() {
            for _ in 0..MAX_DRAINED_WHILE_PAUSED {
                if gilrs.next_event().is_none() {
                    break;
                }
            }
        }
    }

    /// Deterministic variant of [`Self::drain_pending`] using caller-supplied events.
    pub fn drain_pending_events<F>(&mut self, mut next_event: F)
    where
        F: FnMut() -> Option<(usize, EventType)>,
    {
        self.was_paused = false;
        self.mapper.reset();
        for _ in 0..MAX_DRAINED_WHILE_PAUSED {
            if next_event().is_none() {
                break;
            }
        }
    }

    /// Polls gamepad events only when not paused and not in [`SessionState::Running`].
    ///
    /// While paused (and on the `was_paused -> active` transition if [`Self::drain_pending`]
    /// was not already called), drains queued `gilrs` hardware events so in-game button
    /// presses never accumulate and replay onto the launcher on exit.
    pub fn poll_for_session(&mut self, session: SessionState, now: Duration) -> Vec<Nav> {
        if self.is_paused(session) {
            self.drain_pending();
            self.was_paused = true;
            return Vec::new();
        }
        if self.was_paused {
            self.drain_pending();
            return Vec::new();
        }
        let Some(gilrs) = self.gilrs.as_mut() else {
            return Vec::new();
        };
        let mut batch = Vec::new();
        for _ in 0..MAX_EVENTS_PER_POLL {
            let Some(ev) = gilrs.next_event() else {
                break;
            };
            let id_num = usize::from(ev.id);
            let pad = gilrs.gamepad(ev.id);
            self.mapper
                .register_device_kind(id_num, pad.vendor_id(), pad.product_id(), pad.name());
            batch.push((id_num, ev.event));
        }
        let mut iter = batch.into_iter();
        self.mapper.poll_events(now, || iter.next())
    }

    /// Deterministic variant of [`Self::poll_for_session`] using caller-supplied events.
    pub fn poll_events_for_session<F>(
        &mut self,
        session: SessionState,
        now: Duration,
        next_event: F,
    ) -> Vec<Nav>
    where
        F: FnMut() -> Option<(usize, EventType)>,
    {
        if self.is_paused(session) {
            self.drain_pending_events(next_event);
            self.was_paused = true;
            return Vec::new();
        }
        if self.was_paused {
            self.was_paused = false;
            self.mapper.reset();
        }
        self.mapper.poll_events(now, next_event)
    }

    /// Registers a synthetic or live gamepad identity on the underlying [`GamepadMapper`].
    pub fn register_device_kind(
        &mut self,
        device_id: usize,
        vendor: Option<u16>,
        product: Option<u16>,
        name: &str,
    ) -> PadKind {
        self.mapper
            .register_device_kind(device_id, vendor, product, name)
    }

    /// Returns the active controller [`PadKind`] driving launcher prompts.
    pub const fn active_pad_kind(&self) -> PadKind {
        self.mapper.active_pad_kind()
    }

    /// Returns the adaptive launcher prompt bar string for the active controller.
    pub const fn active_prompt_hint(&self) -> &'static str {
        self.mapper.active_prompt_hint()
    }
}
