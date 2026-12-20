// SPDX-License-Identifier: MIT
// Adapted from iannitram/universal-libs crates/universal-core/src/aspect.rs
// @ b9766eba18fad132cf24f34225b66f62abd141dc (commit a5518d3b77cf23ca569bd71ac42accfa51d7b283)
// Ported from iannitram/ACNH-Universal @ b7cc8f74405e32454a227ebd36d80239091b688a:
//   runtime/src/nvn/nvn_aspect.h, runtime/src/nvn/nvn_aspect.cpp,
//   runtime/src/touch_safe.h, and window_size in runtime/src/platform_android_wrapper.cpp.
// Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
// Copyright (c) 2026 ACNHRecomp contributors
// Copyright (c) 2026 iannitram and universal-libs contributors
//! Aspect factor, Hor+/Vert+ perspective, orthographic bounds, safe-area regions, letterboxing,
//! render sizing, and viewport-span scaling.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// The 16:9 base aspect most ports draw for.
pub const BASE_ASPECT_16_9: f64 = 16.0 / 9.0;
/// The smallest aspect factor: an upright 5:6 foldable screen gives about 0.469.
pub const MIN_ASPECT_FACTOR: f64 = 0.45;
/// The largest aspect factor: 32:9 against 16:9 is 2.0; anything past 3.0 is clamped.
pub const MAX_ASPECT_FACTOR: f64 = 3.0;

/// The aspect a port's picture and UI were drawn for. The default is 16:9.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BaseAspect(pub f64);

impl Default for BaseAspect {
    fn default() -> Self {
        Self::WIDE_16_9
    }
}

impl BaseAspect {
    /// 16:9.
    pub const WIDE_16_9: BaseAspect = BaseAspect(BASE_ASPECT_16_9);

    /// The base ratio, or 16:9 when it is not a finite number above 0.
    #[must_use]
    pub fn ratio(self) -> f64 {
        if self.0 > 0.0 && self.0.is_finite() {
            self.0
        } else {
            BASE_ASPECT_16_9
        }
    }

    /// The aspect factor `k = aspect / base`, clamped to `0.45..=3.0`, snapped to `1.0` within 2%
    /// and quantised to `1/256` (so a window a pixel off does not change every number). An aspect
    /// that is not a finite number above 0 gives `1.0`.
    #[must_use]
    pub fn factor(self, aspect: f64) -> f32 {
        if !(aspect.is_finite() && aspect > 0.0) {
            return 1.0;
        }
        let mut k = (aspect / self.ratio()).clamp(MIN_ASPECT_FACTOR, MAX_ASPECT_FACTOR);
        if (k - 1.0).abs() < 0.02 {
            k = 1.0;
        }
        ((k * 256.0).round() / 256.0) as f32
    }

    /// The aspect factor for an aspect setting and the window's size in pixels.
    #[must_use]
    pub fn parse_setting(self, setting: &str, win_w: u32, win_h: u32) -> f32 {
        let s = setting.trim();
        let aspect = match s {
            "auto" | "window" | "1" if win_w > 0 && win_h > 0 => {
                f64::from(win_w) / f64::from(win_h)
            }
            "auto" | "window" | "1" => self.ratio(),
            _ => parse_ratio(s).unwrap_or_else(|| self.ratio()),
        };
        self.factor(aspect)
    }

    /// The perspective for a camera drawn at `base_fov_y` (vertical field of view, radians) on the
    /// base aspect, at aspect factor `k`.
    #[must_use]
    pub fn perspective(self, base_fov_y: f32, k: f32, vert_plus: bool) -> Perspective {
        let k = safe_k(k);
        let fov_y = if k < 1.0 && vert_plus {
            2.0 * ((base_fov_y * 0.5).tan() / k).atan()
        } else {
            base_fov_y
        };
        Perspective {
            aspect: (self.ratio() * f64::from(k)) as f32,
            fov_y,
        }
    }
}

fn parse_ratio(s: &str) -> Option<f64> {
    let (n, d) = s.split_once(':').or_else(|| s.split_once('x'))?;
    let n: f64 = n.trim().parse().ok()?;
    let d: f64 = d.trim().parse().ok()?;
    (n > 0.0 && d > 0.0 && n.is_finite() && d.is_finite()).then(|| n / d)
}

fn safe_k(k: f32) -> f32 {
    if k > 0.0 && k.is_finite() {
        k
    } else {
        1.0
    }
}

/// [`BaseAspect::factor`] against 16:9.
#[must_use]
pub fn aspect_factor(aspect: f64) -> f32 {
    BaseAspect::WIDE_16_9.factor(aspect)
}

