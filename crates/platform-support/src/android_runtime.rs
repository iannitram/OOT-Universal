// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Pure-Rust Android ARM64 Vulkan runtime preflight planner, ELF64 aarch64
//! shared-library validator, and fail-closed game library resolver.
//!
//! Integrates:
//! - `android_cpu` ARM64 worker topology budgeting;
//! - `adreno_layer_scratch` Qualcomm Adreno 830 multi-layer MRT workaround (`#330`);
//! - `spirv_shuffle_xor` Qualcomm `libllvm-qgl.so` SPIR-V shuffle-XOR rewrite (`#330`);
//! - `android_pad` 5-tier Player-1 controller priority arbitration (`#327`); and
//! - `android_thread_name` 15-byte printable-ASCII `TASK_COMM_LEN` sanitization (`#327`).
//!
//! ## Remaining / Implementation Guide (`U06`, `U12`, `U13`, `M18`, `#198`)
//! - **Implemented today:** Pure-Rust, zero-FFI Android ARM64 Vulkan preflight planner
//!   (`plan_android_vulkan_runtime`), bounded `ELF64` `EM_AARCH64` `ET_DYN` validator
//!   (`validate_android_elf_aarch64`), and fail-closed `librelink_game.so` resolver.
//! - **Missing:**
//!   1. **Live JNI / NDK Vulkan handoff (`U06`, `U12`, `M18`):** Bridge Android NDK/JNI
//!      observations into `AndroidVulkanRuntimeInput` (query `vkGetPhysicalDeviceProperties`
//!      and `vkGetPhysicalDeviceDriverProperties` -> `VulkanDeviceObservation`, read
//!      `/sys/devices/system/cpu/cpu*/cpufreq/cpuinfo_max_freq` -> `CpuClock`, enumerate
//!      Android `InputManager` gamepads -> `AndroidPadCandidate`, and apply
//!      `render_thread_name` via Bionic `pthread_setname_np`).
//!   2. **Renderer workaround & FSR wiring (`U06`, `U13`, `M18`):** Invoke
//!      `AndroidVulkanRuntimePlan::apply_spirv_workarounds` before `vkCreateShaderModule` on
//!      Qualcomm drivers, wire `layer_scratch_slots` into multi-layer MRT render passes on
//!      Adreno 830, connect `ANativeWindow` swapchain presentation, and integrate Vulkan FSR.
//!   3. **On-device compiler handoff (`#198`, `M15`, `M18`):** [`prepare_android_native_library_handoff`]
//!      now enforces the `MainApp` vs. `CompilerSandbox` boundary (`#198`), validates
//!      `librelink_game.so` inside the verified app-local builds root, and builds the
//!      scrubbed [`AndroidDlopenPlan`] for the JNI / `NativeActivity` `dlopen` shell.
//!      Physical SM-X840 `:compiler` APK proof (`#198`) and physical Android device runtime
//!      acceptance (`M15`, `M18`) remain gated on owner hardware.
//! - **Invariants to preserve:** Keep this module `#![forbid(unsafe_code)]` and pure-Rust;
//!   isolate JNI/Vulkan FFI in the Android runtime shell. Preserve `R28`/`M10` (no prebuilt
//!   game libraries, symlink-refusing path resolution, host-path-redacted diagnostics).

use std::borrow::Cow;
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::adreno_layer_scratch::{
    is_adreno_830_proprietary, is_layer_scratch_enabled, layer_scratch_slot_count,
    ColorAttachmentSlot, LayerScratchPolicy, VulkanDeviceObservation,
};
use crate::android_cpu::{cpu_worker_limit, CpuClock, CpuTopologyError};
use crate::android_pad::{
    select_player_one, AndroidPadCandidate, PadArbiterError, PadLayoutOverride, PlayerOneSelection,
};
use crate::android_thread_name::{sanitize_thread_name, SanitizedThreadName, ThreadNameError};
use crate::spirv_shuffle_xor::{
    qualcomm_driver_needs_shuffle_xor, rewrite_spirv_shuffles_to_xor, SpirvShuffleRewrite,
};

/// Minimum byte length of an ELF64 header (`sizeof(Elf64_Ehdr)`).
pub const ELF64_EHDR_SIZE: usize = 64;

/// 4-byte ELF magic signature (`\x7fELF`).
pub const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];

/// ELF `EI_CLASS` value for 64-bit objects (`ELFCLASS64`).
pub const ELFCLASS64: u8 = 2;

/// ELF `EI_DATA` value for 2's complement little-endian objects (`ELFDATA2LSB`).
pub const ELFDATA2LSB: u8 = 1;

/// ELF `EI_VERSION` / `e_version` value for current ELF format (`EV_CURRENT`).
pub const EV_CURRENT: u8 = 1;

/// ELF `e_type` value for shared object / PIE binaries (`ET_DYN`).
pub const ET_DYN: u16 = 3;

/// ELF `e_machine` value for 64-bit ARM (`EM_AARCH64`).
pub const EM_AARCH64: u16 = 183;

/// Default render thread name used when constructing [`AndroidVulkanRuntimeInput`].
pub const DEFAULT_ANDROID_RENDER_THREAD_NAME: &str = "oot-vk-render";

/// Primary on-device compiled Android ARM64 game shared-library filename (`U12`).
pub const ANDROID_GAME_SO_NAME: &str = "librelink_game.so";

/// Default JNI / `NativeActivity` entrypoint symbol resolved via `dlsym` after `dlopen`.
pub const DEFAULT_ANDROID_GAME_ENTRYPOINT: &str = "relink_android_main";

/// Ambient environment variables scrubbed before `dlopen("librelink_game.so")` (`R11`, `R28`).
pub const ANDROID_SCRUBBED_ENV_KEYS: [&str; 2] = ["LD_PRELOAD", "RELINK_NGX_SDK"];

/// Caller-supplied snapshot for planning the Android ARM64 Vulkan runtime configuration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AndroidVulkanRuntimeInput<'a> {
    /// Vulkan physical device and driver observation.
    pub device: VulkanDeviceObservation<'a>,
    /// Policy governing the Adreno 830 layer-scratch workaround.
    pub layer_scratch_policy: LayerScratchPolicy,
    /// Total available logical CPU cores reported by Android.
    pub available_cores: usize,
    /// Per-core maximum frequency readings for big-core worker budgeting.
    pub cpu_clocks: &'a [CpuClock],
    /// Caller-requested worker count (clamped to the ARM64 topology floor/ceiling).
    pub requested_workers: usize,
    /// Connected Android `InputDevice` gamepad candidates for Player-1 arbitration.
    pub pad_candidates: &'a [AndroidPadCandidate<'a>],
    /// Optional user-selected controller descriptor for Tier-0 (`Chosen`) priority.
    pub chosen_pad_descriptor: Option<&'a str>,
    /// Face-button layout override for the winning Player-1 controller.
    pub pad_layout_override: PadLayoutOverride,
    /// Raw render thread name to sanitize into a 15-byte printable-ASCII `TASK_COMM_LEN` name.
    pub render_thread_name: &'a str,
}

/// Errors returned while constructing an [`AndroidVulkanRuntimePlan`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidRuntimePlanError {
    /// Caller-supplied CPU topology readings failed validation.
    CpuTopology(CpuTopologyError),
    /// Caller-supplied gamepad candidate list failed arbitration validation.
    PadArbiter(PadArbiterError),
    /// Caller-supplied thread name was invalid (empty).
    ThreadName(ThreadNameError),
}

impl fmt::Display for AndroidRuntimePlanError {
    /// Formats a plain-language diagnostic for an Android runtime planning failure.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CpuTopology(e) => write!(f, "Android CPU topology error: {e}"),
            Self::PadArbiter(e) => write!(f, "Android gamepad arbitration error: {e}"),
            Self::ThreadName(e) => write!(f, "Android thread name error: {e}"),
        }
    }
}

impl std::error::Error for AndroidRuntimePlanError {
    /// Returns the wrapped sub-module error.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::CpuTopology(e) => Some(e),
            Self::PadArbiter(e) => Some(e),
            Self::ThreadName(e) => Some(e),
        }
    }
}

impl From<CpuTopologyError> for AndroidRuntimePlanError {
    /// Wraps a [`CpuTopologyError`] into [`AndroidRuntimePlanError::CpuTopology`].
    fn from(error: CpuTopologyError) -> Self {
        Self::CpuTopology(error)
    }
}

impl From<PadArbiterError> for AndroidRuntimePlanError {
    /// Wraps a [`PadArbiterError`] into [`AndroidRuntimePlanError::PadArbiter`].
    fn from(error: PadArbiterError) -> Self {
        Self::PadArbiter(error)
    }
}

impl From<ThreadNameError> for AndroidRuntimePlanError {
    /// Wraps a [`ThreadNameError`] into [`AndroidRuntimePlanError::ThreadName`].
    fn from(error: ThreadNameError) -> Self {
        Self::ThreadName(error)
    }
}

