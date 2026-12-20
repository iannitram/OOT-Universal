// SPDX-License-Identifier: MIT
//! Android Adreno/Mali/Vulkan GPU model detection, tier classification,
//! render-size budgeting, and preflight checks.
//!
//! Adapted from `iannitram/universal-libs` commit
//! `e878a30806f77968fd2a72ff43f97d4f664cc291` (MIT),
//! `crates/android/src/gpu.rs`
//! (lineage `iannitram/ACNH-Universal`
//! `runtime/src/platform_android_wrapper.cpp` @
//! `b7cc8f74405e32454a227ebd36d80239091b688a`).
//!
//! Copyright (c) 2026 iannitram
//! Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
//! Copyright (c) 2026 ACNHRecomp contributors

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// Extracts the Adreno model number from a Vulkan physical-device name.
///
/// Recognizes vendor driver strings such as `"Adreno (TM) 740"` and Mesa
/// Turnip strings such as `"Turnip Adreno (TM) 740"`. Compute SKUs return the
/// leading digit (`7` for `"Adreno 7c+ Gen 3"`, `8` for `"Adreno 8cx"`).
/// Returns `0` when the name contains no Adreno model number.
#[must_use]
pub fn adreno_model(device_name: &str) -> u32 {
    let Some(at) = device_name.find("Adreno") else {
        return 0;
    };
    let rest = device_name[at + "Adreno".len()..].trim_start();
    let rest = rest.strip_prefix("(TM)").unwrap_or(rest).trim_start();
    leading_number(rest)
}

fn leading_number(s: &str) -> u32 {
    s.bytes().take_while(u8::is_ascii_digit).fold(0u32, |n, b| {
        n.saturating_mul(10).saturating_add(u32::from(b - b'0'))
    })
}

fn mali_model(device_name: &str) -> (u32, u32) {
    let Some(at) = device_name.find("Mali-G") else {
        return (0, 0);
    };
    let rest = &device_name[at + "Mali-G".len()..];
    let model = leading_number(rest);
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits == 0 {
        return (0, 0);
    }
    let cores = rest[digits..]
        .trim_start()
        .strip_prefix("MC")
        .map_or(0, leading_number);
    (model, cores)
}

/// Coarse performance tier for mobile Vulkan GPUs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum GpuTier {
    /// Flagship-class GPU able to hold the caller's full target row budget.
    Fast,
    /// Mid-range GPU capped at 900 vertical rows by default.
    Mid,
    /// Entry-level or older GPU capped at 720 vertical rows by default.
    Slow,
}

impl GpuTier {
    /// Clamps `target_rows` to the default vertical ceiling for this tier.
    #[must_use]
    pub fn max_rows(self, target_rows: u32) -> u32 {
        match self {
            Self::Fast => target_rows,
            Self::Mid => target_rows.min(900),
            Self::Slow => target_rows.min(720),
        }
    }
}

/// Classifies a mobile Vulkan `deviceName` into a [`GpuTier`].
#[must_use]
pub fn gpu_tier(device_name: &str) -> GpuTier {
    let has = |s: &str| device_name.contains(s);
    if has("Immortalis") || has("Xclipse") {
        return GpuTier::Fast;
    }
    if has("Mali-G1-") || has("Mali-G1 ") {
        return if has("Ultra") {
            GpuTier::Fast
        } else {
            GpuTier::Mid
        };
    }
    let adreno = adreno_model(device_name);
    if adreno >= 820 || (725..800).contains(&adreno) {
        return GpuTier::Fast;
    }
    if adreno >= 710 || (630..700).contains(&adreno) || (1..100).contains(&adreno) {
        return GpuTier::Mid;
    }
    let (mali, cores) = mali_model(device_name);
    if mali >= 710 {
        GpuTier::Fast
    } else if mali == 310 || mali == 510 || (mali >= 600 && (1..=2).contains(&cores)) {
        GpuTier::Slow
    } else if mali >= 76 {
        GpuTier::Mid
    } else {
        GpuTier::Slow
    }
}

