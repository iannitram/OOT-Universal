// SPDX-License-Identifier: GPL-3.0-only
//! Wave 20A integration tests covering `gpu_caps`, `cpu_level`, and `screen_fit` (`#423`, `#424`).

use std::ffi::OsStr;

use oot_platform_support::cpu_level::{
    arm64_cpu_missing, build_level, level_of, level_problem, ARMV8_1_REQUIRED, NOT_X86, V2, V3,
};
use oot_platform_support::gpu_caps::{
    classify, pick_shape, pipeline_retry_flags, ComponentType, CoopShape, DriverFamily,
    PipelineRetryLogBudget, PipelineRetryOutcome, Vendor, VkPipelineKind,
    DEVICE_TYPE_INTEGRATED_GPU, MAX_PIPELINE_RETRY_LOGS, SHAPE_16X16X16_F16, SHAPE_16X8X16_F16,
    VENDOR_AMD, VENDOR_QUALCOMM, VK_ERROR_OUT_OF_DEVICE_MEMORY, VK_ERROR_UNKNOWN,
    VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT, VK_SUCCESS,
};
use oot_platform_support::screen_fit::{
    choose, fit_aspect_viewport, game_mode, sdl_video_driver_hint, Layout, ScreenPlatform,
    TextSize, WindowMode, DEFAULT_DESIGN, MIN_SCALE,
};

#[test]
fn gpu_caps_classifies_steamos_radv_adreno_turnip_and_pipeline_retries() {
    let strix_radv = classify(VENDOR_AMD, DEVICE_TYPE_INTEGRATED_GPU, 3);
    assert_eq!(strix_radv.vendor, Vendor::Amd);
    assert!(strix_radv.amd_integrated());
    assert!(strix_radv.is_radv());

    let adreno_turnip = classify(VENDOR_QUALCOMM, DEVICE_TYPE_INTEGRATED_GPU, 18);
    assert_eq!(adreno_turnip.driver, DriverFamily::MesaTurnip);
    assert!(!adreno_turnip.amd_integrated());

    let rdna3_shapes = [
        SHAPE_16X16X16_F16,
        CoopShape::f16_inputs(16, 16, 16, ComponentType::F32),
    ];
    assert_eq!(
        pick_shape(&rdna3_shapes, &[SHAPE_16X8X16_F16, SHAPE_16X16X16_F16]),
        Some(SHAPE_16X16X16_F16)
    );
    assert_eq!(pick_shape(&[], &[SHAPE_16X8X16_F16]), None);

    assert_eq!(pipeline_retry_flags(VK_SUCCESS, 0), None);
    assert_eq!(pipeline_retry_flags(VK_ERROR_OUT_OF_DEVICE_MEMORY, 0), None);
    assert_eq!(
        pipeline_retry_flags(VK_ERROR_UNKNOWN, 0x10),
        Some(0x10 | VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT)
    );
    assert_eq!(
        pipeline_retry_flags(
            VK_ERROR_UNKNOWN,
            VK_PIPELINE_CREATE_DISABLE_OPTIMIZATION_BIT
        ),
        None
    );

    let mut budget = PipelineRetryLogBudget::new();
    let outcome = PipelineRetryOutcome {
        kind: VkPipelineKind::Compute,
        program_key: None,
        first_result: VK_ERROR_UNKNOWN,
        retry_result: VK_SUCCESS,
    };
    for _ in 0..MAX_PIPELINE_RETRY_LOGS {
        assert!(budget.record(&outcome).is_some());
    }
    assert!(budget.record(&outcome).is_none());
}

#[test]
fn cpu_level_and_screen_fit_cover_all_four_active_platforms() {
    assert_eq!(level_of(|_| true), V3);
    assert_eq!(build_level(V2), V2);
    assert_eq!(build_level(NOT_X86), V3);
    assert_eq!(
        level_problem(V3, V2, |f| f != "avx2").as_deref(),
        Some("cpu: the library is built for x86-64-v3, this processor lacks AVX2")
    );

    let arm_v80 = "Features\t: fp asimd crc32\n";
    let arm_v82 = "Features\t: fp asimd crc32 atomics\n";
    assert_eq!(
        arm64_cpu_missing(arm_v80, ARMV8_1_REQUIRED),
        Some("atomics")
    );
    assert_eq!(arm64_cpu_missing(arm_v82, ARMV8_1_REQUIRED), None);

    assert!(game_mode(Some("KDE:gamescope"), false));
    assert_eq!(
        sdl_video_driver_hint(None, Some(OsStr::new(":0"))),
        Some("x11,wayland")
    );
    assert_eq!(
        WindowMode::detect_for(ScreenPlatform::Android, false, None, false),
        WindowMode::FullScreen
    );
    assert_eq!(
        WindowMode::detect_for(ScreenPlatform::Windows, false, None, false),
        WindowMode::Window
    );

    let choice = choose(2560, 1600, 2.0, DEFAULT_DESIGN, TextSize::Large, |_| true);
    assert!(choice.fitted);
    assert_eq!(choice.fit.layout, Layout::Wide);
    assert!((choice.fit.scale - 1.0).abs() < 1e-6);

    let degenerate = choose(
        u32::MAX,
        u32::MAX,
        1.0e-40,
        DEFAULT_DESIGN,
        TextSize::Normal,
        |_| true,
    );
    assert!(!degenerate.fitted);
    assert_eq!(degenerate.fit.scale, MIN_SCALE);

    assert_eq!(
        fit_aspect_viewport(1280, 800, 16, 9),
        Some((0, 40, 1280, 720))
    );
}