/// Deterministic, pure-Rust Android ARM64 Vulkan runtime preflight configuration plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AndroidVulkanRuntimePlan<'a> {
    /// Whether the observed Vulkan device matches Qualcomm Adreno 830 proprietary drivers.
    pub is_adreno_830_proprietary: bool,
    /// Whether the Adreno 830 multi-layer MRT scratch redirection workaround is enabled.
    pub enable_adreno_layer_scratch: bool,
    /// Whether the Qualcomm `libllvm-qgl.so` SPIR-V `OpGroupNonUniformShuffle` -> `ShuffleXor`
    /// rewrite pass is enabled.
    pub enable_spirv_shuffle_xor: bool,
    /// Maximum worker count permitted by `android_cpu::cpu_worker_limit`.
    pub cpu_worker_limit: usize,
    /// Recommended worker count (`requested_workers.max(1).min(cpu_worker_limit)`).
    pub recommended_workers: usize,
    /// Selected Player-1 gamepad and resolved face-button layout, if any candidate qualified.
    pub player_one: Option<PlayerOneSelection<'a>>,
    /// Sanitized 15-byte printable-ASCII render thread name safe for Bionic `pthread_setname_np`.
    pub render_thread_name: SanitizedThreadName,
}

impl AndroidVulkanRuntimePlan<'_> {
    /// Applies active SPIR-V workarounds to `words`.
    ///
    /// When [`Self::enable_spirv_shuffle_xor`] is `true`, delegates to
    /// [`crate::spirv_shuffle_xor::rewrite_spirv_shuffles_to_xor`]. When `false`,
    /// borrows `words` unchanged with zero allocations and `rewritten_sites == 0`.
    pub fn apply_spirv_workarounds<'s>(&self, words: &'s [u32]) -> SpirvShuffleRewrite<'s> {
        if self.enable_spirv_shuffle_xor {
            rewrite_spirv_shuffles_to_xor(words)
        } else {
            SpirvShuffleRewrite {
                words: Cow::Borrowed(words),
                rewritten_sites: 0,
                entrypoint_interfaces_added: 0,
            }
        }
    }

    /// Evaluates how many color-attachment slots require single-layer scratch redirection
    /// for a render pass under this runtime plan (`0` when disabled or unaffected).
    pub fn layer_scratch_slots(
        &self,
        slots: &[ColorAttachmentSlot],
        framebuffer_layers: u32,
        pass_samples: u32,
    ) -> usize {
        if !self.enable_adreno_layer_scratch {
            return 0;
        }
        layer_scratch_slot_count(slots, framebuffer_layers, pass_samples)
    }

    /// Chains existing Qualcomm shuffle-XOR rewriting with Arm Mali `SA1`
    /// `FloatControls2` sanitization when `supports_float_controls2` is `false`.
    ///
    /// Keeps [`Self::apply_spirv_workarounds`] untouched for backwards compatibility.
    pub fn apply_all_spirv_workarounds(
        &self,
        words: &[u32],
        supports_float_controls2: bool,
    ) -> Vec<u32> {
        let rewritten = self.apply_spirv_workarounds(words);
        if supports_float_controls2 {
            return rewritten.words.into_owned();
        }
        MaliSpirvSanitizer::strip_float_controls2(&rewritten.words)
    }

    /// Returns whether `vkCmdSetDepthBias` is allowed for the given depth format (`SA2`).
    ///
    /// On Arm Mali / Immortalis drivers, sub-integer `D16_UNORM` depth bias is unsafe and
    /// must be replaced by the matched FP32 `VS`+`FS` nudge (`android_mali::MALI_D16_FP32_NUDGE`).
    pub fn mali_depth_bias_allowed(
        &self,
        device: &VulkanDeviceObservation<'_>,
        format_is_d16_unorm: bool,
    ) -> bool {
        !(is_arm_mali_device(device) && format_is_d16_unorm)
    }

    /// Plans `SA4` 64-byte SSBO staging fallback when push-constant bytes exceed `128` bytes
    /// or the device's `maxPushConstantsSize`.
    pub fn mali_push_constant_ssbo_plan(
        &self,
        device: &VulkanDeviceObservation<'_>,
        push_constant_bytes: u32,
        max_push_constants_bytes: u32,
    ) -> Option<u32> {
        if !is_arm_mali_device(device) {
            return None;
        }
        let effective_limit = max_push_constants_bytes.min(128);
        if push_constant_bytes > effective_limit {
            let align = 64u32;
            push_constant_bytes.div_ceil(align).checked_mul(align)
        } else {
            None
        }
    }
}

/// Pure-Rust `SA1` SPIR-V sanitizer stripping unsupported `SPV_KHR_float_controls2`
/// capability, extension, and `OpExecutionModeId` declarations for Arm Mali drivers.
pub struct MaliSpirvSanitizer;

impl MaliSpirvSanitizer {
    /// SPIR-V `OpExtension` opcode.
    const OP_EXTENSION: u16 = 10;
    /// SPIR-V `OpExecutionModeId` opcode.
    const OP_EXECUTION_MODE_ID: u16 = 331;
    /// SPIR-V `OpCapability` opcode.
    const OP_CAPABILITY: u16 = 17;
    /// `Capability::ShaderFloatControls2` (`6029`).
    const CAP_FLOAT_CONTROLS2: u32 = 6029;
    /// `ExecutionMode::FPFastMathDefault` (`4028`).
    const EXEC_MODE_FP_FAST_MATH_DEFAULT: u32 = 4028;

    /// Strips `ShaderFloatControls2` capability, `"SPV_KHR_float_controls2"` extension,
    /// and `FPFastMathDefault` `OpExecutionModeId` instructions from a SPIR-V word stream.
    pub fn strip_float_controls2(words: &[u32]) -> Vec<u32> {
        if words.len() < 5 {
            return words.to_vec();
        }
        let mut out = Vec::with_capacity(words.len());
        out.extend_from_slice(&words[..5]);
        let mut i = 5;
        while i < words.len() {
            let header = words[i];
            let wc = (header >> 16) as usize;
            let op = (header & 0xFFFF) as u16;
            if wc == 0 || i + wc > words.len() {
                out.extend_from_slice(&words[i..]);
                break;
            }
            let inst = &words[i..i + wc];
            let drop_inst = match op {
                Self::OP_CAPABILITY => inst.len() >= 2 && inst[1] == Self::CAP_FLOAT_CONTROLS2,
                Self::OP_EXTENSION => Self::is_float_controls2_ext(&inst[1..]),
                Self::OP_EXECUTION_MODE_ID => {
                    inst.len() >= 3 && inst[2] == Self::EXEC_MODE_FP_FAST_MATH_DEFAULT
                }
                _ => false,
            };
            if !drop_inst {
                out.extend_from_slice(inst);
            }
            i += wc;
        }
        out
    }

    /// Returns `true` when an `OpExtension` operand slice decodes to `"SPV_KHR_float_controls2"`.
    fn is_float_controls2_ext(operands: &[u32]) -> bool {
        let mut bytes = Vec::with_capacity(operands.len() * 4);
        for word in operands {
            for b in word.to_le_bytes() {
                if b == 0 {
                    return bytes == b"SPV_KHR_float_controls2";
                }
                bytes.push(b);
            }
        }
        bytes == b"SPV_KHR_float_controls2"
    }
}

/// TBDR compatibility knobs applied on Arm Mali / Immortalis Android GPUs (`SA1`–`SA7`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaliTbdrPolicy {
    /// Mask unwritten MRT color targets so TBDR tile writeback never corrupts adjacent attachments.
    pub mask_unwritten_mrt_targets: bool,
    /// Decode BC-compressed textures on CPU when the driver lacks hardware BC sampling.
    pub cpu_bc_texture_decode: bool,
}

/// Complete Arm Mali / Immortalis compatibility policy derived from a Vulkan device observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AndroidMaliPolicy {
    /// Whether the observed device matched Arm Mali / Immortalis (`0x13B5` or name match).
    pub is_arm_mali: bool,
    /// Whether `SPV_KHR_float_controls2` must be stripped (`SA1`).
    pub sanitize_float_controls2: bool,
    /// Whether sub-integer `D16_UNORM` depth bias must be disabled (`SA2`).
    pub disable_d16_depth_bias: bool,
    /// Whether >128 B push constants use 64-byte aligned SSBO staging (`SA4`).
    pub ssbo_push_stage: bool,
    /// Tile-based deferred renderer policy knobs.
    pub tbdr: MaliTbdrPolicy,
}

/// Returns `true` if `device` identifies an Arm Mali or Immortalis GPU.
pub fn is_arm_mali_device(device: &VulkanDeviceObservation<'_>) -> bool {
    if device.vendor_id == crate::android_mali::ARM_MALI_VENDOR_ID {
        return true;
    }
    let name = device.device_name.unwrap_or("").to_ascii_lowercase();
    let driver = device.driver_name.unwrap_or("").to_ascii_lowercase();
    name.contains("mali")
        || name.contains("immortalis")
        || driver.contains("mali")
        || driver.contains("arm proprietary")
}

