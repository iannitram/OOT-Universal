// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Android `WindowInfoTracker` foldable posture decoder and hinge-safe game viewport calculator
//! (`U12`, `M18`, `#425`).
//!
//! Adapted from `iannitram/universal-libs` `crates/android/src/fold.rs` (`v0.4.0` @
//! `b9766eba18fad132cf24f34225b66f62abd141dc`, commit
//! `92a97e4bfe1665f303c503754be9b3a87b7456c2`, `MIT`),
//! `Copyright (c) 2026 iannitram` and `universal-libs` contributors. See
//! `crates/platform-support/licenses/universal-libs-MIT.txt`.

/// Lowest Android API level exposing `WindowManager.getMaximumWindowMetrics()` (`30`).
pub const MAX_WINDOW_METRICS_MIN_API: u32 = 30;

/// Foldable hinge state encoded as a single integer across the JNI display bridge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum FoldState {
    /// `0`: no folding feature in the current window (slab device, cover screen, or unknown).
    #[default]
    None,
    /// `1`: `FoldingFeature.State.FLAT` (opened flat).
    Flat,
    /// `2`: `FoldingFeature.State.HALF_OPENED` (tabletop or book posture).
    HalfOpened,
}

impl FoldState {
    /// Decodes the JNI bridge integer (`0` -> `None`, `1` -> `Flat`, `2` -> `HalfOpened`, other -> `None`).
    #[must_use]
    pub const fn from_raw(raw: i32) -> Self {
        match raw {
            1 => Self::Flat,
            2 => Self::HalfOpened,
            _ => Self::None,
        }
    }

    /// Returns the JNI bridge integer for this [`FoldState`].
    #[must_use]
    pub const fn raw(self) -> i32 {
        match self {
            Self::None => 0,
            Self::Flat => 1,
            Self::HalfOpened => 2,
        }
    }
}

/// Axis-aligned rectangle in window pixels (`w == 0` or `h == 0` for a zero-gap crease).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Bounds {
    /// Left offset in window pixels.
    pub x: i32,
    /// Top offset in window pixels.
    pub y: i32,
    /// Width in window pixels.
    pub w: u32,
    /// Height in window pixels.
    pub h: u32,
}

/// Snapshot of the primary `FoldingFeature` crossing an Android window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub struct Fold {
    /// Decoded fold posture state.
    pub state: FoldState,
    /// `true` when the hinge runs top-to-bottom (book fold splitting left and right).
    pub vertical: bool,
    /// `true` when `FoldingFeature.isSeparating` requests keeping UI elements apart across the hinge.
    pub separating: bool,
    /// Hinge rectangle in window pixels.
    pub bounds: Bounds,
}

fn clamp_span(start: i32, extent: u32, limit: u32) -> (u32, u32) {
    let lim = i64::from(limit);
    let s = i64::from(start).clamp(0, lim);
    let e = (i64::from(start) + i64::from(extent)).clamp(s, lim);
    (s as u32, e as u32)
}

impl Fold {
    /// Constructs a [`Fold`] from raw JNI bridge parameters.
    ///
    /// When `state` decodes to [`FoldState::None`], all remaining fields are zeroed; negative
    /// `w`/`h` values clamp to `0`.
    #[must_use]
    pub fn from_bridge(
        state: i32,
        vertical: bool,
        separating: bool,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
    ) -> Self {
        let state = FoldState::from_raw(state);
        if state == FoldState::None {
            return Self::default();
        }
        Self {
            state,
            vertical,
            separating,
            bounds: Bounds {
                x,
                y,
                w: w.max(0) as u32,
                h: h.max(0) as u32,
            },
        }
    }

    /// Returns `true` when a folding feature is present in the window.
    #[must_use]
    pub const fn is_present(&self) -> bool {
        !matches!(self.state, FoldState::None)
    }

    /// Returns `true` when half-opened with a horizontal crease (tabletop posture).
    #[must_use]
    pub const fn is_tabletop(&self) -> bool {
        matches!(self.state, FoldState::HalfOpened) && !self.vertical
    }

    /// Returns `true` when half-opened with a vertical crease (book posture).
    #[must_use]
    pub const fn is_book(&self) -> bool {
        matches!(self.state, FoldState::HalfOpened) && self.vertical
    }

