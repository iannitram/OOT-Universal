// SPDX-License-Identifier: MIT
// Adapted from:
//   - iannitram/universal-libs (commit b9766eba18fad132cf24f34225b66f62abd141dc)
//     Copyright (c) 2026 universal-libs contributors
//     File: crates/universal-core/src/pad/layout.rs
//   - enjoyerofslop/droidplay-core (commit f73b0bbb65450b7c45ec4fe28cbc085d934960df)
//     Copyright (c) 2026 enjoyerofslop, DeathKhan, and droidplay-core contributors.
//     Copyright (c) 2026 seedds
//     File: dm/android/front_android.c
//! Face-button layout presets, glyph labels, and analog hat/D-pad hold-repeat state machine.
//!
//! Covers canonical Nintendo (`B/A/Y/X`) vs. Xbox (`A/B/X/Y`) face-button layouts across
//! Linux/SteamOS, Windows, macOS, and Android, along with axis-merged hat/trigger state
//! (`buttons | axis_buttons`) so Android key-repeat events never drop a held hat D-pad or
//! analog trigger.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Bitmask constants for digital gamepad buttons.
pub mod bits {
    /// South face button (physical bottom).
    pub const SOUTH: u32 = 1 << 0;
    /// East face button (physical right).
    pub const EAST: u32 = 1 << 1;
    /// West face button (physical left).
    pub const WEST: u32 = 1 << 2;
    /// North face button (physical top).
    pub const NORTH: u32 = 1 << 3;
    /// D-pad up.
    pub const DPAD_UP: u32 = 1 << 4;
    /// D-pad down.
    pub const DPAD_DOWN: u32 = 1 << 5;
    /// D-pad left.
    pub const DPAD_LEFT: u32 = 1 << 6;
    /// D-pad right.
    pub const DPAD_RIGHT: u32 = 1 << 7;
    /// Left analog/digital trigger (`LTRIGGER` / `BRAKE` / `ZL`).
    pub const TRIGGER_LEFT: u32 = 1 << 8;
    /// Right analog/digital trigger (`RTRIGGER` / `GAS` / `ZR`).
    pub const TRIGGER_RIGHT: u32 = 1 << 9;
    /// Left shoulder bumper (`L1` / `LB` / `L`).
    pub const BUMPER_LEFT: u32 = 1 << 10;
    /// Right shoulder bumper (`R1` / `RB` / `R`).
    pub const BUMPER_RIGHT: u32 = 1 << 11;
    /// Select / Back / View / Minus button.
    pub const SELECT: u32 = 1 << 12;
    /// Start / Menu / Plus button.
    pub const START: u32 = 1 << 13;
}

/// Default axis threshold for digital hat directions (`AXIS_HAT_X` / `AXIS_HAT_Y`).
pub const HAT_PRESS_THRESHOLD: f32 = 0.5;
/// Default release threshold providing deadzone hysteresis for analog hats and triggers.
pub const HAT_RELEASE_THRESHOLD: f32 = 0.35;
/// Default axis threshold for analog triggers (`LTRIGGER`/`BRAKE`, `RTRIGGER`/`GAS`).
pub const TRIGGER_PRESS_THRESHOLD: f32 = 0.5;
/// Default release threshold providing hysteresis for analog triggers.
pub const TRIGGER_RELEASE_THRESHOLD: f32 = 0.35;
/// Default initial delay before a held D-pad/hat direction begins repeating (milliseconds).
pub const DEFAULT_REPEAT_INITIAL_DELAY_MS: u64 = 400;
/// Default steady repeat interval once repeating has started (milliseconds).
pub const DEFAULT_REPEAT_INTERVAL_MS: u64 = 50;

/// Physical face-button diamond position.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FacePosition {
    /// Bottom face button.
    South,
    /// Right face button.
    East,
    /// Left face button.
    West,
    /// Top face button.
    North,
}

/// Logical confirm/cancel/action role for face buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FaceAction {
    /// Primary confirm / accept action.
    Confirm,
    /// Secondary cancel / back action.
    Cancel,
    /// Primary auxiliary / interact action.
    ActionPrimary,
    /// Secondary auxiliary / menu action.
    ActionSecondary,
}

