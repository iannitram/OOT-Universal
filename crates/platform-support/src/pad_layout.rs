// SPDX-License-Identifier: MIT
// Adapted from:
//   - iannitram/universal-libs (v0.4.0 @ b9766eba18fad132cf24f34225b66f62abd141dc
//     and v0.5.0 @ 4ee2657d7fec9f88ab388bb25038e9a4c47a4044)
//     Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
//     Copyright (c) 2026 ACNHRecomp contributors
//     Copyright (c) 2026 iannitram and universal-libs contributors
//     Files: crates/universal-core/src/pad.rs, crates/universal-core/src/pad/layout.rs,
//            crates/universal-core/src/pad/nav.rs
//   - enjoyerofslop/droidplay-core (commit f73b0bbb65450b7c45ec4fe28cbc085d934960df)
//     Copyright (c) 2026 enjoyerofslop, DeathKhan, and droidplay-core contributors.
//     Copyright (c) 2026 seedds
//     File: dm/android/front_android.c
//! Controller family classification (`PadKind`), positional button equivalence across
//! Xbox / PlayStation (PS4/PS5 DualSense) / Nintendo Switch / Steam Deck, confirm-button
//! `Layout`, adaptive prompt strings, stick deadzone scaling, and analog hat/D-pad repeat.
//!
//! Buttons map across controller families by **physical diamond location** rather than
//! printed letter:
//! - [`FacePosition::South`] (bottom): Xbox `A` = PlayStation `Cross` (`✕` / `X`) = Switch `B`
//! - [`FacePosition::East`] (right): Xbox `B` = PlayStation `Circle` (`○` / `O`) = Switch `A`
//! - [`FacePosition::West`] (left): Xbox `X` = PlayStation `Square` (`□`) = Switch `Y`
//! - [`FacePosition::North`] (top): Xbox `Y` = PlayStation `Triangle` (`△`) = Switch `X`

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fmt;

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
    /// Left analog/digital trigger (`LTRIGGER` / `BRAKE` / `L2` / `LT` / `ZL`).
    pub const TRIGGER_LEFT: u32 = 1 << 8;
    /// Right analog/digital trigger (`RTRIGGER` / `GAS` / `R2` / `RT` / `ZR`).
    pub const TRIGGER_RIGHT: u32 = 1 << 9;
    /// Left shoulder bumper (`L1` / `LB` / `L`).
    pub const BUMPER_LEFT: u32 = 1 << 10;
    /// Right shoulder bumper (`R1` / `RB` / `R`).
    pub const BUMPER_RIGHT: u32 = 1 << 11;
    /// Select / Back / View / Create / Minus button.
    pub const SELECT: u32 = 1 << 12;
    /// Start / Menu / Options / Plus button.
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
/// Maximum magnitude of a signed 16-bit stick axis (`0x7FFF`, matching SDL and console reports).
pub const STICK_MAX_I16: i32 = i16::MAX as i32;

/// Scales a normalized `-1.0..=1.0` stick axis to `-max..=max` with deadzone zeroing.
///
/// Values with `val.abs() < deadzone` (or non-finite inputs) return `0`; values outside
/// `-1.0..=1.0` are clamped first and truncated toward zero.
#[must_use]
pub fn scale_stick_axis(val: f32, deadzone: f32, max: i32) -> i32 {
    if !val.is_finite() || val.abs() < deadzone {
        0
    } else {
        (val.clamp(-1.0, 1.0) * max as f32) as i32
    }
}

/// Physical controller button location across the face diamond, shoulders, triggers, and system row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PositionalButton {
    /// Bottom face button (Xbox `A`, PlayStation `Cross` / `X`, Switch `B`).
    South,
    /// Right face button (Xbox `B`, PlayStation `Circle` / `O`, Switch `A`).
    East,
    /// Left face button (Xbox `X`, PlayStation `Square`, Switch `Y`).
    West,
    /// Top face button (Xbox `Y`, PlayStation `Triangle`, Switch `X`).
    North,
    /// Left shoulder bumper (Xbox `LB`, PlayStation `L1`, Switch `L`).
    BumperLeft,
    /// Right shoulder bumper (Xbox `RB`, PlayStation `R1`, Switch `R`).
    BumperRight,
    /// Left analog/digital trigger (Xbox `LT`, PlayStation `L2`, Switch `ZL`).
    TriggerLeft,
    /// Right analog/digital trigger (Xbox `RT`, PlayStation `R2`, Switch `ZR`).
    TriggerRight,
    /// Left system button (Xbox `View`, PlayStation `Create`, Switch `-`).
    Select,
    /// Right system button (Xbox `Menu` / `Start`, PlayStation `Options`, Switch `+`).
    Start,
}

