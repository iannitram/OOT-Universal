// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Vulkan GPU vendor/device/driver facts, cooperative-matrix shape selection, and non-OOM
//! pipeline-creation optimizer-disable retry policy (`#169`, `#423`).
//!
//! Combines two license-compatible adaptations inside `oot-platform-support` (`GPL-3.0-only`):
//! - **GPU facts & cooperative-matrix shape picker (`MIT`)**: adapted from
//!   `iannitram/universal-libs` `crates/universal-core/src/gpu.rs` (`v0.4.0` @
//!   `b9766eba18fad132cf24f34225b66f62abd141dc`, commits
//!   `b2cba8ec484b684352a00e9bf7992b047d65a75f` and
//!   `21b26fc9fc6758dd2d6a6f5514874ec5f24599d3`),
//!   `Copyright (c) 2026 iannitram` and `universal-libs` contributors. See
//!   `crates/platform-support/licenses/universal-libs-MIT.txt`.
//! - **Vulkan pipeline non-OOM optimizer-disable retry policy (`GPL-3.0`)**: adapted from
//!   `pixl27/ProjectReLink` `gpu/vk/vk_draw.cpp` @
//!   `81cd7fda540e3465b7228b7c5c29c3ee91744a35`,
//!   `Copyright (c) 2026 ProjectReLink contributors`.
//!
//! Pure `std` and Vulkan-header-free: callers pass integer identifiers reported by
//! `VkPhysicalDeviceProperties`, `VkPhysicalDeviceDriverProperties`,
//! `vkGetPhysicalDeviceCooperativeMatrixPropertiesKHR`, and `vkCreate*Pipelines` so every
//! classification and retry rule is deterministic and host-testable without a GPU.

/// PCI vendor identifier of AMD (`0x1002`).
pub const VENDOR_AMD: u32 = 0x1002;
/// PCI vendor identifier of NVIDIA (`0x10DE`).
pub const VENDOR_NVIDIA: u32 = 0x10DE;
/// PCI vendor identifier of Intel (`0x8086`).
pub const VENDOR_INTEL: u32 = 0x8086;
/// PCI vendor identifier of Arm Mali GPUs (`0x13B5`).
pub const VENDOR_ARM: u32 = 0x13B5;
/// PCI vendor identifier reported by Qualcomm for Adreno GPUs (`0x5143`).
pub const VENDOR_QUALCOMM: u32 = 0x5143;
/// PCI vendor identifier of Apple Silicon GPUs (`0x106B`).
pub const VENDOR_APPLE: u32 = 0x106B;

/// Hardware GPU vendor decoded from `VkPhysicalDeviceProperties::vendorID`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Vendor {
    /// AMD (`0x1002`).
    Amd,
    /// NVIDIA (`0x10DE`).
    Nvidia,
    /// Intel (`0x8086`).
    Intel,
    /// Arm (`0x13B5`).
    Arm,
    /// Qualcomm (`0x5143`).
    Qualcomm,
    /// Apple (`0x106B`).
    Apple,
    /// Any other PCI vendor ID or Khronos `VkVendorId` (`0x10000` and above).
    Other(u32),
}

impl Vendor {
    /// Decodes a `VkPhysicalDeviceProperties::vendorID` integer into [`Vendor`].
    #[must_use]
    pub const fn from_pci(id: u32) -> Self {
        match id {
            VENDOR_AMD => Self::Amd,
            VENDOR_NVIDIA => Self::Nvidia,
            VENDOR_INTEL => Self::Intel,
            VENDOR_ARM => Self::Arm,
            VENDOR_QUALCOMM => Self::Qualcomm,
            VENDOR_APPLE => Self::Apple,
            other => Self::Other(other),
        }
    }

    /// Returns the raw `vendorID` represented by this [`Vendor`].
    #[must_use]
    pub const fn pci_id(self) -> u32 {
        match self {
            Self::Amd => VENDOR_AMD,
            Self::Nvidia => VENDOR_NVIDIA,
            Self::Intel => VENDOR_INTEL,
            Self::Arm => VENDOR_ARM,
            Self::Qualcomm => VENDOR_QUALCOMM,
            Self::Apple => VENDOR_APPLE,
            Self::Other(id) => id,
        }
    }
}