/// Host operating system family used to select sensible default button layouts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HostPlatform {
    /// Linux / SteamOS desktop or handheld.
    LinuxSteamOs,
    /// Windows desktop or handheld.
    Windows,
    /// macOS desktop.
    MacOs,
    /// Android handheld or phone.
    Android,
}

/// Canonical face-button labeling preset.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FaceLayout {
    /// Nintendo diamond (`B` south, `A` east, `Y` west, `X` north).
    Nintendo,
    /// Xbox/Steam diamond (`A` south, `B` east, `X` west, `Y` north).
    #[default]
    Xbox,
}

/// Controller button-prompt glyph family matched by the runtime and launcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ControllerPromptFamily {
    /// Nintendo Switch glyphs (`A/B/X/Y` right/bottom/top/left).
    Nintendo,
    /// Xbox / Steam Deck glyphs (`A/B/X/Y` bottom/right/left/top).
    Xbox,
    /// PlayStation glyphs (`Cross/Circle/Square/Triangle`).
    PlayStation,
}

impl ControllerPromptFamily {
    /// Returns the lowercase runtime environment token (`"nintendo"`, `"xbox"`, `"playstation"`).
    #[must_use]
    pub const fn as_env_str(self) -> &'static str {
        match self {
            Self::Nintendo => "nintendo",
            Self::Xbox => "xbox",
            Self::PlayStation => "playstation",
        }
    }

    /// Returns the `relink_options.ini` `button_prompts` integer code (`0`, `1`, or `2`).
    #[must_use]
    pub const fn ini_code(self) -> u8 {
        match self {
            Self::Nintendo => 0,
            Self::Xbox => 1,
            Self::PlayStation => 2,
        }
    }

    /// Returns the corresponding physical face-button layout preset.
    #[must_use]
    pub const fn face_layout(self) -> FaceLayout {
        match self {
            Self::Nintendo => FaceLayout::Nintendo,
            Self::Xbox | Self::PlayStation => FaceLayout::Xbox,
        }
    }
}

/// Classifies a connected controller into a [`ControllerPromptFamily`] using its optional USB
/// vendor ID, optional product ID, and human-readable device name.
///
/// Mirrors the runtime classification in `host/hos_sdl.c::hos_sdl_pad_family`:
/// - Sony (`0x054C`) -> [`ControllerPromptFamily::PlayStation`]
/// - Nintendo (`0x057E`) -> [`ControllerPromptFamily::Nintendo`]
/// - Microsoft (`0x045E`) and Valve / Steam Deck (`0x28DE`) -> [`ControllerPromptFamily::Xbox`]
/// - Multi-mode vendors (such as 8BitDo or Hori) and unknown IDs fall back to case-insensitive
///   device name matching, then [`ControllerPromptFamily::Xbox`].
#[must_use]
pub fn classify_controller_family(
    vendor_id: Option<u16>,
    _product_id: Option<u16>,
    name: &str,
) -> ControllerPromptFamily {
    if let Some(vid) = vendor_id {
        match vid {
            0x054C => return ControllerPromptFamily::PlayStation,
            0x057E => return ControllerPromptFamily::Nintendo,
            0x045E | 0x28DE => return ControllerPromptFamily::Xbox,
            _ => {}
        }
    }
    let lower = name.to_ascii_lowercase();
    if [
        "dualsense",
        "dualshock",
        "playstation",
        "ps5",
        "ps4",
        "ps3",
        "sony",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        return ControllerPromptFamily::PlayStation;
    }
    if ["switch", "joy-con", "joycon", "pro controller", "nintendo"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return ControllerPromptFamily::Nintendo;
    }
    if ["xbox", "xinput", "steam"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return ControllerPromptFamily::Xbox;
    }
    ControllerPromptFamily::Xbox
}

impl FaceLayout {
    /// Returns the default face-button layout for a given host platform.
    #[must_use]
    pub const fn default_for_platform(platform: HostPlatform) -> Self {
        match platform {
            HostPlatform::LinuxSteamOs
            | HostPlatform::Windows
            | HostPlatform::MacOs
            | HostPlatform::Android => Self::Xbox,
        }
    }

