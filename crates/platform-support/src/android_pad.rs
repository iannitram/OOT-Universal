// SPDX-License-Identifier: MIT
// Copyright (c) 2026 seedds
// Copyright (c) 2026 Swap2-Native / BananaNative contributors
// Adapted from BananaNative's PadOrder.java and PadMap.java at
// 9362bc00a47e and bf88eb129dc87d83700d59c93a8dd2c598ce8b91.
// See licenses/banananative-MIT.txt for the retained copyright and permission notice.

//! Pure 5-tier Android Player-1 gamepad priority arbiter and USB/Bluetooth face-button layout classifier.
//!
//! Android phones and tablets frequently enumerate internal or synthetic input
//! devices (such as `uinput-xiaomi` or virtual bridges) with gamepad capability
//! bits ahead of real USB/Bluetooth controllers. Adapting `PadOrder.java`,
//! [`classify_pad_tier`] and [`select_player_one`] rank devices strictly by
//! structural capabilities (`descriptor`, `is_external`, `is_virtual`,
//! `has_full_controls`, `vendor_id`) rather than fragile device-name substrings,
//! and prevent idle non-external devices from claiming Player 1 before sending
//! real button or >0.5 axis input.
//!
//! Adapting `PadMap.java`'s positional vs label-aligned defaults,
//! [`classify_face_button_preset`] and [`resolve_face_button_layout`] map
//! `(vendor_id, product_id)` (`u16`, `u16`) pairs to Nintendo (`B/A/Y/X`),
//! Xbox/standard (`A/B/X/Y`), or PlayStation (`Cross/Circle/Square/Triangle`)
//! face-button presets with caller override support.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fmt;

/// Maximum number of connected input-device candidates evaluated in one stack-only pass.
pub const MAX_PAD_CANDIDATES: usize = 64;

/// Maximum number of axis samples inspected per motion event when testing wake threshold.
pub const MAX_PAD_AXES: usize = 32;

/// Minimum absolute stick, trigger, or hat deflection (`> 0.5`) required to wake a non-external pad.
pub const PAD_WAKE_THRESHOLD: f32 = 0.5;

/// USB-IF / Bluetooth SIG vendor ID for Nintendo Co., Ltd.
pub const USB_VENDOR_NINTENDO: u16 = 0x057E;

/// USB-IF / Bluetooth SIG vendor ID for Sony Interactive Entertainment.
pub const USB_VENDOR_SONY: u16 = 0x054C;

/// USB-IF / Bluetooth SIG vendor ID for Microsoft Corporation.
pub const USB_VENDOR_MICROSOFT: u16 = 0x045E;

/// USB-IF vendor ID for HORI Co., Ltd. (produces licensed Switch, PlayStation, and Xbox pads).
pub const USB_VENDOR_HORI: u16 = 0x0F0D;

/// USB-IF vendor ID for PowerA / Bensussen Deutsch & Associates.
pub const USB_VENDOR_POWERA: u16 = 0x20D6;

/// USB-IF vendor ID for Performance Designed Products (PDP).
pub const USB_VENDOR_PDP: u16 = 0x0E6F;

/// Five-tier Player-1 priority rank adapted from `PadOrder.java`, ordered highest priority first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PadTier {
    /// Tier 0 (`CHOSEN`): non-virtual device matching the caller's explicitly chosen descriptor.
    Chosen,
    /// Tier 1 (`CONTROLLER`): non-virtual external (USB/Bluetooth) pad with A/B buttons and X/Y axes.
    ExternalController,
    /// Tier 2 (`EXTERNAL`): non-virtual external gamepad-like device without full stick+button set.
    ExternalGamepad,
    /// Tier 3 (`BUILT_IN`): non-virtual built-in handheld controller with full controls and non-zero vendor ID.
    BuiltInController,
    /// Tier 4 (`OTHER`): zero-vendor internal pseudo-gamepads, virtual/touch bridges, or fallback devices.
    FallbackOther,
}

impl PadTier {
    /// Returns `true` when devices in this tier claim a player slot immediately on connection.
    ///
    /// Tiers 0..=2 (`Chosen`, `ExternalController`, `ExternalGamepad`) join at
    /// connect time; `BuiltInController` and `FallbackOther` claim a slot only
    /// after sending an explicit button press or axis motion above [`PAD_WAKE_THRESHOLD`].
    pub const fn joins_at_connect(self) -> bool {
        matches!(
            self,
            Self::Chosen | Self::ExternalController | Self::ExternalGamepad
        )
    }
}

