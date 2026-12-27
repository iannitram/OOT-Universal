// SPDX-License-Identifier: MIT
// Authored for OOT-Universal from the Switch-to-Android Arm Mali bug-class catalog
// (`iannitram/universal-libs` v0.5.0 @ 4ee2657d7fec9f88ab388bb25038e9a4c47a4044:
// `docs/bug-classes/switch-android.md` SA1–SA7 and `docs/platforms/android-mali.md`,
// plus `iannitram/save-relay` v1.0.0-rc.5 `docs/android.md` AAR exclusivity rule).
// Game-neutral pure-Rust module suitable for upstream extraction into `universal-android`.
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Switch-to-Android Arm Mali (`vendorID == 0x13b5`) compatibility policies and preflight
//! sanitizers covering bug classes `SA1` through `SA7` (`M18`: Galaxy Tab S12 `SM-X840` &
//! Google Pixel Fold) plus `save-relay` Android `.aar` exclusivity checks.

/// Vulkan PCI/Khronos vendor ID for Arm Mali GPUs (`0x13b5`).
pub const ARM_MALI_VENDOR_ID: u32 = 0x13b5;

/// Minimum Vulkan API version (`1.3.0`) required on Arm Mali Switch ports.
pub const MALI_MIN_VULKAN_API_VERSION: u32 = (1 << 22) | (3 << 12);

/// SPIR-V magic word (`0x07230203`).
pub const SPIRV_MAGIC: u32 = 0x0723_0203;

/// SPIR-V version `1.4` word (`0x00010400`), below which `Private` globals in `OpEntryPoint` are illegal (`SA1`).
pub const SPIRV_VERSION_1_4: u32 = 0x0001_0400;

/// Maximum SPIR-V word count accepted by [`audit_and_sanitize_mali_spirv`] (`4 MiB` / `1,048,576` words).
pub const MAX_MALI_SPIRV_WORDS: usize = 1_048_576;

/// Sub-ULP FP32 depth tie-breaker nudge in `D16_UNORM` units (`0.25` step) for matched `VS` + `FS` (`SA2`).
pub const MALI_D16_NUDGE_UNITS: f32 = 0.25;

/// Full-scale `D16_UNORM` integer range (`65535.0`) used to compute [`MALI_D16_FP32_NUDGE`] (`SA2`).
pub const MALI_D16_QUANTIZATION_STEPS: f32 = 65535.0;

/// Matched FP32 `VS` (`Position.z`) and `FS` (`gl_FragDepth`) nudge (`0.25 / 65535.0`) replacing sub-integer `vkCmdSetDepthBias` (`SA2`).
pub const MALI_D16_FP32_NUDGE: f32 = MALI_D16_NUDGE_UNITS / MALI_D16_QUANTIZATION_STEPS;

/// Required `minStorageBufferOffsetAlignment` (bytes) on Arm Mali GPUs (`SA3`).
pub const MALI_MIN_SSBO_OFFSET_ALIGNMENT: u64 = 64;

/// Vulkan `VkShaderStageFlagBits::VK_SHADER_STAGE_VERTEX_BIT` (`0x00000001`).
pub const VK_SHADER_STAGE_VERTEX_BIT: u32 = 0x0000_0001;

const OP_EXTENSION: u16 = 10;
const OP_ENTRY_POINT: u16 = 15;
const OP_CAPABILITY: u16 = 17;
const OP_TYPE_IMAGE: u16 = 25;
const OP_VARIABLE: u16 = 59;
const OP_IMAGE_WRITE: u16 = 99;

const CAP_FLOAT64: u32 = 10;
const CAP_IMAGE_MS_ARRAY: u32 = 25;
const CAP_CLIP_DISTANCE: u32 = 32;
const CAP_CULL_DISTANCE: u32 = 33;
const CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT: u32 = 56;
const CAP_GROUP_NON_UNIFORM: u32 = 61;
const CAP_GROUP_NON_UNIFORM_VOTE: u32 = 62;
const CAP_GROUP_NON_UNIFORM_BALLOT: u32 = 64;
const CAP_GROUP_NON_UNIFORM_SHUFFLE: u32 = 65;
const CAP_FRAGMENT_SHADER_PIXEL_INTERLOCK_EXT: u32 = 5378;