    /// Returns the printed glyph label at the given physical diamond position.
    #[must_use]
    pub const fn glyph(self, pos: FacePosition) -> &'static str {
        match (self, pos) {
            (Self::Nintendo, FacePosition::South) => "B",
            (Self::Nintendo, FacePosition::East) => "A",
            (Self::Nintendo, FacePosition::West) => "Y",
            (Self::Nintendo, FacePosition::North) => "X",
            (Self::Xbox, FacePosition::South) => "A",
            (Self::Xbox, FacePosition::East) => "B",
            (Self::Xbox, FacePosition::West) => "X",
            (Self::Xbox, FacePosition::North) => "Y",
        }
    }

    /// Returns the logical [`FaceAction`] mapped to a physical diamond position.
    ///
    /// On Nintendo layouts, east (`A`) confirms and south (`B`) cancels; on Xbox layouts,
    /// south (`A`) confirms and east (`B`) cancels.
    #[must_use]
    pub const fn action_for(self, pos: FacePosition) -> FaceAction {
        match (self, pos) {
            (Self::Nintendo, FacePosition::East) | (Self::Xbox, FacePosition::South) => {
                FaceAction::Confirm
            }
            (Self::Nintendo, FacePosition::South) | (Self::Xbox, FacePosition::East) => {
                FaceAction::Cancel
            }
            (Self::Nintendo, FacePosition::North) | (Self::Xbox, FacePosition::West) => {
                FaceAction::ActionPrimary
            }
            (Self::Nintendo, FacePosition::West) | (Self::Xbox, FacePosition::North) => {
                FaceAction::ActionSecondary
            }
        }
    }

    /// Returns the physical [`FacePosition`] that triggers a logical [`FaceAction`].
    #[must_use]
    pub const fn position_for(self, action: FaceAction) -> FacePosition {
        match (self, action) {
            (Self::Nintendo, FaceAction::Confirm) | (Self::Xbox, FaceAction::Cancel) => {
                FacePosition::East
            }
            (Self::Nintendo, FaceAction::Cancel) | (Self::Xbox, FaceAction::Confirm) => {
                FacePosition::South
            }
            (Self::Nintendo, FaceAction::ActionPrimary)
            | (Self::Xbox, FaceAction::ActionSecondary) => FacePosition::North,
            (Self::Nintendo, FaceAction::ActionSecondary)
            | (Self::Xbox, FaceAction::ActionPrimary) => FacePosition::West,
        }
    }

    /// Returns the glyph label bound to a logical [`FaceAction`].
    #[must_use]
    pub const fn glyph_for_action(self, action: FaceAction) -> &'static str {
        self.glyph(self.position_for(action))
    }

    /// Swaps the south/east and west/north face-button bits when converting between
    /// Nintendo and Xbox layouts, leaving all non-face bits unchanged.
    #[must_use]
    pub const fn swap_face_bits(mask: u32) -> u32 {
        let non_face = mask & !(bits::SOUTH | bits::EAST | bits::WEST | bits::NORTH);
        let mut out = non_face;
        if mask & bits::SOUTH != 0 {
            out |= bits::EAST;
        }
        if mask & bits::EAST != 0 {
            out |= bits::SOUTH;
        }
        if mask & bits::WEST != 0 {
            out |= bits::NORTH;
        }
        if mask & bits::NORTH != 0 {
            out |= bits::WEST;
        }
        out
    }

    /// Maps a raw physical button bitmask into a target layout's face positions.
    #[must_use]
    pub const fn remap_mask(self, target: Self, mask: u32) -> u32 {
        match (self, target) {
            (Self::Nintendo, Self::Nintendo) | (Self::Xbox, Self::Xbox) => mask,
            (Self::Nintendo, Self::Xbox) | (Self::Xbox, Self::Nintendo) => {
                Self::swap_face_bits(mask)
            }
        }
    }
}

/// Cardinal D-pad / hat direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HatDirection {
    /// Up (`-Y`).
    Up,
    /// Down (`+Y`).
    Down,
    /// Left (`-X`).
    Left,
    /// Right (`+X`).
    Right,
}

impl HatDirection {
    /// Returns the corresponding bitmask constant from [`bits`].
    #[must_use]
    pub const fn to_bit(self) -> u32 {
        match self {
            Self::Up => bits::DPAD_UP,
            Self::Down => bits::DPAD_DOWN,
            Self::Left => bits::DPAD_LEFT,
            Self::Right => bits::DPAD_RIGHT,
        }
    }
}