impl PositionalButton {
    /// Resolves an Xbox-style button name into its physical [`PositionalButton`] location.
    #[must_use]
    pub fn from_xbox_name(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case("a") || name.eq_ignore_ascii_case("south") {
            Some(Self::South)
        } else if name.eq_ignore_ascii_case("b") || name.eq_ignore_ascii_case("east") {
            Some(Self::East)
        } else if name.eq_ignore_ascii_case("x") || name.eq_ignore_ascii_case("west") {
            Some(Self::West)
        } else if name.eq_ignore_ascii_case("y") || name.eq_ignore_ascii_case("north") {
            Some(Self::North)
        } else if name.eq_ignore_ascii_case("lb") || name.eq_ignore_ascii_case("l1") {
            Some(Self::BumperLeft)
        } else if name.eq_ignore_ascii_case("rb") || name.eq_ignore_ascii_case("r1") {
            Some(Self::BumperRight)
        } else if name.eq_ignore_ascii_case("lt") || name.eq_ignore_ascii_case("l2") {
            Some(Self::TriggerLeft)
        } else if name.eq_ignore_ascii_case("rt") || name.eq_ignore_ascii_case("r2") {
            Some(Self::TriggerRight)
        } else if name.eq_ignore_ascii_case("view")
            || name.eq_ignore_ascii_case("back")
            || name.eq_ignore_ascii_case("select")
        {
            Some(Self::Select)
        } else if name.eq_ignore_ascii_case("menu") || name.eq_ignore_ascii_case("start") {
            Some(Self::Start)
        } else {
            None
        }
    }
}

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

impl From<FacePosition> for PositionalButton {
    fn from(pos: FacePosition) -> Self {
        match pos {
            FacePosition::South => Self::South,
            FacePosition::East => Self::East,
            FacePosition::West => Self::West,
            FacePosition::North => Self::North,
        }
    }
}

/// Controller hardware family determining on-screen button prompts (`universal_core::pad::PadKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PadKind {
    /// Unrecognized or generic controller (uses positional Xbox-style `A/B/X/Y` prompts).
    #[default]
    Generic,
    /// Microsoft Xbox controller or Xbox-mode handheld/pad (`A/B/X/Y`).
    Xbox,
    /// Sony PlayStation controller (PS5 DualSense, DualSense Edge, PS4 DualShock 4: `Cross/Circle/Square/Triangle`).
    PlayStation,
    /// Nintendo Switch controller (Switch Pro Controller, Joy-Con, 8BitDo Switch mode: `B/A/Y/X`).
    Switch,
    /// Valve Steam Deck built-in controller (`A/B/X/Y` diamond with `L1/R1` & `Menu`).
    SteamDeck,
}

impl PadKind {
    /// All controller families in canonical C-ABI word order.
    pub const ALL: [Self; 5] = [
        Self::Switch,
        Self::Xbox,
        Self::PlayStation,
        Self::SteamDeck,
        Self::Generic,
    ];