/// Computes the Arm Mali / Immortalis (`SA1`–`SA7`) policy for `device`.
pub fn plan_android_mali_policy(device: &VulkanDeviceObservation<'_>) -> AndroidMaliPolicy {
    let is_arm_mali = is_arm_mali_device(device);
    AndroidMaliPolicy {
        is_arm_mali,
        sanitize_float_controls2: is_arm_mali,
        disable_d16_depth_bias: is_arm_mali,
        ssbo_push_stage: is_arm_mali,
        tbdr: MaliTbdrPolicy {
            mask_unwritten_mrt_targets: is_arm_mali,
            cpu_bc_texture_decode: is_arm_mali,
        },
    }
}

/// Computes a deterministic [`AndroidVulkanRuntimePlan`] from hardware, topology,
/// gamepad, and thread-name observations without touching system files or Vulkan FFI.
pub fn plan_android_vulkan_runtime<'a>(
    input: &AndroidVulkanRuntimeInput<'a>,
) -> Result<AndroidVulkanRuntimePlan<'a>, AndroidRuntimePlanError> {
    let worker_limit = cpu_worker_limit(input.available_cores, input.cpu_clocks)?;
    let recommended_workers = input.requested_workers.max(1).min(worker_limit);

    let adreno_830 = is_adreno_830_proprietary(&input.device);
    let enable_adreno_layer_scratch =
        is_layer_scratch_enabled(&input.device, input.layer_scratch_policy);
    let enable_spirv_shuffle_xor =
        qualcomm_driver_needs_shuffle_xor(input.device.vendor_id, input.device.driver_name);

    let player_one = select_player_one(
        input.pad_candidates,
        input.chosen_pad_descriptor,
        input.pad_layout_override,
    )?;

    let render_thread_name = sanitize_thread_name(input.render_thread_name)?;

    Ok(AndroidVulkanRuntimePlan {
        is_adreno_830_proprietary: adreno_830,
        enable_adreno_layer_scratch,
        enable_spirv_shuffle_xor,
        cpu_worker_limit: worker_limit,
        recommended_workers,
        player_one,
        render_thread_name,
    })
}

/// Validated metadata extracted from an Android ARM64 (`aarch64`) ELF64 shared library header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AndroidElf64Header {
    /// ELF object type (`ET_DYN == 3`).
    pub object_type: u16,
    /// ELF target machine (`EM_AARCH64 == 183`).
    pub machine: u16,
    /// ELF format version (`EV_CURRENT == 1`).
    pub elf_version: u32,
    /// Entry-point virtual address (`e_entry`).
    pub entry_point: u64,
    /// Program header table file offset (`e_phoff`).
    pub program_header_offset: u64,
    /// Program header entry count (`e_phnum`).
    pub program_header_count: u16,
}

/// Validation failure returned by [`validate_android_elf_aarch64`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidElfError {
    /// Input buffer was shorter than the 64-byte ELF64 header.
    Truncated {
        /// Observed byte length.
        actual_bytes: usize,
        /// Minimum required byte length (`64`).
        required_bytes: usize,
    },
    /// First four bytes were not `\x7fELF`.
    InvalidMagic([u8; 4]),
    /// `e_ident[EI_CLASS]` was not `ELFCLASS64` (`2`).
    UnsupportedClass(u8),
    /// `e_ident[EI_DATA]` was not `ELFDATA2LSB` (`1`, little-endian).
    UnsupportedEndianness(u8),
    /// `e_ident[EI_VERSION]` was not `EV_CURRENT` (`1`).
    UnsupportedIdentVersion(u8),
    /// `e_type` was not `ET_DYN` (`3`, shared object).
    UnsupportedObjectType(u16),
    /// `e_machine` was not `EM_AARCH64` (`183`).
    UnsupportedMachine(u16),
    /// `e_version` was not `EV_CURRENT` (`1`).
    UnsupportedElfVersion(u32),
}

impl fmt::Display for AndroidElfError {
    /// Formats a plain-language diagnostic for an invalid Android ARM64 ELF shared library.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated {
                actual_bytes,
                required_bytes,
            } => write!(
                f,
                "ELF64 header truncated: got {actual_bytes} bytes, need at least {required_bytes}"
            ),
            Self::InvalidMagic(magic) => write!(
                f,
                "invalid ELF magic bytes: {:02x} {:02x} {:02x} {:02x}",
                magic[0], magic[1], magic[2], magic[3]
            ),
            Self::UnsupportedClass(class) => write!(
                f,
                "unsupported ELF class {class} (expected ELFCLASS64 = {ELFCLASS64})"
            ),
            Self::UnsupportedEndianness(data) => write!(
                f,
                "unsupported ELF endianness {data} (expected ELFDATA2LSB = {ELFDATA2LSB})"
            ),
            Self::UnsupportedIdentVersion(ver) => write!(
                f,
                "unsupported ELF ident version {ver} (expected EV_CURRENT = {EV_CURRENT})"
            ),
            Self::UnsupportedObjectType(ty) => write!(
                f,
                "unsupported ELF object type {ty} (expected ET_DYN = {ET_DYN})"
            ),
            Self::UnsupportedMachine(mach) => write!(
                f,
                "unsupported ELF machine {mach} (expected EM_AARCH64 = {EM_AARCH64})"
            ),
            Self::UnsupportedElfVersion(ver) => write!(
                f,
                "unsupported ELF header version {ver} (expected EV_CURRENT = {EV_CURRENT})"
            ),
        }
    }
}

impl std::error::Error for AndroidElfError {}

/// Pure-Rust ELF64 little-endian `ET_DYN` (`3`) `EM_AARCH64` (`183`) shared-library
/// validator for on-device compiled `librelink_game.so` / `librelink_vk.so`.
pub fn validate_android_elf_aarch64(bytes: &[u8]) -> Result<AndroidElf64Header, AndroidElfError> {
    if bytes.len() < ELF64_EHDR_SIZE {
        return Err(AndroidElfError::Truncated {
            actual_bytes: bytes.len(),
            required_bytes: ELF64_EHDR_SIZE,
        });
    }

    let magic = [bytes[0], bytes[1], bytes[2], bytes[3]];
    if magic != ELF_MAGIC {
        return Err(AndroidElfError::InvalidMagic(magic));
    }
    if bytes[4] != ELFCLASS64 {
        return Err(AndroidElfError::UnsupportedClass(bytes[4]));
    }
    if bytes[5] != ELFDATA2LSB {
        return Err(AndroidElfError::UnsupportedEndianness(bytes[5]));
    }
    if bytes[6] != EV_CURRENT {
        return Err(AndroidElfError::UnsupportedIdentVersion(bytes[6]));
    }

    let object_type = u16::from_le_bytes([bytes[16], bytes[17]]);
    if object_type != ET_DYN {
        return Err(AndroidElfError::UnsupportedObjectType(object_type));
    }

    let machine = u16::from_le_bytes([bytes[18], bytes[19]]);
    if machine != EM_AARCH64 {
        return Err(AndroidElfError::UnsupportedMachine(machine));
    }

    let elf_version = u32::from_le_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if elf_version != u32::from(EV_CURRENT) {
        return Err(AndroidElfError::UnsupportedElfVersion(elf_version));
    }

    let entry_point = u64::from_le_bytes([
        bytes[24], bytes[25], bytes[26], bytes[27], bytes[28], bytes[29], bytes[30], bytes[31],
    ]);
    let program_header_offset = u64::from_le_bytes([
        bytes[32], bytes[33], bytes[34], bytes[35], bytes[36], bytes[37], bytes[38], bytes[39],
    ]);
    let program_header_count = u16::from_le_bytes([bytes[56], bytes[57]]);

    Ok(AndroidElf64Header {
        object_type,
        machine,
        elf_version,
        entry_point,
        program_header_offset,
        program_header_count,
    })
}