/// `VK_PHYSICAL_DEVICE_TYPE_OTHER` (`0`).
pub const DEVICE_TYPE_OTHER: i32 = 0;
/// `VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU` (`1`).
pub const DEVICE_TYPE_INTEGRATED_GPU: i32 = 1;
/// `VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU` (`2`).
pub const DEVICE_TYPE_DISCRETE_GPU: i32 = 2;
/// `VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU` (`3`).
pub const DEVICE_TYPE_VIRTUAL_GPU: i32 = 3;
/// `VK_PHYSICAL_DEVICE_TYPE_CPU` (`4`).
pub const DEVICE_TYPE_CPU: i32 = 4;

/// Decoded `VkPhysicalDeviceType` reported by Vulkan (`VK_HEADER_VERSION` 363).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceType {
    /// `VK_PHYSICAL_DEVICE_TYPE_OTHER` (`0`).
    Other,
    /// `VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU` (`1`).
    IntegratedGpu,
    /// `VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU` (`2`).
    DiscreteGpu,
    /// `VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU` (`3`).
    VirtualGpu,
    /// `VK_PHYSICAL_DEVICE_TYPE_CPU` (`4`).
    Cpu,
    /// Value not named by `vulkan_core.h` 1.4.363.
    Unknown(i32),
}

impl DeviceType {
    /// Maps a raw `VkPhysicalDeviceType` value into [`DeviceType`].
    #[must_use]
    pub const fn from_vk(v: i32) -> Self {
        match v {
            DEVICE_TYPE_OTHER => Self::Other,
            DEVICE_TYPE_INTEGRATED_GPU => Self::IntegratedGpu,
            DEVICE_TYPE_DISCRETE_GPU => Self::DiscreteGpu,
            DEVICE_TYPE_VIRTUAL_GPU => Self::VirtualGpu,
            DEVICE_TYPE_CPU => Self::Cpu,
            other => Self::Unknown(other),
        }
    }
}

