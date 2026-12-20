//! Audio output sample saturation knee transfer function.
//!
//! Adapted from `Sacrappy/HeyListen` (`nn_audio.c`, commit
//! `5fb84a88a5ff39772358020f42421e7851a8360c`, GPL-3.0). At `100%` volume or
//! below (`gain <= 1.0`), samples are hard-clamped identically to
//! `[-32768.0, 32767.0]`. When boosted above `100%` (`gain > 1.0`), peaks past
//! `0.8 * 32767.0` pass through a continuous, monotonic `tanh` soft-saturation
//! knee matched in value and slope at the threshold and bounded within
//! `i16::MIN..=i16::MAX`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Default user volume percentage (`100%`).
pub const DEFAULT_VOLUME_PERCENT: i32 = 100;

/// Minimum allowed volume percentage (`0%`).
pub const MIN_VOLUME_PERCENT: i32 = 0;

/// Maximum allowed volume percentage (`200%`).
pub const MAX_VOLUME_PERCENT: i32 = 200;

/// Positive 16-bit PCM full-scale magnitude (`32767.0`).
pub const PCM_FULL_SCALE: f32 = 32_767.0;

/// Soft-saturation knee threshold (`0.8 * 32767.0`).
pub const KNEE_THRESHOLD: f32 = 0.8 * PCM_FULL_SCALE;

/// Remaining headroom between [`KNEE_THRESHOLD`] and [`PCM_FULL_SCALE`].
pub const KNEE_HEADROOM: f32 = PCM_FULL_SCALE - KNEE_THRESHOLD;

/// Clamps a volume percentage into `0..=200`.
pub fn clamp_volume_percent(percent: i32) -> i32 {
    percent.clamp(MIN_VOLUME_PERCENT, MAX_VOLUME_PERCENT)
}

/// Converts a volume percentage (`0..=200`) into quadratic linear gain (`0.0..=4.0`).
pub fn volume_percent_to_gain(percent: i32) -> f32 {
    let pct = clamp_volume_percent(percent) as f32;
    (pct * pct) / 10_000.0
}

/// Applies the HeyListen saturation transfer function to a scaled PCM sample.
///
/// `sample` is expected in 16-bit PCM scale (roughly `-32768.0..=32767.0`
/// before boost). NaN inputs are silenced to `0`.
/// - When `target_gain <= 1.0`, performs a bit-identical hard clamp to
///   `[-32768.0, 32767.0]`.
/// - When `target_gain > 1.0`, applies a `tanh` soft-saturation knee symmetrically
///   above `KNEE_THRESHOLD` and below `-KNEE_THRESHOLD`.
pub fn saturate_sample_i16(sample: f32, target_gain: f32) -> i16 {
    let mut a = if sample.is_nan() { 0.0 } else { sample };
    if target_gain > 1.0 {
        if a > KNEE_THRESHOLD {
            a = KNEE_THRESHOLD + KNEE_HEADROOM * ((a - KNEE_THRESHOLD) / KNEE_HEADROOM).tanh();
        } else if a < -KNEE_THRESHOLD {
            a = -(KNEE_THRESHOLD + KNEE_HEADROOM * ((-a - KNEE_THRESHOLD) / KNEE_HEADROOM).tanh());
        }
    } else {
        a = a.clamp(-32_768.0, 32_767.0);
    }
    a as i16
}

/// Floating-point counterpart of [`saturate_sample_i16`] before integer truncation.
pub fn saturate_sample_f32(sample: f32, target_gain: f32) -> f32 {
    let a = if sample.is_nan() { 0.0 } else { sample };
    if target_gain > 1.0 {
        if a > KNEE_THRESHOLD {
            KNEE_THRESHOLD + KNEE_HEADROOM * ((a - KNEE_THRESHOLD) / KNEE_HEADROOM).tanh()
        } else if a < -KNEE_THRESHOLD {
            -(KNEE_THRESHOLD + KNEE_HEADROOM * ((-a - KNEE_THRESHOLD) / KNEE_HEADROOM).tanh())
        } else {
            a
        }
    } else {
        a.clamp(-32_768.0, 32_767.0)
    }
}

/// Returns a descriptive log suffix indicating whether soft saturation is active.
pub fn saturation_mode_label(percent: i32) -> &'static str {
    if clamp_volume_percent(percent) > DEFAULT_VOLUME_PERCENT {
        "above 100%: peaks saturate softly"
    } else {
        "100% or less: peaks hard-clipped"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_percent_clamps_and_squares() {
        assert_eq!(clamp_volume_percent(-50), 0);
        assert_eq!(clamp_volume_percent(100), 100);
        assert_eq!(clamp_volume_percent(350), 200);
        assert_eq!(volume_percent_to_gain(0), 0.0);
        assert_eq!(volume_percent_to_gain(100), 1.0);
        assert_eq!(volume_percent_to_gain(200), 4.0);
        assert!((volume_percent_to_gain(150) - 2.25).abs() < 1e-6);
    }

    #[test]
    fn hard_clip_at_or_below_unity_is_bit_identical() {
        for &gain in &[0.0f32, 0.25, 1.0] {
            for &sample in &[
                -40_000.0f32,
                -32_768.0,
                -30_000.0,
                0.0,
                26_213.6,
                30_000.0,
                32_767.0,
                40_000.0,
                1.0e6,
            ] {
                let want = sample.clamp(-32_768.0, 32_767.0) as i16;
                assert_eq!(
                    saturate_sample_i16(sample, gain),
                    want,
                    "gain={gain} sample={sample}"
                );
            }
        }
        assert_eq!(saturate_sample_i16(f32::NAN, 1.0), 0);
        assert_eq!(saturate_sample_i16(f32::NAN, 4.0), 0);
    }

    #[test]
    fn soft_knee_is_continuous_unit_slope_and_monotonic() {
        let gain = 4.0;
        let t = KNEE_THRESHOLD;
        let lo = saturate_sample_f32(t - 1.0, gain);
        let hi = saturate_sample_f32(t + 1.0, gain);
        assert!(
            ((hi - (lo + 2.0)).abs()) < 0.002,
            "slope mismatch: lo={lo} hi={hi}"
        );

        // Symmetric negative knee.
        let nlo = saturate_sample_f32(-t + 1.0, gain);
        let nhi = saturate_sample_f32(-t - 1.0, gain);
        assert!((nlo + lo).abs() < 1e-4);
        assert!((nhi + hi).abs() < 1e-4);

        // Monotonic sweep from -40,000 up to +1,000,000 and strictly within i16.
        let mut prev = i16::MIN;
        let mut x = -40_000.0f32;
        while x <= 40_000.0 {
            let y = saturate_sample_i16(x, gain);
            assert!(y >= prev, "non-monotonic at x={x}: {y} < {prev}");
            prev = y;
            x += 50.0;
        }
        let huge = saturate_sample_i16(1.0e6, gain);
        let neg_huge = saturate_sample_i16(-1.0e6, gain);
        assert!(huge >= prev);
        assert!(neg_huge <= -32_766);
        assert_eq!(huge, 32_767);
    }

    #[test]
    fn saturation_mode_label_reflects_threshold() {
        assert!(saturation_mode_label(100).contains("hard-clipped"));
        assert!(saturation_mode_label(101).contains("saturate softly"));
    }
}