const STORAGE_CLASS_PRIVATE: u32 = 6;
const EXEC_MODEL_VERTEX: u32 = 0;

/// Device capability snapshot used to sanitize Maxwell-to-SPIR-V modules for Arm Mali (`SA1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaliSpirvDeviceCaps {
    /// `VkPhysicalDeviceFeatures::shaderFloat64`.
    pub shader_float64: bool,
    /// `VkPhysicalDeviceFeatures::shaderStorageImageMultisample` / `ImageMSArray`.
    pub image_ms_array: bool,
    /// `VkPhysicalDeviceFragmentShaderInterlockFeaturesEXT::fragmentShaderPixelInterlock`.
    pub fragment_shader_interlock: bool,
    /// `VkPhysicalDeviceFeatures::shaderClipDistance`.
    pub shader_clip_distance: bool,
    /// `VkPhysicalDeviceFeatures::shaderCullDistance`.
    pub shader_cull_distance: bool,
    /// `VkPhysicalDeviceFeatures::shaderStorageImageWriteWithoutFormat` (`true` on Arm Mali).
    pub storage_image_write_without_format: bool,
    /// `VkPhysicalDeviceFeatures::vertexPipelineStoresAndAtomics` (`false` on Arm Mali).
    pub vertex_pipeline_stores_and_atomics: bool,
    /// `VkPhysicalDeviceSubgroupProperties::supportedStages` bitmask (`0x3f30`, excludes vertex on Mali).
    pub subgroup_supported_stages: u32,
}

impl MaliSpirvDeviceCaps {
    /// Baseline feature profile of proprietary Arm Mali Vulkan `1.3` drivers (`r54p1`, `SM-X840` & Pixel Fold).
    #[must_use]
    pub const fn stock_arm_mali() -> Self {
        Self {
            shader_float64: false,
            image_ms_array: false,
            fragment_shader_interlock: false,
            shader_clip_distance: false,
            shader_cull_distance: false,
            storage_image_write_without_format: true,
            vertex_pipeline_stores_and_atomics: false,
            subgroup_supported_stages: 0x3f30, // Fragment + Compute, no Vertex (0x1)
        }
    }
}

/// Errors or unguarded `SA1` violations detected in a SPIR-V module.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaliSpirvError {
    /// SPIR-V word slice is shorter than the 5-word header, exceeds [`MAX_MALI_SPIRV_WORDS`], or lacks [`SPIRV_MAGIC`].
    InvalidHeader,
    /// An instruction declared a zero word count or ran past the end of the module.
    MalformedInstruction,
    /// A vertex shader uses subgroup capabilities while `VK_SHADER_STAGE_VERTEX_BIT` is unsupported (`SA1`).
    UnsupportedVertexSubgroup,
    /// `OpEntryPoint` on SPIR-V `< 1.4` lists a `Private` storage-class variable (`SA1`).
    EntryPointListsPrivateBefore14,
}

/// Result of auditing and sanitizing a SPIR-V module for Arm Mali (`SA1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaliSpirvSanitizeReport {
    /// Rewritten SPIR-V words ready for `vkCreateShaderModule`.
    pub words: Vec<u32>,
    /// Number of dead `OpCapability` / `OpExtension` declarations stripped.
    pub stripped_declarations: usize,
    /// Whether `OpCapability StorageImageWriteWithoutFormat` (`56`) was injected for an `Unknown`-format `OpImageWrite`.
    pub injected_write_without_format: bool,
}

/// Decodes a NUL-terminated UTF-8 literal starting at `words[0..]` in a SPIR-V instruction.
fn decode_spirv_literal(words: &[u32]) -> Option<String> {
    let mut bytes = Vec::with_capacity(words.len() * 4);
    for &w in words {
        for b in w.to_le_bytes() {
            if b == 0 {
                return String::from_utf8(bytes).ok();
            }
            bytes.push(b);
        }
    }
    None
}