/// Returns `true` when `meta` describes a symbolic link or Win32 reparse point (`0x0400`).
fn is_symlink_or_reparse_meta(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if crate::windows_paths::has_win32_reparse_attribute(meta.file_attributes()) {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Probes one candidate Android game shared-library path without following symlinks, returning
/// `Ok(true)` for a real regular file, `Ok(false)` when absent, and `Err(InvalidInput)` for
/// symlinks, reparse points, directories, or special filesystem entries.
fn probe_regular_android_lib_candidate(candidate: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(candidate) {
        Ok(meta) => {
            if is_symlink_or_reparse_meta(&meta) || !meta.file_type().is_file() {
                Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "Android game library candidate must be a real non-symlink regular file",
                ))
            } else {
                Ok(true)
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err),
    }
}

/// Resolves the on-device compiled Android game shared library inside `generation_dir` in
/// fail-closed priority order:
/// 1. `<generation_dir>/librelink_game.so`
/// 2. `<generation_dir>/lib/arm64-v8a/librelink_game.so`
/// 3. `<generation_dir>/librelink.so`
///
/// Rejects empty paths, embedded NUL bytes, `..` traversal segments, symlink or reparse-point
/// ancestors, and non-regular or symlinked candidate files with [`io::ErrorKind::InvalidInput`].
pub fn resolve_android_game_library(generation_dir: &Path) -> io::Result<PathBuf> {
    if generation_dir.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "generation directory path must not be empty",
        ));
    }
    if generation_dir.as_os_str().as_encoded_bytes().contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "generation directory path must not contain NUL bytes",
        ));
    }

    let mut cursor = PathBuf::new();
    for component in generation_dir.components() {
        match component {
            Component::Prefix(prefix) => {
                cursor.push(prefix.as_os_str());
                continue;
            }
            Component::RootDir | Component::CurDir => {
                cursor.push(component.as_os_str());
                continue;
            }
            Component::ParentDir => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "generation directory path must not contain `..` traversal",
                ));
            }
            Component::Normal(seg) => {
                if seg == ".." {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "generation directory path must not contain `..` traversal",
                    ));
                }
                cursor.push(seg);
            }
        }
        let meta = std::fs::symlink_metadata(&cursor)?;
        if is_symlink_or_reparse_meta(&meta) || !meta.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "generation directory and its ancestors must be real non-symlink directories",
            ));
        }
    }

    let root_meta = std::fs::symlink_metadata(generation_dir)?;
    if is_symlink_or_reparse_meta(&root_meta) || !root_meta.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "generation directory must be a real non-symlink directory",
        ));
    }

    // 1. Direct `<generation_dir>/librelink_game.so`
    let direct = generation_dir.join("librelink_game.so");
    if probe_regular_android_lib_candidate(&direct)? {
        return Ok(direct);
    }

    // 2. ABI subdirectory `<generation_dir>/lib/arm64-v8a/librelink_game.so`
    let lib_dir = generation_dir.join("lib");
    match std::fs::symlink_metadata(&lib_dir) {
        Ok(lib_meta) => {
            if is_symlink_or_reparse_meta(&lib_meta) || !lib_meta.file_type().is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "generation `lib` entry must be a real non-symlink directory",
                ));
            }
            let abi_dir = lib_dir.join("arm64-v8a");
            match std::fs::symlink_metadata(&abi_dir) {
                Ok(abi_meta) => {
                    if is_symlink_or_reparse_meta(&abi_meta) || !abi_meta.file_type().is_dir() {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "generation `lib/arm64-v8a` entry must be a real non-symlink directory",
                        ));
                    }
                    let in_abi = abi_dir.join("librelink_game.so");
                    if probe_regular_android_lib_candidate(&in_abi)? {
                        return Ok(in_abi);
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    // 3. Legacy `<generation_dir>/librelink.so`
    let legacy = generation_dir.join("librelink.so");
    if probe_regular_android_lib_candidate(&legacy)? {
        return Ok(legacy);
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no Android game library (librelink_game.so, lib/arm64-v8a/librelink_game.so, or librelink.so) found in generation directory",
    ))
}

// ---------------------------------------------------------------------------
// JNI / NativeActivity `dlopen("librelink_game.so")` handoff seam (`#198`, `U12`)
// ---------------------------------------------------------------------------

/// Android process role enforcing the `#198` `:compiler` sandbox isolation boundary.
///
/// The game shared library (`librelink_game.so`) may only be loaded inside [`Self::MainApp`].
/// Attempting to prepare a game `dlopen` handoff inside [`Self::CompilerSandbox`] fails closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidProcessRole {
    /// Primary interactive `NativeActivity` / game runtime process.
    MainApp,
    /// Isolated `:compiler` build service process (`#198` — never permitted to launch the game).
    CompilerSandbox,
}

/// Verified, scrubbed JNI / `NativeActivity` `dlopen` handoff plan for `librelink_game.so`.
///
/// The pure-Rust core constructs and validates this plan; the Android JNI shell applies `env`
/// (after unsetting [`ANDROID_SCRUBBED_ENV_KEYS`]), invokes `dlopen(library_path)`, and resolves
/// `dlsym(handle, symbol_entrypoint)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidDlopenPlan {
    /// Verified non-symlink path to `librelink_game.so` inside the app-local builds root.
    pub library_path: PathBuf,
    /// Validated C symbol entrypoint to resolve via `dlsym`.
    pub symbol_entrypoint: String,
    /// Verified app-local saves directory (`OOT_ANDROID_SAVES_DIR`).
    pub saves_dir: PathBuf,
    /// Verified app-local Vulkan/Adreno shader cache directory.
    pub shader_cache_dir: PathBuf,
    /// Deterministic runtime environment variables (`RELINK_NO_UPDATE_CHECK=1`,
    /// `RELINK_VK_PREBUILT_OFF=1`, Adreno shader cache and workaround flags).
    /// Never includes `LD_PRELOAD` or `RELINK_NGX_SDK`.
    pub env: Vec<(String, String)>,
    /// Verified process role (always [`AndroidProcessRole::MainApp`]).
    pub process_role: AndroidProcessRole,
}

/// Strictly host-path-free failure returned by [`prepare_android_native_library_handoff`] (`M10`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidHandoffError {
    /// Refused launching `librelink_game.so` from the isolated `:compiler` process (`#198`).
    CompilerSandboxForbidden,
    /// A supplied directory path was empty, relative, contained `..`, or contained control/NUL bytes.
    InvalidPath(&'static str),
    /// `generation_dir` is not strictly contained inside `builds_root`.
    GenerationOutsideBuildsRoot,
    /// Entrypoint symbol name was empty, too long, or not a valid ASCII C identifier.
    InvalidEntrypointSymbol(&'static str),
    /// `librelink_game.so` could not be located inside `generation_dir`.
    LibraryNotFound,
    /// Encountered a symbolic link or Win32 reparse point along a verified path or library.
    SymlinkOrReparseRefused(&'static str),
    /// `librelink_game.so` failed 64-bit little-endian `aarch64` `ET_DYN` ELF header validation.
    InvalidElf(AndroidElfError),
    /// Underlying filesystem I/O failure (path-free [`io::ErrorKind`] only, `M10`).
    Io(io::ErrorKind),
}

impl fmt::Display for AndroidHandoffError {
    /// Formats a strictly host-path-free diagnostic (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CompilerSandboxForbidden => f.write_str(
                "refused loading librelink_game.so inside isolated :compiler sandbox process (#198)",
            ),
            Self::InvalidPath(reason) => write!(f, "invalid Android handoff path: {reason}"),
            Self::GenerationOutsideBuildsRoot => f.write_str(
                "Android generation directory must reside strictly inside the verified app-local builds root",
            ),
            Self::InvalidEntrypointSymbol(reason) => {
                write!(f, "invalid Android native entrypoint symbol: {reason}")
            }
            Self::LibraryNotFound => {
                f.write_str("librelink_game.so was not found in the verified Android generation")
            }
            Self::SymlinkOrReparseRefused(what) => {
                write!(f, "refused symlink or reparse point for {what}")
            }
            Self::InvalidElf(err) => write!(f, "Android game library failed ELF64 aarch64 check: {err}"),
            Self::Io(kind) => write!(f, "Android handoff I/O failed: {kind:?}"),
        }
    }
}

impl std::error::Error for AndroidHandoffError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::InvalidElf(err) => Some(err),
            _ => None,
        }
    }
}

fn validate_handoff_symbol(symbol: &str) -> Result<(), AndroidHandoffError> {
    if symbol.is_empty() {
        return Err(AndroidHandoffError::InvalidEntrypointSymbol(
            "symbol must not be empty",
        ));
    }
    if symbol.len() > 128 {
        return Err(AndroidHandoffError::InvalidEntrypointSymbol(
            "symbol exceeds 128-byte bound",
        ));
    }
    let bytes = symbol.as_bytes();
    if !(bytes[0].is_ascii_alphabetic() || bytes[0] == b'_') {
        return Err(AndroidHandoffError::InvalidEntrypointSymbol(
            "symbol must begin with an ASCII letter or underscore",
        ));
    }
    if !bytes[1..]
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    {
        return Err(AndroidHandoffError::InvalidEntrypointSymbol(
            "symbol must contain only ASCII alphanumeric characters or underscores",
        ));
    }
    Ok(())
}

fn validate_handoff_dir_path(
    path: &Path,
    must_exist: bool,
    what: &'static str,
) -> Result<(), AndroidHandoffError> {
    let raw = path.as_os_str().as_encoded_bytes();
    if raw.is_empty() || !path.is_absolute() {
        return Err(AndroidHandoffError::InvalidPath(what));
    }
    if raw.iter().any(|b| matches!(b, 0 | b'\r' | b'\n')) {
        return Err(AndroidHandoffError::InvalidPath(what));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(AndroidHandoffError::InvalidPath(what));
    }

    let mut cursor = PathBuf::new();
    for component in path.components() {
        cursor.push(component.as_os_str());
        if matches!(component, Component::Prefix(_)) {
            continue;
        }
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if is_symlink_or_reparse_meta(&meta) {
                    return Err(AndroidHandoffError::SymlinkOrReparseRefused(what));
                }
                if !meta.file_type().is_dir() {
                    return Err(AndroidHandoffError::InvalidPath(what));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                if must_exist {
                    return Err(AndroidHandoffError::InvalidPath(what));
                }
                break;
            }
            Err(err) => return Err(AndroidHandoffError::Io(err.kind())),
        }
    }
    Ok(())
}

