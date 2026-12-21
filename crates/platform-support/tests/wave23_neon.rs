// SPDX-License-Identifier: MIT
//! Hermetic integration tests for Wave 23 Neon modules (`#443` + `#444`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use oot_platform_support::android_gpu::{
    adreno_model, api_version, auto_keeps_system_driver, gpu_tier, preflight_reason, render_size,
    GpuInfo, GpuTier, Needs, NO_DRIVER, NO_GPU, NO_INSTANCE,
};
use oot_platform_support::android_runtime::{
    plan_android_device_preflight_and_thermal, AndroidDevicePreflightInput,
};
use oot_platform_support::android_thermal::{
    frame_bin, FrameWindow, ThermalEvent, ThermalGovernor, ThermalMode, FRAME_CUTOFF_NS, K_BINS,
    K_CPU_START_LEVEL,
};
use oot_platform_support::device_targets::{
    classify, classify_android, target, AndroidDeviceClass, DeviceClass, Signals, Target, TargetOs,
    Targets, HINGE_FEATURE, TABLET_MIN_DP, TARGET_30_720, TARGET_60_1080,
};

const SAMPLE_DISCOVER: &str = "\
kgpu 680000000
freqs 305000000 441000000 580000000 680000000
limit 2400000
policy 0 1800000 1800000 1200000 1500000 1800000
policy 4 2800000 2800000 1200000 1600000 2100000 2800000
zone 0 battery
zone 1 cpu-1-0
id 0
";

#[test]
fn android_gpu_detection_tiers_and_preflight_edge_cases() {
    assert!(!NO_DRIVER.is_empty());
    assert!(!NO_INSTANCE.is_empty());
    assert!(!NO_GPU.is_empty());

    assert_eq!(adreno_model("Turnip Adreno (TM) 740"), 740);
    assert_eq!(adreno_model("Adreno (TM) 830"), 830);
    assert_eq!(gpu_tier("Adreno (TM) 830"), GpuTier::Fast);
    assert_eq!(gpu_tier("Mali-G78"), GpuTier::Mid);
    assert_eq!(gpu_tier("Mali-G610 MC2"), GpuTier::Slow);
    assert!(auto_keeps_system_driver("adreno", "Adreno (TM) 830"));
    assert!(!auto_keeps_system_driver("adreno", "Adreno (TM) 740"));

    assert_eq!(render_size(0, 1080, 720, None), (0, 0));
    assert_eq!(render_size(1920, 0, 720, None), (0, 0));
    assert_eq!(render_size(1920, 1080, 0, None), (0, 0));
    assert_eq!(render_size(2400, 1080, 1080, Some(f32::NAN)), (2400, 1080));
    assert_eq!(
        render_size(2400, 1080, 1080, Some(f32::INFINITY)),
        (2400, 1080)
    );
    assert_eq!(
        render_size(u32::MAX, u32::MAX, u32::MAX, Some(1.0)),
        (u32::MAX - 1, u32::MAX - 1)
    );

    let info = GpuInfo {
        name: "Adreno (TM) 740".to_string(),
        api: api_version((1 << 22) | (3 << 12)),
        graphics_queue: true,
        dynamic_rendering: true,
    };
    let needs = Needs {
        min_api: (1, 3),
        dynamic_rendering: true,
    };
    assert_eq!(preflight_reason(&info, &needs), None);
}

#[test]
fn device_targets_enforces_four_os_scope_and_android_classes() {
    assert_eq!(TargetOs::ALL.len(), 4);
    assert_eq!(TABLET_MIN_DP, 600);
    assert_eq!(HINGE_FEATURE, "android.hardware.sensor.hinge_angle");

    assert_eq!(classify_android(599, false), AndroidDeviceClass::Phone);
    assert_eq!(classify_android(600, false), AndroidDeviceClass::Tablet);
    assert_eq!(classify_android(840, true), AndroidDeviceClass::Foldable);

    assert_eq!(
        classify(TargetOs::Linux, Signals::None),
        DeviceClass::Computer
    );
    assert_eq!(
        classify(TargetOs::Windows, Signals::None),
        DeviceClass::Computer
    );
    assert_eq!(
        classify(TargetOs::Mac, Signals::None),
        DeviceClass::Computer
    );
    assert_eq!(target(DeviceClass::Computer), TARGET_60_1080);
    assert_eq!(target(DeviceClass::Tablet), TARGET_60_1080);
    assert_eq!(target(DeviceClass::Foldable), TARGET_30_720);
    assert_eq!(target(DeviceClass::Phone), TARGET_30_720);

    let custom = Targets::default().with(
        DeviceClass::Phone,
        Target {
            fps: 60,
            render_height: 720,
        },
    );
    assert_eq!(custom.target(DeviceClass::Phone).fps, 60);
    assert_eq!(custom.target(DeviceClass::Foldable), TARGET_30_720);
}