/// Audits and sanitizes a SPIR-V module against Arm Mali `SA1` pipeline-creation failures.
///
/// Strips dead `Float64`, `ImageMSArray`, `FragmentShaderPixelInterlockEXT` /
/// `SPV_EXT_fragment_shader_interlock`, and unsupported `ClipDistance` / `CullDistance` headers,
/// injects `OpCapability StorageImageWriteWithoutFormat` when an `OpImageWrite` targets an
/// `Unknown`-format image, and rejects SPIR-V `< 1.4` `OpEntryPoint` `Private` globals or
/// unlowered vertex-stage subgroup capabilities.
pub fn audit_and_sanitize_mali_spirv(
    spv: &[u32],
    caps: &MaliSpirvDeviceCaps,
) -> Result<MaliSpirvSanitizeReport, MaliSpirvError> {
    if spv.len() < 5 || spv.len() > MAX_MALI_SPIRV_WORDS || spv[0] != SPIRV_MAGIC {
        return Err(MaliSpirvError::InvalidHeader);
    }
    let version = spv[1];

    let mut has_write_without_format_cap = false;
    let mut has_vertex_entry = false;
    let mut has_subgroup_cap = false;
    let mut unknown_format_image_types: Vec<u32> = Vec::new();
    let mut unknown_image_vars: Vec<u32> = Vec::new();
    let mut private_vars: Vec<u32> = Vec::new();
    let mut entry_point_interfaces: Vec<u32> = Vec::new();
    let mut writes_unknown_format_image = false;

    let mut pc = 5usize;
    while pc < spv.len() {
        let header = spv[pc];
        let wc = (header >> 16) as usize;
        let op = (header & 0xFFFF) as u16;
        if wc == 0 || pc + wc > spv.len() {
            return Err(MaliSpirvError::MalformedInstruction);
        }
        let inst = &spv[pc..pc + wc];
        match op {
            OP_CAPABILITY if wc >= 2 => {
                let cap = inst[1];
                if cap == CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT {
                    has_write_without_format_cap = true;
                }
                if matches!(
                    cap,
                    CAP_GROUP_NON_UNIFORM
                        | CAP_GROUP_NON_UNIFORM_VOTE
                        | CAP_GROUP_NON_UNIFORM_BALLOT
                        | CAP_GROUP_NON_UNIFORM_SHUFFLE
                ) {
                    has_subgroup_cap = true;
                }
            }
            OP_ENTRY_POINT if wc >= 4 => {
                if inst[1] == EXEC_MODEL_VERTEX {
                    has_vertex_entry = true;
                }
                // Skip ExecutionModel (1), EntryPoint ID (2), and literal Name string (3..name_end).
                let mut idx = 3usize;
                let mut found_nul = false;
                while idx < wc {
                    if inst[idx].to_le_bytes().contains(&0) {
                        idx += 1;
                        found_nul = true;
                        break;
                    }
                    idx += 1;
                }
                if !found_nul {
                    return Err(MaliSpirvError::MalformedInstruction);
                }
                entry_point_interfaces.extend_from_slice(&inst[idx..wc]);
            }
            OP_TYPE_IMAGE if wc >= 9 => {
                // inst[1] = Result <id>, inst[8] = Image Format (0 == Unknown).
                if inst[8] == 0 {
                    unknown_format_image_types.push(inst[1]);
                }
            }
            OP_VARIABLE if wc >= 4 => {
                let result_type = inst[1];
                let result_id = inst[2];
                let storage_class = inst[3];
                if storage_class == STORAGE_CLASS_PRIVATE {
                    private_vars.push(result_id);
                }
                if unknown_format_image_types.contains(&result_type) {
                    unknown_image_vars.push(result_id);
                }
            }
            OP_IMAGE_WRITE if wc >= 4 => {
                // inst[1] = Image operand <id>. If Unknown-format image types exist, ensure capability is present.
                if !unknown_format_image_types.is_empty()
                    && (unknown_image_vars.is_empty() || unknown_image_vars.contains(&inst[1]))
                {
                    writes_unknown_format_image = true;
                }
            }
            _ => {}
        }
        pc += wc;
    }

    if version < SPIRV_VERSION_1_4
        && entry_point_interfaces
            .iter()
            .any(|id| private_vars.contains(id))
    {
        return Err(MaliSpirvError::EntryPointListsPrivateBefore14);
    }

    if has_vertex_entry
        && has_subgroup_cap
        && (caps.subgroup_supported_stages & VK_SHADER_STAGE_VERTEX_BIT) == 0
    {
        return Err(MaliSpirvError::UnsupportedVertexSubgroup);
    }

    let need_inject_write_without_format = writes_unknown_format_image
        && !has_write_without_format_cap
        && caps.storage_image_write_without_format;

    let mut out = Vec::with_capacity(spv.len() + 2);
    out.extend_from_slice(&spv[..5]);
    let mut stripped_declarations = 0usize;
    let mut injected_write_without_format = false;

    pc = 5;
    while pc < spv.len() {
        let header = spv[pc];
        let wc = (header >> 16) as usize;
        let op = (header & 0xFFFF) as u16;
        let inst = &spv[pc..pc + wc];

        if need_inject_write_without_format && !injected_write_without_format && op != OP_CAPABILITY
        {
            out.push((2u32 << 16) | u32::from(OP_CAPABILITY));
            out.push(CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT);
            injected_write_without_format = true;
        }

        let strip = match op {
            OP_CAPABILITY if wc == 2 => match inst[1] {
                CAP_FLOAT64 => !caps.shader_float64,
                CAP_IMAGE_MS_ARRAY => !caps.image_ms_array,
                CAP_FRAGMENT_SHADER_PIXEL_INTERLOCK_EXT => !caps.fragment_shader_interlock,
                CAP_CLIP_DISTANCE => !caps.shader_clip_distance,
                CAP_CULL_DISTANCE => !caps.shader_cull_distance,
                _ => false,
            },
            OP_EXTENSION if wc >= 2 => {
                !caps.fragment_shader_interlock
                    && decode_spirv_literal(&inst[1..]).as_deref()
                        == Some("SPV_EXT_fragment_shader_interlock")
            }
            _ => false,
        };

        if strip {
            stripped_declarations += 1;
        } else {
            out.extend_from_slice(inst);
        }
        pc += wc;
    }

    if need_inject_write_without_format && !injected_write_without_format {
        out.push((2u32 << 16) | u32::from(OP_CAPABILITY));
        out.push(CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT);
        injected_write_without_format = true;
    }

    Ok(MaliSpirvSanitizeReport {
        words: out,
        stripped_declarations,
        injected_write_without_format,
    })
}