/// Validates and prepares a JNI / `NativeActivity` `dlopen("librelink_game.so")` handoff plan.
///
/// Enforces:
/// - `#198` process isolation: refuses [`AndroidProcessRole::CompilerSandbox`].
/// - Strict containment of `generation_dir` inside `builds_root` without `..` or symlink ancestors.
/// - Regular non-symlink `librelink_game.so` verified as 64-bit little-endian `aarch64` `ET_DYN` ELF.
/// - `R11`/`R28` runtime environment hygiene (`RELINK_NO_UPDATE_CHECK=1`,
///   `RELINK_VK_PREBUILT_OFF=1`, Adreno shader cache env, and scrubbed `LD_PRELOAD`/`RELINK_NGX_SDK`).
///
/// Physical Android `NativeActivity` `dlopen` execution remains gated on `M15`, `M18`, and `#198`.
pub fn prepare_android_native_library_handoff(
    process_role: AndroidProcessRole,
    builds_root: &Path,
    generation_dir: &Path,
    saves_dir: &Path,
    shader_cache_dir: &Path,
    symbol_entrypoint: &str,
    runtime_plan: Option<&AndroidVulkanRuntimePlan<'_>>,
) -> Result<AndroidDlopenPlan, AndroidHandoffError> {
    if process_role == AndroidProcessRole::CompilerSandbox {
        return Err(AndroidHandoffError::CompilerSandboxForbidden);
    }
    validate_handoff_symbol(symbol_entrypoint)?;
    validate_handoff_dir_path(builds_root, true, "app-local builds root")?;
    validate_handoff_dir_path(generation_dir, true, "generation directory")?;
    validate_handoff_dir_path(saves_dir, false, "saves directory")?;
    validate_handoff_dir_path(shader_cache_dir, false, "shader cache directory")?;

    let canon_builds =
        std::fs::canonicalize(builds_root).map_err(|e| AndroidHandoffError::Io(e.kind()))?;
    let canon_gen =
        std::fs::canonicalize(generation_dir).map_err(|e| AndroidHandoffError::Io(e.kind()))?;
    if !canon_gen.starts_with(&canon_builds) || canon_gen == canon_builds {
        return Err(AndroidHandoffError::GenerationOutsideBuildsRoot);
    }

    let library_path = match resolve_android_game_library(generation_dir) {
        Ok(path) => path,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(AndroidHandoffError::LibraryNotFound);
        }
        Err(err) if err.kind() == io::ErrorKind::InvalidInput => {
            return Err(AndroidHandoffError::SymlinkOrReparseRefused(
                ANDROID_GAME_SO_NAME,
            ));
        }
        Err(err) => return Err(AndroidHandoffError::Io(err.kind())),
    };

    // Require `librelink_game.so` (direct or `lib/arm64-v8a/librelink_game.so`), not legacy fallback.
    if library_path.file_name().and_then(|n| n.to_str()) != Some(ANDROID_GAME_SO_NAME) {
        return Err(AndroidHandoffError::LibraryNotFound);
    }

    let lib_meta =
        std::fs::symlink_metadata(&library_path).map_err(|e| AndroidHandoffError::Io(e.kind()))?;
    if is_symlink_or_reparse_meta(&lib_meta) || !lib_meta.file_type().is_file() {
        return Err(AndroidHandoffError::SymlinkOrReparseRefused(
            ANDROID_GAME_SO_NAME,
        ));
    }

    let mut header = [0u8; ELF64_EHDR_SIZE];
    {
        use std::io::Read;
        let mut file =
            std::fs::File::open(&library_path).map_err(|e| AndroidHandoffError::Io(e.kind()))?;
        let mut filled = 0usize;
        while filled < header.len() {
            let n = file
                .read(&mut header[filled..])
                .map_err(|e| AndroidHandoffError::Io(e.kind()))?;
            if n == 0 {
                break;
            }
            filled += n;
        }
        validate_android_elf_aarch64(&header[..filled]).map_err(AndroidHandoffError::InvalidElf)?;
    }

    let saves_str = saves_dir.to_str().ok_or(AndroidHandoffError::InvalidPath(
        "saves directory must be UTF-8",
    ))?;
    let shader_cache_str = shader_cache_dir
        .to_str()
        .ok_or(AndroidHandoffError::InvalidPath(
            "shader cache directory must be UTF-8",
        ))?;

    let mut env = vec![
        ("RELINK_NO_UPDATE_CHECK".to_owned(), "1".to_owned()),
        ("RELINK_VK_PREBUILT_OFF".to_owned(), "1".to_owned()),
        ("OOT_ANDROID_SAVES_DIR".to_owned(), saves_str.to_owned()),
        (
            "OOT_ANDROID_SHADER_CACHE_DIR".to_owned(),
            shader_cache_str.to_owned(),
        ),
        (
            "OOT_ADRENO_SHADER_CACHE_DIR".to_owned(),
            shader_cache_str.to_owned(),
        ),
        (
            "MESA_SHADER_CACHE_DIR".to_owned(),
            shader_cache_str.to_owned(),
        ),
    ];

    if let Some(plan) = runtime_plan {
        env.push((
            "OOT_ADRENO_LAYER_SCRATCH".to_owned(),
            if plan.enable_adreno_layer_scratch {
                "1".to_owned()
            } else {
                "0".to_owned()
            },
        ));
        env.push((
            "OOT_SPIRV_SHUFFLE_XOR".to_owned(),
            if plan.enable_spirv_shuffle_xor {
                "1".to_owned()
            } else {
                "0".to_owned()
            },
        ));
        env.push((
            "OOT_ANDROID_CPU_WORKERS".to_owned(),
            plan.recommended_workers.to_string(),
        ));
        env.push((
            "OOT_ANDROID_RENDER_THREAD".to_owned(),
            plan.render_thread_name.as_str().to_owned(),
        ));
    }

    debug_assert!(!env
        .iter()
        .any(|(k, _)| ANDROID_SCRUBBED_ENV_KEYS.contains(&k.as_str())));

    Ok(AndroidDlopenPlan {
        library_path,
        symbol_entrypoint: symbol_entrypoint.to_owned(),
        saves_dir: saves_dir.to_path_buf(),
        shader_cache_dir: shader_cache_dir.to_path_buf(),
        env,
        process_role,
    })
}

// ---------------------------------------------------------------------------
// Extended Android ARM64 Vulkan runtime preflight planner (`#426`, Wave 20.4)
// ---------------------------------------------------------------------------

/// Preflight decision for an optional custom Android Vulkan driver `.so` (`#426`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CustomDriverVerdict {
    /// No custom driver payload was supplied; use the system Vulkan driver.
    UseSystemDefault,
    /// Custom driver passed ELF64 `ET_DYN` `EM_AARCH64` and 16 KiB `PT_LOAD` alignment checks
    /// and is not blocked by a failed crash trial.
    LoadCustom,
    /// Custom driver passed ELF64 checks, but [`crate::android_driver_trial::DriverTrial`]
    /// flagged it as blocked after repeated startup crashes.
    SkippedFailedTrial,
    /// Custom driver payload failed ELF64 `ET_DYN` `EM_AARCH64` or 16 KiB `PT_LOAD` validation.
    RejectedInvalidElf,
}

/// Extended caller-supplied preflight observations composing Waves 17–20 Android policies
/// (`pad_choice`, `pad_layout`, `frame_pacing`, `android_screen`, `android_fold`, `android_adpf`,
/// `android_driver_file`, and `android_driver_trial`) without breaking [`AndroidVulkanRuntimeInput`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AndroidExtendedRuntimeInput<'a> {
    /// Baseline Android Vulkan runtime preflight input.
    pub base: AndroidVulkanRuntimeInput<'a>,
    /// Observed Android `ro.build.version.sdk` API level (`33+` enables ADPF).
    pub sdk_int: i32,
    /// Live open controller samples evaluated by [`crate::pad_choice::PadChoice`].
    pub live_pads: &'a [crate::pad_choice::Pad],
    /// Monotonic sample timestamp in milliseconds for [`crate::pad_choice::PadChoice::choose`].
    pub pad_sample_time_ms: u64,
    /// Active face-button layout (`Nintendo` vs `Xbox`) from [`crate::pad_layout::FaceLayout`].
    pub face_layout: crate::pad_layout::FaceLayout,
    /// `Configuration.smallestScreenWidthDp` for [`crate::android_screen::orientation_for`].
    pub smallest_width_dp: i32,
    /// `Display.getRefreshRate()` in Hz for [`crate::android_screen::refresh_rate_hz`].
    pub display_refresh_rate: f32,
    /// `ANativeWindow_setFrameRate` setting string (`"auto"`, `"off"`, etc.).
    pub window_frame_rate_mode: &'a str,
    /// Target game frame rate (`30` or `60` FPS).
    pub target_fps: u32,
    /// Current foldable posture from [`crate::android_fold::Fold`].
    pub fold: crate::android_fold::Fold,
    /// Current window width in physical pixels.
    pub window_width_px: u32,
    /// Current window height in physical pixels.
    pub window_height_px: u32,
    /// Android `PowerManager` thermal status (`0` = none/light .. `>= 4` = critical/emergency).
    pub adpf_thermal_status: i32,
    /// Raw `GameManager.getGameMode()` integer (`0..=4`).
    pub game_mode_raw: i32,
    /// `true` when [`crate::android_driver_trial::DriverTrial`] blocked the custom driver after
    /// startup crashes.
    pub custom_driver_trial_blocked: bool,
    /// Optional raw bytes of the candidate custom Vulkan driver `.so` for ELF64 preflight.
    pub custom_driver_elf: Option<&'a [u8]>,
}

