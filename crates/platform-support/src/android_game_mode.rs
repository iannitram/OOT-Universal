// SPDX-License-Identifier: MIT
//! Android `GameManager` mode constants and action hints.
//!
//! Adapted from `iannitram/universal-libs` `v0.4.0`
//! (`b9766eba18fad132cf24f34225b66f62abd141dc`),
//! `crates/android/src/game_mode.rs`
//! (commit `0315d5f5a9451b46867888ef4bdf0faef153e678`, lineage
//! `iannitram/ACNH-Universal` @ `b7cc8f74405e32454a227ebd36d80239091b688a`,
//! MIT).
//!
//! Copyright (c) 2026 iannitram and universal-libs contributors

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use crate::android_adpf::GameModeHint;

/// Android `GameManager.GAME_MODE_UNSUPPORTED`.
pub const GAME_MODE_UNSUPPORTED: i32 = 0;

/// Android `GameManager.GAME_MODE_STANDARD`.
pub const GAME_MODE_STANDARD: i32 = 1;

/// Android `GameManager.GAME_MODE_PERFORMANCE`.
pub const GAME_MODE_PERFORMANCE: i32 = 2;

/// Android `GameManager.GAME_MODE_BATTERY`.
pub const GAME_MODE_BATTERY: i32 = 3;

/// Android `GameManager.GAME_MODE_CUSTOM`.
pub const GAME_MODE_CUSTOM: i32 = 4;

/// Parsed Android `GameManager` mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GameMode {
    /// Device or manifest does not support Game Mode (`0` or unknown).
    Unsupported,
    /// Default balanced mode (`1`).
    Standard,
    /// User/system requested peak performance (`2`).
    Performance,
    /// User/system requested lower power draw (`3`).
    Battery,
    /// User-defined custom profile (`4`).
    Custom,
}

/// Actionable hint extracted from a [`GameMode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GameModeActionHint {
    /// Favor higher clocks, frame rate, or worker concurrency.
    Performance,
    /// Reduce power draw, frame rate, or worker concurrency.
    Battery,
}

impl GameMode {
    /// Converts a raw Android `GameManager.getGameMode()` integer into a [`GameMode`].
    pub const fn from_raw(mode: i32) -> Self {
        match mode {
            GAME_MODE_STANDARD => Self::Standard,
            GAME_MODE_PERFORMANCE => Self::Performance,
            GAME_MODE_BATTERY => Self::Battery,
            GAME_MODE_CUSTOM => Self::Custom,
            _ => Self::Unsupported,
        }
    }

    /// Returns the lowercase canonical name used by `cmd game list-modes`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Unsupported => "unsupported",
            Self::Standard => "standard",
            Self::Performance => "performance",
            Self::Battery => "battery",
            Self::Custom => "custom",
        }
    }

    /// Returns an actionable hint for modes that explicitly ask to bias
    /// toward performance or battery life.
    pub const fn hint(self) -> Option<GameModeActionHint> {
        match self {
            Self::Performance => Some(GameModeActionHint::Performance),
            Self::Battery => Some(GameModeActionHint::Battery),
            Self::Unsupported | Self::Standard | Self::Custom => None,
        }
    }

    /// Converts this [`GameMode`] into [`crate::android_adpf::GameModeHint`].
    pub const fn to_adpf_hint(self) -> GameModeHint {
        match self {
            Self::Unsupported => GameModeHint::Unsupported,
            Self::Standard => GameModeHint::Standard,
            Self::Performance => GameModeHint::Performance,
            Self::Battery => GameModeHint::Battery,
            Self::Custom => GameModeHint::Custom,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_raw_values_names_and_adpf_hints() {
        let cases = [
            (
                GAME_MODE_UNSUPPORTED,
                GameMode::Unsupported,
                "unsupported",
                None,
                GameModeHint::Unsupported,
            ),
            (
                GAME_MODE_STANDARD,
                GameMode::Standard,
                "standard",
                None,
                GameModeHint::Standard,
            ),
            (
                GAME_MODE_PERFORMANCE,
                GameMode::Performance,
                "performance",
                Some(GameModeActionHint::Performance),
                GameModeHint::Performance,
            ),
            (
                GAME_MODE_BATTERY,
                GameMode::Battery,
                "battery",
                Some(GameModeActionHint::Battery),
                GameModeHint::Battery,
            ),
            (
                GAME_MODE_CUSTOM,
                GameMode::Custom,
                "custom",
                None,
                GameModeHint::Custom,
            ),
            (
                99,
                GameMode::Unsupported,
                "unsupported",
                None,
                GameModeHint::Unsupported,
            ),
        ];

        for (raw, mode, name, hint, adpf_hint) in cases {
            let parsed = GameMode::from_raw(raw);
            assert_eq!(parsed, mode);
            assert_eq!(parsed.name(), name);
            assert_eq!(parsed.hint(), hint);
            assert_eq!(parsed.to_adpf_hint(), adpf_hint);
        }
    }
}