/// [`BaseAspect::parse_setting`] against 16:9.
#[must_use]
pub fn parse_aspect_setting(setting: &str, win_w: u32, win_h: u32) -> f32 {
    BaseAspect::WIDE_16_9.parse_setting(setting, win_w, win_h)
}

/// [`BaseAspect::perspective`] against 16:9.
#[must_use]
pub fn perspective(base_fov_y: f32, k: f32, vert_plus: bool) -> Perspective {
    BaseAspect::WIDE_16_9.perspective(base_fov_y, k, vert_plus)
}

/// Render-target scale and UI squeeze for one resolution scale and aspect factor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TargetScale {
    /// Horizontal render-target scale: `s * max(1, k)`.
    pub sx: f32,
    /// Vertical render-target scale: `s * max(1, 1/k)`.
    pub sy: f32,
    /// Horizontal UI squeeze, at most 1 (`1/k` on a wide window, else 1).
    pub ax: f32,
    /// Vertical UI squeeze, at most 1 (`k` on a tall window, else 1).
    pub ay: f32,
}

/// The render targets grow on the long side and the UI is squeezed back so it keeps its shape.
#[must_use]
pub fn target_scale(s: f32, k: f32) -> TargetScale {
    let s = if s > 0.0 && s.is_finite() { s } else { 1.0 };
    let k = safe_k(k);
    let sx = s * k.max(1.0);
    let sy = s * (1.0 / k).max(1.0);
    TargetScale {
        sx,
        sy,
        ax: if sy < sx { sy / sx } else { 1.0 },
        ay: if sx < sy { sx / sy } else { 1.0 },
    }
}

/// Scale a viewport/scissor span (`x`, `w`) by `f` into a target `extent` long.
#[must_use]
pub fn scale_viewport_span(x: i32, w: i32, extent: u32, f: f32) -> (i32, i32) {
    let f = f64::from(f);
    let extent = i64::from(extent);
    let x0 = (f64::from(x) * f).round() as i64;
    let mut ww = (f64::from(w.max(0)) * f).round() as i64;
    if (extent - ww).abs() <= 2 && x == 0 {
        ww = extent;
    }
    if x0 + ww > extent {
        ww = (extent - x0).max(0);
    }
    (to_i32(x0), to_i32(ww))
}

fn to_i32(v: i64) -> i32 {
    v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// A perspective projection's aspect and vertical field of view (radians).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Perspective {
    /// Projection aspect ratio.
    pub aspect: f32,
    /// Vertical field of view in radians.
    pub fov_y: f32,
}

/// An orthographic 2D projection's edges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OrthoBounds {
    /// Top edge.
    pub top: f32,
    /// Bottom edge.
    pub bottom: f32,
    /// Left edge.
    pub left: f32,
    /// Right edge.
    pub right: f32,
}

impl OrthoBounds {
    /// Bounds `w` wide and `h` tall centred on 0.
    #[must_use]
    pub fn centered(w: f32, h: f32) -> Self {
        Self {
            top: h * 0.5,
            bottom: -h * 0.5,
            left: -w * 0.5,
            right: w * 0.5,
        }
    }
}

/// `base` widened about its centre on a wide window or heightened on a tall one.
#[must_use]
pub fn ortho_bounds(base: OrthoBounds, k: f32) -> OrthoBounds {
    let k = safe_k(k);
    let kx = k.max(1.0);
    let ky = (1.0 / k).max(1.0);
    let cy = (base.top + base.bottom) * 0.5;
    let cx = (base.left + base.right) * 0.5;
    OrthoBounds {
        top: cy + (base.top - cy) * ky,
        bottom: cy + (base.bottom - cy) * ky,
        left: cx + (base.left - cx) * kx,
        right: cx + (base.right - cx) * kx,
    }
}

/// How far a UI canvas grows at its edges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SafeEdges {
    /// Horizontal scale factor of the UI root (`>= 1.0`).
    pub root_scale_x: f32,
    /// Vertical scale factor of the UI root (`>= 1.0`).
    pub root_scale_y: f32,
    /// Extra margin added on the left edge.
    pub left: f32,
    /// Extra margin added on the right edge.
    pub right: f32,
    /// Extra margin added on the top edge.
    pub top: f32,
    /// Extra margin added on the bottom edge.
    pub bottom: f32,
}