#[test]
fn thermal_governor_handles_non_finite_and_clock_regression_inputs() {
    let mut gov = ThermalGovernor::new();
    assert_eq!(
        gov.discover_parse("id 1000\n"),
        Err(ThermalEvent::NotRoot { uid: 1000 })
    );
    gov.discover_parse(SAMPLE_DISCOVER).expect("discover ok");

    assert_eq!(frame_bin(100, 0), 0);
    assert_eq!(frame_bin(-10, 16_666_666), 0);
    assert_eq!(frame_bin(i64::MAX, 1), K_BINS - 1);

    let mut win = FrameWindow::new(16_666_666);
    assert!(!win.record(FRAME_CUTOFF_NS + 1, 1_000_000));
    for _ in 0..25 {
        assert!(win.record(16_666_666, 8_000_000));
    }

    let spec = ThermalMode::Balanced.spec();
    let _ = gov.decide(spec, &win, 50_000_000_000, f32::NAN, true);
    assert_eq!(gov.headroom(), -1.0);
    let _ = gov.decide(spec, &win, 10_000_000_000, f32::NEG_INFINITY, true);
    assert_eq!(gov.headroom(), -1.0);
    assert!(gov.load().1.is_finite());

    gov.discover_parse(SAMPLE_DISCOVER).expect("discover ok");
    let _ = gov.sample_parse("t 99999999999999999\nbat 99999999999999999\n");
    assert_eq!(gov.temp(), i32::MAX);
    assert_eq!(gov.battery(), i32::MAX);

    let caps = gov.plan_caps(spec);
    assert!(!caps.writes.is_empty());
    gov.mark_restored();
    gov.reset_on_resume();
    assert_eq!(gov.cpu_level(), K_CPU_START_LEVEL);
}

#[test]
fn runtime_helper_composes_gpu_device_targets_and_thermal_governor() {
    let gpu = GpuInfo {
        name: "Adreno (TM) 830".to_string(),
        api: (1, 3),
        graphics_queue: true,
        dynamic_rendering: true,
    };
    let needs = Needs {
        min_api: (1, 3),
        dynamic_rendering: true,
    };
    let mut gov = ThermalGovernor::new();
    gov.discover_parse(SAMPLE_DISCOVER).expect("discover ok");
    let mut win = FrameWindow::new(16_666_666);
    for _ in 0..24 {
        assert!(win.record(16_666_666, 7_000_000));
    }

    let plan = plan_android_device_preflight_and_thermal(AndroidDevicePreflightInput {
        gpu: &gpu,
        needs,
        vulkan_hardware: "adreno",
        smallest_dp: 840,
        hinge: false,
        screen_w: 2560,
        screen_h: 1600,
        user_scale: Some(1.0),
        game_mode_raw: 3, // Battery -> Cool
        thermal: Some(&mut gov),
        thermal_window: Some(&win),
        now_ns: 20_000_000_000,
        thermal_headroom: 0.5,
        dyn_res_on: true,
    });

    assert_eq!(plan.android_device_class, AndroidDeviceClass::Tablet);
    assert_eq!(plan.device_class, DeviceClass::Tablet);
    assert_eq!(plan.default_target, TARGET_60_1080);
    assert_eq!(plan.gpu_tier, GpuTier::Fast);
    assert_eq!(plan.max_rows, 1080);
    assert_eq!(plan.render_size, (1728, 1080));
    assert!(plan.keep_system_driver);
    assert_eq!(plan.preflight_error, None);
    assert_eq!(plan.thermal_mode, ThermalMode::Cool);
    assert_eq!(plan.thermal_render_scale, 1.0);
}
