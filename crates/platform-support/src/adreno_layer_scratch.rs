// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
// Copyright (c) 2026 DeathKhan, enjoyerofslop, and droidplay-core contributors
// Adapted from enjoyerofslop/droidplay-core dm/android/layer_scratch.h at
// f9c4792d9a86ba67381562739c069f40d037943f.
// See licenses/droidplay-core-MIT.txt for the upstream copyright and permission notice.
//! Pure hardware-workaround predicate for Qualcomm Adreno 830 multi-layer
//! single-level MRT color-attachment render passes.
//!
//! On Qualcomm's proprietary Vulkan driver for Adreno 830 (`vendor_id == 0x5143`,
//! `device_id == 0x80320048`), a non-layered (`framebuffer_layers == 1`),
//! single-sample (`pass_samples == 1`) render pass that binds two or more
//! distinct array/cubemap layers of the same mip level of the same 2D array or
//! cubemap image as multiple color attachments (such as a 6-face cubemap mip
//! filter pass) misroutes fragment outputs into the wrong layers.
//!
//! Redirecting each active color slot of such a pass to a dedicated single-layer
//! 2D scratch image and copying texels before/after the pass avoids the driver
//! layer-routing defect.

/// PCI / Vulkan vendor identifier for Qualcomm (`0x5143`).
pub const QUALCOMM_VENDOR_ID: u32 = 0x5143;

/// Vulkan `VkPhysicalDeviceProperties::deviceID` reported by Qualcomm's driver
/// for Adreno 830 (`0x80320048`).
pub const ADRENO_830_DEVICE_ID: u32 = 0x8032_0048;

/// Maximum Vulkan color attachment slots evaluated by [`layer_scratch_slot_count`].
pub const MAX_MRT_COLOR_SLOTS: usize = 8;

/// Standard face count of a cubemap image (`6` faces: `+X`, `-X`, `+Y`, `-Y`, `+Z`, `-Z`).
pub const CUBEMAP_FACE_COUNT: usize = 6;

/// Explicit runtime policy controlling whether the Adreno layer-scratch workaround runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LayerScratchPolicy {
    /// Enable automatically on affected Qualcomm Adreno 830 proprietary-driver devices.
    #[default]
    AutoHardwareMatch,
    /// Force-enable on any GPU for diagnostic validation.
    ForceEnable,
    /// Force-disable regardless of hardware identity.
    ForceDisable,
}

/// Hardware and driver identity observed from `VkPhysicalDeviceProperties` / driver properties.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VulkanDeviceObservation<'a> {
    /// `VkPhysicalDeviceProperties::vendorID`.
    pub vendor_id: u32,
    /// `VkPhysicalDeviceProperties::deviceID`.
    pub device_id: u32,
    /// Optional `VkPhysicalDeviceProperties::deviceName`.
    pub device_name: Option<&'a str>,
    /// Optional driver name/info string (used to distinguish Qualcomm proprietary vs Mesa Turnip).
    pub driver_name: Option<&'a str>,
}

/// Descriptor for one color-attachment slot of a Vulkan render pass, matching
/// `lsc_slot` in `droidplay-core` `dm/android/layer_scratch.h`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorAttachmentSlot {
    /// Non-zero opaque image identifier when bound; `0` when the attachment slot is empty.
    pub image_handle: u64,
    /// Bound mipmap level (`lv`).
    pub mip_level: u32,
    /// Bound 2D array or cubemap face layer (`ly`).
    pub array_layer: u32,
    /// `true` (`plain != 0`) when the target is a 2D array or cubemap image with
    /// more than one layer, `VK_SAMPLE_COUNT_1_BIT`, color aspect, held in its
    /// native uncompressed format with matching attachment format so a direct
    /// 2D layer copy moves texels unchanged.
    pub is_plain_multi_layer_2d: bool,
}

impl ColorAttachmentSlot {
    /// Constructs an empty (unbound) color-attachment slot (`img == 0`).
    pub const fn empty() -> Self {
        Self {
            image_handle: 0,
            mip_level: 0,
            array_layer: 0,
            is_plain_multi_layer_2d: false,
        }
    }

    /// Constructs a bound color-attachment slot.
    pub const fn bound(
        image_handle: u64,
        mip_level: u32,
        array_layer: u32,
        is_plain_multi_layer_2d: bool,
    ) -> Self {
        Self {
            image_handle,
            mip_level,
            array_layer,
            is_plain_multi_layer_2d,
        }
    }

    /// Returns `true` when this slot has no bound color attachment (`image_handle == 0`).
    pub const fn is_empty(&self) -> bool {
        self.image_handle == 0
    }
}

