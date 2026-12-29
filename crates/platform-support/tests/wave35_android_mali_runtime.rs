// SPDX-License-Identifier: GPL-3.0-only
//! Wave 35B tests for Arm Mali / Immortalis (`SA1`–`SA7`) Android runtime integration.

use oot_platform_support::adreno_layer_scratch::{LayerScratchPolicy, VulkanDeviceObservation};
use oot_platform_support::android_cpu::CpuClock;
use oot_platform_support::android_mali::{ARM_MALI_VENDOR_ID, SPIRV_MAGIC};
use oot_platform_support::android_pad::PadLayoutOverride;
use oot_platform_support::android_runtime::{
    is_arm_mali_device, plan_android_mali_policy, plan_android_vulkan_runtime,
    AndroidVulkanRuntimeInput, MaliSpirvSanitizer,
};

fn base_input<'a>(
    device: VulkanDeviceObservation<'a>,
    clocks: &'a [CpuClock],
) -> AndroidVulkanRuntimeInput<'a> {
    AndroidVulkanRuntimeInput {
        device,
        layer_scratch_policy: LayerScratchPolicy::AutoHardwareMatch,
        available_cores: 8,
        cpu_clocks: clocks,
        requested_workers: 4,
        pad_candidates: &[],
        chosen_pad_descriptor: None,
        pad_layout_override: PadLayoutOverride::Auto,
        render_thread_name: "oot-vk-render",
    }
}

#[test]
fn galaxy_tab_s12_immortalis_and_pixel_fold_mali_activate_mali_policy() {
    let tab_s12 = VulkanDeviceObservation {
        vendor_id: ARM_MALI_VENDOR_ID,
        device_id: 0xB8A3,
        device_name: Some("Immortalis-G925"),
        driver_name: Some("Arm proprietary"),
    };
    let pixel_fold = VulkanDeviceObservation {
        vendor_id: ARM_MALI_VENDOR_ID,
        device_id: 0xA867,
        device_name: Some("Mali-G710"),
        driver_name: Some("Arm proprietary"),
    };
    let adreno = VulkanDeviceObservation {
        vendor_id: 0x5143,
        device_id: 0x0403_0000,
        device_name: Some("Adreno 830"),
        driver_name: Some("Qualcomm Technologies Inc. Adreno Vulkan Driver"),
    };

    for mali in [tab_s12, pixel_fold] {
        assert!(is_arm_mali_device(&mali));
        let policy = plan_android_mali_policy(&mali);
        assert!(policy.is_arm_mali);
        assert!(policy.sanitize_float_controls2);
        assert!(policy.disable_d16_depth_bias);
        assert!(policy.ssbo_push_stage);
        assert!(policy.tbdr.mask_unwritten_mrt_targets);
        assert!(policy.tbdr.cpu_bc_texture_decode);
    }

    assert!(!is_arm_mali_device(&adreno));
    let adreno_policy = plan_android_mali_policy(&adreno);
    assert!(!adreno_policy.is_arm_mali);
    assert!(!adreno_policy.sanitize_float_controls2);
    assert!(!adreno_policy.disable_d16_depth_bias);
}

#[test]
fn spirv_float_controls2_sanitizer_and_d16_ssbo_guards() {
    let clocks: Vec<CpuClock> = (0..8)
        .map(|cpu_index| CpuClock {
            cpu_index,
            max_khz: Some(3_000_000),
        })
        .collect();
    let mali = VulkanDeviceObservation {
        vendor_id: ARM_MALI_VENDOR_ID,
        device_id: 0xB8A3,
        device_name: Some("Immortalis-G925"),
        driver_name: Some("Arm proprietary"),
    };
    let plan = plan_android_vulkan_runtime(&base_input(mali, &clocks)).unwrap();

    // Minimal SPIR-V containing Shader capability (1), ShaderFloatControls2 (6029),
    // OpExtension "SPV_KHR_float_controls2", and OpExecutionModeId FPFastMathDefault (4028).
    let ext_bytes = b"SPV_KHR_float_controls2\0";
    let ext_words: Vec<u32> = ext_bytes
        .chunks(4)
        .map(|c| {
            let mut b = [0u8; 4];
            b[..c.len()].copy_from_slice(c);
            u32::from_le_bytes(b)
        })
        .collect();

    let mut spirv = vec![SPIRV_MAGIC, 0x0001_0500, 0, 16, 0];
    spirv.push((2 << 16) | 17); // OpCapability Shader
    spirv.push(1);
    spirv.push((2 << 16) | 17); // OpCapability ShaderFloatControls2
    spirv.push(6029);
    spirv.push((((1 + ext_words.len()) as u32) << 16) | 10); // OpExtension
    spirv.extend_from_slice(&ext_words);
    spirv.push((4 << 16) | 331); // OpExecutionModeId FPFastMathDefault
    spirv.push(1);
    spirv.push(4028);
    spirv.push(2);

    let sanitized = plan.apply_all_spirv_workarounds(&spirv, false);
    assert!(sanitized.len() < spirv.len());
    assert_eq!(sanitized[0], SPIRV_MAGIC);
    // Keeping it when supported leaves module intact.
    assert_eq!(plan.apply_all_spirv_workarounds(&spirv, true), spirv);
    assert_eq!(
        MaliSpirvSanitizer::strip_float_controls2(&sanitized),
        sanitized
    );

    assert!(!plan.mali_depth_bias_allowed(&mali, true));
    assert!(plan.mali_depth_bias_allowed(&mali, false));
    assert_eq!(
        plan.mali_push_constant_ssbo_plan(&mali, 160, 128),
        Some(192)
    );
    assert_eq!(plan.mali_push_constant_ssbo_plan(&mali, 128, 128), None);

    let adreno = VulkanDeviceObservation {
        vendor_id: 0x5143,
        device_id: 0x0403_0000,
        device_name: Some("Adreno 830"),
        driver_name: Some("Qualcomm proprietary"),
    };
    assert!(plan.mali_depth_bias_allowed(&adreno, true));
    assert_eq!(plan.mali_push_constant_ssbo_plan(&adreno, 160, 128), None);
}