/// Decoded `VkDriverId` covering every named driver in Khronos `vulkan_core.h` `1.4.363`
/// (`1..=30`, excluding reserved `31`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DriverFamily {
    /// `VK_DRIVER_ID_AMD_PROPRIETARY` (`1`).
    AmdProprietary,
    /// `VK_DRIVER_ID_AMD_OPEN_SOURCE` (`2`, AMDVLK).
    AmdOpenSource,
    /// `VK_DRIVER_ID_MESA_RADV` (`3`).
    MesaRadv,
    /// `VK_DRIVER_ID_NVIDIA_PROPRIETARY` (`4`).
    NvidiaProprietary,
    /// `VK_DRIVER_ID_INTEL_PROPRIETARY_WINDOWS` (`5`).
    IntelProprietaryWindows,
    /// `VK_DRIVER_ID_INTEL_OPEN_SOURCE_MESA` (`6`, ANV).
    IntelOpenSourceMesa,
    /// `VK_DRIVER_ID_IMAGINATION_PROPRIETARY` (`7`).
    ImaginationProprietary,
    /// `VK_DRIVER_ID_QUALCOMM_PROPRIETARY` (`8`).
    QualcommProprietary,
    /// `VK_DRIVER_ID_ARM_PROPRIETARY` (`9`).
    ArmProprietary,
    /// `VK_DRIVER_ID_GOOGLE_SWIFTSHADER` (`10`).
    GoogleSwiftshader,
    /// `VK_DRIVER_ID_GGP_PROPRIETARY` (`11`).
    GgpProprietary,
    /// `VK_DRIVER_ID_BROADCOM_PROPRIETARY` (`12`).
    BroadcomProprietary,
    /// `VK_DRIVER_ID_MESA_LLVMPIPE` (`13`).
    MesaLlvmpipe,
    /// `VK_DRIVER_ID_MOLTENVK` (`14`).
    MoltenVk,
    /// `VK_DRIVER_ID_COREAVI_PROPRIETARY` (`15`).
    CoreaviProprietary,
    /// `VK_DRIVER_ID_JUICE_PROPRIETARY` (`16`).
    JuiceProprietary,
    /// `VK_DRIVER_ID_VERISILICON_PROPRIETARY` (`17`).
    VerisiliconProprietary,
    /// `VK_DRIVER_ID_MESA_TURNIP` (`18`).
    MesaTurnip,
    /// `VK_DRIVER_ID_MESA_V3DV` (`19`).
    MesaV3dv,
    /// `VK_DRIVER_ID_MESA_PANVK` (`20`).
    MesaPanvk,
    /// `VK_DRIVER_ID_SAMSUNG_PROPRIETARY` (`21`).
    SamsungProprietary,
    /// `VK_DRIVER_ID_MESA_VENUS` (`22`).
    MesaVenus,
    /// `VK_DRIVER_ID_MESA_DOZEN` (`23`).
    MesaDozen,
    /// `VK_DRIVER_ID_MESA_NVK` (`24`).
    MesaNvk,
    /// `VK_DRIVER_ID_IMAGINATION_OPEN_SOURCE_MESA` (`25`).
    ImaginationOpenSourceMesa,
    /// `VK_DRIVER_ID_MESA_HONEYKRISP` (`26`).
    MesaHoneykrisp,
    /// `VK_DRIVER_ID_VULKAN_SC_EMULATION_ON_VULKAN` (`27`).
    VulkanScEmulationOnVulkan,
    /// `VK_DRIVER_ID_MESA_KOSMICKRISP` (`28`).
    MesaKosmickrisp,
    /// `VK_DRIVER_ID_MESA_GFXSTREAM` (`29`).
    MesaGfxstream,
    /// `VK_DRIVER_ID_APE_SOFT` (`30`).
    ApeSoft,
    /// `0` (not queried), reserved `31`, or an identifier added by a newer Vulkan header.
    Unknown(i32),
}

const DRIVER_IDS: [(i32, DriverFamily); 30] = [
    (1, DriverFamily::AmdProprietary),
    (2, DriverFamily::AmdOpenSource),
    (3, DriverFamily::MesaRadv),
    (4, DriverFamily::NvidiaProprietary),
    (5, DriverFamily::IntelProprietaryWindows),
    (6, DriverFamily::IntelOpenSourceMesa),
    (7, DriverFamily::ImaginationProprietary),
    (8, DriverFamily::QualcommProprietary),
    (9, DriverFamily::ArmProprietary),
    (10, DriverFamily::GoogleSwiftshader),
    (11, DriverFamily::GgpProprietary),
    (12, DriverFamily::BroadcomProprietary),
    (13, DriverFamily::MesaLlvmpipe),
    (14, DriverFamily::MoltenVk),
    (15, DriverFamily::CoreaviProprietary),
    (16, DriverFamily::JuiceProprietary),
    (17, DriverFamily::VerisiliconProprietary),
    (18, DriverFamily::MesaTurnip),
    (19, DriverFamily::MesaV3dv),
    (20, DriverFamily::MesaPanvk),
    (21, DriverFamily::SamsungProprietary),
    (22, DriverFamily::MesaVenus),
    (23, DriverFamily::MesaDozen),
    (24, DriverFamily::MesaNvk),
    (25, DriverFamily::ImaginationOpenSourceMesa),
    (26, DriverFamily::MesaHoneykrisp),
    (27, DriverFamily::VulkanScEmulationOnVulkan),
    (28, DriverFamily::MesaKosmickrisp),
    (29, DriverFamily::MesaGfxstream),
    (30, DriverFamily::ApeSoft),
];