/// Returns `true` when `device` identifies Qualcomm Adreno 830 running Qualcomm's
/// proprietary Vulkan driver (`vendor_id == 0x5143` and `device_id == 0x80320048`
/// or `"Adreno"` + `"830"` device name, excluding Mesa Turnip).
pub fn is_adreno_830_proprietary(device: &VulkanDeviceObservation<'_>) -> bool {
    if device.vendor_id != QUALCOMM_VENDOR_ID {
        return false;
    }
    if let Some(drv) = device.driver_name {
        if contains_ascii_ci(drv, "turnip") || contains_ascii_ci(drv, "mesa") {
            return false;
        }
    }
    if device.device_id == ADRENO_830_DEVICE_ID {
        return true;
    }
    if let Some(name) = device.device_name {
        if contains_ascii_ci(name, "adreno") && contains_ascii_ci(name, "830") {
            return true;
        }
    }
    false
}

/// Evaluates whether the Adreno layer-scratch workaround is active for `device`
/// under `policy`.
pub fn is_layer_scratch_enabled(
    device: &VulkanDeviceObservation<'_>,
    policy: LayerScratchPolicy,
) -> bool {
    match policy {
        LayerScratchPolicy::ForceEnable => true,
        LayerScratchPolicy::ForceDisable => false,
        LayerScratchPolicy::AutoHardwareMatch => is_adreno_830_proprietary(device),
    }
}

/// Pure port of `lsc_takes` from `droidplay-core` `dm/android/layer_scratch.h`.
///
/// Returns the number of occupied color slots (`>= 2`) that must be redirected
/// into single-layer 2D scratch images, or `0` when the render pass can draw
/// directly into its targets.
///
/// A pass triggers scratch redirection if and only if:
/// - `framebuffer_layers == 1` (non-layered framebuffer) and `pass_samples == 1`;
/// - `slots.len() <= MAX_MRT_COLOR_SLOTS` (`8`);
/// - every non-empty slot has `is_plain_multi_layer_2d == true`;
/// - all non-empty slots reference the exact same `image_handle` and `mip_level`;
/// - all non-empty slots bind pairwise distinct `array_layer` indices; and
/// - at least `2` non-empty color slots are bound (including the 6-face cubemap MRT case).
pub fn layer_scratch_slot_count(
    slots: &[ColorAttachmentSlot],
    framebuffer_layers: u32,
    pass_samples: u32,
) -> usize {
    if framebuffer_layers != 1 || pass_samples != 1 || slots.len() > MAX_MRT_COLOR_SLOTS {
        return 0;
    }

    let mut used = 0usize;
    let mut first_target: Option<(u64, u32)> = None;

    for (idx, slot) in slots.iter().enumerate() {
        if slot.image_handle == 0 {
            continue;
        }
        if !slot.is_plain_multi_layer_2d {
            return 0;
        }
        match first_target {
            None => first_target = Some((slot.image_handle, slot.mip_level)),
            Some((first_img, first_lv)) => {
                if slot.image_handle != first_img || slot.mip_level != first_lv {
                    return 0;
                }
            }
        }
        for earlier in &slots[..idx] {
            if earlier.image_handle != 0 && earlier.array_layer == slot.array_layer {
                return 0;
            }
        }
        used += 1;
    }

    if used >= 2 {
        used
    } else {
        0
    }
}

/// Returns `true` when `slots` represents a full 6-face cubemap single-mip MRT
/// color pass (`6` distinct face layers `0..6` on one plain cubemap mip level).
pub fn is_six_face_cubemap_mrt_hazard(
    slots: &[ColorAttachmentSlot],
    framebuffer_layers: u32,
    pass_samples: u32,
) -> bool {
    if layer_scratch_slot_count(slots, framebuffer_layers, pass_samples) != CUBEMAP_FACE_COUNT {
        return false;
    }
    let mut face_mask = 0u8;
    for slot in slots {
        if slot.image_handle == 0 {
            continue;
        }
        if slot.array_layer >= CUBEMAP_FACE_COUNT as u32 {
            return false;
        }
        face_mask |= 1u8 << slot.array_layer;
    }
    face_mask == 0b0011_1111
}

/// Combined hardware + render-pass predicate: returns the number of color slots
/// (`>= 2`) requiring single-layer scratch redirection on `device` under `policy`,
/// or `0` when no scratch redirection is required.
pub fn evaluate_adreno_layer_scratch(
    device: &VulkanDeviceObservation<'_>,
    policy: LayerScratchPolicy,
    slots: &[ColorAttachmentSlot],
    framebuffer_layers: u32,
    pass_samples: u32,
) -> usize {
    if !is_layer_scratch_enabled(device, policy) {
        return 0;
    }
    layer_scratch_slot_count(slots, framebuffer_layers, pass_samples)
}

/// ASCII case-insensitive substring check.
fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
}