    /// Canonical lowercase C-ABI token (`"switch"`, `"xbox"`, `"playstation"`, `"deck"`, `"generic"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Switch => "switch",
            Self::Xbox => "xbox",
            Self::PlayStation => "playstation",
            Self::SteamDeck => "deck",
            Self::Generic => "generic",
        }
    }

    /// Parses a lowercase C-ABI token produced by [`Self::as_str`].
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }

    /// Folds [`Self::SteamDeck`] to [`Self::Generic`] for game runtimes without dedicated Deck art,
    /// preserving [`Self::Switch`], [`Self::Xbox`], [`Self::PlayStation`], and [`Self::Generic`].
    #[must_use]
    pub const fn prompt_kind(self) -> Self {
        match self {
            Self::SteamDeck => Self::Generic,
            other => other,
        }
    }

    /// Returns the human-readable button label at the physical [`PositionalButton`] location.
    ///
    /// Preserves positional equivalence across every controller family (for example,
    /// [`PositionalButton::South`] is `"A"` on Xbox/Steam Deck, `"Cross"` on PS5/PlayStation,
    /// and `"B"` on Nintendo Switch).
    #[must_use]
    pub const fn label_at(self, button: PositionalButton) -> &'static str {
        match (self, button) {
            (Self::Switch, PositionalButton::South) => "B",
            (Self::Switch, PositionalButton::East) => "A",
            (Self::Switch, PositionalButton::West) => "Y",
            (Self::Switch, PositionalButton::North) => "X",
            (Self::Switch, PositionalButton::BumperLeft) => "L",
            (Self::Switch, PositionalButton::BumperRight) => "R",
            (Self::Switch, PositionalButton::TriggerLeft) => "ZL",
            (Self::Switch, PositionalButton::TriggerRight) => "ZR",
            (Self::Switch, PositionalButton::Select) => "-",
            (Self::Switch, PositionalButton::Start) => "+",

            (Self::PlayStation, PositionalButton::South) => "Cross",
            (Self::PlayStation, PositionalButton::East) => "Circle",
            (Self::PlayStation, PositionalButton::West) => "Square",
            (Self::PlayStation, PositionalButton::North) => "Triangle",
            (Self::PlayStation, PositionalButton::BumperLeft) => "L1",
            (Self::PlayStation, PositionalButton::BumperRight) => "R1",
            (Self::PlayStation, PositionalButton::TriggerLeft) => "L2",
            (Self::PlayStation, PositionalButton::TriggerRight) => "R2",
            (Self::PlayStation, PositionalButton::Select) => "Create",
            (Self::PlayStation, PositionalButton::Start) => "Options",

            (Self::SteamDeck, PositionalButton::South) => "A",
            (Self::SteamDeck, PositionalButton::East) => "B",
            (Self::SteamDeck, PositionalButton::West) => "X",
            (Self::SteamDeck, PositionalButton::North) => "Y",
            (Self::SteamDeck, PositionalButton::BumperLeft) => "L1",
            (Self::SteamDeck, PositionalButton::BumperRight) => "R1",
            (Self::SteamDeck, PositionalButton::TriggerLeft) => "L2",
            (Self::SteamDeck, PositionalButton::TriggerRight) => "R2",
            (Self::SteamDeck, PositionalButton::Select) => "View",
            (Self::SteamDeck, PositionalButton::Start) => "Menu",

            (Self::Xbox | Self::Generic, PositionalButton::South) => "A",
            (Self::Xbox | Self::Generic, PositionalButton::East) => "B",
            (Self::Xbox | Self::Generic, PositionalButton::West) => "X",
            (Self::Xbox | Self::Generic, PositionalButton::North) => "Y",
            (Self::Xbox | Self::Generic, PositionalButton::BumperLeft) => "LB",
            (Self::Xbox | Self::Generic, PositionalButton::BumperRight) => "RB",
            (Self::Xbox | Self::Generic, PositionalButton::TriggerLeft) => "LT",
            (Self::Xbox | Self::Generic, PositionalButton::TriggerRight) => "RT",
            (Self::Xbox | Self::Generic, PositionalButton::Select) => "View",
            (Self::Xbox | Self::Generic, PositionalButton::Start) => "Start",
        }
    }

    /// Returns the face-button label at physical [`FacePosition`].
    #[must_use]
    pub const fn face_glyph(self, pos: FacePosition) -> &'static str {
        match pos {
            FacePosition::South => self.label_at(PositionalButton::South),
            FacePosition::East => self.label_at(PositionalButton::East),
            FacePosition::West => self.label_at(PositionalButton::West),
            FacePosition::North => self.label_at(PositionalButton::North),
        }
    }

    /// Returns the compact Unicode/ASCII glyph symbol at physical [`FacePosition`]
    /// (`✕`/`○`/`□`/`△` on PlayStation, `B`/`A`/`Y`/`X` on Switch, `A`/`B`/`X`/`Y` on Xbox/Deck).
    #[must_use]
    pub const fn face_symbol(self, pos: FacePosition) -> &'static str {
        match (self, pos) {
            (Self::PlayStation, FacePosition::South) => "✕",
            (Self::PlayStation, FacePosition::East) => "○",
            (Self::PlayStation, FacePosition::West) => "□",
            (Self::PlayStation, FacePosition::North) => "△",
            _ => self.face_glyph(pos),
        }
    }

    /// Converts an Xbox button name (`"A"`, `"B"`, `"X"`, `"Y"`, `"LB"`, `"RB"`, `"LT"`, `"RT"`,
    /// `"View"`, `"Start"`/`"Menu"`) to the button at the **same physical location** on `self`.
    #[must_use]
    pub fn convert_xbox_button(self, xbox_button: &str) -> Option<&'static str> {
        PositionalButton::from_xbox_name(xbox_button).map(|pos| self.label_at(pos))
    }

    /// Formats the launcher header/footer prompt hint adapted to `self` and `layout`.
    #[must_use]
    pub const fn launcher_prompt_hint(self, layout: Layout) -> &'static str {
        let xbox_pos = layout.xbox_confirm(self);
        match (self, xbox_pos) {
            (Self::PlayStation, true) => {
                "L1/R1: Pages • Options: Settings • Cross (X): Confirm • Circle (O): Back"
            }
            (Self::PlayStation, false) => {
                "L1/R1: Pages • Options: Settings • Circle (O): Confirm • Cross (X): Back"
            }
            (Self::Switch, false) => "L/R: Pages • +: Settings • A: Confirm • B: Back",
            (Self::Switch, true) => "L/R: Pages • +: Settings • B: Confirm • A: Back",
            (Self::SteamDeck, true) => "L1/R1: Pages • Menu: Settings • A: Confirm • B: Back",
            (Self::SteamDeck, false) => "L1/R1: Pages • Menu: Settings • B: Confirm • A: Back",
            (Self::Xbox | Self::Generic, true) => {
                "LB/RB: Pages • Start: Settings • A: Confirm • B: Back"
            }
            (Self::Xbox | Self::Generic, false) => {
                "LB/RB: Pages • Start: Settings • B: Confirm • A: Back"
            }
        }
    }
}