/// Computes an even-dimensioned `(width, height)` render target for a screen
/// of `(screen_w, screen_h)` bounded by `max_rows` and an optional user `scale`.
///
/// Non-finite scales (`NaN`, `±inf`) fall back to `1.0`. The effective scale is
/// clamped to `[0.25, 1.0]`. Returns `(0, 0)` if `max_rows == 0` or if either
/// screen dimension is `0`.
#[must_use]
pub fn render_size(screen_w: u32, screen_h: u32, max_rows: u32, scale: Option<f32>) -> (u32, u32) {
    if screen_w == 0 || screen_h == 0 || max_rows == 0 {
        return (0, 0);
    }
    let raw_scale = scale
        .filter(|s| s.is_finite())
        .map(f64::from)
        .unwrap_or(1.0)
        .clamp(0.25, 1.0);
    let short = f64::from(screen_w.min(screen_h));
    let capped_scale = raw_scale.min(f64::from(max_rows) / short);
    let side = |dim: u32| -> u32 {
        let scaled = (f64::from(dim) * capped_scale + 0.5).floor();
        if !scaled.is_finite() || scaled <= 0.0 {
            0
        } else if scaled >= f64::from(u32::MAX) {
            u32::MAX - 1
        } else {
            (scaled as u32) & !1
        }
    };
    (side(screen_w), side(screen_h))
}

/// Returns `true` when automatic driver selection should keep the system
/// Vulkan driver instead of switching to a custom Turnip build.
///
/// Non-Adreno hardware and Adreno 8xx+ devices keep the system driver by default.
#[must_use]
pub fn auto_keeps_system_driver(vulkan_hardware: &str, system_device_name: &str) -> bool {
    vulkan_hardware != "adreno" || adreno_model(system_device_name) >= 800
}

/// Minimum Vulkan capabilities required by the renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Needs {
    /// Minimum `(major, minor)` Vulkan API version.
    pub min_api: (u32, u32),
    /// Whether `dynamicRendering` (Vulkan 1.3 or `VK_KHR_dynamic_rendering`) is required.
    pub dynamic_rendering: bool,
}

/// Vulkan physical-device properties inspected during Android startup preflight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuInfo {
    /// Reported `VkPhysicalDeviceProperties::deviceName`.
    pub name: String,
    /// Decoded `(major, minor)` Vulkan API version from [`api_version`].
    pub api: (u32, u32),
    /// Whether the physical device exposes a graphics queue family.
    pub graphics_queue: bool,
    /// Whether dynamic rendering is supported.
    pub dynamic_rendering: bool,
}

impl GpuInfo {
    /// Formats a human-readable label such as `"Adreno (TM) 740 (Vulkan 1.3)"`.
    #[must_use]
    pub fn label(&self) -> String {
        format!("{} (Vulkan {}.{})", self.name, self.api.0, self.api.1)
    }
}

/// Decodes a packed Vulkan `apiVersion` (`VK_MAKE_API_VERSION`) into `(major, minor)`.
#[must_use]
pub fn api_version(packed: u32) -> (u32, u32) {
    ((packed >> 22) & 0x7f, (packed >> 12) & 0x3ff)
}

/// Preflight error string when no Vulkan loader/driver can be opened.
pub const NO_DRIVER: &str = "gpu: no Vulkan driver could be loaded on this device";

/// Preflight error string when Vulkan instance creation fails.
pub const NO_INSTANCE: &str = "gpu: the Vulkan driver would not start";

/// Preflight error string when the Vulkan instance enumerates zero GPUs.
pub const NO_GPU: &str = "gpu: the Vulkan driver reports no GPU";

