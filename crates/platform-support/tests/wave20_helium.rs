// SPDX-License-Identifier: GPL-3.0-only
//! Wave 20B integration tests covering `android_screen`, `android_fold`, `metal_texview_cache`,
//! and `plan_android_extended_vulkan_runtime` (`#425`, `#426`).

use oot_platform_support::adreno_layer_scratch::{LayerScratchPolicy, VulkanDeviceObservation};
use oot_platform_support::android_adpf::{AdpfPath, GameModeHint};
use oot_platform_support::android_cpu::CpuClock;
use oot_platform_support::android_fold::{Bounds, Fold};
use oot_platform_support::android_pad::{AndroidPadCandidate, PadLayoutOverride};
use oot_platform_support::android_runtime::{
    plan_android_extended_vulkan_runtime, AndroidExtendedRuntimeInput, AndroidVulkanRuntimeInput,
    CustomDriverVerdict, DEFAULT_ANDROID_RENDER_THREAD_NAME,
};
use oot_platform_support::android_screen::{ORIENTATION_FULL_USER, ORIENTATION_SENSOR_LANDSCAPE};
use oot_platform_support::metal_texview_cache::{MetalBaseViewCache, MetalViewKey, VB_AGE};
use oot_platform_support::pad_choice::Pad;
use oot_platform_support::pad_layout::FaceLayout;

fn synthetic_elf64_aarch64_so(align: u64, et_type: u16, machine: u16) -> Vec<u8> {
    let mut buf = vec![0u8; 128];
    buf[0..4].copy_from_slice(&[0x7f, b'E', b'L', b'F']);
    buf[4] = 2; // ELFCLASS64
    buf[5] = 1; // ELFDATA2LSB
    buf[6] = 1; // EV_CURRENT
    buf[16..18].copy_from_slice(&et_type.to_le_bytes());
    buf[18..20].copy_from_slice(&machine.to_le_bytes());
    buf[20..24].copy_from_slice(&1u32.to_le_bytes());
    buf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff = 64
    buf[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize = 56
    buf[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum = 1
                                                      // Single PT_LOAD program header at offset 64..120
    buf[64..68].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
    buf[68..72].copy_from_slice(&5u32.to_le_bytes()); // PF_R | PF_X
    buf[88..96].copy_from_slice(&128u64.to_le_bytes()); // p_filesz
    buf[96..104].copy_from_slice(&128u64.to_le_bytes()); // p_memsz
    buf[112..120].copy_from_slice(&align.to_le_bytes()); // p_align
    buf
}

fn sample_base_input<'a>(
    clocks: &'a [CpuClock],
    pads: &'a [AndroidPadCandidate<'a>],
) -> AndroidVulkanRuntimeInput<'a> {
    AndroidVulkanRuntimeInput {
        device: VulkanDeviceObservation {
            vendor_id: 0x5143,
            device_id: 0x4305_1401,
            device_name: Some("Adreno (TM) 830"),
            driver_name: Some(
                "Qualcomm Technologies Inc. Adreno Vulkan Driver V@0777.0 (libllvm-qgl.so)",
            ),
        },
        layer_scratch_policy: LayerScratchPolicy::AutoHardwareMatch,
        available_cores: 8,
        cpu_clocks: clocks,
        requested_workers: 6,
        pad_candidates: pads,
        chosen_pad_descriptor: None,
        pad_layout_override: PadLayoutOverride::Auto,
        render_thread_name: DEFAULT_ANDROID_RENDER_THREAD_NAME,
    }
}

#[test]
fn extended_android_runtime_happy_path_tabletop_and_16k_custom_driver() {
    let clocks = [
        CpuClock {
            cpu_index: 0,
            max_khz: Some(2_200_000),
        },
        CpuClock {
            cpu_index: 1,
            max_khz: Some(2_200_000),
        },
        CpuClock {
            cpu_index: 2,
            max_khz: Some(3_200_000),
        },
        CpuClock {
            cpu_index: 3,
            max_khz: Some(3_200_000),
        },
        CpuClock {
            cpu_index: 4,
            max_khz: Some(3_200_000),
        },
        CpuClock {
            cpu_index: 5,
            max_khz: Some(3_200_000),
        },
        CpuClock {
            cpu_index: 6,
            max_khz: Some(4_300_000),
        },
        CpuClock {
            cpu_index: 7,
            max_khz: Some(4_300_000),
        },
    ];
    let pads = [AndroidPadCandidate {
        device_id: 10,
        descriptor: "usb-xbox-pad",
        is_external: true,
        is_virtual: false,
        has_full_controls: true,
        vendor_id: 0x045e,
        product_id: 0x0b12,
        has_active_input: true,
    }];
    let live_pads = [
        Pad {
            id: 10,
            buttons: 0x1,
            left_trigger: 0,
            right_trigger: 0,
        },
        Pad {
            id: 11,
            buttons: 0x1,
            left_trigger: 0,
            right_trigger: 0,
        },
    ];
    let valid_driver = synthetic_elf64_aarch64_so(16_384, 3, 183);

    let ext_input = AndroidExtendedRuntimeInput {
        base: sample_base_input(&clocks, &pads),
        sdk_int: 35,
        live_pads: &live_pads,
        pad_sample_time_ms: 100,
        face_layout: FaceLayout::Xbox,
        smallest_width_dp: 720,
        display_refresh_rate: 119.88,
        window_frame_rate_mode: "auto",
        target_fps: 60,
        fold: Fold::from_bridge(2, false, true, 0, 900, 2208, 20),
        window_width_px: 2208,
        window_height_px: 1840,
        adpf_thermal_status: 1,
        game_mode_raw: 2,
        custom_driver_trial_blocked: false,
        custom_driver_elf: Some(&valid_driver),
    };

    let plan = plan_android_extended_vulkan_runtime(&ext_input).expect("extended plan succeeds");
    assert!(plan.base.is_adreno_830_proprietary);
    assert_eq!(plan.adpf_path, AdpfPath::SetThreads);
    assert_eq!(plan.game_mode_hint, GameModeHint::Performance);
    assert_eq!(plan.requested_orientation, ORIENTATION_FULL_USER);
    assert_eq!(plan.panel_refresh_rate_hz, Some(120));
    assert!(plan.set_window_frame_rate);
    assert_eq!(plan.target_frame_interval_ns, 16_666_666);
    assert_eq!(
        plan.safe_viewport,
        Bounds {
            x: 0,
            y: 0,
            w: 2208,
            h: 900
        }
    );
    assert_eq!(plan.active_pad_id, 10);
    assert_eq!(plan.face_layout, FaceLayout::Xbox);
    assert_eq!(plan.custom_driver_verdict, CustomDriverVerdict::LoadCustom);
    assert_eq!(plan.effective_workers, plan.base.recommended_workers);
}