impl DriverFamily {
    /// Decodes `VkPhysicalDeviceDriverProperties::driverID` into [`DriverFamily`].
    #[must_use]
    pub fn from_vk(v: i32) -> Self {
        DRIVER_IDS
            .iter()
            .find(|(id, _)| *id == v)
            .map_or(Self::Unknown(v), |(_, d)| *d)
    }

    /// Returns the raw `VkDriverId` integer corresponding to this [`DriverFamily`].
    #[must_use]
    pub fn vk_id(self) -> i32 {
        match self {
            Self::Unknown(v) => v,
            known => DRIVER_IDS
                .iter()
                .find(|(_, d)| *d == known)
                .map_or(0, |(id, _)| *id),
        }
    }
}

/// Orthogonal hardware and driver facts used by Vulkan presentation, synchronization, and shader
/// policies without conflating Windows AMD proprietary iGPUs with Linux/SteamOS Mesa RADV APUs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GpuFacts {
    /// Hardware vendor (`vendorID`).
    pub vendor: Vendor,
    /// `true` when `deviceType == VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU`.
    pub integrated: bool,
    /// Active Vulkan driver family (`driverID`).
    pub driver: DriverFamily,
}

/// Classifies raw Vulkan `vendorID`, `deviceType`, and `driverID` (`0` when unqueried) into
/// orthogonal [`GpuFacts`].
#[must_use]
pub fn classify(vendor_id: u32, device_type: i32, driver_id: i32) -> GpuFacts {
    GpuFacts {
        vendor: Vendor::from_pci(vendor_id),
        integrated: DeviceType::from_vk(device_type) == DeviceType::IntegratedGpu,
        driver: DriverFamily::from_vk(driver_id),
    }
}

impl GpuFacts {
    /// Returns `true` for an AMD integrated GPU (APU) regardless of driver (RADV, AMDVLK, or
    /// AMD proprietary).
    #[must_use]
    pub const fn amd_integrated(&self) -> bool {
        matches!(self.vendor, Vendor::Amd) && self.integrated
    }

    /// Returns `true` when Mesa RADV drives this GPU (default on Linux and SteamOS).
    #[must_use]
    pub const fn is_radv(&self) -> bool {
        matches!(self.driver, DriverFamily::MesaRadv)
    }
}

/// Scalar element type (`VkComponentTypeKHR`) of a `VK_KHR_cooperative_matrix` operand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ComponentType {
    /// `VK_COMPONENT_TYPE_FLOAT16_KHR` (`0`).
    F16,
    /// `VK_COMPONENT_TYPE_FLOAT32_KHR` (`1`).
    F32,
    /// `VK_COMPONENT_TYPE_FLOAT64_KHR` (`2`).
    F64,
    /// `VK_COMPONENT_TYPE_SINT8_KHR` (`3`).
    S8,
    /// `VK_COMPONENT_TYPE_SINT16_KHR` (`4`).
    S16,
    /// `VK_COMPONENT_TYPE_SINT32_KHR` (`5`).
    S32,
    /// `VK_COMPONENT_TYPE_SINT64_KHR` (`6`).
    S64,
    /// `VK_COMPONENT_TYPE_UINT8_KHR` (`7`).
    U8,
    /// `VK_COMPONENT_TYPE_UINT16_KHR` (`8`).
    U16,
    /// `VK_COMPONENT_TYPE_UINT32_KHR` (`9`).
    U32,
    /// `VK_COMPONENT_TYPE_UINT64_KHR` (`10`).
    U64,
    /// `VK_COMPONENT_TYPE_BFLOAT16_KHR` (`1000141000`).
    Bf16,
    /// Any other `VkComponentTypeKHR` value.
    Other(i32),
}

impl ComponentType {
    /// Decodes a raw `VkComponentTypeKHR` integer into [`ComponentType`].
    #[must_use]
    pub const fn from_vk(v: i32) -> Self {
        match v {
            0 => Self::F16,
            1 => Self::F32,
            2 => Self::F64,
            3 => Self::S8,
            4 => Self::S16,
            5 => Self::S32,
            6 => Self::S64,
            7 => Self::U8,
            8 => Self::U16,
            9 => Self::U32,
            10 => Self::U64,
            1_000_141_000 => Self::Bf16,
            other => Self::Other(other),
        }
    }
}