impl fmt::Display for PadKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Classifies a controller into [`PadKind`] from its USB `(vendor, product)` IDs and reported name.
///
/// Matches `universal_core::pad::pad_kind` across Valve Steam Deck (`0x28de:0x1205`), Nintendo
/// (`0x057e`), Microsoft (`0x045e`), Sony (`0x054c`, PS4 DualShock 4 & PS5 DualSense), Lenovo
/// Legion Go, 8BitDo Switch/XInput PIDs, Hori/PowerA/PDP licensed pads, and Bluetooth name fallbacks.
#[must_use]
pub fn pad_kind(vendor: Option<u16>, product: Option<u16>, name: &str) -> PadKind {
    let n = name.to_ascii_lowercase();
    match (vendor, product) {
        (Some(0x28de), Some(0x1205)) => return PadKind::SteamDeck,
        (Some(0x057e), _) => return PadKind::Switch,
        (Some(0x045e), _) => return PadKind::Xbox,
        (Some(0x054c), _) => return PadKind::PlayStation,
        (Some(0x17ef), _) if n.contains("legion") => return PadKind::Xbox,
        (
            Some(0x2dc8),
            Some(0x6001 | 0x6002 | 0x6006 | 0x6007 | 0x6101 | 0x6102 | 0x9006 | 0x9012),
        ) => return PadKind::Switch,
        (Some(0x2dc8), Some(0x2000)) => return PadKind::Xbox,
        (Some(0x2dc8), _) if n.contains("switch") => return PadKind::Switch,
        (Some(0x0f0d), Some(0x00ee | 0x0150)) => return PadKind::PlayStation,
        (Some(0x20d6), Some(0xa711 | 0xa713)) => return PadKind::Switch,
        (Some(0x0e6f), Some(0x0185 | 0x0187)) => return PadKind::Switch,
        _ => {}
    }
    if n.contains("nintendo") || n.contains("pro controller") || n.contains("joy-con") {
        PadKind::Switch
    } else if n.contains("steam deck") {
        PadKind::SteamDeck
    } else if n.contains("xbox") {
        PadKind::Xbox
    } else if n.contains("dualsense")
        || n.contains("dualshock")
        || n.contains("playstation")
        || n.contains("ps5")
        || n.contains("ps4")
    {
        PadKind::PlayStation
    } else {
        PadKind::Generic
    }
}