#[test]
fn extended_android_runtime_clamps_thermal_workers_and_rejects_bad_custom_drivers() {
    let clocks = [
        CpuClock {
            cpu_index: 0,
            max_khz: Some(3_000_000),
        },
        CpuClock {
            cpu_index: 1,
            max_khz: Some(3_000_000),
        },
        CpuClock {
            cpu_index: 2,
            max_khz: Some(3_000_000),
        },
        CpuClock {
            cpu_index: 3,
            max_khz: Some(3_000_000),
        },
    ];
    let bad_4k_driver = synthetic_elf64_aarch64_so(4096, 3, 183);
    let mut input = AndroidExtendedRuntimeInput {
        base: sample_base_input(&clocks, &[]),
        sdk_int: 34,
        live_pads: &[],
        pad_sample_time_ms: 0,
        face_layout: FaceLayout::Nintendo,
        smallest_width_dp: 412,
        display_refresh_rate: 60.0,
        window_frame_rate_mode: "off",
        target_fps: 30,
        fold: Fold::default(),
        window_width_px: 2400,
        window_height_px: 1080,
        adpf_thermal_status: 4, // THERMAL_STATUS_CRITICAL -> clamps workers to 1
        game_mode_raw: 3,       // BATTERY
        custom_driver_trial_blocked: false,
        custom_driver_elf: Some(&bad_4k_driver),
    };

    let plan_4k = plan_android_extended_vulkan_runtime(&input).expect("plan");
    assert_eq!(plan_4k.requested_orientation, ORIENTATION_SENSOR_LANDSCAPE);
    assert!(!plan_4k.set_window_frame_rate);
    assert_eq!(plan_4k.game_mode_hint, GameModeHint::Battery);
    assert_eq!(plan_4k.effective_workers, 1);
    assert_eq!(
        plan_4k.custom_driver_verdict,
        CustomDriverVerdict::RejectedInvalidElf
    );

    // Carbon regression test: 16 KiB PT_LOAD aligned ET_EXEC (et_type = 2, not ET_DYN = 3) MUST be rejected!
    let bad_et_exec = synthetic_elf64_aarch64_so(16_384, 2, 183);
    input.custom_driver_elf = Some(&bad_et_exec);
    let plan_exec = plan_android_extended_vulkan_runtime(&input).expect("plan");
    assert_eq!(
        plan_exec.custom_driver_verdict,
        CustomDriverVerdict::RejectedInvalidElf
    );

    // Valid ELF64 ET_DYN 16 KiB driver skipped when crash trial blocked it.
    let valid_driver = synthetic_elf64_aarch64_so(16_384, 3, 183);
    input.custom_driver_elf = Some(&valid_driver);
    input.custom_driver_trial_blocked = true;
    input.adpf_thermal_status = 2; // MODERATE -> halves workers (>= 1)
    let plan_trial = plan_android_extended_vulkan_runtime(&input).expect("plan");
    assert_eq!(
        plan_trial.custom_driver_verdict,
        CustomDriverVerdict::SkippedFailedTrial
    );
    assert!(plan_trial.effective_workers >= 1);
    assert!(plan_trial.effective_workers < plan_trial.base.recommended_workers);
}

#[test]
fn metal_base_view_cache_end_to_end_lifecycle() {
    let mut cache = MetalBaseViewCache::new();
    let key = MetalViewKey {
        pixel_format: 70,
        texture_type: 2,
        level_start: 0,
        level_count: 1,
        slice_start: 0,
        slice_count: 1,
        swizzle: [2, 3, 4, 5],
    };
    assert!(cache.insert(42, key, 9001, 500, false));
    assert_eq!(cache.lookup(42, &key, 500 + VB_AGE, false), Some(9001));
    assert!(!cache.on_parent_deferred_release(42, true));
    assert!(cache.on_parent_deferred_release(42, false));
    assert_eq!(cache.lookup(42, &key, 500 + VB_AGE + 1, false), None);
}
