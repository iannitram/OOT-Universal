// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted from MagicBeanDev/Longshot commits:
// - 3c8fcf6b923e8b7ee598cdd9102a62543b50f390 (PR #3896, `gpu/vk/rt_fetch_rule.h`, author `neotoxic`)
// - 8283a504fe51615bffe6a881122428d58ae2cc71 (PR #4346, `crash_facts.rs`, author `dyst`)

//! Windows AMD proprietary ray-tracing position-fetch guard (`RX_VK_RT_FETCH`)
//! and GPU driver TDR/device-lost recovery guidance helpers.
//!
//! Pure-Rust module with zero Vulkan or OS dependencies so policy and recovery
//! ordering tests run deterministically on all platforms.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

/// `VK_DRIVER_ID_AMD_PROPRIETARY` numeric constant (needs no Vulkan headers).
pub const DRIVER_ID_AMD_PROPRIETARY: u32 = 1;

/// Environment variable overriding optional ray-tracing position fetch.
pub const ENV_RT_FETCH: &str = "RX_VK_RT_FETCH";

/// Substring in `VkPhysicalDeviceDriverProperties::driverInfo` identifying the
/// AMD proprietary Windows shader compiler affected by `VK_ERROR_DEVICE_LOST`.
pub const AMD_PROPRIETARY_COMPILER_MARKER: &str = "proprietary shader compiler";

/// Reboot-first GPU driver failure recovery text matching Longshot `Cause::GpuDriver`.
pub const GPU_DRIVER_RECOVERY_TEXT: &str =
    "The graphics driver failed. Restart your PC and try again: after a failure \
     the driver can keep failing until then. If it still happens, update your \
     graphics driver, and turn off overlays and tools hooked into the game.";

/// Known graphics driver module filename prefixes (lowercase, no paths).
const DRIVER_MODULES: [&str; 12] = [
    "nvoglv64",
    "nvgpucomp",
    "nvvk",
    "amdvlk",
    "amdxc",
    "igvk",
    "igc",
    "igd",
    "libnvidia-",
    "libvulkan_",
    "libglx_nvidia",
    "libamdvlk",
];

/// Structured reboot-first guidance shown after a GPU driver crash or device loss.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DriverCrashHint {
    /// First step the user should take (always reboot/restart first).
    pub primary_action: &'static str,
    /// Secondary step if the failure persists after rebooting.
    pub secondary_action: &'static str,
    /// Full human-readable guidance string.
    pub message: &'static str,
    /// Whether the device matches a known handheld AMD RDNA 3 APU prone to
    /// wedged driver/mesh states (e.g. Radeon 780M / Z1 Extreme).
    pub wedged_apu_note: bool,
}

/// Returns whether optional ray-tracing position fetch should be enabled by
/// default on the given platform/driver combination.
///
/// Disables position fetch by default only on Windows when `driver_id` is
/// [`DRIVER_ID_AMD_PROPRIETARY`] (`1`) and `driver_info` contains
/// [`AMD_PROPRIETARY_COMPILER_MARKER`]. Linux RADV and other drivers remain on.
#[must_use]
pub fn default_on(windows: bool, driver_id: u32, driver_info: Option<&str>) -> bool {
    let amd_proprietary = driver_id == DRIVER_ID_AMD_PROPRIETARY;
    !(windows
        && amd_proprietary
        && driver_info.is_some_and(|info| info.contains(AMD_PROPRIETARY_COMPILER_MARKER)))
}

/// Returns the inverse of [`default_on`] (`rt_fetch_default_off` in device policy).
#[must_use]
pub fn default_off(windows: bool, driver_id: u32, driver_info: Option<&str>) -> bool {
    !default_on(windows, driver_id, driver_info)
}

/// Evaluates whether shaders and BLAS builds should use ray-tracing position fetch.
///
/// - `feature`: whether the device supports `rayTracingPositionFetch` and the
///   extension was requested.
/// - `env_value`: parsed numeric value of `RX_VK_RT_FETCH` (`None` when unset).
///   Any nonzero integer (including negative) enables it; `0` disables it.
/// - `is_default_off`: result of [`default_off`].
#[must_use]
pub fn wanted(feature: bool, env_value: Option<i32>, is_default_off: bool) -> bool {
    if !feature {
        return false;
    }
    match env_value {
        Some(v) => v != 0,
        None => !is_default_off,
    }
}

/// Parses an `RX_VK_RT_FETCH` environment string into `Option<i32>` without panicking.
#[must_use]
pub fn parse_env_int(raw: &str) -> Option<i32> {
    raw.trim().parse::<i32>().ok()
}

/// Returns `true` if `module` (a file name, never a path) matches a known
/// graphics driver binary prefix (ASCII case-insensitive).
#[must_use]
pub fn driver_module(module: &str) -> bool {
    let m = module.as_bytes();
    DRIVER_MODULES.iter().any(|prefix| {
        let p = prefix.as_bytes();
        m.len() >= p.len()
            && p.iter()
                .zip(m.iter())
                .all(|(&want, &actual)| actual.to_ascii_lowercase() == want)
    })
}