/// Snapshot of one Android `InputDevice` candidate supplied by the platform boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AndroidPadCandidate<'a> {
    /// Monotonic Android `InputDevice.getId()` identifier, unique among connected devices.
    pub device_id: i32,
    /// Stable `InputDevice.getDescriptor()` string across reconnects (empty if unreported).
    pub descriptor: &'a str,
    /// `InputDevice.isExternal()` (`true` for USB or Bluetooth peripherals).
    pub is_external: bool,
    /// `InputDevice.isVirtual()` (`true` for virtual/injected/touch-overlay devices).
    pub is_virtual: bool,
    /// `true` when the device reports both primary face buttons (`A`, `B`) and `AXIS_X` / `AXIS_Y`.
    pub has_full_controls: bool,
    /// `InputDevice.getVendorId()` truncated/validated to `u16` (`0` when absent).
    pub vendor_id: u16,
    /// `InputDevice.getProductId()` truncated/validated to `u16` (`0` when absent).
    pub product_id: u16,
    /// `true` once the device has delivered a pad button press or [`axis_wakes_pad`] motion.
    pub has_active_input: bool,
}

/// Logical four-button diamond actions corresponding to standard A/B/X/Y controller targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogicalFaceButton {
    /// Primary confirm / A target.
    A,
    /// Secondary back / B target.
    B,
    /// Tertiary / X target.
    X,
    /// Quaternary / Y target.
    Y,
}

/// Physical glyph labels printed at the four cardinal face-button positions (`South`, `East`, `West`, `North`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FaceButtonLabels {
    /// Bottom face button (`Android KEYCODE_BUTTON_A` / keycode 96).
    pub south: &'static str,
    /// Right face button (`Android KEYCODE_BUTTON_B` / keycode 97).
    pub east: &'static str,
    /// Left face button (`Android KEYCODE_BUTTON_X` / keycode 99).
    pub west: &'static str,
    /// Top face button (`Android KEYCODE_BUTTON_Y` / keycode 100).
    pub north: &'static str,
}

/// Mapping from Android's positional cardinal face buttons (`South`, `East`, `West`, `North`) to logical targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FaceButtonMapping {
    /// Logical target triggered by the bottom face button (`KEYCODE_BUTTON_A`).
    pub south: LogicalFaceButton,
    /// Logical target triggered by the right face button (`KEYCODE_BUTTON_B`).
    pub east: LogicalFaceButton,
    /// Logical target triggered by the left face button (`KEYCODE_BUTTON_X`).
    pub west: LogicalFaceButton,
    /// Logical target triggered by the top face button (`KEYCODE_BUTTON_Y`).
    pub north: LogicalFaceButton,
}

impl FaceButtonMapping {
    /// Returns a copy with `south` and `east` swapped while keeping `west` and `north` intact.
    pub const fn with_swapped_south_east(self) -> Self {
        Self {
            south: self.east,
            east: self.south,
            west: self.west,
            north: self.north,
        }
    }
}

/// Controller face-button family inferred from `(vendor_id, product_id)` or chosen by override.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FaceButtonPreset {
    /// Nintendo layout (`South = B`, `East = A`, `West = Y`, `North = X`).
    Nintendo,
    /// Xbox / Android HID standard layout (`South = A`, `East = B`, `West = X`, `North = Y`).
    XboxStandard,
    /// Sony PlayStation layout (`South = Cross`, `East = Circle`, `West = Square`, `North = Triangle`).
    PlayStation,
}

impl FaceButtonPreset {
    /// Returns the physical glyph labels printed at `(south, east, west, north)` for this preset.
    pub const fn labels(self) -> FaceButtonLabels {
        match self {
            Self::Nintendo => FaceButtonLabels {
                south: "B",
                east: "A",
                west: "Y",
                north: "X",
            },
            Self::XboxStandard => FaceButtonLabels {
                south: "A",
                east: "B",
                west: "X",
                north: "Y",
            },
            Self::PlayStation => FaceButtonLabels {
                south: "Cross",
                east: "Circle",
                west: "Square",
                north: "Triangle",
            },
        }
    }

    /// Returns the default cardinal-position-to-logical-button mapping for this preset.
    pub const fn default_mapping(self) -> FaceButtonMapping {
        match self {
            Self::Nintendo => FaceButtonMapping {
                south: LogicalFaceButton::B,
                east: LogicalFaceButton::A,
                west: LogicalFaceButton::Y,
                north: LogicalFaceButton::X,
            },
            Self::XboxStandard | Self::PlayStation => FaceButtonMapping {
                south: LogicalFaceButton::A,
                east: LogicalFaceButton::B,
                west: LogicalFaceButton::X,
                north: LogicalFaceButton::Y,
            },
        }
    }
}