/// Confirm-button layout setting (`universal_core::pad::Layout`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Layout {
    /// Follow the active controller: positional South confirm on Xbox, PlayStation (PS5 Cross),
    /// Steam Deck, and Generic pads; East (`A`) confirm on Nintendo Switch pads.
    #[default]
    Auto,
    /// Always use positional South confirm (Xbox `A` / PlayStation `Cross` / Switch `B`).
    Xbox,
    /// Always use console East confirm (Switch `A` / PlayStation `Circle` / Xbox `B`).
    Console,
}

impl Layout {
    /// Parses a persisted layout setting (`"xbox"`, `"console"`, `"nintendo"`, or `"auto"`).
    #[must_use]
    pub fn parse(setting: &str) -> Self {
        match setting {
            "xbox" => Self::Xbox,
            "console" | "nintendo" => Self::Console,
            _ => Self::Auto,
        }
    }

    /// Returns the canonical lowercase string token (`"auto"`, `"xbox"`, or `"console"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Xbox => "xbox",
            Self::Console => "console",
        }
    }

    /// Returns `true` when Confirm sits on the physical South face button for `kind`.
    #[must_use]
    pub const fn xbox_confirm(self, kind: PadKind) -> bool {
        match self {
            Self::Xbox => true,
            Self::Console => false,
            Self::Auto => !matches!(kind, PadKind::Switch),
        }
    }

    /// Physical [`FacePosition`] assigned to primary Confirm for `kind`.
    #[must_use]
    pub const fn confirm_position(self, kind: PadKind) -> FacePosition {
        if self.xbox_confirm(kind) {
            FacePosition::South
        } else {
            FacePosition::East
        }
    }

    /// Physical [`FacePosition`] assigned to Cancel/Back for `kind`.
    #[must_use]
    pub const fn cancel_position(self, kind: PadKind) -> FacePosition {
        if self.xbox_confirm(kind) {
            FacePosition::East
        } else {
            FacePosition::South
        }
    }
}

/// Active input prompt family (`universal_core::pad::nav::Prompts`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Prompts {
    /// Keyboard navigation prompts.
    #[default]
    Keyboard,
    /// Touch navigation prompts.
    Touch,
    /// Gamepad navigation prompts for a specific [`PadKind`].
    Pad(PadKind),
}