/// Depth-bias resolution for `VK_FORMAT_D16_UNORM` passes on Arm Mali (`SA2`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MaliD16DepthBiasAction {
    /// Depth bias is zero or >= 1 integer step (or pass is not `D16_UNORM` `EQUAL`).
    KeepDynamicDepthBias,
    /// Sub-integer `vkCmdSetDepthBias` would quantize to `0` on Mali's fixed-point `D16` unit;
    /// replace with matched `VS` + `FS` FP32 nudge ([`MALI_D16_FP32_NUDGE`]) and differentiate the pre-raster key.
    UseMatchedSpirvFp32Nudge {
        /// FP32 depth nudge (`0.25 / 65535.0`).
        fp32_nudge: f32,
        /// Whether pre-raster pipeline-library keys must include the `D16_UNORM` bit.
        differentiate_pre_raster_key: bool,
    },
}

/// Evaluates whether a `vkCmdSetDepthBias` call triggers `SA2` `D16_UNORM` black-lighting rejection on Mali.
#[must_use]
pub fn evaluate_mali_d16_depth_bias(
    vendor_id: u32,
    is_d16_unorm: bool,
    is_compare_equal: bool,
    constant_factor: f32,
) -> MaliD16DepthBiasAction {
    if vendor_id == ARM_MALI_VENDOR_ID
        && is_d16_unorm
        && is_compare_equal
        && constant_factor.is_finite()
        && constant_factor.abs() > 0.0
        && constant_factor.abs() < 1.0
    {
        MaliD16DepthBiasAction::UseMatchedSpirvFp32Nudge {
            fp32_nudge: MALI_D16_FP32_NUDGE,
            differentiate_pre_raster_key: true,
        }
    } else {
        MaliD16DepthBiasAction::KeepDynamicDepthBias
    }
}