/// Composed Android ARM64 Vulkan runtime plan returned by
/// [`plan_android_extended_vulkan_runtime`] (`#426`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AndroidExtendedRuntimePlan<'a> {
    /// Baseline runtime plan (`adreno_layer_scratch`, `spirv_shuffle_xor`, `player_one`, thread name).
    pub base: AndroidVulkanRuntimePlan<'a>,
    /// Selected ADPF capability tier for `sdk_int`.
    pub adpf_path: crate::android_adpf::AdpfPath,
    /// Mapped Android Game Mode performance/battery hint.
    pub game_mode_hint: crate::android_adpf::GameModeHint,
    /// Effective worker count after applying thermal status clamping (`>= 1`).
    pub effective_workers: usize,
    /// Active live controller identifier selected by [`crate::pad_choice::PadChoice`] (`0` if none).
    pub active_pad_id: u32,
    /// Resolved face-button layout preset.
    pub face_layout: crate::pad_layout::FaceLayout,
    /// Requested Android `ActivityInfo` screen orientation constant (`13` full user or `6` landscape).
    pub requested_orientation: i32,
    /// Validated whole-Hz panel refresh rate (`20..=500 Hz`), if valid.
    pub panel_refresh_rate_hz: Option<u32>,
    /// Panel vblank budget in nanoseconds from [`crate::android_adpf::frame_budget_ns`], if valid.
    pub panel_frame_budget_ns: Option<u64>,
    /// Whether `ANativeWindow_setFrameRate` should be called.
    pub set_window_frame_rate: bool,
    /// Target frame interval in nanoseconds (`16_666_666` for 60 FPS; defaults to 60 FPS if `0`).
    pub target_frame_interval_ns: u64,
    /// Hinge-safe game presentation viewport inside the current window.
    pub safe_viewport: crate::android_fold::Bounds,
    /// Custom Vulkan driver `.so` preflight verdict.
    pub custom_driver_verdict: CustomDriverVerdict,
}

/// Evaluates [`plan_android_vulkan_runtime`] together with Waves 17–20 controller deduplication,
/// screen/foldable layout, frame-pacing, ADPF thermal throttling, and custom driver ELF64 `ET_DYN`
/// + 16 KiB `PT_LOAD` alignment checks (`#426`).
pub fn plan_android_extended_vulkan_runtime<'a>(
    input: &AndroidExtendedRuntimeInput<'a>,
) -> Result<AndroidExtendedRuntimePlan<'a>, AndroidRuntimePlanError> {
    let base = plan_android_vulkan_runtime(&input.base)?;
    let adpf_path = crate::android_adpf::AdpfPath::select(input.sdk_int);
    let game_mode_hint = crate::android_adpf::GameModeHint::from_android_mode(input.game_mode_raw);

    // Clamp worker concurrency under sustained thermal pressure or battery Game Mode, never < 1.
    let mut effective_workers = base.recommended_workers.max(1);
    if input.adpf_thermal_status >= 4 {
        effective_workers = 1;
    } else if input.adpf_thermal_status >= 2
        || matches!(game_mode_hint, crate::android_adpf::GameModeHint::Battery)
    {
        effective_workers = (effective_workers / 2).max(1);
    }

    let mut pad_choice = crate::pad_choice::PadChoice::new();
    let active_pad_id = pad_choice.choose(input.live_pads, input.pad_sample_time_ms);

    let requested_orientation = crate::android_screen::orientation_for(input.smallest_width_dp);
    let panel_refresh_rate_hz = crate::android_screen::refresh_rate_hz(input.display_refresh_rate);
    let panel_frame_budget_ns = crate::android_adpf::frame_budget_ns(input.display_refresh_rate);
    let set_window_frame_rate =
        crate::android_screen::should_set_window_frame_rate(input.window_frame_rate_mode);
    let target_frame_interval_ns =
        crate::frame_pacing::frame_interval_ns(input.target_fps).unwrap_or(16_666_666);
    let safe_viewport = input
        .fold
        .safe_game_viewport(input.window_width_px, input.window_height_px);

    let custom_driver_verdict = match input.custom_driver_elf {
        None => CustomDriverVerdict::UseSystemDefault,
        Some(elf_bytes) => {
            let mut cursor = std::io::Cursor::new(elf_bytes);
            let is_valid_so = crate::android_driver_file::is_aarch64_shared_object(
                &mut cursor,
                elf_bytes.len() as u64,
            );
            let is_16k_aligned =
                crate::android_driver_trial::verify_android_elf64_16k_alignment(elf_bytes).is_ok();
            if !is_valid_so || !is_16k_aligned {
                CustomDriverVerdict::RejectedInvalidElf
            } else if input.custom_driver_trial_blocked {
                CustomDriverVerdict::SkippedFailedTrial
            } else {
                CustomDriverVerdict::LoadCustom
            }
        }
    };

    Ok(AndroidExtendedRuntimePlan {
        base,
        adpf_path,
        game_mode_hint,
        effective_workers,
        active_pad_id,
        face_layout: input.face_layout,
        requested_orientation,
        panel_refresh_rate_hz,
        panel_frame_budget_ns,
        set_window_frame_rate,
        target_frame_interval_ns,
        safe_viewport,
        custom_driver_verdict,
    })
}

/// Composed Wave 22 Android thread placement, ADPF target duration, and Game Mode plan (`#436`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidThreadPlacementPlan {
    /// CPU indices assigned to [`crate::android_placement::Role::Present`].
    pub present_cpus: Vec<usize>,
    /// CPU indices assigned to [`crate::android_placement::Role::GameMain`].
    pub game_main_cpus: Vec<usize>,
    /// Fallback CPU indices excluding the slowest efficiency cluster when heterogeneous.
    pub fallback_cpus: Vec<usize>,
    /// ADPF target work duration in nanoseconds from [`crate::android_perf_hint::session_target_ns`].
    pub adpf_target_ns: i64,
    /// Parsed Android `GameManager` mode from [`crate::android_game_mode::GameMode::from_raw`].
    pub game_mode: crate::android_game_mode::GameMode,
}

/// Computes big.LITTLE thread placement masks, ADPF target work duration, and parsed
/// Android `GameManager` mode from per-CPU max clock readings, target frame rate, optional
/// panel vblank budget, and raw Game Mode integer (`#436`).
pub fn plan_android_thread_placement_and_adpf_target(
    cpu_clocks: &[Option<u64>],
    target_fps: u32,
    panel_frame_budget_ns: Option<u64>,
    game_mode_raw: i32,
) -> AndroidThreadPlacementPlan {
    let filled = crate::android_placement::fill_unknown_as_little(cpu_clocks);
    let clusters = crate::android_placement::clusters_from_max_freqs(&filled);
    let present_cpus =
        crate::android_placement::cpus_for_role(crate::android_placement::Role::Present, &clusters);
    let game_main_cpus = crate::android_placement::cpus_for_role(
        crate::android_placement::Role::GameMain,
        &clusters,
    );
    let fallback_cpus = crate::android_placement::fallback_cpus(&clusters);
    let period_ns = panel_frame_budget_ns
        .and_then(|ns| i64::try_from(ns).ok())
        .unwrap_or(0);
    let adpf_target_ns = crate::android_perf_hint::session_target_ns(period_ns, None, target_fps);
    let game_mode = crate::android_game_mode::GameMode::from_raw(game_mode_raw);

    AndroidThreadPlacementPlan {
        present_cpus,
        game_main_cpus,
        fallback_cpus,
        adpf_target_ns,
        game_mode,
    }
}