/// Caller-supplied preference overriding or refining automatic `(vendor_id, product_id)` classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PadLayoutOverride {
    /// Use the preset automatically inferred from `(vendor_id, product_id)`.
    Auto,
    /// Force a specific preset (`Nintendo`, `XboxStandard`, or `PlayStation`).
    Preset(FaceButtonPreset),
    /// Keep the detected preset's labels and X/Y targets, swapping only South/East (`PadMap` A/B swap).
    SwapSouthEast,
    /// Apply an explicit four-button cardinal mapping while retaining detected glyph labels.
    Custom(FaceButtonMapping),
}

/// Resolved face-button preset, UI glyph labels, and logical mapping after applying any caller override.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ResolvedPadLayout {
    /// Hardware preset detected strictly from `(vendor_id, product_id)`.
    pub detected_preset: FaceButtonPreset,
    /// Effective preset governing UI glyph labels (`detected_preset` unless overridden via [`PadLayoutOverride::Preset`]).
    pub effective_preset: FaceButtonPreset,
    /// Physical face-button glyph labels for prompts (`B/A/Y/X`, `A/B/X/Y`, or `Cross/Circle/Square/Triangle`).
    pub labels: FaceButtonLabels,
    /// Effective logical face-button mapping for `South`, `East`, `West`, and `North`.
    pub mapping: FaceButtonMapping,
}

/// Winning Player-1 device and its resolved face-button layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerOneSelection<'a> {
    /// Index of the winning device in the caller's `candidates` slice.
    pub index: usize,
    /// Android `InputDevice` ID of the winning Player-1 controller.
    pub device_id: i32,
    /// Priority tier under which the winning controller qualified.
    pub tier: PadTier,
    /// Snapshot metadata for the winning controller.
    pub candidate: AndroidPadCandidate<'a>,
    /// Resolved face-button preset, glyph labels, and logical mapping for the winning controller.
    pub layout: ResolvedPadLayout,
}

/// Validation failure when arbitrating a caller-supplied Android gamepad candidate list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadArbiterError {
    /// Candidate slice length exceeded [`MAX_PAD_CANDIDATES`].
    TooManyCandidates {
        /// Supplied candidate count.
        count: usize,
        /// Maximum supported candidate budget.
        max: usize,
    },
    /// Two candidates carried the same `device_id`.
    DuplicateDeviceId {
        /// Repeated Android `InputDevice` identifier.
        device_id: i32,
    },
}

impl fmt::Display for PadArbiterError {
    /// Formats a diagnostic message for invalid gamepad candidate sets.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooManyCandidates { count, max } => {
                write!(
                    f,
                    "gamepad candidate count ({count}) exceeds budget of {max}"
                )
            }
            Self::DuplicateDeviceId { device_id } => {
                write!(f, "duplicate Android InputDevice ID {device_id}")
            }
        }
    }
}

impl std::error::Error for PadArbiterError {}

/// Classifies one input device into the 5-tier `PadOrder` hierarchy without allocation.
///
/// Virtual devices (`is_virtual == true`) always fall into [`PadTier::FallbackOther`]
/// so synthetic or touch-injected devices never outrank physical controllers,
/// even if a stale descriptor matches `chosen_descriptor`.
pub fn classify_pad_tier(
    candidate: &AndroidPadCandidate<'_>,
    chosen_descriptor: Option<&str>,
) -> PadTier {
    if candidate.is_virtual {
        return PadTier::FallbackOther;
    }
    if let Some(chosen) = chosen_descriptor {
        if !chosen.is_empty() && candidate.descriptor == chosen {
            return PadTier::Chosen;
        }
    }
    if candidate.is_external {
        return if candidate.has_full_controls {
            PadTier::ExternalController
        } else {
            PadTier::ExternalGamepad
        };
    }
    if candidate.has_full_controls && candidate.vendor_id != 0 {
        PadTier::BuiltInController
    } else {
        PadTier::FallbackOther
    }
}

/// Returns `true` if any finite axis sample within [`MAX_PAD_AXES`] exceeds [`PAD_WAKE_THRESHOLD`] (`0.5`).
///
/// Matches `PadOrder.wakes`: resting stick drift (`<= 0.5`) and `NaN` values do not wake a fallback device.
pub fn axis_wakes_pad(axis_values: &[f32]) -> bool {
    axis_values
        .iter()
        .take(MAX_PAD_AXES)
        .any(|&value| value.is_finite() && value.abs() > PAD_WAKE_THRESHOLD)
}