/// GPU-side SSBO alignment plan for 64-byte `minStorageBufferOffsetAlignment` on Arm Mali (`SA3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaliSsboStagePlan {
    /// 64-byte aligned descriptor bind offset.
    pub aligned_offset: u64,
    /// Byte delta (`0..64`) inside the staged or original range.
    pub intra_block_offset: u64,
    /// Effective clamped byte size (never `maxStorageBufferRange` when `requested_size == 0`).
    pub effective_size: u64,
    /// Whether the range must be staged on the GPU via `vkCmdCopyBuffer` before dispatch/draw (never CPU `memcpy`).
    pub requires_gpu_copy_stage: bool,
    /// Whether the staged buffer must be copied back via `vkCmdCopyBuffer` after a read-write shader pass.
    pub requires_gpu_writeback: bool,
}

/// Plans an SSBO binding for Arm Mali's 64-byte alignment requirement (`SA3`).
///
/// Refuses unbounded `requested_size == 0` fallbacks by clamping to `reflected_or_pool_bound`,
/// and schedules GPU `vkCmdCopyBuffer` staging (plus write-back when `shader_writes` is `true`)
/// whenever `offset % min_alignment != 0`.
#[must_use]
pub const fn plan_mali_ssbo_binding(
    offset: u64,
    requested_size: u64,
    reflected_or_pool_bound: u64,
    min_alignment: u64,
    shader_writes: bool,
) -> MaliSsboStagePlan {
    let align = if min_alignment == 0 {
        MALI_MIN_SSBO_OFFSET_ALIGNMENT
    } else {
        min_alignment
    };
    let effective_size = if requested_size == 0
        || (reflected_or_pool_bound > 0 && requested_size > reflected_or_pool_bound)
    {
        reflected_or_pool_bound
    } else {
        requested_size
    };
    let rem = offset % align;
    if rem == 0 {
        MaliSsboStagePlan {
            aligned_offset: offset,
            intra_block_offset: 0,
            effective_size,
            requires_gpu_copy_stage: false,
            requires_gpu_writeback: false,
        }
    } else {
        MaliSsboStagePlan {
            aligned_offset: offset - rem,
            intra_block_offset: rem,
            effective_size,
            requires_gpu_copy_stage: true,
            requires_gpu_writeback: shader_writes,
        }
    }
}

/// Arm Mali TBDR flicker-elimination and BC-texture fallback policy (`SA4`, `SA5`, `SA6`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaliTbdrPolicy {
    /// Zero `colorWriteMask` on MRT attachments unwritten by the bound fragment shader (`SA4`).
    pub mask_unwritten_mrt_targets: bool,
    /// Snapshot UBO ranges per submission with descriptor renaming instead of pass-splitting `vkCmdUpdateBuffer` (`SA5`).
    pub ubo_snapshot_rename: bool,
    /// Keep `mprotect`/SIGSEGV page-guard frame lag disabled (`false`) to avoid ~8.8 ms 64 KiB page stalls (`SA5`).
    pub mprotect_page_guard_frame_lag: bool,
    /// Enable CPU `BC1`–`BC7` software decode when `textureCompressionBC == false` (`SA6`).
    pub cpu_bc_texture_decode: bool,
}

impl MaliTbdrPolicy {
    /// Resolves the recommended TBDR and BC-decode policy for `vendor_id` and `texture_compression_bc`.
    #[must_use]
    pub const fn for_device(vendor_id: u32, texture_compression_bc: bool) -> Self {
        let is_mali = vendor_id == ARM_MALI_VENDOR_ID;
        Self {
            mask_unwritten_mrt_targets: is_mali,
            ubo_snapshot_rename: is_mali,
            mprotect_page_guard_frame_lag: false,
            cpu_bc_texture_decode: !texture_compression_bc,
        }
    }
}