/// Composed Wave 23 Android GPU preflight, form-factor default target, and
/// opt-in thermal governor snapshot (`#443` + `#444`).
#[derive(Debug, Clone, PartialEq)]
pub struct AndroidDevicePreflightPlan {
    /// Classified Android form factor (`Phone`, `Foldable`, or `Tablet`).
    pub android_device_class: crate::device_targets::AndroidDeviceClass,
    /// Cross-platform device class derived from [`crate::device_targets::classify`].
    pub device_class: crate::device_targets::DeviceClass,
    /// Default frame-rate and vertical render-height target for `device_class`.
    pub default_target: crate::device_targets::Target,
    /// Coarse GPU tier classified from `gpu.name`.
    pub gpu_tier: crate::android_gpu::GpuTier,
    /// Vertical render-row ceiling after combining `default_target` and `gpu_tier`.
    pub max_rows: u32,
    /// Even-dimensioned `(width, height)` render target for the current window.
    pub render_size: (u32, u32),
    /// Whether automatic driver selection should keep the system Vulkan driver.
    pub keep_system_driver: bool,
    /// Preflight rejection message, or `None` when `gpu` satisfies `needs`.
    pub preflight_error: Option<String>,
    /// Selected opt-in thermal mode (from `game_mode_raw` or `Balanced` fallback).
    pub thermal_mode: crate::android_thermal::ThermalMode,
    /// Current dynamic render scale reported by the supplied [`crate::android_thermal::ThermalGovernor`].
    pub thermal_render_scale: f32,
}

/// Parameters for [`plan_android_device_preflight_and_thermal`].
#[derive(Debug)]
pub struct AndroidDevicePreflightInput<'a> {
    /// Vulkan physical-device properties collected at startup.
    pub gpu: &'a crate::android_gpu::GpuInfo,
    /// Minimum Vulkan capabilities required by the renderer.
    pub needs: crate::android_gpu::Needs,
    /// Driver hardware family key (e.g., `"adreno"` or `"mali"`).
    pub vulkan_hardware: &'a str,
    /// `Configuration.smallestScreenWidthDp`.
    pub smallest_dp: i32,
    /// Whether the device reports `android.hardware.sensor.hinge_angle`.
    pub hinge: bool,
    /// Presentation window width in pixels.
    pub screen_w: u32,
    /// Presentation window height in pixels.
    pub screen_h: u32,
    /// Optional user render-scale override in `[0.25, 1.0]`.
    pub user_scale: Option<f32>,
    /// Raw Android `GameManager` mode integer.
    pub game_mode_raw: i32,
    /// Optional opt-in thermal governor state to evaluate for this tick.
    pub thermal: Option<&'a mut crate::android_thermal::ThermalGovernor>,
    /// Completed frame window paired with `thermal`.
    pub thermal_window: Option<&'a crate::android_thermal::FrameWindow>,
    /// Monotonic timestamp in nanoseconds paired with `thermal`.
    pub now_ns: u64,
    /// ADPF thermal headroom reading paired with `thermal`.
    pub thermal_headroom: f32,
    /// Whether dynamic resolution scaling is enabled inside `thermal`.
    pub dyn_res_on: bool,
}