/// Classifies a `(vendor_id, product_id)` pair into Nintendo, PlayStation, or Xbox/standard face-button presets.
pub const fn classify_face_button_preset(vendor_id: u16, product_id: u16) -> FaceButtonPreset {
    match vendor_id {
        USB_VENDOR_NINTENDO => FaceButtonPreset::Nintendo,
        USB_VENDOR_SONY => FaceButtonPreset::PlayStation,
        USB_VENDOR_MICROSOFT => FaceButtonPreset::XboxStandard,
        // Licensed third-party Switch controllers (HORI Horipad/Pokken/Taiko, PowerA Core, PDP Fight Pad).
        USB_VENDOR_HORI
            if matches!(
                product_id,
                0x0092 | 0x00C1 | 0x00F0 | 0x00F6 | 0x0138 | 0x0184
            ) =>
        {
            FaceButtonPreset::Nintendo
        }
        // Licensed HORI PlayStation pads (Fighting Commander OCTA / Onyx / mini PS4).
        USB_VENDOR_HORI if matches!(product_id, 0x00EE | 0x0150) => FaceButtonPreset::PlayStation,
        USB_VENDOR_POWERA if matches!(product_id, 0xA711 | 0xA713) => FaceButtonPreset::Nintendo,
        USB_VENDOR_PDP if matches!(product_id, 0x0185 | 0x0187) => FaceButtonPreset::Nintendo,
        _ => FaceButtonPreset::XboxStandard,
    }
}

/// Resolves the effective face-button preset, labels, and logical mapping for `(vendor_id, product_id)`.
pub const fn resolve_face_button_layout(
    vendor_id: u16,
    product_id: u16,
    override_choice: PadLayoutOverride,
) -> ResolvedPadLayout {
    let detected_preset = classify_face_button_preset(vendor_id, product_id);
    match override_choice {
        PadLayoutOverride::Auto => ResolvedPadLayout {
            detected_preset,
            effective_preset: detected_preset,
            labels: detected_preset.labels(),
            mapping: detected_preset.default_mapping(),
        },
        PadLayoutOverride::Preset(forced) => ResolvedPadLayout {
            detected_preset,
            effective_preset: forced,
            labels: forced.labels(),
            mapping: forced.default_mapping(),
        },
        PadLayoutOverride::SwapSouthEast => ResolvedPadLayout {
            detected_preset,
            effective_preset: detected_preset,
            labels: detected_preset.labels(),
            mapping: detected_preset.default_mapping().with_swapped_south_east(),
        },
        PadLayoutOverride::Custom(custom_mapping) => ResolvedPadLayout {
            detected_preset,
            effective_preset: detected_preset,
            labels: detected_preset.labels(),
            mapping: custom_mapping,
        },
    }
}

/// Deterministically selects the Player-1 controller across up to [`MAX_PAD_CANDIDATES`] connected devices.
///
/// External and explicitly chosen non-virtual controllers qualify immediately on
/// connection; built-in handheld controllers and fallback/virtual devices qualify
/// only when `has_active_input` is `true` (preventing idle phone input nodes
/// like `uinput-xiaomi` from stealing Player 1). Ties within the same tier break
/// deterministically in favor of active input first, then lowest `device_id`.
pub fn select_player_one<'a>(
    candidates: &[AndroidPadCandidate<'a>],
    chosen_descriptor: Option<&str>,
    layout_override: PadLayoutOverride,
) -> Result<Option<PlayerOneSelection<'a>>, PadArbiterError> {
    if candidates.len() > MAX_PAD_CANDIDATES {
        return Err(PadArbiterError::TooManyCandidates {
            count: candidates.len(),
            max: MAX_PAD_CANDIDATES,
        });
    }

    // Stack-only O(n^2) duplicate check bounded by MAX_PAD_CANDIDATES (64 -> <= 2016 comparisons).
    for (idx, candidate) in candidates.iter().enumerate() {
        for earlier in &candidates[..idx] {
            if earlier.device_id == candidate.device_id {
                return Err(PadArbiterError::DuplicateDeviceId {
                    device_id: candidate.device_id,
                });
            }
        }
    }

    let mut winner: Option<(usize, PadTier, AndroidPadCandidate<'a>)> = None;
    for (idx, &candidate) in candidates.iter().enumerate() {
        let tier = classify_pad_tier(&candidate, chosen_descriptor);
        if !tier.joins_at_connect() && !candidate.has_active_input {
            continue;
        }
        let beats_current = match winner {
            None => true,
            Some((_, best_tier, best_candidate)) => {
                if tier != best_tier {
                    tier < best_tier
                } else if candidate.has_active_input != best_candidate.has_active_input {
                    candidate.has_active_input
                } else {
                    candidate.device_id < best_candidate.device_id
                }
            }
        };
        if beats_current {
            winner = Some((idx, tier, candidate));
        }
    }

    Ok(winner.map(|(index, tier, candidate)| PlayerOneSelection {
        index,
        device_id: candidate.device_id,
        tier,
        candidate,
        layout: resolve_face_button_layout(
            candidate.vendor_id,
            candidate.product_id,
            layout_override,
        ),
    }))
}