/// The growth of a base UI canvas at aspect factor `k`.
#[must_use]
pub fn safe_edges(base_w: f32, base_h: f32, k: f32, tall_edges: bool) -> SafeEdges {
    let k = safe_k(k);
    let root_scale_x = k.max(1.0);
    let root_scale_y = if tall_edges { (1.0 / k).max(1.0) } else { 1.0 };
    let side = (base_w * (root_scale_x - 1.0) * 0.5).max(0.0);
    let edge = (base_h * (root_scale_y - 1.0) * 0.5).max(0.0);
    SafeEdges {
        root_scale_x,
        root_scale_y,
        left: side,
        right: side,
        top: edge,
        bottom: edge,
    }
}

/// Where a picture lands inside a destination target, kept in shape.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Letterbox {
    /// Normalized left coordinate (`0..=1`).
    pub x: f32,
    /// Normalized top coordinate (`0..=1`).
    pub y: f32,
    /// Normalized width (`0..=1`).
    pub w: f32,
    /// Normalized height (`0..=1`).
    pub h: f32,
    /// Pixel left coordinate.
    pub px_x: i32,
    /// Pixel top coordinate.
    pub px_y: i32,
    /// Pixel width.
    pub px_w: i32,
    /// Pixel height.
    pub px_h: i32,
}

/// Fit a `src_w` x `src_h` picture into `dst_w` x `dst_h` keeping its shape.
#[must_use]
pub fn letterbox(src_w: f32, src_h: f32, dst_w: f32, dst_h: f32) -> Letterbox {
    let finite_dst_w = if dst_w.is_finite() && dst_w > 0.0 {
        dst_w.clamp(0.0, i32::MAX as f32) as i32
    } else {
        0
    };
    let finite_dst_h = if dst_h.is_finite() && dst_h > 0.0 {
        dst_h.clamp(0.0, i32::MAX as f32) as i32
    } else {
        0
    };
    if !(src_w.is_finite()
        && src_h.is_finite()
        && dst_w.is_finite()
        && dst_h.is_finite()
        && src_w > 0.0
        && src_h > 0.0
        && dst_w > 0.0
        && dst_h > 0.0)
    {
        return Letterbox {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
            px_x: 0,
            px_y: 0,
            px_w: finite_dst_w,
            px_h: finite_dst_h,
        };
    }
    let fit = (dst_w / src_w).min(dst_h / src_h);
    let bw = src_w * fit / dst_w;
    let bh = src_h * fit / dst_h;
    let px_w = finite_dst_w
        .min((f64::from(src_w) * f64::from(fit) + 0.5).clamp(0.0, f64::from(i32::MAX)) as i32);
    let px_h = finite_dst_h
        .min((f64::from(src_h) * f64::from(fit) + 0.5).clamp(0.0, f64::from(i32::MAX)) as i32);
    Letterbox {
        x: (1.0 - bw) * 0.5,
        y: (1.0 - bh) * 0.5,
        w: bw,
        h: bh,
        px_x: (finite_dst_w - px_w) / 2,
        px_y: (finite_dst_h - px_h) / 2,
        px_w,
        px_h,
    }
}

/// The render size for a screen of `screen_w` x `screen_h` pixels.
#[must_use]
pub fn render_size(screen_w: u32, screen_h: u32, scale: f32, max_short_side: u32) -> (u32, u32) {
    let mut scale = if scale.is_finite() {
        f64::from(scale.clamp(0.25, 1.0))
    } else {
        1.0
    };
    let short = screen_w.min(screen_h);
    if short > 0 && max_short_side > 0 {
        scale = scale.min(f64::from(max_short_side) / f64::from(short));
    }
    let side = |v: u32| ((f64::from(v) * scale + 0.5).clamp(0.0, f64::from(u32::MAX)) as u32) & !1;
    (side(screen_w), side(screen_h))
}

/// A window's unsafe edges (a notch, rounded corners, a home indicator), in the window's units.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Insets {
    /// Left unsafe edge inset.
    pub left: f32,
    /// Top unsafe edge inset.
    pub top: f32,
    /// Right unsafe edge inset.
    pub right: f32,
    /// Bottom unsafe edge inset.
    pub bottom: f32,
}

/// The safe area as a rectangle of the window, in the window's units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Region {
    /// Left coordinate of the safe area.
    pub x: f32,
    /// Top coordinate of the safe area.
    pub y: f32,
    /// Width of the safe area.
    pub w: f32,
    /// Height of the safe area.
    pub h: f32,
}

impl Default for Region {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            w: 1.0,
            h: 1.0,
        }
    }
}

impl Region {
    /// Width over height; 16:9 for a region with no height.
    #[must_use]
    pub fn aspect(&self) -> f32 {
        if self.h > 0.0 {
            self.w / self.h
        } else {
            16.0 / 9.0
        }
    }
}