/// Presenter mode selected for Android surface handoff (`SA7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidPresenterMode {
    /// Zero-copy `AHardwareBuffer` import when gralloc supports linear/compatible modifiers.
    ZeroCopyHardwareBuffer,
    /// Standard `ANativeWindow` Vulkan swapchain copy fallback (required when Mali gralloc rejects `DRM_FORMAT_MODIFIER_LINEAR`).
    NativeWindowSwapchainFallback,
}

/// Chooses the safe Android presenter path (`SA7`).
#[must_use]
pub const fn choose_android_presenter(
    vendor_id: u32,
    ahb_linear_import_supported: bool,
) -> AndroidPresenterMode {
    let _ = vendor_id;
    if ahb_linear_import_supported {
        AndroidPresenterMode::ZeroCopyHardwareBuffer
    } else {
        AndroidPresenterMode::NativeWindowSwapchainFallback
    }
}

/// Returns `true` when an Android 15–17 `/sdcard/Android/data/<pkg>/files` FUSE mode is readable
/// by the app UID (`SA7`: `adb push` defaults to `0660`/`2770` `shell:ext_data_rw`, requiring `chmod a+rX`).
#[must_use]
pub const fn fuse_mode_readable_by_app_uid(mode: u32, is_dir: bool) -> bool {
    if is_dir {
        (mode & 0o005) == 0o005
    } else {
        (mode & 0o004) != 0
    }
}

/// Selected `save-relay` Android packaging mode (`save-relay/docs/android.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveRelayAndroidPackaging {
    /// Kotlin release `.aar` (`save-relay-<ver>-aarch64-linux-android.aar`).
    KotlinAar,
    /// Java-only release `.aar` (`save-relay-<ver>-aarch64-linux-android-java.aar`).
    JavaAar,
    /// Embedded Rust `libsave_relay.a` (`features = ["ffi"]`) + `save_relay_jni.c` inside the app's own `.so`
    /// via `SaveRelay.useLibrary("<app_lib>")`, with **no** standalone `libsave_relay.so`.
    EmbeddedStaticFfi,
}

/// Violation of `save-relay/docs/android.md` Android artifact rules.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveRelayAndroidArtifactError {
    /// Both `-aarch64-linux-android.aar` and `-aarch64-linux-android-java.aar` were included (duplicate classes & `.so`).
    BothKotlinAndJavaAarPresent,
    /// Standalone `libsave_relay.so` was shipped alongside `libsave_relay.a` static embedding.
    DuplicateStandaloneSoWithEmbeddedStaticlib,
}