impl Prompts {
    /// Formats the launcher prompt bar text for the active input source and [`Layout`].
    #[must_use]
    pub const fn launcher_prompt_hint(self, layout: Layout) -> &'static str {
        match self {
            Self::Keyboard => "PgUp/PgDn: Pages • F1: Settings • Enter: Confirm • Esc: Back",
            Self::Touch => "Tap tab: Pages • Settings: Configure • Tap action: Confirm",
            Self::Pad(kind) => kind.launcher_prompt_hint(layout),
        }
    }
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

    /// Maps a [`PadKind`] from `universal-libs` into the runtime's 3-family glyph set.
    #[must_use]
    pub const fn from_pad_kind(kind: PadKind) -> Self {
        match kind {
            PadKind::Switch => Self::Nintendo,
            PadKind::PlayStation => Self::PlayStation,
            PadKind::Xbox | PadKind::SteamDeck | PadKind::Generic => Self::Xbox,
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

impl From<PadKind> for ControllerPromptFamily {
    fn from(kind: PadKind) -> Self {
        Self::from_pad_kind(kind)
    }
}

/// Classifies a connected controller into a [`ControllerPromptFamily`] using its optional USB
/// vendor ID, optional product ID, and human-readable device name.
///
/// Delegates to [`pad_kind`] (reusing the full `universal-libs v0.5.0` VID/PID table covering
/// Sony, Nintendo, Microsoft, Valve Steam Deck, Lenovo Legion Go, 8BitDo, Hori, PowerA, and PDP)
/// and falls back to extra Bluetooth name tokens only when [`pad_kind`] returns
/// [`PadKind::Generic`].
#[must_use]
pub fn classify_controller_family(
    vendor_id: Option<u16>,
    product_id: Option<u16>,
    name: &str,
) -> ControllerPromptFamily {
    let kind = pad_kind(vendor_id, product_id, name);
    if kind != PadKind::Generic {
        return ControllerPromptFamily::from_pad_kind(kind);
    }
    let lower = name.to_ascii_lowercase();
    if ["ps3", "sony"].iter().any(|needle| lower.contains(needle)) {
        return ControllerPromptFamily::PlayStation;
    }
    if ["switch", "joycon"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return ControllerPromptFamily::Nintendo;
    }
    if ["xinput", "steam"]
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

    /// Derives the positional confirm [`FaceLayout`] for `kind` under `layout`.
    #[must_use]
    pub const fn for_pad(kind: PadKind, layout: Layout) -> Self {
        if layout.xbox_confirm(kind) {
            Self::Xbox
        } else {
            Self::Nintendo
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
    fn pad_kind_words_and_hardware_detection_round_trip() {
        let words: Vec<&str> = PadKind::ALL.iter().map(|k| k.as_str()).collect();
        assert_eq!(words, ["switch", "xbox", "playstation", "deck", "generic"]);
        for kind in PadKind::ALL {
            assert_eq!(PadKind::parse(kind.as_str()), Some(kind));
            assert_eq!(kind.to_string(), kind.as_str());
        }
        assert_eq!(PadKind::SteamDeck.prompt_kind(), PadKind::Generic);
        assert_eq!(PadKind::PlayStation.prompt_kind(), PadKind::PlayStation);

        for (vendor, product, name, expected) in [
            (
                Some(0x28de),
                Some(0x1205),
                "Valve Steam Deck",
                PadKind::SteamDeck,
            ),
            (
                Some(0x17ef),
                Some(0x6182),
                "Legion Go Controller",
                PadKind::Xbox,
            ),
            (
                Some(0x045e),
                Some(0x0b12),
                "Xbox Wireless Controller",
                PadKind::Xbox,
            ),
            (
                Some(0x054c),
                Some(0x0ce6),
                "DualSense Wireless Controller",
                PadKind::PlayStation,
            ),
            (
                Some(0x054c),
                Some(0x0df2),
                "DualSense Edge Wireless Controller",
                PadKind::PlayStation,
            ),
            (
                Some(0x054c),
                Some(0x09cc),
                "DualShock 4",
                PadKind::PlayStation,
            ),
            (
                Some(0x057e),
                Some(0x2009),
                "Switch Pro Controller",
                PadKind::Switch,
            ),
            (Some(0x2dc8), Some(0x6006), "8BitDo Pro 2", PadKind::Switch),
            (None, None, "PS5 DualSense Bluetooth", PadKind::PlayStation),
            (None, None, "Pro Controller", PadKind::Switch),
            (None, None, "Unknown HID Pad", PadKind::Generic),
        ] {
            assert_eq!(pad_kind(vendor, product, name), expected, "{name}");
        }
    }

    #[test]
    fn positional_buttons_convert_xbox_to_ps5_switch_and_deck_by_location() {
        // South (bottom): Xbox A == PS5 Cross (✕) == Switch B == Deck A
        assert_eq!(PadKind::PlayStation.convert_xbox_button("A"), Some("Cross"));
        assert_eq!(PadKind::PlayStation.face_symbol(FacePosition::South), "✕");
        assert_eq!(PadKind::Switch.convert_xbox_button("A"), Some("B"));
        assert_eq!(PadKind::SteamDeck.convert_xbox_button("A"), Some("A"));

        // East (right): Xbox B == PS5 Circle (○) == Switch A
        assert_eq!(
            PadKind::PlayStation.convert_xbox_button("B"),
            Some("Circle")
        );
        assert_eq!(PadKind::PlayStation.face_symbol(FacePosition::East), "○");
        assert_eq!(PadKind::Switch.convert_xbox_button("B"), Some("A"));

        // West (left): Xbox X == PS5 Square (□) == Switch Y
        assert_eq!(
            PadKind::PlayStation.convert_xbox_button("X"),
            Some("Square")
        );
        assert_eq!(PadKind::PlayStation.face_symbol(FacePosition::West), "□");
        assert_eq!(PadKind::Switch.convert_xbox_button("X"), Some("Y"));

        // North (top): Xbox Y == PS5 Triangle (△) == Switch X
        assert_eq!(
            PadKind::PlayStation.convert_xbox_button("Y"),
            Some("Triangle")
        );
        assert_eq!(PadKind::PlayStation.face_symbol(FacePosition::North), "△");
        assert_eq!(PadKind::Switch.convert_xbox_button("Y"), Some("X"));

        // Shoulders, triggers, and system buttons convert by position too.
        assert_eq!(PadKind::PlayStation.convert_xbox_button("LB"), Some("L1"));
        assert_eq!(PadKind::PlayStation.convert_xbox_button("RT"), Some("R2"));
        assert_eq!(
            PadKind::PlayStation.convert_xbox_button("Start"),
            Some("Options")
        );
        assert_eq!(PadKind::Switch.convert_xbox_button("LB"), Some("L"));
        assert_eq!(PadKind::Switch.convert_xbox_button("RT"), Some("ZR"));
        assert_eq!(PadKind::Switch.convert_xbox_button("Start"), Some("+"));
    }

    #[test]
    fn layout_and_prompt_hints_adapt_across_pad_families() {
        assert_eq!(Layout::parse("auto"), Layout::Auto);
        assert_eq!(Layout::parse("xbox"), Layout::Xbox);
        assert_eq!(Layout::parse("console"), Layout::Console);
        assert_eq!(Layout::parse("nintendo"), Layout::Console);

        // Under Auto, Xbox, PS5, Deck, and Generic confirm on physical South; Switch confirms on East.
        assert!(Layout::Auto.xbox_confirm(PadKind::Xbox));
        assert!(Layout::Auto.xbox_confirm(PadKind::PlayStation));
        assert!(Layout::Auto.xbox_confirm(PadKind::SteamDeck));
        assert!(Layout::Auto.xbox_confirm(PadKind::Generic));
        assert!(!Layout::Auto.xbox_confirm(PadKind::Switch));

        assert_eq!(
            Prompts::Pad(PadKind::Xbox).launcher_prompt_hint(Layout::Auto),
            "LB/RB: Pages • Start: Settings • A: Confirm • B: Back"
        );
        assert_eq!(
            Prompts::Pad(PadKind::PlayStation).launcher_prompt_hint(Layout::Auto),
            "L1/R1: Pages • Options: Settings • Cross (X): Confirm • Circle (O): Back"
        );
        assert_eq!(
            Prompts::Pad(PadKind::Switch).launcher_prompt_hint(Layout::Auto),
            "L/R: Pages • +: Settings • A: Confirm • B: Back"
        );
        assert_eq!(
            Prompts::Pad(PadKind::Switch).launcher_prompt_hint(Layout::Xbox),
            "L/R: Pages • +: Settings • B: Confirm • A: Back"
        );
    }

    #[test]
    fn stick_deadzone_and_clamping_match_universal_core() {
        assert_eq!(scale_stick_axis(0.199, 0.2, STICK_MAX_I16), 0);
        assert_eq!(scale_stick_axis(-0.199, 0.2, STICK_MAX_I16), 0);
        assert_eq!(scale_stick_axis(f32::NAN, 0.2, STICK_MAX_I16), 0);
        assert_eq!(scale_stick_axis(0.25, 0.25, 1000), 250);
        assert_eq!(scale_stick_axis(1.7, 0.1, STICK_MAX_I16), 0x7FFF);
        assert_eq!(scale_stick_axis(-3.0, 0.1, STICK_MAX_I16), -0x7FFF);
    }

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