/// The window (`win_w` x `win_h`) less its insets.
#[must_use]
pub fn safe_region(win_w: f32, win_h: f32, insets: Insets) -> Region {
    let left = insets.left.max(0.0);
    let top = insets.top.max(0.0);
    let right = insets.right.max(0.0);
    let bottom = insets.bottom.max(0.0);
    let r = Region {
        x: left,
        y: top,
        w: win_w - left - right,
        h: win_h - top - bottom,
    };
    if !(win_w > 0.0 && win_h > 0.0) || r.w < win_w * 0.25 || r.h < win_h * 0.25 {
        return Region {
            x: 0.0,
            y: 0.0,
            w: if win_w > 0.0 { win_w } else { 1.0 },
            h: if win_h > 0.0 { win_h } else { 1.0 },
        };
    }
    r
}

/// A point of the window (`fx`, `fy`: 0..1 across it) to the layout's coordinates.
#[must_use]
pub fn window_to_layout(r: Region, win_w: f32, win_h: f32, fx: f32, fy: f32) -> (f32, f32) {
    let lx = if r.w > 0.0 {
        (fx * win_w - r.x) / r.w
    } else {
        fx
    };
    let ly = if r.h > 0.0 {
        (fy * win_h - r.y) / r.h
    } else {
        fy
    };
    (lx, ly)
}