/// Dimensions and operand/accumulator component types of one `VkCooperativeMatrixPropertiesKHR`
/// entry (`#169`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CoopShape {
    /// Matrix `M` dimension.
    pub m: u32,
    /// Matrix `N` dimension.
    pub n: u32,
    /// Matrix `K` dimension.
    pub k: u32,
    /// Operand `A` component type.
    pub a_type: ComponentType,
    /// Operand `B` component type.
    pub b_type: ComponentType,
    /// Accumulator `C` component type.
    pub c_type: ComponentType,
    /// Result matrix component type.
    pub result_type: ComponentType,
}

impl CoopShape {
    /// Constructs a cooperative-matrix shape with `f16` `A`/`B` inputs and `acc` for `C`/result.
    #[must_use]
    pub const fn f16_inputs(m: u32, n: u32, k: u32, acc: ComponentType) -> Self {
        Self {
            m,
            n,
            k,
            a_type: ComponentType::F16,
            b_type: ComponentType::F16,
            c_type: acc,
            result_type: acc,
        }
    }
}

/// `16x8x16` all-`f16` cooperative-matrix shape typically exposed on NVIDIA GPUs.
pub const SHAPE_16X8X16_F16: CoopShape = CoopShape::f16_inputs(16, 8, 16, ComponentType::F16);
/// `16x16x16` all-`f16` cooperative-matrix shape listed by AMD RDNA 3 / RDNA 3.5 GPUs under RADV.
pub const SHAPE_16X16X16_F16: CoopShape = CoopShape::f16_inputs(16, 16, 16, ComponentType::F16);

/// Picks the first shape in `wanted` (ordered by caller preference) that appears in `available`.
///
/// Returning `None` ensures a missing hardware shape is logged explicitly rather than silently
/// dropping into slow software cooperative-matrix emulation (`#169`).
#[must_use]
pub fn pick_shape(available: &[CoopShape], wanted: &[CoopShape]) -> Option<CoopShape> {
    wanted.iter().copied().find(|w| available.contains(w))
}

// ---------------------------------------------------------------------------
// Vulkan non-OOM pipeline compiler failure single-retry policy
// Adapted from pixl27/ProjectReLink gpu/vk/vk_draw.cpp @ 81cd7fda540e3465b7228b7c5c29c3ee91744a35
// ---------------------------------------------------------------------------

/// Vulkan `VK_SUCCESS` (`0`).
pub const VK_SUCCESS: i32 = 0;
/// Vulkan `VK_ERROR_OUT_OF_HOST_MEMORY` (`-1`).
pub const VK_ERROR_OUT_OF_HOST_MEMORY: i32 = -1;
/// Vulkan `VK_ERROR_OUT_OF_DEVICE_MEMORY` (`-2`).
pub const VK_ERROR_OUT_OF_DEVICE_MEMORY: i32 = -2;
/// Vulkan `VK_ERROR_UNKNOWN` (`-13`, observed on AMD proprietary shader-optimizer crashes).
pub const VK_ERROR_UNKNOWN: i32 = -13;
/// Vulkan `VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT` (`0x0000_0001`).
pub const VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT: u32 = 0x0000_0001;
/// Maximum number of retry diagnostic messages emitted per pipeline category (`20`).
pub const MAX_PIPELINE_RETRY_LOGS: u32 = 20;

/// Vulkan pipeline build category for optimizer-disable retry diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VkPipelineKind {
    /// Monolithic graphics pipeline (`vkCreateGraphicsPipelines`, `part < 0`).
    Graphics,
    /// Graphics pipeline library part (`vkCreateGraphicsPipelines`, `part >= 0`).
    GraphicsLibrary,
    /// Compute pipeline (`vkCreateComputePipelines`).
    Compute,
}

