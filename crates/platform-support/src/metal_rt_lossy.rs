// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
// Copyright (c) 2026 seedds
// Adapted from RedSolos/ocarina dm/gfx/nvn/nvn_mtl.m (and test dm/gfx/tests/t_rt_lossy.m) at
// commit af07b1df5bdb8aeff76c8bcfd816be4295d5e06f. See licenses/nxnative-MIT.txt.
//! Apple Silicon Metal render-target lossy compression eligibility policy (`#416`).
//!
//! Pure-Rust port of the `rt_lossy_apply` guard behind `DM_NVN_RT_LOSSY=1` (off by default).
//! Only color render targets on Apple GPU family 8+ with private storage, GPU-optimized
//! contents enabled, no shader-write/atomic/pixel-format-view usage, non-1D/buffer texture
//! types, non-family/pool heap placement, and one of the 8 measured pixel formats are
//! approved for `MTLTextureCompressionTypeLossy`.
//!
//! Metal asserts on unsupported formats instead of returning `nil`, so every check fails
//! closed with a specific [`RtLossyRejection`] reason.

use std::fmt;

/// Environment variable that opts in to Metal render-target lossy compression (`"1"`).
pub const RT_LOSSY_ENV_VAR: &str = "DM_NVN_RT_LOSSY";

/// Metal texture usage bitmask constants mirroring `MTLTextureUsage`.
pub mod usage {
    /// Texture may be used as a render-target attachment (`MTLTextureUsageRenderTarget`).
    pub const RENDER_TARGET: u32 = 1 << 2;
    /// Texture may be written from a shader (`MTLTextureUsageShaderWrite`).
    pub const SHADER_WRITE: u32 = 1 << 1;
    /// Texture may be accessed with shader atomics (`MTLTextureUsageShaderAtomic`).
    pub const SHADER_ATOMIC: u32 = 1 << 5;
    /// Texture may be reinterpreted with a different pixel format view (`MTLTextureUsagePixelFormatView`).
    pub const PIXEL_FORMAT_VIEW: u32 = 1 << 4;
}

/// Subset of Metal texture dimensions relevant to lossy compression eligibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MetalTextureKind {
    /// `MTLTextureType1D`.
    Type1D,
    /// `MTLTextureType1DArray`.
    Type1DArray,
    /// `MTLTextureType2D`.
    Type2D,
    /// `MTLTextureType2DArray`.
    Type2DArray,
    /// `MTLTextureType2DMultisample`.
    Type2DMultisample,
    /// `MTLTextureTypeCube`.
    TypeCube,
    /// `MTLTextureTypeCubeArray`.
    TypeCubeArray,
    /// `MTLTextureType3D`.
    Type3D,
    /// `MTLTextureTypeTextureBuffer`.
    TypeTextureBuffer,
}

/// Subset of Metal storage modes relevant to lossy compression eligibility.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MetalStorageMode {
    /// `MTLStorageModeShared`.
    Shared,
    /// `MTLStorageModeManaged`.
    Managed,
    /// `MTLStorageModePrivate`.
    Private,
    /// `MTLStorageModeMemoryless`.
    Memoryless,
}

/// Metal pixel formats evaluated by the lossy render-target compression allowlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MetalPixelFormat {
    /// `MTLPixelFormatR8Unorm` (approved on Apple8+).
    R8Unorm,
    /// `MTLPixelFormatR32Float` (approved on Apple8+).
    R32Float,
    /// `MTLPixelFormatRG16Float` (approved on Apple8+).
    RG16Float,
    /// `MTLPixelFormatRGBA8Unorm` (approved on Apple8+).
    RGBA8Unorm,
    /// `MTLPixelFormatRGBA8Unorm_sRGB` (approved on Apple8+).
    RGBA8UnormSrgb,
    /// `MTLPixelFormatBGRA8Unorm` (approved on Apple8+).
    BGRA8Unorm,
    /// `MTLPixelFormatRGB10A2Unorm` (approved on Apple8+).
    RGB10A2Unorm,
    /// `MTLPixelFormatRGBA16Float` (approved on Apple8+).
    RGBA16Float,
    /// `MTLPixelFormatRG11B10Float` (rejected).
    RG11B10Float,
    /// `MTLPixelFormatDepth32Float` (rejected).
    Depth32Float,
    /// `MTLPixelFormatBC1_RGBA` (rejected).
    BC1Rgba,
    /// `MTLPixelFormatASTC_4x4_LDR` (rejected).
    Astc4x4Ldr,
    /// Any other Metal pixel format outside the measured 8-format allowlist (rejected).
    Other(u32),
}

