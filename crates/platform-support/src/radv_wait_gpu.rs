#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Vulkan-header-free policy module for SteamOS / Mesa RADV integrated-GPU `WAIT_GPU`
//! synchronization (`#159`).
//!
//! Default policy sets `wait_gpu_frames = 0` for AMD integrated GPUs (`Mesa RADV` and
//! `AMD Proprietary`) while preserving `default_frames_ahead` for discrete RADV, non-RADV
//! integrated GPUs (e.g., Intel ANV / Apple / Mali), and NVIDIA devices. An explicit
//! `RX_VK_WAIT_GPU` override in `0..=8` always takes precedence and is parsed fail-closed.

/// Vulkan `VkDriverId` for AMD proprietary driver.
pub const VK_DRIVER_ID_AMD_PROPRIETARY: u32 = 1;
/// Vulkan `VkDriverId` for AMD open-source driver (`AMDVLK`).
pub const VK_DRIVER_ID_AMD_OPEN_SOURCE: u32 = 2;
/// Vulkan `VkDriverId` for Mesa RADV driver.
pub const VK_DRIVER_ID_MESA_RADV: u32 = 15;

/// Vulkan `VkPhysicalDeviceType` for integrated GPUs.
pub const VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU: u32 = 1;
/// Vulkan `VkPhysicalDeviceType` for discrete GPUs.
pub const VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU: u32 = 2;

/// Minimum allowed explicit `RX_VK_WAIT_GPU` override.
pub const MIN_WAIT_GPU_FRAMES: u32 = 0;
/// Maximum allowed explicit `RX_VK_WAIT_GPU` override.
pub const MAX_WAIT_GPU_FRAMES: u32 = 8;

/// Input descriptor for resolving the `#159` `WAIT_GPU` frame-ahead count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitGpuPolicyInput<'a> {
    /// Vulkan `VkDriverId` raw numeric value.
    pub driver_id: u32,
    /// Vulkan `VkPhysicalDeviceType` raw numeric value.
    pub device_type: u32,
    /// Default frames-ahead count when no override or integrated AMD rule applies (e.g. `2`).
    pub default_frames_ahead: u32,
    /// Optional raw value of the `RX_VK_WAIT_GPU` environment variable.
    pub env_override: Option<&'a str>,
}

/// Source explaining why a `wait_gpu_frames` value was selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitGpuDecisionSource {
    /// Selected by an explicit valid `RX_VK_WAIT_GPU` environment override (`0..=8`).
    EnvOverride,
    /// Forced to `0` by the `#159` integrated AMD/RADV rule.
    AmdIntegratedDefault,
    /// Selected from the caller-provided `default_frames_ahead`.
    CallerDefault,
}

/// Resolved `#159` `WAIT_GPU` decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaitGpuDecision {
    /// Effective frames-ahead count (`0` means wait synchronously every frame).
    pub wait_gpu_frames: u32,
    /// Whether the device matches the AMD integrated GPU predicate (`amd_igpu()`).
    pub is_amd_igpu: bool,
    /// Whether the explicit `RX_VK_WAIT_GPU` string was rejected as invalid.
    pub env_override_rejected: bool,
    /// Rule that produced `wait_gpu_frames`.
    pub source: WaitGpuDecisionSource,
}

/// Returns `true` when `(driver_id, device_type)` identifies an AMD integrated GPU
/// using either Mesa RADV or the AMD proprietary driver.
#[must_use]
pub const fn is_amd_igpu(driver_id: u32, device_type: u32) -> bool {
    device_type == VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU
        && (driver_id == VK_DRIVER_ID_MESA_RADV || driver_id == VK_DRIVER_ID_AMD_PROPRIETARY)
}

/// Parses an explicit `RX_VK_WAIT_GPU` override fail-closed (`0..=8`, ASCII digits only).
#[must_use]
pub fn parse_wait_gpu_env(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let val: u32 = trimmed.parse().ok()?;
    if (MIN_WAIT_GPU_FRAMES..=MAX_WAIT_GPU_FRAMES).contains(&val) {
        Some(val)
    } else {
        None
    }
}

/// Resolves the effective `wait_gpu_frames` value according to `#159`.
#[must_use]
pub fn resolve_wait_gpu_frames(input: WaitGpuPolicyInput<'_>) -> WaitGpuDecision {
    let amd_igpu = is_amd_igpu(input.driver_id, input.device_type);
    if let Some(raw) = input.env_override {
        if let Some(parsed) = parse_wait_gpu_env(raw) {
            return WaitGpuDecision {
                wait_gpu_frames: parsed,
                is_amd_igpu: amd_igpu,
                env_override_rejected: false,
                source: WaitGpuDecisionSource::EnvOverride,
            };
        }
        return WaitGpuDecision {
            wait_gpu_frames: if amd_igpu {
                0
            } else {
                input.default_frames_ahead
            },
            is_amd_igpu: amd_igpu,
            env_override_rejected: true,
            source: if amd_igpu {
                WaitGpuDecisionSource::AmdIntegratedDefault
            } else {
                WaitGpuDecisionSource::CallerDefault
            },
        };
    }

    if amd_igpu {
        WaitGpuDecision {
            wait_gpu_frames: 0,
            is_amd_igpu: true,
            env_override_rejected: false,
            source: WaitGpuDecisionSource::AmdIntegratedDefault,
        }
    } else {
        WaitGpuDecision {
            wait_gpu_frames: input.default_frames_ahead,
            is_amd_igpu: false,
            env_override_rejected: false,
            source: WaitGpuDecisionSource::CallerDefault,
        }
    }
}

/// GPU texture fast-path flags preserved untouched for AMD/RADV integrated GPUs (`#159`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuTextureFastPaths {
    /// When `false`, ASTC decoding stays on the GPU path.
    pub astc_on_cpu: bool,
    /// When `true`, texture unswizzling stays on the GPU path.
    pub gpu_unswizzle: bool,
}

/// Returns the texture fast-path predicate proving `#159` does not disable GPU texture
/// fast paths (`astc_on_cpu == false`, `gpu_unswizzle == true`) on RADV integrated GPUs.
#[must_use]
pub const fn should_keep_gpu_texture_fast_paths(
    driver_id: u32,
    device_type: u32,
) -> GpuTextureFastPaths {
    let _ = (driver_id, device_type);
    GpuTextureFastPaths {
        astc_on_cpu: false,
        gpu_unswizzle: true,
    }
}