/// Returns `true` if a log line reports Vulkan device loss.
#[must_use]
pub fn is_device_lost_line(line: &str) -> bool {
    line.contains("device lost") || line.contains("VK_ERROR_DEVICE_LOST")
}

/// Returns `true` for Radeon 780M / Ryzen Z1 Extreme handheld APUs where a
/// wedged driver/mesh state may persist until a full system restart.
#[must_use]
pub fn is_wedged_amd_handheld(device_name: &str) -> bool {
    let lower = device_name.to_ascii_lowercase();
    lower.contains("780m") || lower.contains("z1 extreme")
}

/// Classifies whether a crash/exit warrants GPU driver recovery guidance and
/// returns reboot-first recovery advice when applicable.
#[must_use]
pub fn driver_crash_hint(
    device_lost: bool,
    reason: &str,
    module: &str,
    device_name: Option<&str>,
) -> Option<DriverCrashHint> {
    let is_gpu_driver =
        reason == "device lost" || reason == "Vulkan fatal" || device_lost || driver_module(module);
    if !is_gpu_driver {
        return None;
    }
    let wedged_apu_note = device_name.is_some_and(is_wedged_amd_handheld);
    Some(DriverCrashHint {
        primary_action: "Restart your PC",
        secondary_action: "Update your graphics driver and turn off overlays",
        message: GPU_DRIVER_RECOVERY_TEXT,
        wedged_apu_note,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rt_fetch_default_disables_only_windows_amd_proprietary_compiler() {
        assert!(!default_on(
            true,
            DRIVER_ID_AMD_PROPRIETARY,
            Some("AMD proprietary shader compiler 24.10")
        ));
        assert!(default_off(
            true,
            DRIVER_ID_AMD_PROPRIETARY,
            Some("AMD proprietary shader compiler 24.10")
        ));

        // Linux RADV or AMD proprietary string on non-Windows remains enabled.
        assert!(default_on(
            false,
            DRIVER_ID_AMD_PROPRIETARY,
            Some("AMD proprietary shader compiler 24.10")
        ));
        assert!(default_on(false, 3, Some("radv (Mesa 25.0)")));

        // Windows with a different driver ID or without proprietary shader compiler marker.
        assert!(default_on(true, 3, Some("AMD proprietary shader compiler")));
        assert!(default_on(true, DRIVER_ID_AMD_PROPRIETARY, Some("LLPC")));
        assert!(default_on(true, DRIVER_ID_AMD_PROPRIETARY, None));
    }

    #[test]
    fn rt_fetch_wanted_respects_feature_and_env_overrides() {
        // Feature unavailable always yields false, even when forced via env.
        assert!(!wanted(false, Some(1), false));
        assert!(!wanted(false, Some(1), true));
        assert!(!wanted(false, None, false));

        // Unset follows default_off.
        assert!(wanted(true, None, false));
        assert!(!wanted(true, None, true));

        // Explicit env overrides default_off; any nonzero (including negative) is on.
        assert!(wanted(true, Some(1), true));
        assert!(wanted(true, Some(-1), true));
        assert!(!wanted(true, Some(0), false));
        assert!(!wanted(true, Some(0), true));

        assert_eq!(parse_env_int("1"), Some(1));
        assert_eq!(parse_env_int(" 0 "), Some(0));
        assert_eq!(parse_env_int("-2"), Some(-2));
        assert_eq!(parse_env_int("invalid"), None);
    }

    #[test]
    fn driver_module_matches_case_insensitively() {
        assert!(driver_module("amdvlk64.dll"));
        assert!(driver_module("AMDXC64.DLL"));
        assert!(driver_module("nvoglv64.dll"));
        assert!(driver_module("libvulkan_radeon.so"));
        assert!(driver_module("libGLX_nvidia.so.0"));
        assert!(!driver_module("oot-launcher"));
        assert!(!driver_module(""));
    }

    #[test]
    fn gpu_driver_crash_hint_orders_reboot_before_update() {
        assert!(is_device_lost_line(
            "[vk] vkQueueSubmit: VK_ERROR_DEVICE_LOST"
        ));
        assert!(is_device_lost_line("FATAL: device lost during present"));
        assert!(!is_device_lost_line("normal exit"));

        let hint = driver_crash_hint(
            true,
            "",
            "",
            Some("AMD Radeon 780M Graphics (RADV PHOENIX)"),
        )
        .expect("device lost must emit GPU driver hint");
        assert_eq!(hint.primary_action, "Restart your PC");
        assert!(hint.wedged_apu_note);

        let restart_pos = hint.message.find("Restart your PC").unwrap();
        let update_pos = hint.message.find("update your graphics driver").unwrap();
        let overlay_pos = hint.message.find("turn off overlays").unwrap();
        assert!(restart_pos < update_pos);
        assert!(update_pos < overlay_pos);

        let z1 = driver_crash_hint(false, "Vulkan fatal", "", Some("Ryzen Z1 Extreme"))
            .expect("Vulkan fatal must emit hint");
        assert!(z1.wedged_apu_note);

        let by_mod = driver_crash_hint(false, "", "amdxc64.dll", None)
            .expect("driver module crash must emit hint");
        assert!(!by_mod.wedged_apu_note);

        assert!(driver_crash_hint(false, "clean", "oot-universal", None).is_none());
    }
}