/// Evaluates whether a failed Vulkan pipeline creation should be retried once without the driver
/// shader optimizer (`VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT`).
///
/// Matches `pixl27/ProjectReLink` `81cd7fda540e3465b7228b7c5c29c3ee91744a35`:
/// - Never retries [`VK_SUCCESS`], [`VK_ERROR_OUT_OF_HOST_MEMORY`], or
///   [`VK_ERROR_OUT_OF_DEVICE_MEMORY`].
/// - Never retries when `current_flags` already sets
///   [`VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT`].
/// - Otherwise returns `Some(current_flags | VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT)`.
#[must_use]
pub const fn pipeline_retry_flags(first_result: i32, current_flags: u32) -> Option<u32> {
    if first_result == VK_SUCCESS
        || first_result == VK_ERROR_OUT_OF_HOST_MEMORY
        || first_result == VK_ERROR_OUT_OF_DEVICE_MEMORY
        || (current_flags & VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT) != 0
    {
        None
    } else {
        Some(current_flags | VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT)
    }
}

/// Outcome of retrying a failed Vulkan pipeline build with
/// [`VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PipelineRetryOutcome {
    /// Pipeline category that failed its optimized build.
    pub kind: VkPipelineKind,
    /// Optional 64-bit shader/program key (`None` for unkeyed compute pipelines).
    pub program_key: Option<u64>,
    /// Initial `VkResult` returned with optimization enabled.
    pub first_result: i32,
    /// Second `VkResult` returned with `VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT`.
    pub retry_result: i32,
}

impl PipelineRetryOutcome {
    /// Returns `true` when the unoptimized retry succeeded (`retry_result == VK_SUCCESS`).
    #[must_use]
    pub const fn succeeded(&self) -> bool {
        self.retry_result == VK_SUCCESS
    }

    /// Formats a strictly host-path-free (`M10`) diagnostic string matching upstream's log wording.
    #[must_use]
    pub fn format_diagnostic(&self) -> String {
        let suffix = if self.succeeded() {
            "made without it"
        } else {
            "not made without it either"
        };
        match (self.kind, self.program_key) {
            (VkPipelineKind::Compute, None) => format!(
                "vk: a compute pipeline failed ({}) with the driver's optimizer: {suffix}",
                self.first_result
            ),
            (VkPipelineKind::Compute, Some(key)) => format!(
                "vk: compute pipeline for {key:016x} failed ({}) with the driver's optimizer: {suffix}",
                self.first_result
            ),
            (VkPipelineKind::GraphicsLibrary, key) => format!(
                "vk: a library of {:016x} failed ({}) with the driver's optimizer: {suffix}",
                key.unwrap_or(0),
                self.first_result
            ),
            (VkPipelineKind::Graphics, key) => format!(
                "vk: graphics pipeline for {:016x} failed ({}) with the driver's optimizer: {suffix}",
                key.unwrap_or(0),
                self.first_result
            ),
        }
    }
}

/// Bounded counter capping pipeline-retry log emission at [`MAX_PIPELINE_RETRY_LOGS`] (`20`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PipelineRetryLogBudget {
    emitted: u32,
}

impl PipelineRetryLogBudget {
    /// Creates a fresh retry log budget with zero emitted messages.
    #[must_use]
    pub const fn new() -> Self {
        Self { emitted: 0 }
    }

    /// Returns the number of retry diagnostics emitted so far.
    #[must_use]
    pub const fn emitted_count(&self) -> u32 {
        self.emitted
    }