/// Evaluates Android GPU preflight, [`crate::device_targets`] default targets,
/// render-size budgeting, and an optional opt-in [`crate::android_thermal::ThermalGovernor`]
/// decision step (`#443` + `#444`).
pub fn plan_android_device_preflight_and_thermal(
    input: AndroidDevicePreflightInput<'_>,
) -> AndroidDevicePreflightPlan {
    let android_device_class =
        crate::device_targets::classify_android(input.smallest_dp, input.hinge);
    let device_class = crate::device_targets::classify(
        crate::device_targets::TargetOs::Android,
        crate::device_targets::Signals::Android {
            smallest_dp: input.smallest_dp,
            hinge: input.hinge,
        },
    );
    let default_target = crate::device_targets::target(device_class);
    let gpu_tier = crate::android_gpu::gpu_tier(&input.gpu.name);
    let max_rows = gpu_tier.max_rows(default_target.render_height);
    let render_size =
        crate::android_gpu::render_size(input.screen_w, input.screen_h, max_rows, input.user_scale);
    let keep_system_driver =
        crate::android_gpu::auto_keeps_system_driver(input.vulkan_hardware, &input.gpu.name);
    let preflight_error = crate::android_gpu::preflight_reason(input.gpu, &input.needs);
    let thermal_mode = crate::android_thermal::ThermalMode::from_game_mode(input.game_mode_raw)
        .unwrap_or(crate::android_thermal::ThermalMode::Balanced);
    let thermal_render_scale = match (input.thermal, input.thermal_window) {
        (Some(gov), Some(window)) => {
            let _ = gov.decide(
                thermal_mode.spec(),
                window,
                input.now_ns,
                input.thermal_headroom,
                input.dyn_res_on,
            );
            gov.render_scale()
        }
        (Some(gov), None) => gov.render_scale(),
        (None, _) => 1.0,
    };

    AndroidDevicePreflightPlan {
        android_device_class,
        device_class,
        default_target,
        gpu_tier,
        max_rows,
        render_size,
        keep_system_driver,
        preflight_error,
        thermal_mode,
        thermal_render_scale,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adreno_layer_scratch::{ADRENO_830_DEVICE_ID, QUALCOMM_VENDOR_ID};
    use crate::android_pad::{FaceButtonPreset, PadTier, USB_VENDOR_NINTENDO, USB_VENDOR_SONY};
    use crate::spirv_shuffle_xor::{
        BUILTIN_SUBGROUP_LOCAL_INVOCATION_ID, DECORATION_BUILTIN, OP_DECORATE, OP_ENTRY_POINT,
        OP_FUNCTION, OP_FUNCTION_END, OP_GROUP_NON_UNIFORM_SHUFFLE, OP_TYPE_INT, OP_VARIABLE,
        SPIRV_MAGIC_NUMBER, SPIRV_VERSION_1_4, STORAGE_CLASS_INPUT,
    };
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    fn make_valid_elf64_aarch64() -> Vec<u8> {
        let mut buf = vec![0u8; ELF64_EHDR_SIZE + 16];
        buf[0..4].copy_from_slice(&ELF_MAGIC);
        buf[4] = ELFCLASS64;
        buf[5] = ELFDATA2LSB;
        buf[6] = EV_CURRENT;
        buf[16..18].copy_from_slice(&ET_DYN.to_le_bytes());
        buf[18..20].copy_from_slice(&EM_AARCH64.to_le_bytes());
        buf[20..24].copy_from_slice(&u32::from(EV_CURRENT).to_le_bytes());
        buf[24..32].copy_from_slice(&0x1000u64.to_le_bytes());
        buf[32..40].copy_from_slice(&64u64.to_le_bytes());
        buf[56..58].copy_from_slice(&4u16.to_le_bytes());
        buf
    }

    fn make_spirv_shuffle_module() -> Vec<u32> {
        let mut words = vec![
            SPIRV_MAGIC_NUMBER,
            SPIRV_VERSION_1_4,
            0,  // generator
            20, // bound
            0,  // schema
        ];
        // OpEntryPoint GLCompute %10 "main"
        words.extend_from_slice(&[
            (5u32 << 16) | u32::from(OP_ENTRY_POINT),
            5, // GLCompute
            10,
            u32::from_le_bytes(*b"main"),
            0,
        ]);
        // OpDecorate %3 BuiltIn SubgroupLocalInvocationId
        words.extend_from_slice(&[
            (4u32 << 16) | u32::from(OP_DECORATE),
            3,
            DECORATION_BUILTIN,
            BUILTIN_SUBGROUP_LOCAL_INVOCATION_ID,
        ]);
        // OpTypeInt %1 32 0
        words.extend_from_slice(&[(4u32 << 16) | u32::from(OP_TYPE_INT), 1, 32, 0]);
        // OpVariable %2 %3 Input
        words.extend_from_slice(&[
            (4u32 << 16) | u32::from(OP_VARIABLE),
            2,
            3,
            STORAGE_CLASS_INPUT,
        ]);
        // OpFunction %4 %10 None %5
        words.extend_from_slice(&[(5u32 << 16) | u32::from(OP_FUNCTION), 4, 10, 0, 5]);
        // OpGroupNonUniformShuffle %1 %12 %6 %7 %8
        words.extend_from_slice(&[
            (6u32 << 16) | u32::from(OP_GROUP_NON_UNIFORM_SHUFFLE),
            1,
            12,
            6,
            7,
            8,
        ]);
        // OpFunctionEnd
        words.push((1u32 << 16) | u32::from(OP_FUNCTION_END));
        words
    }

    #[test]
    fn elf64_aarch64_validator_accepts_valid_and_rejects_malformed() {
        let valid = make_valid_elf64_aarch64();
        let hdr = validate_android_elf_aarch64(&valid).unwrap();
        assert_eq!(hdr.object_type, ET_DYN);
        assert_eq!(hdr.machine, EM_AARCH64);
        assert_eq!(hdr.elf_version, 1);
        assert_eq!(hdr.entry_point, 0x1000);
        assert_eq!(hdr.program_header_offset, 64);
        assert_eq!(hdr.program_header_count, 4);

        // Truncated
        assert_eq!(
            validate_android_elf_aarch64(&valid[..63]),
            Err(AndroidElfError::Truncated {
                actual_bytes: 63,
                required_bytes: 64
            })
        );

        // Wrong magic
        let mut bad_magic = valid.clone();
        bad_magic[0] = 0x00;
        assert_eq!(
            validate_android_elf_aarch64(&bad_magic),
            Err(AndroidElfError::InvalidMagic([0x00, b'E', b'L', b'F']))
        );

        // ELF32 class
        let mut bad_class = valid.clone();
        bad_class[4] = 1;
        assert_eq!(
            validate_android_elf_aarch64(&bad_class),
            Err(AndroidElfError::UnsupportedClass(1))
        );

        // Big-endian
        let mut bad_endian = valid.clone();
        bad_endian[5] = 2;
        assert_eq!(
            validate_android_elf_aarch64(&bad_endian),
            Err(AndroidElfError::UnsupportedEndianness(2))
        );

        // Bad ident version
        let mut bad_iver = valid.clone();
        bad_iver[6] = 2;
        assert_eq!(
            validate_android_elf_aarch64(&bad_iver),
            Err(AndroidElfError::UnsupportedIdentVersion(2))
        );

        // ET_EXEC instead of ET_DYN
        let mut bad_type = valid.clone();
        bad_type[16..18].copy_from_slice(&2u16.to_le_bytes());
        assert_eq!(
            validate_android_elf_aarch64(&bad_type),
            Err(AndroidElfError::UnsupportedObjectType(2))
        );

        // EM_X86_64 (62) instead of EM_AARCH64 (183)
        let mut bad_mach = valid.clone();
        bad_mach[18..20].copy_from_slice(&62u16.to_le_bytes());
        assert_eq!(
            validate_android_elf_aarch64(&bad_mach),
            Err(AndroidElfError::UnsupportedMachine(62))
        );

        // Bad e_version
        let mut bad_ver = valid;
        bad_ver[20..24].copy_from_slice(&9u32.to_le_bytes());
        assert_eq!(
            validate_android_elf_aarch64(&bad_ver),
            Err(AndroidElfError::UnsupportedElfVersion(9))
        );
    }

    #[test]
    fn plan_android_vulkan_runtime_integrates_adreno_spirv_cpu_pad_and_thread_name() {
        let clocks = [
            CpuClock {
                cpu_index: 0,
                max_khz: Some(2_000_000),
            },
            CpuClock {
                cpu_index: 1,
                max_khz: Some(2_000_000),
            },
            CpuClock {
                cpu_index: 2,
                max_khz: Some(3_200_000),
            },
            CpuClock {
                cpu_index: 3,
                max_khz: Some(3_200_000),
            },
        ];
        let pads = [
            AndroidPadCandidate {
                device_id: 1,
                descriptor: "uinput-xiaomi",
                is_external: false,
                is_virtual: true,
                has_full_controls: true,
                vendor_id: 0,
                product_id: 0,
                has_active_input: true,
            },
            AndroidPadCandidate {
                device_id: 7,
                descriptor: "bt-switch-pro",
                is_external: true,
                is_virtual: false,
                has_full_controls: true,
                vendor_id: USB_VENDOR_NINTENDO,
                product_id: 0x2009,
                has_active_input: false,
            },
        ];

        let input = AndroidVulkanRuntimeInput {
            device: VulkanDeviceObservation {
                vendor_id: QUALCOMM_VENDOR_ID,
                device_id: ADRENO_830_DEVICE_ID,
                device_name: Some("Adreno (TM) 830"),
                driver_name: Some("Qualcomm Technologies Inc. Adreno Vulkan Driver V@0762.12"),
            },
            layer_scratch_policy: LayerScratchPolicy::AutoHardwareMatch,
            available_cores: 4,
            cpu_clocks: &clocks,
            requested_workers: 8,
            pad_candidates: &pads,
            chosen_pad_descriptor: None,
            pad_layout_override: PadLayoutOverride::Auto,
            render_thread_name: "oot-vk-render-thread-long\x07",
        };

        let plan = plan_android_vulkan_runtime(&input).unwrap();
        assert!(plan.is_adreno_830_proprietary);
        assert!(plan.enable_adreno_layer_scratch);
        assert!(plan.enable_spirv_shuffle_xor);
        assert_eq!(plan.cpu_worker_limit, 2);
        assert_eq!(plan.recommended_workers, 2);
        assert_eq!(plan.render_thread_name.as_str(), "oot-vk-render-t");

        let p1 = plan.player_one.expect("external pad should win");
        assert_eq!(p1.device_id, 7);
        assert_eq!(p1.tier, PadTier::ExternalController);
        assert_eq!(p1.layout.effective_preset, FaceButtonPreset::Nintendo);

        // SPIR-V workaround executes when enabled.
        let spv = make_spirv_shuffle_module();
        let rewritten = plan.apply_spirv_workarounds(&spv);
        assert_eq!(rewritten.rewritten_sites, 1);
        assert_eq!(rewritten.entrypoint_interfaces_added, 1);

        // Layer-scratch slot predicate activates on 2+ distinct layers of same cubemap mip.
        let slots = [
            ColorAttachmentSlot::bound(42, 0, 0, true),
            ColorAttachmentSlot::bound(42, 0, 1, true),
        ];
        assert_eq!(plan.layer_scratch_slots(&slots, 1, 1), 2);

        // Mesa Turnip on Qualcomm disables both proprietary workarounds.
        let mut turnip_input = input;
        turnip_input.device.driver_name = Some("Mesa Turnip 25.0");
        turnip_input.pad_candidates = &[AndroidPadCandidate {
            device_id: 9,
            descriptor: "usb-dualsense",
            is_external: true,
            is_virtual: false,
            has_full_controls: true,
            vendor_id: USB_VENDOR_SONY,
            product_id: 0x0CE6,
            has_active_input: false,
        }];
        let turnip_plan = plan_android_vulkan_runtime(&turnip_input).unwrap();
        assert!(!turnip_plan.is_adreno_830_proprietary);
        assert!(!turnip_plan.enable_adreno_layer_scratch);
        assert!(!turnip_plan.enable_spirv_shuffle_xor);
        assert_eq!(turnip_plan.layer_scratch_slots(&slots, 1, 1), 0);
        let untouched = turnip_plan.apply_spirv_workarounds(&spv);
        assert_eq!(untouched.rewritten_sites, 0);
        assert!(matches!(untouched.words, Cow::Borrowed(_)));
    }

    #[test]
    fn resolve_android_game_library_priority_and_fail_closed_checks() {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        #[cfg(windows)]
        let temp_base = std::env::temp_dir();
        #[cfg(not(windows))]
        let temp_base =
            std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let base = temp_base.join(format!("oot-android-rt-lib-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();

        // Empty path & traversal rejected.
        assert_eq!(
            resolve_android_game_library(Path::new(""))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(
            resolve_android_game_library(&base.join("../escape"))
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidInput
        );

        // Empty generation dir -> NotFound.
        assert_eq!(
            resolve_android_game_library(&base).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );

        // 3rd priority: librelink.so
        std::fs::write(base.join("librelink.so"), b"legacy").unwrap();
        assert_eq!(
            resolve_android_game_library(&base).unwrap(),
            base.join("librelink.so")
        );

        // 2nd priority: lib/arm64-v8a/librelink_game.so
        std::fs::create_dir_all(base.join("lib/arm64-v8a")).unwrap();
        std::fs::write(base.join("lib/arm64-v8a/librelink_game.so"), b"abi").unwrap();
        assert_eq!(
            resolve_android_game_library(&base).unwrap(),
            base.join("lib/arm64-v8a/librelink_game.so")
        );

        // 1st priority: librelink_game.so
        std::fs::write(base.join("librelink_game.so"), b"direct").unwrap();
        assert_eq!(
            resolve_android_game_library(&base).unwrap(),
            base.join("librelink_game.so")
        );

        // Non-regular candidate (directory) rejected with InvalidInput.
        std::fs::remove_file(base.join("librelink_game.so")).unwrap();
        std::fs::create_dir(base.join("librelink_game.so")).unwrap();
        assert_eq!(
            resolve_android_game_library(&base).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        std::fs::remove_dir(base.join("librelink_game.so")).unwrap();

        // Symlink rejection on Unix.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let outside = base.join("outside.so");
            std::fs::write(&outside, b"outside").unwrap();
            symlink(&outside, base.join("librelink_game.so")).unwrap();
            assert_eq!(
                resolve_android_game_library(&base).unwrap_err().kind(),
                io::ErrorKind::InvalidInput
            );
            std::fs::remove_file(base.join("librelink_game.so")).unwrap();

            let linked_dir = base.join("linked-gen");
            symlink(&base, &linked_dir).unwrap();
            assert_eq!(
                resolve_android_game_library(&linked_dir)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
        }

        let _ = std::fs::remove_dir_all(&base);
    }
}