impl MetalPixelFormat {
    /// Returns `true` if the pixel format is in the 8-format allowlist measured on Apple8+.
    #[must_use]
    pub const fn supports_lossy_rt(self) -> bool {
        matches!(
            self,
            Self::R8Unorm
                | Self::R32Float
                | Self::RG16Float
                | Self::RGBA8Unorm
                | Self::RGBA8UnormSrgb
                | Self::BGRA8Unorm
                | Self::RGB10A2Unorm
                | Self::RGBA16Float
        )
    }
}

/// Hardware and descriptor inputs for [`evaluate_rt_lossy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtLossyDescriptor {
    /// Whether `DM_NVN_RT_LOSSY` opt-in is enabled (default `false`).
    pub enabled: bool,
    /// Whether the active Metal device supports `MTLGPUFamilyApple8` or newer.
    pub apple8_or_newer: bool,
    /// Texture storage mode (`MTLStorageMode`).
    pub storage_mode: MetalStorageMode,
    /// `MTLTextureDescriptor.allowGPUOptimizedContents`.
    pub allow_gpu_optimized_contents: bool,
    /// `MTLTextureUsage` bitmask.
    pub usage_bits: u32,
    /// Texture dimensionality (`MTLTextureType`).
    pub texture_kind: MetalTextureKind,
    /// Texture pixel format (`MTLPixelFormat`).
    pub pixel_format: MetalPixelFormat,
    /// Whether the texture is placed in a shared family/pool heap (uncompressed).
    pub in_family_pool_heap: bool,
    /// Whether the texture will be CPU-readback or staged back to host memory.
    pub cpu_readback: bool,
    /// Whether the texture is a multisample resolve hazard (`sample_count > 1`).
    pub multisample_resolve: bool,
}

/// Reason a texture descriptor was rejected for lossy render-target compression.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RtLossyRejection {
    /// `DM_NVN_RT_LOSSY` is disabled.
    Disabled,
    /// Active Metal GPU does not support `MTLGPUFamilyApple8`.
    RequiresApple8OrNewer,
    /// Storage mode is not `MTLStorageModePrivate`.
    NonPrivateStorage,
    /// `allowGPUOptimizedContents` is `false`.
    GpuOptimizedContentsDisabled,
    /// Texture lacks `MTLTextureUsageRenderTarget`.
    NotRenderTarget,
    /// Texture carries `MTLTextureUsageShaderWrite`.
    ShaderWriteHazard,
    /// Texture carries `MTLTextureUsageShaderAtomic`.
    ShaderAtomicHazard,
    /// Texture carries `MTLTextureUsagePixelFormatView`.
    PixelFormatViewHazard,
    /// Texture type is 1D, 1D-array, or texture buffer.
    UnsupportedTextureKind(MetalTextureKind),
    /// Texture is placed in a shared family/pool heap.
    FamilyPoolHeap,
    /// Texture requires CPU readback.
    CpuReadbackHazard,
    /// Texture is a multisample resolve target.
    MultisampleResolveHazard,
    /// Pixel format is not in the measured 8-format Apple8+ allowlist.
    UnsupportedPixelFormat(MetalPixelFormat),
}

impl fmt::Display for RtLossyRejection {
    /// Formats a path-free diagnostic explaining why lossy RT compression was skipped (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Disabled => f.write_str("lossy render-target compression is disabled"),
            Self::RequiresApple8OrNewer => {
                f.write_str("lossy render-target compression requires MTLGPUFamilyApple8 or newer")
            }
            Self::NonPrivateStorage => {
                f.write_str("lossy render-target compression requires private storage mode")
            }
            Self::GpuOptimizedContentsDisabled => {
                f.write_str("lossy render-target compression requires allowGPUOptimizedContents")
            }
            Self::NotRenderTarget => {
                f.write_str("lossy render-target compression requires render-target usage")
            }
            Self::ShaderWriteHazard => {
                f.write_str("lossy render-target compression rejects shader-write textures")
            }
            Self::ShaderAtomicHazard => {
                f.write_str("lossy render-target compression rejects shader-atomic textures")
            }
            Self::PixelFormatViewHazard => {
                f.write_str("lossy render-target compression rejects pixel-format-view textures")
            }
            Self::UnsupportedTextureKind(kind) => {
                write!(
                    f,
                    "lossy render-target compression rejects texture kind {kind:?}"
                )
            }
            Self::FamilyPoolHeap => {
                f.write_str("lossy render-target compression rejects shared family/pool heaps")
            }
            Self::CpuReadbackHazard => {
                f.write_str("lossy render-target compression rejects CPU readback targets")
            }
            Self::MultisampleResolveHazard => {
                f.write_str("lossy render-target compression rejects multisample resolve targets")
            }
            Self::UnsupportedPixelFormat(fmt) => {
                write!(
                    f,
                    "lossy render-target compression rejects pixel format {fmt:?}"
                )
            }
        }
    }
}