/// Combined key + axis button tracker matching Android `front_android.c` merge semantics.
///
/// Key events update only `key_buttons` and emit `key_buttons | axis_buttons` so key-repeat
/// events never drop a held hat D-pad or analog trigger. Motion events update `axis_buttons`
/// and emit `key_buttons | axis_buttons` so stick motion never drops a key-driven D-pad.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PadAxisMergeState {
    key_buttons: u32,
    axis_buttons: u32,
}

impl PadAxisMergeState {
    /// Creates an empty merge state with no buttons pressed.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            key_buttons: 0,
            axis_buttons: 0,
        }
    }

    /// Updates a digital key button state and returns the merged button mask.
    pub fn on_key_event(&mut self, bit: u32, pressed: bool) -> u32 {
        if pressed {
            self.key_buttons |= bit;
        } else {
            self.key_buttons &= !bit;
        }
        self.merged()
    }

    /// Replaces the axis-derived hat and analog trigger bits and returns the merged mask.
    pub fn on_motion_axes(
        &mut self,
        hat_x: f32,
        hat_y: f32,
        trigger_left: f32,
        trigger_right: f32,
    ) -> u32 {
        let mut axis = 0u32;
        if axis_active(
            hat_x,
            -1.0,
            self.axis_buttons & bits::DPAD_LEFT != 0,
            HAT_PRESS_THRESHOLD,
            HAT_RELEASE_THRESHOLD,
        ) {
            axis |= bits::DPAD_LEFT;
        }
        if axis_active(
            hat_x,
            1.0,
            self.axis_buttons & bits::DPAD_RIGHT != 0,
            HAT_PRESS_THRESHOLD,
            HAT_RELEASE_THRESHOLD,
        ) {
            axis |= bits::DPAD_RIGHT;
        }
        if axis_active(
            hat_y,
            -1.0,
            self.axis_buttons & bits::DPAD_UP != 0,
            HAT_PRESS_THRESHOLD,
            HAT_RELEASE_THRESHOLD,
        ) {
            axis |= bits::DPAD_UP;
        }
        if axis_active(
            hat_y,
            1.0,
            self.axis_buttons & bits::DPAD_DOWN != 0,
            HAT_PRESS_THRESHOLD,
            HAT_RELEASE_THRESHOLD,
        ) {
            axis |= bits::DPAD_DOWN;
        }
        if axis_active(
            trigger_left,
            1.0,
            self.axis_buttons & bits::TRIGGER_LEFT != 0,
            TRIGGER_PRESS_THRESHOLD,
            TRIGGER_RELEASE_THRESHOLD,
        ) {
            axis |= bits::TRIGGER_LEFT;
        }
        if axis_active(
            trigger_right,
            1.0,
            self.axis_buttons & bits::TRIGGER_RIGHT != 0,
            TRIGGER_PRESS_THRESHOLD,
            TRIGGER_RELEASE_THRESHOLD,
        ) {
            axis |= bits::TRIGGER_RIGHT;
        }
        self.axis_buttons = axis;
        self.merged()
    }

    /// Returns the merged `key_buttons | axis_buttons` bitmask.
    #[must_use]
    pub const fn merged(self) -> u32 {
        self.key_buttons | self.axis_buttons
    }

    /// Returns only the digital key-event bitmask.
    #[must_use]
    pub const fn key_buttons(self) -> u32 {
        self.key_buttons
    }

    /// Returns only the axis-derived bitmask (hat D-pad + analog triggers).
    #[must_use]
    pub const fn axis_buttons(self) -> u32 {
        self.axis_buttons
    }
}

/// Evaluates whether a signed axis crosses the press or hysteresis release threshold.
fn axis_active(value: f32, sign: f32, was_active: bool, press: f32, release: f32) -> bool {
    if !value.is_finite() {
        return false;
    }
    let projected = value * sign;
    let threshold = if was_active { release } else { press };
    projected >= threshold
}

/// Configuration for [`HatRepeatState`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HatRepeatConfig {
    /// Axis magnitude required to register a press (`0.0..=1.0`).
    pub press_threshold: f32,
    /// Axis magnitude below which an active press releases (`0.0..=press_threshold`).
    pub release_threshold: f32,
    /// Initial delay before the first repeat fires (milliseconds).
    pub initial_delay_ms: u64,
    /// Steady interval between subsequent repeats (milliseconds).
    pub repeat_interval_ms: u64,
}