    /// Computes an unobstructed game presentation viewport inside `window_width x window_height`
    /// avoiding physical hinge occlusion when separating or half-opened.
    #[must_use]
    pub fn safe_game_viewport(&self, window_width: u32, window_height: u32) -> Bounds {
        let full = Bounds {
            x: 0,
            y: 0,
            w: window_width,
            h: window_height,
        };
        if window_width == 0
            || window_height == 0
            || !self.is_present()
            || (!self.separating && !self.is_tabletop() && !self.is_book())
        {
            return full;
        }

        if !self.vertical {
            let (hinge_top, hinge_bottom) = clamp_span(self.bounds.y, self.bounds.h, window_height);
            let top_h = hinge_top;
            let bottom_h = window_height.saturating_sub(hinge_bottom);
            if self.is_tabletop() && top_h > 0 {
                return Bounds {
                    x: 0,
                    y: 0,
                    w: window_width,
                    h: top_h,
                };
            }
            if top_h == 0 && bottom_h == 0 {
                return full;
            }
            if top_h >= bottom_h {
                Bounds {
                    x: 0,
                    y: 0,
                    w: window_width,
                    h: top_h,
                }
            } else {
                Bounds {
                    x: 0,
                    y: i32::try_from(hinge_bottom).unwrap_or(i32::MAX),
                    w: window_width,
                    h: bottom_h,
                }
            }
        } else {
            let (hinge_left, hinge_right) = clamp_span(self.bounds.x, self.bounds.w, window_width);
            let left_w = hinge_left;
            let right_w = window_width.saturating_sub(hinge_right);
            if left_w == 0 && right_w == 0 {
                return full;
            }
            if left_w >= right_w {
                Bounds {
                    x: 0,
                    y: 0,
                    w: left_w,
                    h: window_height,
                }
            } else {
                Bounds {
                    x: i32::try_from(hinge_right).unwrap_or(i32::MAX),
                    y: 0,
                    w: right_w,
                    h: window_height,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_state_and_bridge_round_trip() {
        for s in [FoldState::None, FoldState::Flat, FoldState::HalfOpened] {
            assert_eq!(FoldState::from_raw(s.raw()), s);
        }
        assert_eq!(FoldState::from_raw(99), FoldState::None);
        assert_eq!(
            Fold::from_bridge(0, true, true, 10, 20, 30, 40),
            Fold::default()
        );
        let neg = Fold::from_bridge(1, false, false, 0, 0, -5, -9);
        assert_eq!((neg.bounds.w, neg.bounds.h), (0, 0));
        assert_eq!(MAX_WINDOW_METRICS_MIN_API, 30);
    }

    #[test]
    fn safe_game_viewport_handles_flat_tabletop_book_and_degenerate_hinges() {
        let flat_non_sep = Fold::from_bridge(1, true, false, 1104, 0, 0, 1840);
        assert_eq!(
            flat_non_sep.safe_game_viewport(2208, 1840),
            Bounds {
                x: 0,
                y: 0,
                w: 2208,
                h: 1840
            }
        );

        let tabletop = Fold::from_bridge(2, false, true, 0, 920, 2208, 24);
        assert!(tabletop.is_tabletop());
        assert_eq!(
            tabletop.safe_game_viewport(2208, 1840),
            Bounds {
                x: 0,
                y: 0,
                w: 2208,
                h: 920
            }
        );

        let book = Fold::from_bridge(2, true, true, 1000, 0, 40, 1840);
        assert!(book.is_book());
        assert_eq!(
            book.safe_game_viewport(2208, 1840),
            Bounds {
                x: 1040,
                y: 0,
                w: 1168,
                h: 1840
            }
        );

        // Carbon regression test: i32::MIN negative hinge coordinate cannot overflow i64 clamp.
        let extreme_neg = Fold::from_bridge(2, true, true, i32::MIN, i32::MIN, 100, 100);
        assert_eq!(
            extreme_neg.safe_game_viewport(2208, 1840),
            Bounds {
                x: 0,
                y: 0,
                w: 2208,
                h: 1840
            }
        );
    }
}