    /// Records a retry outcome and returns its formatted diagnostic if still under
    /// [`MAX_PIPELINE_RETRY_LOGS`].
    pub fn record(&mut self, outcome: &PipelineRetryOutcome) -> Option<String> {
        if self.emitted < MAX_PIPELINE_RETRY_LOGS {
            self.emitted += 1;
            Some(outcome.format_diagnostic())
        } else {
            self.emitted = self.emitted.saturating_add(1);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vendor_and_driver_ids_round_trip() {
        for id in [
            VENDOR_AMD,
            VENDOR_NVIDIA,
            VENDOR_INTEL,
            VENDOR_ARM,
            VENDOR_QUALCOMM,
            VENDOR_APPLE,
            0x1_0005,
        ] {
            assert_eq!(Vendor::from_pci(id).pci_id(), id);
        }
        for v in 1..=30 {
            let d = DriverFamily::from_vk(v);
            assert!(!matches!(d, DriverFamily::Unknown(_)), "{v} unnamed");
            assert_eq!(d.vk_id(), v);
        }
        assert_eq!(DriverFamily::from_vk(0), DriverFamily::Unknown(0));
        assert_eq!(DriverFamily::from_vk(31), DriverFamily::Unknown(31));
        assert_eq!(DriverFamily::Unknown(99).vk_id(), 99);
    }

    #[test]
    fn classify_keeps_amd_apu_and_radv_orthogonal() {
        let radv_apu = classify(VENDOR_AMD, DEVICE_TYPE_INTEGRATED_GPU, 3);
        assert!(radv_apu.amd_integrated());
        assert!(radv_apu.is_radv());
        assert_ne!(radv_apu.driver, DriverFamily::AmdProprietary);

        let amd_prop_apu = classify(VENDOR_AMD, DEVICE_TYPE_INTEGRATED_GPU, 1);
        assert!(amd_prop_apu.amd_integrated());
        assert!(!amd_prop_apu.is_radv());

        let turnip = classify(VENDOR_QUALCOMM, DEVICE_TYPE_INTEGRATED_GPU, 18);
        assert_eq!(turnip.driver, DriverFamily::MesaTurnip);
        assert!(!turnip.amd_integrated());
    }

    #[test]
    fn pick_shape_selects_rdna3_16x16x16_or_reports_none() {
        let available = [
            SHAPE_16X16X16_F16,
            CoopShape::f16_inputs(16, 16, 16, ComponentType::F32),
        ];
        let wanted = [SHAPE_16X8X16_F16, SHAPE_16X16X16_F16];
        assert_eq!(pick_shape(&available, &wanted), Some(SHAPE_16X16X16_F16));
        assert_eq!(pick_shape(&[], &wanted), None);
        assert_eq!(ComponentType::from_vk(1_000_141_000), ComponentType::Bf16);
    }

    #[test]
    fn pipeline_retry_skips_success_oom_and_already_unoptimized() {
        assert_eq!(pipeline_retry_flags(VK_SUCCESS, 0), None);
        assert_eq!(pipeline_retry_flags(VK_ERROR_OUT_OF_HOST_MEMORY, 0), None);
        assert_eq!(pipeline_retry_flags(VK_ERROR_OUT_OF_DEVICE_MEMORY, 0), None);
        assert_eq!(
            pipeline_retry_flags(
                VK_ERROR_UNKNOWN,
                VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT
            ),
            None
        );
        assert_eq!(
            pipeline_retry_flags(VK_ERROR_UNKNOWN, 0x4),
            Some(0x4 | VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT)
        );
        assert_eq!(
            pipeline_retry_flags(-77, 0),
            Some(VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT)
        );
    }

    #[test]
    fn retry_log_budget_caps_at_twenty_messages() {
        let mut budget = PipelineRetryLogBudget::new();
        let outcome = PipelineRetryOutcome {
            kind: VkPipelineKind::Graphics,
            program_key: Some(0x4e5c_e183_a33b_0855),
            first_result: VK_ERROR_UNKNOWN,
            retry_result: VK_SUCCESS,
        };
        for i in 0..MAX_PIPELINE_RETRY_LOGS {
            let msg = budget.record(&outcome).expect("within log budget");
            if i == 0 {
                assert!(msg.contains("4e5ce183a33b0855"));
                assert!(msg.contains("made without it"));
            }
        }
        assert_eq!(budget.record(&outcome), None);
        assert_eq!(budget.emitted_count(), MAX_PIPELINE_RETRY_LOGS + 1);
    }
}