/// A circle of the layout (`lx`, `ly`: 0..1 across the safe area; `lr`: a fraction of its height)
/// to the whole window (`x`, `y`, `radius`).
#[must_use]
pub fn layout_to_window(
    r: Region,
    win_w: f32,
    win_h: f32,
    lx: f32,
    ly: f32,
    lr: f32,
) -> (f32, f32, f32) {
    let wx = if win_w > 0.0 {
        (r.x + lx * r.w) / win_w
    } else {
        lx
    };
    let wy = if win_h > 0.0 {
        (r.y + ly * r.h) / win_h
    } else {
        ly
    };
    let wr = if win_h > 0.0 { lr * r.h / win_h } else { lr };
    (wx, wy, wr)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn common_and_foldable_aspect_factors_match_spec() {
        // Exact 16:9 and within-2% snap.
        assert_eq!(aspect_factor(16.0 / 9.0), 1.0);
        assert_eq!(aspect_factor(1.79), 1.0);
        // 16:10 (Steam Deck 1280x800).
        let k_16_10 = aspect_factor(16.0 / 10.0);
        assert!(k_16_10 > 0.89 && k_16_10 < 0.91);
        // 3:2.
        let k_3_2 = aspect_factor(3.0 / 2.0);
        assert!(k_3_2 > 0.83 && k_3_2 < 0.85);
        // Foldable inner 6:5 and upright 5:6.
        let k_6_5 = aspect_factor(6.0 / 5.0);
        assert!(k_6_5 > 0.66 && k_6_5 < 0.69);
        let k_5_6 = aspect_factor(5.0 / 6.0);
        assert!((k_5_6 - 0.46875).abs() < 0.01);
        // Cover screen 2092x1080.
        let k_cover = aspect_factor(2092.0 / 1080.0);
        assert!(k_cover > 1.08 && k_cover < 1.10);
        // 21:9 and 32:9.
        let k_21_9 = aspect_factor(21.0 / 9.0);
        assert!(k_21_9 > 1.30 && k_21_9 < 1.32);
        assert_eq!(aspect_factor(32.0 / 9.0), 2.0);
        // Clamping and invalid inputs.
        assert_eq!(aspect_factor(0.1), 0.44921875); // 0.45 rounded to 1/256 (115/256)
        assert_eq!(aspect_factor(100.0), MAX_ASPECT_FACTOR as f32);
        assert_eq!(aspect_factor(f64::NAN), 1.0);
        assert_eq!(aspect_factor(0.0), 1.0);
        assert_eq!(aspect_factor(-1.0), 1.0);
    }

    #[test]
    fn parse_setting_and_hor_vert_plus_perspective() {
        assert_eq!(parse_aspect_setting("auto", 1920, 1080), 1.0);
        assert_eq!(parse_aspect_setting("32:9", 1920, 1080), 2.0);
        assert_eq!(
            parse_aspect_setting("2092x1080", 0, 0),
            aspect_factor(2092.0 / 1080.0)
        );
        assert_eq!(parse_aspect_setting("invalid", 0, 0), 1.0);

        let base_fov = 60.0f32.to_radians();
        let wide = perspective(base_fov, 1.5, true);
        assert_eq!(wide.fov_y, base_fov);
        assert!((wide.aspect - (16.0 / 9.0 * 1.5) as f32).abs() < 1e-4);

        let tall_vert_plus = perspective(base_fov, 0.5, true);
        assert!(tall_vert_plus.fov_y > base_fov);
        let tall_no_vert_plus = perspective(base_fov, 0.5, false);
        assert_eq!(tall_no_vert_plus.fov_y, base_fov);
    }

    #[test]
    fn ortho_safe_edges_target_scale_and_viewport_span() {
        let base = OrthoBounds::centered(1280.0, 720.0);
        let wide = ortho_bounds(base, 1.5);
        assert_eq!(wide.right, 960.0);
        assert_eq!(wide.top, 360.0);
        let tall = ortho_bounds(base, 0.5);
        assert_eq!(tall.right, 640.0);
        assert_eq!(tall.top, 720.0);

        let edges = safe_edges(1280.0, 720.0, 1.5, true);
        assert_eq!(edges.root_scale_x, 1.5);
        assert_eq!(edges.root_scale_y, 1.0);
        assert_eq!(edges.left, 320.0);
        assert_eq!(edges.top, 0.0);

        let tall_edges = safe_edges(1280.0, 720.0, 0.5, true);
        assert_eq!(tall_edges.top, 360.0);

        let ts = target_scale(1.0, 2.0);
        assert_eq!((ts.sx, ts.sy, ts.ax, ts.ay), (2.0, 1.0, 0.5, 1.0));

        assert_eq!(scale_viewport_span(0, 1279, 1280, 1.0), (0, 1280));
        assert_eq!(scale_viewport_span(100, 1000, 800, 1.0), (100, 700));
    }

    #[test]
    fn letterbox_render_size_and_safe_region_round_trip() {
        let lb = letterbox(16.0, 9.0, 1280.0, 1024.0);
        assert_eq!((lb.px_x, lb.px_y, lb.px_w, lb.px_h), (0, 152, 1280, 720));
        let lb_zero = letterbox(0.0, 0.0, 640.0, 480.0);
        assert_eq!((lb_zero.px_w, lb_zero.px_h), (640, 480));

        assert_eq!(render_size(2560, 1440, 1.0, 720), (1280, 720));
        assert_eq!(render_size(1920, 1080, 0.5, 0), (960, 540));

        let region = safe_region(
            1000.0,
            500.0,
            Insets {
                left: 50.0,
                top: 20.0,
                right: 50.0,
                bottom: 30.0,
            },
        );
        assert_eq!(
            (region.x, region.y, region.w, region.h),
            (50.0, 20.0, 900.0, 450.0)
        );
        assert_eq!(region.aspect(), 2.0);

        let (lx, ly) = window_to_layout(region, 1000.0, 500.0, 0.5, 0.5);
        assert!((lx - 0.5).abs() < 1e-5);
        assert!((ly - 230.0 / 450.0).abs() < 1e-5);

        let (wx, wy, wr) = layout_to_window(region, 1000.0, 500.0, lx, ly, 0.1);
        assert!((wx - 0.5).abs() < 1e-5);
        assert!((wy - 0.5).abs() < 1e-5);
        assert!((wr - 0.09).abs() < 1e-5);

        // Excessive insets fall back to full window.
        let fallback = safe_region(
            100.0,
            100.0,
            Insets {
                left: 60.0,
                top: 60.0,
                right: 60.0,
                bottom: 60.0,
            },
        );
        assert_eq!(
            (fallback.x, fallback.y, fallback.w, fallback.h),
            (0.0, 0.0, 100.0, 100.0)
        );
    }

    #[test]
    fn letterbox_and_render_size_handle_non_finite_and_huge_inputs() {
        let inf_lb = letterbox(f32::INFINITY, 9.0, 1280.0, 720.0);
        assert_eq!(
            (inf_lb.px_x, inf_lb.px_y, inf_lb.px_w, inf_lb.px_h),
            (0, 0, 1280, 720)
        );
        let nan_lb = letterbox(16.0, 9.0, f32::NAN, f32::INFINITY);
        assert_eq!(
            (nan_lb.px_x, nan_lb.px_y, nan_lb.px_w, nan_lb.px_h),
            (0, 0, 0, 0)
        );

        let (rw, rh) = render_size(u32::MAX, u32::MAX, 1.0, 0);
        assert_eq!(rw % 2, 0);
        assert_eq!(rh % 2, 0);
        let (cw, ch) = render_size(u32::MAX, 1080, 1.0, 720);
        assert_eq!(ch, 720);
        assert_eq!(cw % 2, 0);
    }
}