/// Validates `info` against `needs`, returning a user-facing reason if unsupported.
#[must_use]
pub fn preflight_reason(info: &GpuInfo, needs: &Needs) -> Option<String> {
    let label = info.label();
    if info.api < needs.min_api {
        let (major, minor) = needs.min_api;
        Some(format!(
            "gpu: {label} is older than Vulkan {major}.{minor}, which the renderer needs"
        ))
    } else if !info.graphics_queue {
        Some(format!("gpu: {label} has no graphics queue"))
    } else if needs.dynamic_rendering && !info.dynamic_rendering {
        Some(format!(
            "gpu: {label} lacks dynamic rendering (Vulkan 1.3 or VK_KHR_dynamic_rendering), \
             which the renderer needs"
        ))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_adreno_and_turnip_device_names() {
        assert_eq!(adreno_model("Adreno (TM) 740"), 740);
        assert_eq!(adreno_model("Turnip Adreno (TM) 740"), 740);
        assert_eq!(adreno_model("Adreno 7c+ Gen 3"), 7);
        assert_eq!(adreno_model("Adreno 8cx"), 8);
        assert_eq!(adreno_model("Mali-G715 MC7"), 0);
        assert_eq!(adreno_model(""), 0);
    }

    #[test]
    fn classifies_gpu_tiers_and_row_caps() {
        assert_eq!(gpu_tier("Immortalis-G715"), GpuTier::Fast);
        assert_eq!(gpu_tier("Xclipse 940"), GpuTier::Fast);
        assert_eq!(gpu_tier("Mali-G1-Ultra"), GpuTier::Fast);
        assert_eq!(gpu_tier("Mali-G1 Pro"), GpuTier::Mid);
        assert_eq!(gpu_tier("Adreno (TM) 830"), GpuTier::Fast);
        assert_eq!(gpu_tier("Adreno (TM) 740"), GpuTier::Fast);
        assert_eq!(gpu_tier("Adreno (TM) 710"), GpuTier::Mid);
        assert_eq!(gpu_tier("Adreno (TM) 650"), GpuTier::Mid);
        assert_eq!(gpu_tier("Adreno 8cx"), GpuTier::Mid);
        assert_eq!(gpu_tier("Adreno (TM) 610"), GpuTier::Slow);
        assert_eq!(gpu_tier("Mali-G710 MC10"), GpuTier::Fast);
        assert_eq!(gpu_tier("Mali-G610 MC2"), GpuTier::Slow);
        assert_eq!(gpu_tier("Mali-G78"), GpuTier::Mid);
        assert_eq!(gpu_tier("Mali-G57"), GpuTier::Slow);

        assert_eq!(GpuTier::Fast.max_rows(1080), 1080);
        assert_eq!(GpuTier::Mid.max_rows(1080), 900);
        assert_eq!(GpuTier::Slow.max_rows(1080), 720);
        assert_eq!(GpuTier::Slow.max_rows(540), 540);
    }

    #[test]
    fn render_size_clamps_and_handles_adversarial_inputs() {
        assert_eq!(render_size(2400, 1080, 1080, None), (2400, 1080));
        assert_eq!(render_size(2400, 1080, 720, None), (1600, 720));
        assert_eq!(render_size(2400, 1080, 1080, Some(f32::NAN)), (2400, 1080));
        assert_eq!(
            render_size(2400, 1080, 1080, Some(f32::INFINITY)),
            (2400, 1080)
        );
        assert_eq!(
            render_size(2400, 1080, 1080, Some(f32::NEG_INFINITY)),
            (2400, 1080)
        );
        assert_eq!(render_size(2400, 1080, 1080, Some(0.1)), (600, 270));
        assert_eq!(render_size(0, 1080, 720, None), (0, 0));
        assert_eq!(render_size(1920, 1080, 0, None), (0, 0));
        assert_eq!(
            render_size(u32::MAX, u32::MAX, u32::MAX, Some(1.0)),
            (u32::MAX - 1, u32::MAX - 1)
        );
    }

    #[test]
    fn driver_policy_and_preflight_checks() {
        assert!(auto_keeps_system_driver("mali", "Mali-G715"));
        assert!(auto_keeps_system_driver("adreno", "Adreno (TM) 830"));
        assert!(!auto_keeps_system_driver("adreno", "Adreno (TM) 740"));

        assert_eq!(api_version((1 << 22) | (3 << 12) | 275), (1, 3));

        let needs = Needs {
            min_api: (1, 3),
            dynamic_rendering: true,
        };
        let ok = GpuInfo {
            name: "Adreno (TM) 740".to_string(),
            api: (1, 3),
            graphics_queue: true,
            dynamic_rendering: true,
        };
        assert_eq!(preflight_reason(&ok, &needs), None);

        let old_api = GpuInfo {
            api: (1, 2),
            ..ok.clone()
        };
        assert!(preflight_reason(&old_api, &needs)
            .expect("old api rejected")
            .contains("older than Vulkan 1.3"));

        let no_q = GpuInfo {
            graphics_queue: false,
            ..ok.clone()
        };
        assert!(preflight_reason(&no_q, &needs)
            .expect("no queue rejected")
            .contains("no graphics queue"));

        let no_dyn = GpuInfo {
            dynamic_rendering: false,
            ..ok
        };
        assert!(preflight_reason(&no_dyn, &needs)
            .expect("no dynamic rendering rejected")
            .contains("dynamic rendering"));
    }
}