impl Default for HatRepeatConfig {
    fn default() -> Self {
        Self {
            press_threshold: HAT_PRESS_THRESHOLD,
            release_threshold: HAT_RELEASE_THRESHOLD,
            initial_delay_ms: DEFAULT_REPEAT_INITIAL_DELAY_MS,
            repeat_interval_ms: DEFAULT_REPEAT_INTERVAL_MS,
        }
    }
}

/// Hold-repeat state machine for an analog hat / D-pad with deadzone hysteresis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HatRepeatState {
    config: HatRepeatConfig,
    held: Option<HatDirection>,
    next_repeat_ms: Option<u64>,
}

impl HatRepeatState {
    /// Creates a new state machine with the given configuration.
    #[must_use]
    pub const fn new(config: HatRepeatConfig) -> Self {
        Self {
            config,
            held: None,
            next_repeat_ms: None,
        }
    }

    /// Returns the currently held direction, if any.
    #[must_use]
    pub const fn held(&self) -> Option<HatDirection> {
        self.held
    }

    /// Advances the state machine with the latest hat axis readings and monotonic timestamp.
    ///
    /// Returns `Some(direction)` on an initial press or scheduled repeat tick, or `None` when
    /// idle or waiting between repeats.
    pub fn update(&mut self, hat_x: f32, hat_y: f32, now_ms: u64) -> Option<HatDirection> {
        let next = self.sample_direction(hat_x, hat_y);

        match (self.held, next) {
            (None, None) => None,
            (Some(_), None) => {
                self.held = None;
                self.next_repeat_ms = None;
                None
            }
            (Some(prev), Some(dir)) if prev == dir => {
                let due = self.next_repeat_ms?;
                if now_ms >= due && self.config.repeat_interval_ms > 0 {
                    self.next_repeat_ms =
                        Some(now_ms.saturating_add(self.config.repeat_interval_ms));
                    Some(dir)
                } else {
                    None
                }
            }
            (_, Some(dir)) => {
                self.held = Some(dir);
                self.next_repeat_ms = Some(now_ms.saturating_add(self.config.initial_delay_ms));
                Some(dir)
            }
        }
    }

    /// Clears the held direction and any pending repeat deadline.
    pub fn reset(&mut self) {
        self.held = None;
        self.next_repeat_ms = None;
    }

