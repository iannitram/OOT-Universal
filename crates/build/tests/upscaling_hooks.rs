use std::path::PathBuf;

use oot_build_probe::windows_relink_game::{
    UpscalingBuildOption, WindowsGameBuildSpec, WindowsRendererBuildSpec,
};
use oot_build_probe::{
    compute_production_cache_key, CompilerIdentity, CpuBaseline, ProductionCacheKey,
    ProductionCacheKeyInputs, TargetTriple, PROJECT_RELINK_PIN_SHA,
};
use oot_contracts::UpscalerCapability;

#[cfg(target_os = "linux")]
use oot_build_probe::{build_relink_renderer, GameBuildSpec, RendererBuildSpec, RendererSandbox};

const SAMPLE_ACCEPTED_DIGEST: [u8; 32] = [0x42; 32];
const SAMPLE_PATCH_SERIES_DIGEST: &str =
    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

#[test]
fn production_cache_key_invalidates_across_upscaling_modes_without_host_paths() {
    let compiler = CompilerIdentity::new("clang version 22.1.8").unwrap();
    let target = TargetTriple::new("x86_64-unknown-linux-gnu").unwrap();
    let cpu = CpuBaseline::new("x86-64-v3").unwrap();
    let options = ["RX_RELEASE=1", "RELINK_VERSION=v0.7.9.2"];
    let inputs = ProductionCacheKeyInputs {
        accepted_copy_digest: SAMPLE_ACCEPTED_DIGEST,
        relink_pin: PROJECT_RELINK_PIN_SHA,
        patch_series_digest: SAMPLE_PATCH_SERIES_DIGEST,
        compiler: &compiler,
        target: &target,
        cpu_baseline: &cpu,
        build_options: &options,
    };

    let base = compute_production_cache_key(&inputs).unwrap();
    assert_eq!(
        ProductionCacheKey::compute_with_upscaling(&inputs, None).unwrap(),
        base
    );

    let fsr =
        ProductionCacheKey::compute_with_upscaling(&inputs, Some(UpscalerCapability::FsrVulkan))
            .unwrap();
    let metalfx_spatial = ProductionCacheKey::compute_with_upscaling(
        &inputs,
        Some(UpscalerCapability::MetalFxSpatial),
    )
    .unwrap();
    let metalfx_temporal = ProductionCacheKey::compute_with_upscaling(
        &inputs,
        Some(UpscalerCapability::MetalFxTemporal),
    )
    .unwrap();

    assert_ne!(fsr, base);
    assert_ne!(metalfx_spatial, base);
    assert_ne!(fsr, metalfx_spatial);
    assert_eq!(metalfx_spatial, metalfx_temporal);
    assert_eq!(
        UpscalingBuildOption::FsrVulkan.worker_env_flag(),
        Some(("RX_VK_FSR_ENABLE", "1"))
    );
    assert_eq!(UpscalingBuildOption::Disabled.worker_env_flag(), None);
}

#[test]
fn windows_specs_accept_fsr_vulkan_and_preserve_prebuilt_off_and_no_ngx_sdk() {
    let compiler = CompilerIdentity::new("clang version 22.1.8").unwrap();
    let target = TargetTriple::new("x86_64-pc-windows-msvc").unwrap();

    let rspec = WindowsRendererBuildSpec::new(
        PathBuf::from("/src"),
        PathBuf::from("/cpm"),
        PathBuf::from("/python"),
        vec![PathBuf::from("/tools")],
    )
    .with_upscaling(Some(UpscalerCapability::FsrVulkan));
    assert_eq!(rspec.upscaling, Some(UpscalerCapability::FsrVulkan));

    let gspec = WindowsGameBuildSpec::new(
        PathBuf::from("/src"),
        PathBuf::from("/extracted"),
        PathBuf::from("/cpm"),
        PathBuf::from("/python"),
        vec![PathBuf::from("/tools")],
        SAMPLE_PATCH_SERIES_DIGEST.to_owned(),
        compiler,
        target,
    )
    .with_upscaling(Some(UpscalerCapability::FsrVulkan));
    assert_eq!(gspec.upscaling, Some(UpscalerCapability::FsrVulkan));
    assert!(gspec
        .build_options
        .iter()
        .any(|o| o == "RELINK_VK_PREBUILT_OFF=1"));
    assert!(!gspec
        .build_options
        .iter()
        .any(|o| o.contains("RELINK_NGX_SDK")));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_renderer_rejects_metalfx_upscaling_before_launching_worker() {
    let temp = std::env::temp_dir().join(format!("oot-u13-renderer-{}", std::process::id()));
    let src = temp.join("src");
    let cpm = temp.join("cpm");
    let out = temp.join("out");
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(src.join("nx2")).unwrap();
    std::fs::write(src.join("nx2/build.py"), "# stub\n").unwrap();
    std::fs::create_dir_all(&cpm).unwrap();

    let spec = RendererBuildSpec::new(
        src.clone(),
        cpm.clone(),
        PathBuf::from("/usr/bin/python3"),
        RendererSandbox::Direct,
    )
    .with_upscaling(Some(UpscalerCapability::MetalFxSpatial));

    let err = build_relink_renderer(&spec, &out, || false).unwrap_err();
    assert!(err.to_string().contains("MetalFX"));

    // Verify GameBuildSpec accepts FsrVulkan cleanly.
    let compiler = CompilerIdentity::new("clang version 22.1.8").unwrap();
    let target = TargetTriple::new("x86_64-unknown-linux-gnu").unwrap();
    let gspec = GameBuildSpec::new(
        src,
        temp.join("extracted"),
        cpm,
        PathBuf::from("/usr/bin/python3"),
        RendererSandbox::Direct,
        SAMPLE_PATCH_SERIES_DIGEST.to_owned(),
        compiler,
        target,
    )
    .with_upscaling(Some(UpscalerCapability::FsrVulkan));
    assert_eq!(gspec.upscaling, Some(UpscalerCapability::FsrVulkan));

    let _ = std::fs::remove_dir_all(&temp);
}