/// Evaluates whether a `DM_NVN_RT_LOSSY` environment value enables lossy compression.
///
/// Matches the donor rule: enabled only when the parsed integer value is strictly positive.
#[must_use]
pub fn is_rt_lossy_enabled(env_value: Option<&str>) -> bool {
    env_value
        .map(str::trim)
        .and_then(|s| s.parse::<i64>().ok())
        .is_some_and(|v| v > 0)
}

/// Evaluates whether `desc` is eligible for `MTLTextureCompressionTypeLossy`.
///
/// Returns `Ok(())` only when every safety, device-family, storage, usage, texture-type,
/// heap, hazard, and pixel-format check passes.
pub fn evaluate_rt_lossy(desc: &RtLossyDescriptor) -> Result<(), RtLossyRejection> {
    if !desc.enabled {
        return Err(RtLossyRejection::Disabled);
    }
    if !desc.apple8_or_newer {
        return Err(RtLossyRejection::RequiresApple8OrNewer);
    }
    if desc.storage_mode != MetalStorageMode::Private {
        return Err(RtLossyRejection::NonPrivateStorage);
    }
    if !desc.allow_gpu_optimized_contents {
        return Err(RtLossyRejection::GpuOptimizedContentsDisabled);
    }
    if desc.usage_bits & usage::RENDER_TARGET == 0 {
        return Err(RtLossyRejection::NotRenderTarget);
    }
    if desc.usage_bits & usage::SHADER_WRITE != 0 {
        return Err(RtLossyRejection::ShaderWriteHazard);
    }
    if desc.usage_bits & usage::SHADER_ATOMIC != 0 {
        return Err(RtLossyRejection::ShaderAtomicHazard);
    }
    if desc.usage_bits & usage::PIXEL_FORMAT_VIEW != 0 {
        return Err(RtLossyRejection::PixelFormatViewHazard);
    }
    if matches!(
        desc.texture_kind,
        MetalTextureKind::Type1D
            | MetalTextureKind::Type1DArray
            | MetalTextureKind::TypeTextureBuffer
    ) {
        return Err(RtLossyRejection::UnsupportedTextureKind(desc.texture_kind));
    }
    if desc.in_family_pool_heap {
        return Err(RtLossyRejection::FamilyPoolHeap);
    }
    if desc.cpu_readback {
        return Err(RtLossyRejection::CpuReadbackHazard);
    }
    if desc.multisample_resolve || desc.texture_kind == MetalTextureKind::Type2DMultisample {
        return Err(RtLossyRejection::MultisampleResolveHazard);
    }
    if !desc.pixel_format.supports_lossy_rt() {
        return Err(RtLossyRejection::UnsupportedPixelFormat(desc.pixel_format));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eligible_desc() -> RtLossyDescriptor {
        RtLossyDescriptor {
            enabled: true,
            apple8_or_newer: true,
            storage_mode: MetalStorageMode::Private,
            allow_gpu_optimized_contents: true,
            usage_bits: usage::RENDER_TARGET,
            texture_kind: MetalTextureKind::Type2D,
            pixel_format: MetalPixelFormat::RGBA8Unorm,
            in_family_pool_heap: false,
            cpu_readback: false,
            multisample_resolve: false,
        }
    }

    #[test]
    fn env_opt_in_is_off_by_default_and_requires_positive_integer() {
        assert!(!is_rt_lossy_enabled(None));
        assert!(!is_rt_lossy_enabled(Some("")));
        assert!(!is_rt_lossy_enabled(Some("0")));
        assert!(!is_rt_lossy_enabled(Some("-1")));
        assert!(!is_rt_lossy_enabled(Some("true")));
        assert!(is_rt_lossy_enabled(Some("1")));
        assert!(is_rt_lossy_enabled(Some(" 2 ")));
    }

    #[test]
    fn approves_all_eight_measured_formats_on_eligible_apple8_render_targets() {
        let allowed = [
            MetalPixelFormat::R8Unorm,
            MetalPixelFormat::R32Float,
            MetalPixelFormat::RG16Float,
            MetalPixelFormat::RGBA8Unorm,
            MetalPixelFormat::RGBA8UnormSrgb,
            MetalPixelFormat::BGRA8Unorm,
            MetalPixelFormat::RGB10A2Unorm,
            MetalPixelFormat::RGBA16Float,
        ];
        for fmt in allowed {
            let mut desc = eligible_desc();
            desc.pixel_format = fmt;
            assert_eq!(evaluate_rt_lossy(&desc), Ok(()), "expected {fmt:?} allowed");
        }
    }

    #[test]
    fn rejects_excluded_formats_and_unknown_formats() {
        let rejected = [
            MetalPixelFormat::BC1Rgba,
            MetalPixelFormat::Astc4x4Ldr,
            MetalPixelFormat::RG11B10Float,
            MetalPixelFormat::Depth32Float,
            MetalPixelFormat::Other(999),
        ];
        for fmt in rejected {
            let mut desc = eligible_desc();
            desc.pixel_format = fmt;
            assert_eq!(
                evaluate_rt_lossy(&desc),
                Err(RtLossyRejection::UnsupportedPixelFormat(fmt))
            );
        }
    }

    #[test]
    fn rejects_device_storage_usage_type_heap_and_hazard_violations() {
        let mut d = eligible_desc();
        d.enabled = false;
        assert_eq!(evaluate_rt_lossy(&d), Err(RtLossyRejection::Disabled));

        let mut d = eligible_desc();
        d.apple8_or_newer = false;
        assert_eq!(
            evaluate_rt_lossy(&d),
            Err(RtLossyRejection::RequiresApple8OrNewer)
        );

        let mut d = eligible_desc();
        d.storage_mode = MetalStorageMode::Shared;
        assert_eq!(
            evaluate_rt_lossy(&d),
            Err(RtLossyRejection::NonPrivateStorage)
        );

        let mut d = eligible_desc();
        d.allow_gpu_optimized_contents = false;
        assert_eq!(
            evaluate_rt_lossy(&d),
            Err(RtLossyRejection::GpuOptimizedContentsDisabled)
        );

        let mut d = eligible_desc();
        d.usage_bits = 0;
        assert_eq!(
            evaluate_rt_lossy(&d),
            Err(RtLossyRejection::NotRenderTarget)
        );

        let mut d = eligible_desc();
        d.usage_bits = usage::RENDER_TARGET | usage::SHADER_WRITE;
        assert_eq!(
            evaluate_rt_lossy(&d),
            Err(RtLossyRejection::ShaderWriteHazard)
        );

        let mut d = eligible_desc();
        d.usage_bits = usage::RENDER_TARGET | usage::SHADER_ATOMIC;
        assert_eq!(
            evaluate_rt_lossy(&d),
            Err(RtLossyRejection::ShaderAtomicHazard)
        );

        let mut d = eligible_desc();
        d.usage_bits = usage::RENDER_TARGET | usage::PIXEL_FORMAT_VIEW;
        assert_eq!(
            evaluate_rt_lossy(&d),
            Err(RtLossyRejection::PixelFormatViewHazard)
        );

        for kind in [
            MetalTextureKind::Type1D,
            MetalTextureKind::Type1DArray,
            MetalTextureKind::TypeTextureBuffer,
        ] {
            let mut d = eligible_desc();
            d.texture_kind = kind;
            assert_eq!(
                evaluate_rt_lossy(&d),
                Err(RtLossyRejection::UnsupportedTextureKind(kind))
            );
        }

        let mut d = eligible_desc();
        d.in_family_pool_heap = true;
        assert_eq!(evaluate_rt_lossy(&d), Err(RtLossyRejection::FamilyPoolHeap));

        let mut d = eligible_desc();
        d.cpu_readback = true;
        assert_eq!(
            evaluate_rt_lossy(&d),
            Err(RtLossyRejection::CpuReadbackHazard)
        );

        let mut d = eligible_desc();
        d.multisample_resolve = true;
        assert_eq!(
            evaluate_rt_lossy(&d),
            Err(RtLossyRejection::MultisampleResolveHazard)
        );

        let mut d = eligible_desc();
        d.texture_kind = MetalTextureKind::Type2DMultisample;
        assert_eq!(
            evaluate_rt_lossy(&d),
            Err(RtLossyRejection::MultisampleResolveHazard)
        );
    }
}