    fn sample_direction(&self, hat_x: f32, hat_y: f32) -> Option<HatDirection> {
        if !hat_x.is_finite() || !hat_y.is_finite() {
            return None;
        }
        let press = self.config.press_threshold;
        let release = self.config.release_threshold.min(press);

        // Preserve the currently held axis direction while it remains above the release threshold.
        if let Some(current) = self.held {
            let still_held = match current {
                HatDirection::Left => hat_x <= -release,
                HatDirection::Right => hat_x >= release,
                HatDirection::Up => hat_y <= -release,
                HatDirection::Down => hat_y >= release,
            };
            if still_held {
                return Some(current);
            }
        }

        // Choose dominant cardinal axis when crossing the press threshold.
        if hat_x.abs() >= hat_y.abs() {
            if hat_x <= -press {
                Some(HatDirection::Left)
            } else if hat_x >= press {
                Some(HatDirection::Right)
            } else if hat_y <= -press {
                Some(HatDirection::Up)
            } else if hat_y >= press {
                Some(HatDirection::Down)
            } else {
                None
            }
        } else if hat_y <= -press {
            Some(HatDirection::Up)
        } else if hat_y >= press {
            Some(HatDirection::Down)
        } else if hat_x <= -press {
            Some(HatDirection::Left)
        } else if hat_x >= press {
            Some(HatDirection::Right)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_presets_and_glyphs_match_conventions() {
        assert_eq!(FaceLayout::Nintendo.glyph(FacePosition::South), "B");
        assert_eq!(FaceLayout::Nintendo.glyph(FacePosition::East), "A");
        assert_eq!(FaceLayout::Nintendo.glyph(FacePosition::West), "Y");
        assert_eq!(FaceLayout::Nintendo.glyph(FacePosition::North), "X");

        assert_eq!(FaceLayout::Xbox.glyph(FacePosition::South), "A");
        assert_eq!(FaceLayout::Xbox.glyph(FacePosition::East), "B");
        assert_eq!(FaceLayout::Xbox.glyph(FacePosition::West), "X");
        assert_eq!(FaceLayout::Xbox.glyph(FacePosition::North), "Y");

        assert_eq!(
            FaceLayout::Nintendo.glyph_for_action(FaceAction::Confirm),
            "A"
        );
        assert_eq!(
            FaceLayout::Nintendo.glyph_for_action(FaceAction::Cancel),
            "B"
        );
        assert_eq!(FaceLayout::Xbox.glyph_for_action(FaceAction::Confirm), "A");
        assert_eq!(FaceLayout::Xbox.glyph_for_action(FaceAction::Cancel), "B");
        assert_eq!(
            FaceLayout::Nintendo.position_for(FaceAction::Confirm),
            FacePosition::East
        );
        assert_eq!(
            FaceLayout::Xbox.position_for(FaceAction::Confirm),
            FacePosition::South
        );
    }

    #[test]
    fn platform_defaults_return_xbox_layout() {
        for platform in [
            HostPlatform::LinuxSteamOs,
            HostPlatform::Windows,
            HostPlatform::MacOs,
            HostPlatform::Android,
        ] {
            assert_eq!(FaceLayout::default_for_platform(platform), FaceLayout::Xbox);
        }
    }

    #[test]
    fn swap_face_bits_preserves_non_face_buttons() {
        let input = bits::SOUTH | bits::WEST | bits::DPAD_UP | bits::START;
        let swapped = FaceLayout::Nintendo.remap_mask(FaceLayout::Xbox, input);
        assert_eq!(
            swapped,
            bits::EAST | bits::NORTH | bits::DPAD_UP | bits::START
        );
        assert_eq!(
            FaceLayout::Xbox.remap_mask(FaceLayout::Nintendo, swapped),
            input
        );
        assert_eq!(FaceLayout::Xbox.remap_mask(FaceLayout::Xbox, input), input);
    }

    #[test]
    fn key_events_preserve_held_hat_and_triggers() {
        let mut state = PadAxisMergeState::new();
        let mask = state.on_motion_axes(1.0, 0.0, 0.8, 0.0);
        assert_eq!(mask, bits::DPAD_RIGHT | bits::TRIGGER_LEFT);

        // Simulated Android key-repeat press & release must keep hat and trigger held.
        let mask = state.on_key_event(bits::SOUTH, true);
        assert_eq!(mask, bits::SOUTH | bits::DPAD_RIGHT | bits::TRIGGER_LEFT);
        let mask = state.on_key_event(bits::SOUTH, false);
        assert_eq!(mask, bits::DPAD_RIGHT | bits::TRIGGER_LEFT);
        assert_eq!(state.key_buttons(), 0);
        assert_eq!(state.axis_buttons(), bits::DPAD_RIGHT | bits::TRIGGER_LEFT);
    }

    #[test]
    fn motion_events_preserve_key_dpad() {
        let mut state = PadAxisMergeState::new();
        let mask = state.on_key_event(bits::DPAD_UP, true);
        assert_eq!(mask, bits::DPAD_UP);

        // Neutral motion event must not clear a key-driven D-pad press.
        let mask = state.on_motion_axes(0.0, 0.0, 0.0, 0.0);
        assert_eq!(mask, bits::DPAD_UP);
    }

    #[test]
    fn hat_repeat_handles_delay_ticks_hysteresis_and_direction_reset() {
        let mut hat = HatRepeatState::new(HatRepeatConfig::default());

        // Below press threshold stays idle.
        assert_eq!(hat.update(0.49, 0.0, 0), None);
        assert_eq!(hat.held(), None);

        // Crossing press threshold fires immediately.
        assert_eq!(hat.update(0.8, 0.0, 100), Some(HatDirection::Right));
        assert_eq!(hat.update(0.8, 0.0, 300), None);
        assert_eq!(hat.update(0.8, 0.0, 499), None);

        // Initial delay of 400 ms elapses at t = 500.
        assert_eq!(hat.update(0.8, 0.0, 500), Some(HatDirection::Right));
        // Deadzone hysteresis keeps Right held at 0.40 (> 0.35 release threshold).
        assert_eq!(hat.update(0.40, 0.0, 549), None);
        assert_eq!(hat.held(), Some(HatDirection::Right));
        // Steady repeat tick every 50 ms.
        assert_eq!(hat.update(0.40, 0.0, 550), Some(HatDirection::Right));

        // Dropping below release threshold clears state.
        assert_eq!(hat.update(0.30, 0.0, 560), None);
        assert_eq!(hat.held(), None);

        // Direction change resets repeat delay timer immediately.
        assert_eq!(hat.update(-1.0, 0.0, 600), Some(HatDirection::Left));
        assert_eq!(hat.update(-1.0, 0.0, 999), None);
        assert_eq!(hat.update(-1.0, 0.0, 1000), Some(HatDirection::Left));

        // Non-finite axis readings safely release.
        assert_eq!(hat.update(f32::NAN, 0.0, 1010), None);
        assert_eq!(hat.held(), None);
    }

    #[test]
    fn hat_direction_bits_match_constants() {
        assert_eq!(HatDirection::Up.to_bit(), bits::DPAD_UP);
        assert_eq!(HatDirection::Down.to_bit(), bits::DPAD_DOWN);
        assert_eq!(HatDirection::Left.to_bit(), bits::DPAD_LEFT);
        assert_eq!(HatDirection::Right.to_bit(), bits::DPAD_RIGHT);
    }

    #[test]
    fn classifies_controller_prompt_families_by_vid_and_name() {
        assert_eq!(
            classify_controller_family(Some(0x054C), Some(0x0CE6), "Wireless Controller"),
            ControllerPromptFamily::PlayStation
        );
        assert_eq!(
            classify_controller_family(Some(0x054C), Some(0x09CC), "DualShock 4"),
            ControllerPromptFamily::PlayStation
        );
        assert_eq!(
            classify_controller_family(Some(0x057E), Some(0x2009), "Pro Controller"),
            ControllerPromptFamily::Nintendo
        );
        assert_eq!(
            classify_controller_family(Some(0x057E), Some(0x2006), "Joy-Con (L)"),
            ControllerPromptFamily::Nintendo
        );
        assert_eq!(
            classify_controller_family(Some(0x045E), Some(0x0B12), "Xbox Wireless Controller"),
            ControllerPromptFamily::Xbox
        );
        assert_eq!(
            classify_controller_family(Some(0x28DE), Some(0x11FF), "Steam Virtual Gamepad"),
            ControllerPromptFamily::Xbox
        );
        assert_eq!(
            classify_controller_family(Some(0x2DC8), Some(0x6006), "8BitDo Switch Pro Controller"),
            ControllerPromptFamily::Nintendo
        );
        assert_eq!(
            classify_controller_family(Some(0x2DC8), Some(0x3106), "8BitDo Ultimate XInput"),
            ControllerPromptFamily::Xbox
        );
        assert_eq!(
            classify_controller_family(None, None, "PS5 DualSense Edge"),
            ControllerPromptFamily::PlayStation
        );
        assert_eq!(
            classify_controller_family(None, None, "Generic USB Gamepad"),
            ControllerPromptFamily::Xbox
        );

        assert_eq!(ControllerPromptFamily::Nintendo.as_env_str(), "nintendo");
        assert_eq!(ControllerPromptFamily::Xbox.as_env_str(), "xbox");
        assert_eq!(
            ControllerPromptFamily::PlayStation.as_env_str(),
            "playstation"
        );
        assert_eq!(ControllerPromptFamily::Nintendo.ini_code(), 0);
        assert_eq!(ControllerPromptFamily::Xbox.ini_code(), 1);
        assert_eq!(ControllerPromptFamily::PlayStation.ini_code(), 2);
        assert_eq!(
            ControllerPromptFamily::Nintendo.face_layout(),
            FaceLayout::Nintendo
        );
        assert_eq!(ControllerPromptFamily::Xbox.face_layout(), FaceLayout::Xbox);
        assert_eq!(
            ControllerPromptFamily::PlayStation.face_layout(),
            FaceLayout::Xbox
        );
    }
}
