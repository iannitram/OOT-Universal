//! Gamepad-to-[`Nav`] adapter powered by `gilrs` 0.11.2 (E9).
//!
//! All button and analog-stick mapping, deadzone hysteresis, debounce, and
//! directional repeat logic live in pure types ([`GamepadMapper`]) that operate
//! on synthetic [`gilrs::EventType`] or [`GamepadInput`] values without
//! requiring physical controller hardware.

use std::time::Duration;

use gilrs::{Axis, Button, EventType, Gilrs};
use oot_launcher::Nav;

/// Maps a standard gamepad button to [`Nav`].
pub const fn map_button_to_nav(button: Button) -> Option<Nav> {
    match button {
        Button::DPadUp => Some(Nav::Up),
        Button::DPadDown => Some(Nav::Down),
        Button::DPadLeft => Some(Nav::Left),
        Button::DPadRight => Some(Nav::Right),
        Button::South => Some(Nav::Confirm),
        Button::East => Some(Nav::Back),
        Button::Start => Some(Nav::Menu),
        Button::RightTrigger => Some(Nav::PageNext),
        Button::LeftTrigger => Some(Nav::PagePrev),
        _ => None,
    }
}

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
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            active: None,
        }
    }
}

impl AxisPairState {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn update(&mut self, is_x: bool, value: f32, cfg: GamepadConfig) -> Option<Nav> {
        if !value.is_finite() {
            return None;
        }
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

        let candidate = pick_dominant_direction(self.x, self.y, cfg.activate_threshold);
        self.active = candidate;
        candidate
    }
}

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

/// Pure, deterministic gamepad state machine mapping controller inputs to [`Nav`].
#[derive(Debug)]
pub struct GamepadMapper {
    config: GamepadConfig,
    pressed_buttons: Vec<Button>,
    last_released: Vec<(Button, Duration)>,
    last_emitted: Vec<(Nav, Duration)>,
    left_stick: AxisPairState,
    axis_dpad: AxisPairState,
    held_dpad: Option<HeldRepeat>,
    held_stick: Option<HeldRepeat>,
}

impl GamepadMapper {
    /// Creates a new mapper with `config`.
    pub fn new(config: GamepadConfig) -> Self {
        Self {
            config,
            pressed_buttons: Vec::new(),
            last_released: Vec::new(),
            last_emitted: Vec::new(),
            left_stick: AxisPairState::default(),
            axis_dpad: AxisPairState::default(),
            held_dpad: None,
            held_stick: None,
        }
    }

    /// Processes a raw [`gilrs::EventType`] at timestamp `now`.
    pub fn handle_event(&mut self, event: &EventType, now: Duration) -> Option<Nav> {
        let input = GamepadInput::from_event(event)?;
        self.handle_input(input, now)
    }

    /// Processes a normalized [`GamepadInput`] at timestamp `now`.
    pub fn handle_input(&mut self, input: GamepadInput, now: Duration) -> Option<Nav> {
        match input {
            GamepadInput::ButtonDown(button) => self.on_button_down(button, now),
            GamepadInput::ButtonUp(button) => {
                self.on_button_up(button, now);
                None
            }
            GamepadInput::Axis(axis, value) => self.on_axis(axis, value, now),
            GamepadInput::Disconnected => {
                self.reset();
                None
            }
        }
    }

    /// Advances repeat timers to `now`, returning a repeated directional [`Nav`] if due.
    pub fn tick(&mut self, now: Duration) -> Option<Nav> {
        if let Some(repeat) = &mut self.held_dpad {
            if now >= repeat.next_at {
                repeat.next_at = now.saturating_add(self.config.repeat_interval);
                return Some(repeat.nav);
            }
            return None;
        }
        if let Some(repeat) = &mut self.held_stick {
            if now >= repeat.next_at {
                repeat.next_at = now.saturating_add(self.config.repeat_interval);
                return Some(repeat.nav);
            }
        }
        None
    }

    /// Clears all held buttons, axis states, and repeat timers.
    pub fn reset(&mut self) {
        self.pressed_buttons.clear();
        self.last_released.clear();
        self.left_stick.reset();
        self.axis_dpad.reset();
        self.held_dpad = None;
        self.held_stick = None;
    }

    fn on_button_down(&mut self, button: Button, now: Duration) -> Option<Nav> {
        if self.pressed_buttons.contains(&button) {
            return None;
        }
        if let Some((_, released_at)) = self.last_released.iter().find(|(b, _)| *b == button) {
            if now.saturating_sub(*released_at) < self.config.debounce {
                return None;
            }
        }
        self.pressed_buttons.push(button);

        let nav = map_button_to_nav(button)?;
        if is_directional(nav) {
            self.held_dpad = Some(HeldRepeat {
                nav,
                next_at: now.saturating_add(self.config.repeat_delay),
            });
        }
        self.emit_debounced(nav, now)
    }

    fn on_button_up(&mut self, button: Button, now: Duration) {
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
            if self.held_dpad.is_some_and(|held| held.nav == nav) {
                self.held_dpad = None;
            }
        }
    }

    fn on_axis(&mut self, axis: Axis, value: f32, now: Duration) -> Option<Nav> {
        let (is_stick, is_x) = match axis {
            Axis::LeftStickX => (true, true),
            Axis::LeftStickY => (true, false),
            Axis::DPadX => (false, true),
            Axis::DPadY => (false, false),
            _ => return None,
        };

        let activated = if is_stick {
            let nav = self.left_stick.update(is_x, value, self.config);
            self.held_stick = self.left_stick.active.map(|dir| HeldRepeat {
                nav: dir,
                next_at: now.saturating_add(self.config.repeat_delay),
            });
            nav
        } else {
            let nav = self.axis_dpad.update(is_x, value, self.config);
            self.held_dpad = self.axis_dpad.active.map(|dir| HeldRepeat {
                nav: dir,
                next_at: now.saturating_add(self.config.repeat_delay),
            });
            nav
        }?;

        self.emit_debounced(activated, now)
    }

    fn emit_debounced(&mut self, nav: Nav, now: Duration) -> Option<Nav> {
        if let Some((_, prev)) = self.last_emitted.iter_mut().find(|(n, _)| *n == nav) {
            if now.saturating_sub(*prev) < self.config.debounce {
                return None;
            }
            *prev = now;
            return Some(nav);
        }
        self.last_emitted.push((nav, now));
        Some(nav)
    }
}

/// Live `gilrs` controller poller backed by [`GamepadMapper`].
///
/// Degrades cleanly to a no-op if `Gilrs::new()` is unavailable on the host.
pub struct GamepadPoller {
    gilrs: Option<Gilrs>,
    mapper: GamepadMapper,
}

impl GamepadPoller {
    /// Initializes `gilrs` if possible, falling back to inert polling if unavailable.
    pub fn try_new(config: GamepadConfig) -> Self {
        Self {
            gilrs: Gilrs::new().ok(),
            mapper: GamepadMapper::new(config),
        }
    }

    /// Polls pending gamepad events and advances repeat timers for `now`.
    pub fn poll(&mut self, now: Duration) -> Vec<Nav> {
        let mut out = Vec::new();
        if let Some(gilrs) = self.gilrs.as_mut() {
            while let Some(ev) = gilrs.next_event() {
                if let Some(nav) = self.mapper.handle_event(&ev.event, now) {
                    out.push(nav);
                }
            }
            if let Some(nav) = self.mapper.tick(now) {
                out.push(nav);
            }
        }
        out
    }
}