/// Validates a list of Android dependency/library filenames against `save-relay/docs/android.md`.
///
/// Enforces:
/// 1. Pick `save-relay-<ver>-aarch64-linux-android.aar` **OR** `-java.aar`, **never both**.
/// 2. When `embeds_static_save_relay` is `true` (`features = ["ffi"]` linked into `liboot_launcher.so`),
///    never bundle a second standalone `libsave_relay.so`.
pub fn validate_save_relay_android_artifacts(
    artifact_names: &[&str],
    embeds_static_save_relay: bool,
) -> Result<Option<SaveRelayAndroidPackaging>, SaveRelayAndroidArtifactError> {
    let mut has_kotlin_aar = false;
    let mut has_java_aar = false;
    let mut has_standalone_so = false;

    for raw in artifact_names {
        let lower = raw.trim().to_ascii_lowercase();
        let file = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
        if file.starts_with("save-relay-") && file.ends_with("-aarch64-linux-android-java.aar") {
            has_java_aar = true;
        } else if file.starts_with("save-relay-") && file.ends_with("-aarch64-linux-android.aar") {
            has_kotlin_aar = true;
        } else if file == "libsave_relay.so" {
            has_standalone_so = true;
        }
    }

    if has_kotlin_aar && has_java_aar {
        return Err(SaveRelayAndroidArtifactError::BothKotlinAndJavaAarPresent);
    }
    if embeds_static_save_relay && (has_standalone_so || has_kotlin_aar || has_java_aar) {
        return Err(SaveRelayAndroidArtifactError::DuplicateStandaloneSoWithEmbeddedStaticlib);
    }

    if embeds_static_save_relay {
        Ok(Some(SaveRelayAndroidPackaging::EmbeddedStaticFfi))
    } else if has_kotlin_aar {
        Ok(Some(SaveRelayAndroidPackaging::KotlinAar))
    } else if has_java_aar {
        Ok(Some(SaveRelayAndroidPackaging::JavaAar))
    } else {
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn op(word_count: u16, opcode: u16) -> u32 {
        ((word_count as u32) << 16) | (opcode as u32)
    }

    #[test]
    fn sa1_strips_dead_mali_caps_and_injects_write_without_format() {
        // Minimal SPIR-V 1.3 compute shader declaring dead Float64 + ImageMSArray and writing an Unknown-format image.
        let spv = vec![
            SPIRV_MAGIC,
            0x0001_0300,
            0,
            10,
            0,
            op(2, OP_CAPABILITY),
            1, // Shader
            op(2, OP_CAPABILITY),
            CAP_FLOAT64,
            op(2, OP_CAPABILITY),
            CAP_IMAGE_MS_ARRAY,
            op(4, OP_ENTRY_POINT),
            5, // GLCompute
            1,
            u32::from_le_bytes(*b"main") & 0x00FF_FFFF, // "mai\0"
            op(9, OP_TYPE_IMAGE),
            2, // Result id
            3, // Sampled type
            1, // 2D
            0,
            0,
            0,
            2, // Storage
            0, // ImageFormat::Unknown
            op(4, OP_VARIABLE),
            2,
            4,
            1, // UniformConstant
            op(4, OP_IMAGE_WRITE),
            4,
            5,
            6,
        ];
        let report =
            audit_and_sanitize_mali_spirv(&spv, &MaliSpirvDeviceCaps::stock_arm_mali()).unwrap();
        assert_eq!(report.stripped_declarations, 2);
        assert!(report.injected_write_without_format);
        assert!(!report.words.windows(2).any(|w| {
            w[0] == op(2, OP_CAPABILITY) && (w[1] == CAP_FLOAT64 || w[1] == CAP_IMAGE_MS_ARRAY)
        }));
        assert!(report.words.windows(2).any(|w| {
            w[0] == op(2, OP_CAPABILITY) && w[1] == CAP_STORAGE_IMAGE_WRITE_WITHOUT_FORMAT
        }));
    }

    #[test]
    fn sa1_rejects_private_var_in_pre_1_4_entrypoint_and_vertex_subgroups() {
        let pre_1_4_private = vec![
            SPIRV_MAGIC,
            0x0001_0300,
            0,
            10,
            0,
            op(2, OP_CAPABILITY),
            1,
            op(5, OP_ENTRY_POINT),
            5,
            1,
            u32::from_le_bytes([b'm', b'a', b'i', 0]),
            7, // Private var illegally in SPIR-V 1.3 OpEntryPoint
            op(4, OP_VARIABLE),
            2,
            7,
            STORAGE_CLASS_PRIVATE,
        ];
        assert_eq!(
            audit_and_sanitize_mali_spirv(&pre_1_4_private, &MaliSpirvDeviceCaps::stock_arm_mali()),
            Err(MaliSpirvError::EntryPointListsPrivateBefore14)
        );

        let vs_subgroup = vec![
            SPIRV_MAGIC,
            0x0001_0500,
            0,
            10,
            0,
            op(2, OP_CAPABILITY),
            CAP_GROUP_NON_UNIFORM_VOTE,
            op(4, OP_ENTRY_POINT),
            EXEC_MODEL_VERTEX,
            1,
            u32::from_le_bytes([b'v', b's', 0, 0]),
        ];
        assert_eq!(
            audit_and_sanitize_mali_spirv(&vs_subgroup, &MaliSpirvDeviceCaps::stock_arm_mali()),
            Err(MaliSpirvError::UnsupportedVertexSubgroup)
        );
    }

    #[test]
    fn sa2_to_sa7_policies_and_save_relay_aar_exclusivity_hold() {
        // SA2: sub-integer D16_UNORM EQUAL depth bias triggers matched FP32 nudge on Arm Mali.
        assert!(matches!(
            evaluate_mali_d16_depth_bias(ARM_MALI_VENDOR_ID, true, true, 0.2),
            MaliD16DepthBiasAction::UseMatchedSpirvFp32Nudge {
                differentiate_pre_raster_key: true,
                ..
            }
        ));
        assert_eq!(
            evaluate_mali_d16_depth_bias(0x5143, true, true, 0.2),
            MaliD16DepthBiasAction::KeepDynamicDepthBias
        );

        // SA3: 32-byte unaligned RW SSBO with size=0 clamps to pool bound and uses GPU copy + writeback.
        let stage = plan_mali_ssbo_binding(96, 0, 4096, 64, true);
        assert_eq!(stage.aligned_offset, 64);
        assert_eq!(stage.intra_block_offset, 32);
        assert_eq!(stage.effective_size, 4096);
        assert!(stage.requires_gpu_copy_stage);
        assert!(stage.requires_gpu_writeback);

        // SA4, SA5, SA6: Mali defaults UNWRITTEN_MASK=true, UB_RENAME=true, FRAME_LAG=false, CPU BC=true.
        let tbdr = MaliTbdrPolicy::for_device(ARM_MALI_VENDOR_ID, false);
        assert!(tbdr.mask_unwritten_mrt_targets);
        assert!(tbdr.ubo_snapshot_rename);
        assert!(!tbdr.mprotect_page_guard_frame_lag);
        assert!(tbdr.cpu_bc_texture_decode);

        // SA7: FUSE 0660/2770 fails app-UID readability; chmod a+rX (0644/0755) passes.
        assert!(!fuse_mode_readable_by_app_uid(0o660, false));
        assert!(!fuse_mode_readable_by_app_uid(0o2770, true));
        assert!(fuse_mode_readable_by_app_uid(0o644, false));
        assert!(fuse_mode_readable_by_app_uid(0o755, true));
        assert_eq!(
            choose_android_presenter(ARM_MALI_VENDOR_ID, false),
            AndroidPresenterMode::NativeWindowSwapchainFallback
        );

        // save-relay docs/android.md: Kotlin AAR XOR Java AAR, never both, never duplicate .so with static FFI.
        assert_eq!(
            validate_save_relay_android_artifacts(
                &["libs/save-relay-1.0.0-rc.5-aarch64-linux-android.aar"],
                false,
            ),
            Ok(Some(SaveRelayAndroidPackaging::KotlinAar))
        );
        assert_eq!(
            validate_save_relay_android_artifacts(
                &["libs/save-relay-1.0.0-rc.5-aarch64-linux-android-java.aar"],
                false,
            ),
            Ok(Some(SaveRelayAndroidPackaging::JavaAar))
        );
        assert_eq!(
            validate_save_relay_android_artifacts(
                &[
                    "libs/save-relay-1.0.0-rc.5-aarch64-linux-android.aar",
                    "libs/save-relay-1.0.0-rc.5-aarch64-linux-android-java.aar",
                ],
                false,
            ),
            Err(SaveRelayAndroidArtifactError::BothKotlinAndJavaAarPresent)
        );
        assert_eq!(
            validate_save_relay_android_artifacts(&["lib/arm64-v8a/libsave_relay.so"], true),
            Err(SaveRelayAndroidArtifactError::DuplicateStandaloneSoWithEmbeddedStaticlib)
        );
        assert_eq!(
            validate_save_relay_android_artifacts(&["lib/arm64-v8a/liboot_launcher.so"], true),
            Ok(Some(SaveRelayAndroidPackaging::EmbeddedStaticFfi))
        );
    }
}
