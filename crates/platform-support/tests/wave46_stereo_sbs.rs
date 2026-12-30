// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! Wave 46 integration tests for XREAL AR glasses detection, Full/Half SBS policy,
//! per-eye viewports, owner-side 3D SBS video conversion planning, and automatic
//! 2D/3D video asset swapping.

use std::path::{Path, PathBuf};

use oot_platform_support::output_guard::{OutputGuard, OutputGuardOs};
use oot_platform_support::sbs_video::{
    plan_sbs_video_conversion, plan_sbs_video_conversion_with_guard, probe_video_variants_on_disk,
    select_video_asset_for_display, variant_relative_path, AvailableVideoVariants,
    SbsVideoConversionParams, SbsVideoError, SbsVideoVariant, VideoSwapFallbackReason,
    VideoVariantStatus, MAX_VIDEO_REL_PATH_BYTES,
};
use oot_platform_support::stereo_sbs::{
    compute_sbs_eye_viewports, detect_sbs_display_capability, detect_xreal_display,
    resolve_stereo_mode, DisplayDescriptor, ResolvedStereoMode, SbsDisplayCapability,
    StereoEyeRect, StereoLayoutError, StereoPolicyNote, StereoSbsMode, StereoTargetPlatform,
    XrealModel, FULL_SBS_HEIGHT, FULL_SBS_WIDTH, HALF_SBS_HEIGHT, HALF_SBS_WIDTH, XREAL_PID_AIR,
    XREAL_PID_AIR2, XREAL_PID_AIR2_PRO, XREAL_PID_AIR2_ULTRA, XREAL_PID_ONE, XREAL_PID_ONE_PRO,
    XREAL_USB_VENDOR_ID,
};

fn git_outside(_args: &[&str]) -> Option<(bool, String, String)> {
    Some((
        false,
        String::new(),
        "fatal: not a git repository".to_owned(),
    ))
}

fn git_inside(_args: &[&str]) -> Option<(bool, String, String)> {
    Some((true, "true\n".to_owned(), String::new()))
}

fn xreal_display(
    product_name: &str,
    edid_manufacturer: Option<&str>,
    usb_ids: Option<(u16, u16)>,
    size: (u32, u32),
    refresh_hz: u32,
    external_usb_c_dp: bool,
) -> DisplayDescriptor {
    DisplayDescriptor {
        edid_manufacturer: edid_manufacturer.map(str::to_owned),
        product_name: product_name.to_owned(),
        usb_vendor_id: usb_ids.map(|(vid, _)| vid),
        usb_product_id: usb_ids.map(|(_, pid)| pid),
        width: size.0,
        height: size.1,
        refresh_hz,
        external_usb_c_dp,
    }
}

#[test]
fn detects_all_xreal_models_via_name_edid_and_usb_vid_pid() {
    let cases = [
        (
            xreal_display(
                "Nreal Air",
                Some("NRL"),
                Some((XREAL_USB_VENDOR_ID, XREAL_PID_AIR)),
                (FULL_SBS_WIDTH, FULL_SBS_HEIGHT),
                60,
                true,
            ),
            XrealModel::Air,
            SbsDisplayCapability::FullSbs3840x1080,
        ),
        (
            xreal_display(
                "XREAL Air 2",
                Some("XRL"),
                Some((XREAL_USB_VENDOR_ID, XREAL_PID_AIR2)),
                (FULL_SBS_WIDTH, FULL_SBS_HEIGHT),
                120,
                true,
            ),
            XrealModel::Air2,
            SbsDisplayCapability::FullSbs3840x1080,
        ),
        (
            xreal_display(
                "XREAL Air 2 Pro",
                Some("XRL"),
                Some((XREAL_USB_VENDOR_ID, XREAL_PID_AIR2_PRO)),
                (HALF_SBS_WIDTH, HALF_SBS_HEIGHT),
                90,
                true,
            ),
            XrealModel::Air2Pro,
            SbsDisplayCapability::HalfSbs1920x1080,
        ),
        (
            xreal_display(
                "XREAL Air 2 Ultra",
                Some("XRL"),
                Some((XREAL_USB_VENDOR_ID, XREAL_PID_AIR2_ULTRA)),
                (FULL_SBS_WIDTH, FULL_SBS_HEIGHT),
                90,
                true,
            ),
            XrealModel::Air2Ultra,
            SbsDisplayCapability::FullSbs3840x1080,
        ),
        (
            xreal_display(
                "XREAL One",
                Some("XRE"),
                Some((XREAL_USB_VENDOR_ID, XREAL_PID_ONE)),
                (FULL_SBS_WIDTH, FULL_SBS_HEIGHT),
                120,
                true,
            ),
            XrealModel::One,
            SbsDisplayCapability::FullSbs3840x1080,
        ),
        (
            xreal_display(
                "XREAL One Pro",
                Some("XRE"),
                Some((XREAL_USB_VENDOR_ID, XREAL_PID_ONE_PRO)),
                (FULL_SBS_WIDTH, FULL_SBS_HEIGHT),
                120,
                true,
            ),
            XrealModel::OnePro,
            SbsDisplayCapability::FullSbs3840x1080,
        ),
        (
            xreal_display(
                "Generic USB-C Monitor",
                Some("NRL"),
                Some((XREAL_USB_VENDOR_ID, 0x9999)),
                (HALF_SBS_WIDTH, HALF_SBS_HEIGHT),
                60,
                true,
            ),
            XrealModel::UnknownXreal,
            SbsDisplayCapability::HalfSbs1920x1080,
        ),
    ];

    for (descriptor, expected_model, expected_cap) in cases {
        let matched = detect_xreal_display(&[descriptor]).expect("should detect XREAL display");
        assert_eq!(matched.model, expected_model);
        assert_eq!(matched.sbs_capability, expected_cap);
        assert_eq!(matched.display_index, 0);
    }

    // USB PID fallback identifies model even when EDID product name is generic.
    let pid_only = xreal_display(
        "External Display",
        None,
        Some((XREAL_USB_VENDOR_ID, XREAL_PID_ONE_PRO)),
        (FULL_SBS_WIDTH, FULL_SBS_HEIGHT),
        120,
        true,
    );
    let matched = detect_xreal_display(&[pid_only]).expect("VID 0x3318 should match");
    assert_eq!(matched.model, XrealModel::OnePro);
}

#[test]
fn ignores_non_xreal_and_zero_dimension_displays_and_prefers_full_sbs() {
    let desktop_monitor = xreal_display(
        "DELL U2723QE",
        Some("DEL"),
        Some((0x413C, 0x1234)),
        (3840, 2160),
        60,
        false,
    );
    let phantom_xreal = xreal_display(
        "XREAL One Pro",
        Some("XRE"),
        Some((XREAL_USB_VENDOR_ID, XREAL_PID_ONE_PRO)),
        (0, 0),
        0,
        true,
    );
    assert_eq!(
        detect_xreal_display(&[desktop_monitor.clone(), phantom_xreal]),
        None
    );

    let half_sbs = xreal_display(
        "XREAL Air 2",
        Some("XRL"),
        Some((XREAL_USB_VENDOR_ID, XREAL_PID_AIR2)),
        (HALF_SBS_WIDTH, HALF_SBS_HEIGHT),
        60,
        true,
    );
    let full_sbs = xreal_display(
        "XREAL One Pro",
        Some("XRE"),
        Some((XREAL_USB_VENDOR_ID, XREAL_PID_ONE_PRO)),
        (FULL_SBS_WIDTH, FULL_SBS_HEIGHT),
        120,
        true,
    );
    let matched = detect_xreal_display(&[desktop_monitor, half_sbs, full_sbs])
        .expect("should pick Full SBS XREAL display");
    assert_eq!(matched.display_index, 2);
    assert_eq!(matched.model, XrealModel::OnePro);
    assert!(matched.is_full_sbs_ready());

    assert_eq!(
        detect_sbs_display_capability(3840, 1080),
        SbsDisplayCapability::FullSbs3840x1080
    );
    assert_eq!(
        detect_sbs_display_capability(1920, 1080),
        SbsDisplayCapability::HalfSbs1920x1080
    );
    assert_eq!(
        detect_sbs_display_capability(2560, 1440),
        SbsDisplayCapability::Unsupported2DOnly
    );
}

#[test]
fn resolve_stereo_mode_enforces_desktop_full_sbs_and_android_half_sbs_thermal_policy() {
    let full_match = detect_xreal_display(&[xreal_display(
        "XREAL One Pro",
        Some("XRE"),
        Some((XREAL_USB_VENDOR_ID, XREAL_PID_ONE_PRO)),
        (FULL_SBS_WIDTH, FULL_SBS_HEIGHT),
        120,
        true,
    )]);
    let half_match = detect_xreal_display(&[xreal_display(
        "XREAL Air 2 Pro",
        Some("XRL"),
        Some((XREAL_USB_VENDOR_ID, XREAL_PID_AIR2_PRO)),
        (HALF_SBS_WIDTH, HALF_SBS_HEIGHT),
        90,
        true,
    )]);
    let unsupported_match = detect_xreal_display(&[xreal_display(
        "XREAL Air",
        Some("NRL"),
        Some((XREAL_USB_VENDOR_ID, XREAL_PID_AIR)),
        (1280, 720),
        60,
        true,
    )]);

    // Windows & Linux/SteamOS: Auto -> Full SBS on 3840x1080, Half SBS only on strict 1920x1080, Off2D when disconnected.
    for desktop in [
        StereoTargetPlatform::Windows,
        StereoTargetPlatform::LinuxSteamOs,
        StereoTargetPlatform::MacOs,
    ] {
        let auto_full = resolve_stereo_mode(StereoSbsMode::Auto, desktop, full_match, true);
        assert_eq!(auto_full.mode, ResolvedStereoMode::FullSbs);
        assert_eq!(auto_full.target_width, Some(3840));
        assert_eq!(auto_full.target_height, Some(1080));
        assert_eq!(auto_full.note, None);

        let auto_half = resolve_stereo_mode(StereoSbsMode::Auto, desktop, half_match, true);
        assert_eq!(auto_half.mode, ResolvedStereoMode::HalfSbs);
        assert_eq!(auto_half.target_width, Some(1920));
        assert_eq!(auto_half.target_height, Some(1080));
        assert_eq!(
            auto_half.note,
            Some(StereoPolicyNote::DisplayHalfSbsOnlyFallback)
        );

        let auto_disc = resolve_stereo_mode(StereoSbsMode::Auto, desktop, None, true);
        assert_eq!(auto_disc.mode, ResolvedStereoMode::Off2D);
        assert_eq!(
            auto_disc.note,
            Some(StereoPolicyNote::DisconnectedFallback2D)
        );

        let auto_unsup = resolve_stereo_mode(StereoSbsMode::Auto, desktop, unsupported_match, true);
        assert_eq!(auto_unsup.mode, ResolvedStereoMode::Off2D);
        assert_eq!(
            auto_unsup.note,
            Some(StereoPolicyNote::DisplayUnsupportedForSbsFallback2D)
        );

        let off = resolve_stereo_mode(StereoSbsMode::Off, desktop, full_match, true);
        assert_eq!(off.mode, ResolvedStereoMode::Off2D);
        assert_eq!(off.note, None);
    }

    // AndroidHighEnd: Auto -> Half SBS when connected + thermal OK; Off2D when disconnected or thermally throttled.
    let android_auto = resolve_stereo_mode(
        StereoSbsMode::Auto,
        StereoTargetPlatform::AndroidHighEnd,
        full_match,
        true,
    );
    assert_eq!(android_auto.mode, ResolvedStereoMode::HalfSbs);
    assert_eq!(android_auto.target_width, Some(1920));
    assert_eq!(android_auto.target_height, Some(1080));
    assert_eq!(android_auto.note, None);

    let android_throttled = resolve_stereo_mode(
        StereoSbsMode::Auto,
        StereoTargetPlatform::AndroidHighEnd,
        full_match,
        false,
    );
    assert_eq!(android_throttled.mode, ResolvedStereoMode::Off2D);
    assert_eq!(
        android_throttled.note,
        Some(StereoPolicyNote::AndroidThermalThrottleFallback2D)
    );

    let android_disconnected = resolve_stereo_mode(
        StereoSbsMode::Auto,
        StereoTargetPlatform::AndroidHighEnd,
        None,
        true,
    );
    assert_eq!(android_disconnected.mode, ResolvedStereoMode::Off2D);
    assert_eq!(
        android_disconnected.note,
        Some(StereoPolicyNote::DisconnectedFallback2D)
    );

    // Explicit FullSbs on Android clamps cleanly to HalfSbs with structured policy note.
    let android_clamped = resolve_stereo_mode(
        StereoSbsMode::FullSbs,
        StereoTargetPlatform::AndroidHighEnd,
        full_match,
        true,
    );
    assert_eq!(android_clamped.mode, ResolvedStereoMode::HalfSbs);
    assert_eq!(
        android_clamped.note,
        Some(StereoPolicyNote::AndroidFullSbsClampedToHalfSbs)
    );

    // Explicit FullSbs on thermally throttled Android still degrades safely to 2D.
    let android_clamped_hot = resolve_stereo_mode(
        StereoSbsMode::FullSbs,
        StereoTargetPlatform::AndroidHighEnd,
        full_match,
        false,
    );
    assert_eq!(android_clamped_hot.mode, ResolvedStereoMode::Off2D);
    assert_eq!(
        android_clamped_hot.note,
        Some(StereoPolicyNote::AndroidThermalThrottleFallback2D)
    );
}

#[test]
fn compute_sbs_eye_viewports_calculates_rects_aspect_scales_and_rejects_invalid_inputs() {
    let full = compute_sbs_eye_viewports(3840, 1080, ResolvedStereoMode::FullSbs).unwrap();
    assert_eq!(
        full.left,
        StereoEyeRect {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080
        }
    );
    assert_eq!(
        full.right,
        StereoEyeRect {
            x: 1920,
            y: 0,
            width: 1920,
            height: 1080
        }
    );
    assert_eq!(full.horizontal_aspect_scale, 1.0);
    assert!((full.effective_eye_aspect_ratio() - (16.0 / 9.0)).abs() < 1e-5);

    let half = compute_sbs_eye_viewports(1920, 1080, ResolvedStereoMode::HalfSbs).unwrap();
    assert_eq!(
        half.left,
        StereoEyeRect {
            x: 0,
            y: 0,
            width: 960,
            height: 1080
        }
    );
    assert_eq!(
        half.right,
        StereoEyeRect {
            x: 960,
            y: 0,
            width: 960,
            height: 1080
        }
    );
    assert_eq!(half.horizontal_aspect_scale, 0.5);
    assert!((half.effective_eye_aspect_ratio() - (16.0 / 9.0)).abs() < 1e-5);

    assert_eq!(
        compute_sbs_eye_viewports(1920, 1080, ResolvedStereoMode::Off2D),
        Err(StereoLayoutError::StereoInactive)
    );
    assert_eq!(
        compute_sbs_eye_viewports(0, 1080, ResolvedStereoMode::FullSbs),
        Err(StereoLayoutError::ZeroDimension {
            width: 0,
            height: 1080
        })
    );
    assert_eq!(
        compute_sbs_eye_viewports(1920, 0, ResolvedStereoMode::HalfSbs),
        Err(StereoLayoutError::ZeroDimension {
            width: 1920,
            height: 0
        })
    );
    assert_eq!(
        compute_sbs_eye_viewports(1921, 1080, ResolvedStereoMode::HalfSbs),
        Err(StereoLayoutError::OddWidth(1921))
    );
    assert_eq!(
        compute_sbs_eye_viewports(u32::MAX - 1, 1080, ResolvedStereoMode::FullSbs),
        Err(StereoLayoutError::DimensionOverflow {
            width: u32::MAX - 1,
            height: 1080
        })
    );
}

#[test]
fn sbs_video_planner_builds_deterministic_non_shell_ffmpeg_argv_and_enforces_output_guard() {
    let base = std::env::temp_dir().join(format!("oot-wave46-sbs-video-{}", std::process::id()));
    let input_root = base.join("source_2d");
    let output_root = base.join("converted_3d");
    let guard = OutputGuard::new(
        OutputGuardOs::current(),
        None,
        Some(input_root.clone()),
        None,
        Vec::new(),
    );

    let params = SbsVideoConversionParams {
        variant: SbsVideoVariant::FullSbs3D,
        depth_strength: 0.4,
        convergence: 0.1,
        crf: 18,
        target_fps: Some(60),
    };
    let assets = ["movies/sample_clip_01.mp4", "cutscenes/demo_scene.mkv"];
    let mut outside = git_outside;
    let jobs = plan_sbs_video_conversion_with_guard(
        &input_root,
        &output_root,
        &assets,
        &params,
        &guard,
        &mut outside,
    )
    .expect("valid external output root should produce deterministic ffmpeg jobs");

    assert_eq!(jobs.len(), 2);
    assert_eq!(jobs[0].source_rel, "movies/sample_clip_01.mp4");
    assert_eq!(jobs[0].output_rel, "sbs3d/full/movies/sample_clip_01.mp4");
    assert_eq!(jobs[0].output_width, 3840);
    assert_eq!(jobs[0].output_height, 1080);
    assert_eq!(jobs[0].ffmpeg_argv[0], "ffmpeg");
    assert!(jobs[0].ffmpeg_argv.contains(&"-nostdin".to_owned()));
    assert!(jobs[0].ffmpeg_argv.contains(&"-filter_complex".to_owned()));
    assert!(jobs[0].ffmpeg_argv.contains(&"18".to_owned()));
    assert!(jobs[0]
        .ffmpeg_argv
        .iter()
        .any(|arg| arg == "stereo_mode=side_by_side_left_first"));
    // Non-shell argv must never contain shell chaining operators.
    for arg in &jobs[0].ffmpeg_argv {
        assert!(!arg.contains("&&"));
        assert!(!arg.contains('|'));
    }

    // Output inside a git checkout is refused by OutputGuard (synthetic git_inside + real repo checkout).
    let mut inside = git_inside;
    let git_err = plan_sbs_video_conversion_with_guard(
        &input_root,
        &output_root,
        &assets,
        &params,
        &guard,
        &mut inside,
    )
    .unwrap_err();
    assert!(matches!(git_err, SbsVideoError::OutputGuard(_)));

    let repo_checkout = Path::new(env!("CARGO_MANIFEST_DIR")).join("target-sbs-out");
    let real_repo_err =
        plan_sbs_video_conversion(&input_root, &repo_checkout, &assets, &params).unwrap_err();
    assert!(
        matches!(real_repo_err, SbsVideoError::OutputGuard(_)),
        "expected OutputGuard refusal for repo checkout, got {real_repo_err:?}"
    );
    // Error Display must never leak the user's home path prefix (`M10`).
    let err_text = real_repo_err.to_string();
    if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME")) {
        if home.len() > 4 {
            assert!(
                !err_text.contains(&home),
                "host home path leaked in error display: {err_text}"
            );
        }
    }
}

#[test]
fn sbs_video_planner_rejects_bad_params_traversal_flag_injection_and_overlapping_roots() {
    let base = std::env::temp_dir().join(format!("oot-wave46-sbs-bad-{}", std::process::id()));
    let input_root = base.join("in");
    let output_root = base.join("out");
    let guard = OutputGuard::new(OutputGuardOs::current(), None, None, None, Vec::new());
    let mut outside = git_outside;

    // Invalid target variant (Standard2D).
    let bad_variant = SbsVideoConversionParams {
        variant: SbsVideoVariant::Standard2D,
        ..SbsVideoConversionParams::default()
    };
    assert_eq!(
        plan_sbs_video_conversion_with_guard(
            &input_root,
            &output_root,
            &["clips/a.mp4"],
            &bad_variant,
            &guard,
            &mut outside,
        ),
        Err(SbsVideoError::InvalidTargetVariant)
    );

    // Non-finite & out-of-range depth/convergence/CRF/FPS.
    for bad_depth in [f32::NAN, f32::INFINITY, -0.1, 1.1] {
        let p = SbsVideoConversionParams {
            depth_strength: bad_depth,
            ..SbsVideoConversionParams::default()
        };
        assert_eq!(
            plan_sbs_video_conversion_with_guard(
                &input_root,
                &output_root,
                &["clips/a.mp4"],
                &p,
                &guard,
                &mut outside,
            ),
            Err(SbsVideoError::DepthOutOfRange)
        );
    }
    for bad_conv in [f32::NAN, f32::NEG_INFINITY, -1.5, 1.5] {
        let p = SbsVideoConversionParams {
            convergence: bad_conv,
            ..SbsVideoConversionParams::default()
        };
        assert_eq!(
            plan_sbs_video_conversion_with_guard(
                &input_root,
                &output_root,
                &["clips/a.mp4"],
                &p,
                &guard,
                &mut outside,
            ),
            Err(SbsVideoError::ConvergenceOutOfRange)
        );
    }
    assert_eq!(
        plan_sbs_video_conversion_with_guard(
            &input_root,
            &output_root,
            &["clips/a.mp4"],
            &SbsVideoConversionParams {
                crf: 10,
                ..SbsVideoConversionParams::default()
            },
            &guard,
            &mut outside,
        ),
        Err(SbsVideoError::CrfOutOfRange(10))
    );
    assert_eq!(
        plan_sbs_video_conversion_with_guard(
            &input_root,
            &output_root,
            &["clips/a.mp4"],
            &SbsVideoConversionParams {
                target_fps: Some(240),
                ..SbsVideoConversionParams::default()
            },
            &guard,
            &mut outside,
        ),
        Err(SbsVideoError::TargetFpsOutOfRange(240))
    );

    // Overlapping output root inside input root is refused.
    assert_eq!(
        plan_sbs_video_conversion_with_guard(
            &input_root,
            &input_root.join("nested_out"),
            &["clips/a.mp4"],
            &SbsVideoConversionParams::default(),
            &guard,
            &mut outside,
        ),
        Err(SbsVideoError::OverlappingRoots)
    );

    // Relative root and traversal/flag-injection filenames are refused.
    assert!(matches!(
        plan_sbs_video_conversion_with_guard(
            Path::new("relative/in"),
            &output_root,
            &["clips/a.mp4"],
            &SbsVideoConversionParams::default(),
            &guard,
            &mut outside,
        ),
        Err(SbsVideoError::InvalidRoot {
            role: "input_root",
            ..
        })
    ));

    for bad_rel in [
        "",
        "../escape.mp4",
        "movies/../../escape.mp4",
        "-flag_injection.mp4",
        "movies/-evil.mp4",
        "/abs/path.mp4",
        "movies/clip.exe",
        "movies/clip with spaces.mp4",
    ] {
        assert!(
            matches!(
                plan_sbs_video_conversion_with_guard(
                    &input_root,
                    &output_root,
                    &[bad_rel],
                    &SbsVideoConversionParams::default(),
                    &guard,
                    &mut outside,
                ),
                Err(SbsVideoError::InvalidRelativeAssetPath(_))
            ),
            "expected InvalidRelativeAssetPath for {bad_rel:?}"
        );
    }

    // Duplicate asset in one batch is refused.
    assert_eq!(
        plan_sbs_video_conversion_with_guard(
            &input_root,
            &output_root,
            &["clips/a.mp4", "clips/a.mp4"],
            &SbsVideoConversionParams::default(),
            &guard,
            &mut outside,
        ),
        Err(SbsVideoError::DuplicateAsset("clips/a.mp4".to_owned()))
    );

    // Verify Display redacts synthetic host user paths.
    let redacted = SbsVideoError::UnsafeFilePath(
        PathBuf::from("/home/alice/secret/clip.mp4")
            .to_string_lossy()
            .into_owned(),
    )
    .to_string();
    assert!(!redacted.contains("/home/alice"));
    assert!(redacted.contains("~/secret/clip.mp4"));
}

#[test]
fn select_video_asset_for_display_swaps_verified_3d_variants_and_falls_back_to_2d() {
    let base_rel = "movies/cutscene_01.mp4";
    let both_verified = AvailableVideoVariants {
        full_sbs: VideoVariantStatus::VERIFIED,
        half_sbs: VideoVariantStatus::VERIFIED,
    };

    // Desktop Full SBS active + auto_swap=true + verified -> FullSbs3D.
    let full =
        select_video_asset_for_display(base_rel, ResolvedStereoMode::FullSbs, true, both_verified)
            .unwrap();
    assert_eq!(full.selected_variant, SbsVideoVariant::FullSbs3D);
    assert_eq!(full.selected_rel_path, "sbs3d/full/movies/cutscene_01.mp4");
    assert!(full.swapped_to_3d);
    assert_eq!(full.fallback_reason, None);

    // Android Half SBS active + auto_swap=true + verified -> HalfSbs3D.
    let half =
        select_video_asset_for_display(base_rel, ResolvedStereoMode::HalfSbs, true, both_verified)
            .unwrap();
    assert_eq!(half.selected_variant, SbsVideoVariant::HalfSbs3D);
    assert_eq!(half.selected_rel_path, "sbs3d/half/movies/cutscene_01.mp4");
    assert!(half.swapped_to_3d);
    assert_eq!(half.fallback_reason, None);

    // XREAL disconnected (Off2D) -> Standard2D.
    let off =
        select_video_asset_for_display(base_rel, ResolvedStereoMode::Off2D, true, both_verified)
            .unwrap();
    assert_eq!(off.selected_variant, SbsVideoVariant::Standard2D);
    assert_eq!(off.selected_rel_path, base_rel);
    assert!(!off.swapped_to_3d);
    assert_eq!(
        off.fallback_reason,
        Some(VideoSwapFallbackReason::StereoInactive)
    );

    // auto_swap_enabled == false -> Standard2D even when stereo active.
    let disabled =
        select_video_asset_for_display(base_rel, ResolvedStereoMode::FullSbs, false, both_verified)
            .unwrap();
    assert_eq!(disabled.selected_variant, SbsVideoVariant::Standard2D);
    assert_eq!(disabled.selected_rel_path, base_rel);
    assert!(!disabled.swapped_to_3d);
    assert_eq!(
        disabled.fallback_reason,
        Some(VideoSwapFallbackReason::AutoSwapDisabled)
    );

    // Absent converted variant -> Standard2D.
    let absent = select_video_asset_for_display(
        base_rel,
        ResolvedStereoMode::FullSbs,
        true,
        AvailableVideoVariants {
            full_sbs: VideoVariantStatus::ABSENT,
            half_sbs: VideoVariantStatus::VERIFIED,
        },
    )
    .unwrap();
    assert_eq!(absent.selected_variant, SbsVideoVariant::Standard2D);
    assert!(!absent.swapped_to_3d);
    assert_eq!(
        absent.fallback_reason,
        Some(VideoSwapFallbackReason::VariantAbsent)
    );

    // Corrupt / unverified converted variant -> Standard2D.
    let corrupt = select_video_asset_for_display(
        base_rel,
        ResolvedStereoMode::HalfSbs,
        true,
        AvailableVideoVariants {
            full_sbs: VideoVariantStatus::VERIFIED,
            half_sbs: VideoVariantStatus::CORRUPT,
        },
    )
    .unwrap();
    assert_eq!(corrupt.selected_variant, SbsVideoVariant::Standard2D);
    assert!(!corrupt.swapped_to_3d);
    assert_eq!(
        select_video_asset_for_display(
            base_rel,
            ResolvedStereoMode::HalfSbs,
            true,
            AvailableVideoVariants {
                full_sbs: VideoVariantStatus::VERIFIED,
                half_sbs: VideoVariantStatus::CORRUPT,
            },
        )
        .unwrap()
        .fallback_reason,
        Some(VideoSwapFallbackReason::VariantCorruptOrUnverified)
    );
}

#[test]
fn carbon_sbs_01_02_xreal_word_boundaries_edid_nul_model_priority_and_aspect_guards() {
    // False-positive substring traps ("UNREAL", "Sunreal", "Monreal", "XReality") must never match.
    let traps = [
        xreal_display(
            "UNREAL Engine Virtual Display",
            Some("UEV"),
            Some((0x1234, XREAL_PID_ONE_PRO)),
            (FULL_SBS_WIDTH, FULL_SBS_HEIGHT),
            120,
            true,
        ),
        xreal_display(
            "Sunreal 3D Monitor",
            Some("SUN"),
            None,
            (FULL_SBS_WIDTH, FULL_SBS_HEIGHT),
            60,
            true,
        ),
        xreal_display(
            "Monreal Studio Panel",
            Some("MON"),
            None,
            (HALF_SBS_WIDTH, HALF_SBS_HEIGHT),
            60,
            false,
        ),
        xreal_display(
            "Sony XReality Pro",
            Some("SNY"),
            None,
            (FULL_SBS_WIDTH, FULL_SBS_HEIGHT),
            120,
            true,
        ),
    ];
    assert_eq!(detect_xreal_display(&traps), None);

    // NUL-padded raw OS EDID manufacturer codes must still match cleanly.
    let nul_edid = xreal_display(
        "USB-C Display",
        Some("xrl\0\0"),
        None,
        (FULL_SBS_WIDTH, FULL_SBS_HEIGHT),
        90,
        true,
    );
    let matched_nul = detect_xreal_display(&[nul_edid]).expect("NUL-padded XRL EDID should match");
    assert_eq!(matched_nul.model, XrealModel::UnknownXreal);

    // Ground-truth USB PID under VID 0x3318 takes precedence over generic "Nreal Air" EDID text.
    let air2_pro_generic_edid = xreal_display(
        "Nreal Air",
        Some("NRL\0"),
        Some((XREAL_USB_VENDOR_ID, XREAL_PID_AIR2_PRO)),
        (FULL_SBS_WIDTH, FULL_SBS_HEIGHT),
        120,
        true,
    );
    assert_eq!(
        detect_xreal_display(&[air2_pro_generic_edid])
            .unwrap()
            .model,
        XrealModel::Air2Pro
    );

    // Underscore/hyphen/13-char EDID variants classify accurately; "Repair" never matches Air.
    for (name, expected) in [
        ("XREAL_One", XrealModel::One),
        ("XREAL-One", XrealModel::One),
        ("XREALAir2Pro", XrealModel::Air2Pro),
        ("XREAL Repair Utility", XrealModel::UnknownXreal),
    ] {
        let d = xreal_display(
            name,
            None,
            None,
            (FULL_SBS_WIDTH, FULL_SBS_HEIGHT),
            60,
            true,
        );
        assert_eq!(
            detect_xreal_display(&[d]).unwrap().model,
            expected,
            "{name}"
        );
    }

    // Explicit FullSbs/HalfSbs without XREAL and Android thermal throttle on HalfSbs.
    for desktop in [
        StereoTargetPlatform::Windows,
        StereoTargetPlatform::LinuxSteamOs,
        StereoTargetPlatform::MacOs,
    ] {
        let forced_full = resolve_stereo_mode(StereoSbsMode::FullSbs, desktop, None, false);
        assert_eq!(forced_full.mode, ResolvedStereoMode::FullSbs);
        assert_eq!(
            forced_full.note,
            Some(StereoPolicyNote::ExplicitWithoutXrealDisplay)
        );
        let forced_half = resolve_stereo_mode(StereoSbsMode::HalfSbs, desktop, None, false);
        assert_eq!(forced_half.mode, ResolvedStereoMode::HalfSbs);
        assert_eq!(
            forced_half.note,
            Some(StereoPolicyNote::ExplicitWithoutXrealDisplay)
        );
    }
    let android_half_no_xreal = resolve_stereo_mode(
        StereoSbsMode::HalfSbs,
        StereoTargetPlatform::AndroidHighEnd,
        None,
        true,
    );
    assert_eq!(android_half_no_xreal.mode, ResolvedStereoMode::HalfSbs);
    assert_eq!(
        android_half_no_xreal.note,
        Some(StereoPolicyNote::ExplicitWithoutXrealDisplay)
    );
    let android_half_hot = resolve_stereo_mode(
        StereoSbsMode::HalfSbs,
        StereoTargetPlatform::AndroidHighEnd,
        Some(matched_nul),
        false,
    );
    assert_eq!(android_half_hot.mode, ResolvedStereoMode::Off2D);
    assert_eq!(
        android_half_hot.note,
        Some(StereoPolicyNote::AndroidThermalThrottleFallback2D)
    );

    // Viewport edge cases: width=1, u32::MAX, and non-finite / zero effective_eye_aspect_ratio.
    assert_eq!(
        compute_sbs_eye_viewports(1, 1080, ResolvedStereoMode::FullSbs),
        Err(StereoLayoutError::OddWidth(1))
    );
    assert_eq!(
        compute_sbs_eye_viewports(u32::MAX, u32::MAX, ResolvedStereoMode::FullSbs),
        Err(StereoLayoutError::DimensionOverflow {
            width: u32::MAX,
            height: u32::MAX
        })
    );
    let mut layout = compute_sbs_eye_viewports(1920, 1080, ResolvedStereoMode::HalfSbs).unwrap();
    for bad_scale in [0.0f32, -0.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        layout.horizontal_aspect_scale = bad_scale;
        assert_eq!(layout.effective_eye_aspect_ratio(), 0.0);
    }
    layout.horizontal_aspect_scale = 0.5;
    layout.left.height = 0;
    assert_eq!(layout.effective_eye_aspect_ratio(), 0.0);
}

#[test]
fn carbon_sbs_03_04_05_06_video_security_overlap_intermediate_links_debug_redaction_and_zero_byte_probe(
) {
    let base =
        std::env::temp_dir().join(format!("oot-wave46-carbon-sbs-sec-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let input_root = base.join("in_root");
    let output_root = base.join("out_root");
    std::fs::create_dir_all(input_root.join("movies")).unwrap();
    std::fs::create_dir_all(&output_root).unwrap();
    std::fs::write(input_root.join("movies/clip.mp4"), b"valid-2d-bytes").unwrap();

    let guard = OutputGuard::new(
        OutputGuardOs::current(),
        None,
        Some(input_root.clone()),
        None,
        Vec::new(),
    );
    let mut outside = git_outside;

    // CARBON-SBS-04: Reverse root overlap (`input_root` inside `output_root/sbs3d/full`) MUST fail
    // so `input_path` and `output_path` can never alias for `ffmpeg -y` in-place truncation.
    let nested_in = output_root.join("sbs3d").join("full");
    let rev_guard = OutputGuard::new(OutputGuardOs::current(), None, None, None, Vec::new());
    assert_eq!(
        plan_sbs_video_conversion_with_guard(
            &nested_in,
            &output_root,
            &["movies/clip.mp4"],
            &SbsVideoConversionParams::default(),
            &rev_guard,
            &mut outside,
        ),
        Err(SbsVideoError::OverlappingRoots)
    );

    // CARBON-SBS-04: Trailing dot/space or control char in root path is rejected.
    #[cfg(not(windows))]
    let trailing_dot_root = PathBuf::from("/tmp/oot_sbs_out.");
    #[cfg(windows)]
    let trailing_dot_root = PathBuf::from(r"C:\oot_sbs_temp\out ");
    assert!(matches!(
        plan_sbs_video_conversion_with_guard(
            &input_root,
            &trailing_dot_root,
            &["movies/clip.mp4"],
            &SbsVideoConversionParams::default(),
            &rev_guard,
            &mut outside,
        ),
        Err(SbsVideoError::InvalidRoot {
            role: "output_root",
            ..
        })
    ));

    // CARBON-SBS-03: Non-directory file blocking an intermediate output directory is refused.
    let sbs_blocker = output_root.join("sbs3d");
    std::fs::write(&sbs_blocker, b"not-a-dir").unwrap();
    assert!(matches!(
        plan_sbs_video_conversion_with_guard(
            &input_root,
            &output_root,
            &["movies/clip.mp4"],
            &SbsVideoConversionParams::default(),
            &guard,
            &mut outside,
        ),
        Err(SbsVideoError::UnsafeFilePath(_))
    ));
    std::fs::remove_file(&sbs_blocker).unwrap();

    // CARBON-SBS-03: Existing directory at the final output leaf path is refused.
    let leaf_dir = output_root.join("sbs3d/full/movies/clip.mp4");
    std::fs::create_dir_all(&leaf_dir).unwrap();
    assert!(matches!(
        plan_sbs_video_conversion_with_guard(
            &input_root,
            &output_root,
            &["movies/clip.mp4"],
            &SbsVideoConversionParams::default(),
            &guard,
            &mut outside,
        ),
        Err(SbsVideoError::UnsafeFilePath(_))
    ));
    std::fs::remove_dir_all(output_root.join("sbs3d")).unwrap();

    // CARBON-SBS-03: Intermediate directory symlink / Windows junction inside `output_root` is refused.
    let escape_target = base.join("escape_target");
    std::fs::create_dir_all(&escape_target).unwrap();
    std::fs::create_dir_all(output_root.join("sbs3d")).unwrap();
    let intermediate_link = output_root.join("sbs3d").join("full");
    let link_created = {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&escape_target, &intermediate_link).is_ok()
        }
        #[cfg(windows)]
        {
            std::process::Command::new("cmd")
                .args([
                    "/C",
                    "mklink",
                    "/J",
                    intermediate_link.to_str().unwrap(),
                    escape_target.to_str().unwrap(),
                ])
                .output()
                .is_ok_and(|o| o.status.success())
        }
    };
    if link_created {
        let link_err = plan_sbs_video_conversion_with_guard(
            &input_root,
            &output_root,
            &["movies/clip.mp4"],
            &SbsVideoConversionParams::default(),
            &guard,
            &mut outside,
        )
        .unwrap_err();
        assert!(
            matches!(link_err, SbsVideoError::UnsafeFilePath(_)),
            "expected UnsafeFilePath for intermediate symlink/junction, got {link_err:?}"
        );
    }
    let _ = std::fs::remove_dir_all(output_root.join("sbs3d"));

    // CARBON-SBS-06: Case-insensitive batch duplicates, Windows reserved device names,
    // recursive `sbs3d/` base paths, and candidate paths exceeding MAX_VIDEO_REL_PATH_BYTES.
    assert!(matches!(
        plan_sbs_video_conversion_with_guard(
            &input_root,
            &output_root,
            &["movies/Clip.mp4", "movies/clip.mp4"],
            &SbsVideoConversionParams::default(),
            &guard,
            &mut outside,
        ),
        Err(SbsVideoError::DuplicateAsset(_))
    ));
    for bad_rel in [
        "movies/CON.mp4",
        "movies/nul.mp4",
        "COM1/clip.mp4",
        "LPT9/clip.mkv",
        "sbs3d/full/movies/clip.mp4",
        "sbs3d/half/movies/clip.mp4",
    ] {
        assert!(
            variant_relative_path(bad_rel, SbsVideoVariant::FullSbs3D).is_err(),
            "expected rejection for {bad_rel}"
        );
        assert!(
            select_video_asset_for_display(
                bad_rel,
                ResolvedStereoMode::FullSbs,
                true,
                AvailableVideoVariants::default(),
            )
            .is_err(),
            "expected select_video_asset_for_display rejection for {bad_rel}"
        );
    }
    let near_max_name = format!("{}.mp4", "a".repeat(MAX_VIDEO_REL_PATH_BYTES - 8));
    assert!(near_max_name.len() <= MAX_VIDEO_REL_PATH_BYTES);
    assert!(
        variant_relative_path(&near_max_name, SbsVideoVariant::FullSbs3D).is_err(),
        "candidate variant path exceeding MAX_VIDEO_REL_PATH_BYTES must fail"
    );

    // CARBON-SBS-06: Zero-byte variant file on disk is classified as CORRUPT and falls back to 2D.
    let full_dir = output_root.join("sbs3d/full/movies");
    let half_dir = output_root.join("sbs3d/half/movies");
    std::fs::create_dir_all(&full_dir).unwrap();
    std::fs::create_dir_all(&half_dir).unwrap();
    std::fs::write(full_dir.join("clip.mp4"), b"").unwrap(); // 0-byte truncated file!
    std::fs::write(half_dir.join("clip.mp4"), b"non-empty-3d-half").unwrap();

    let probed = probe_video_variants_on_disk(&output_root, "movies/clip.mp4", true, true).unwrap();
    assert_eq!(probed.full_sbs, VideoVariantStatus::CORRUPT);
    assert_eq!(probed.half_sbs, VideoVariantStatus::VERIFIED);

    let full_decision = select_video_asset_for_display(
        "movies/clip.mp4",
        ResolvedStereoMode::FullSbs,
        true,
        probed,
    )
    .unwrap();
    assert_eq!(full_decision.selected_variant, SbsVideoVariant::Standard2D);
    assert_eq!(
        full_decision.fallback_reason,
        Some(VideoSwapFallbackReason::VariantCorruptOrUnverified)
    );

    // CARBON-SBS-05: Both Display AND Debug on SbsVideoError redact Unix (/home, /var/home) and Windows home paths.
    let unix_leak = concat!("/home/", "alice/secret/clip.mp4");
    let ostree_leak = concat!("/var/home/", "alice/secret/clip.mp4");
    let win_bs_leak = concat!("C:", "\\Users\\alice\\Videos\\clip.mp4");
    let win_fs_leak = concat!("C:", "/Users/alice/Videos/clip.mp4");
    for sample in [unix_leak, ostree_leak, win_bs_leak, win_fs_leak] {
        let errs = [
            SbsVideoError::InvalidRoot {
                role: "output_root",
                detail: sample.to_owned(),
            },
            SbsVideoError::OutputGuard(sample.to_owned()),
            SbsVideoError::InvalidRelativeAssetPath(sample.to_owned()),
            SbsVideoError::UnsafeFilePath(sample.to_owned()),
            SbsVideoError::DuplicateAsset(sample.to_owned()),
        ];
        for err in &errs {
            let disp = format!("{err}");
            let dbg = format!("{err:?}");
            assert!(!disp.contains("alice"), "Display leaked username: {disp}");
            assert!(!dbg.contains("alice"), "Debug leaked username: {dbg}");
            assert!(disp.contains('~'), "Display missing `~`: {disp}");
            assert!(dbg.contains('~'), "Debug missing `~`: {dbg}");
        }
    }

    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn unix_hardlink_aliasing_and_symlinked_output_root_are_refused() {
    use std::os::unix::fs::symlink;

    let base = std::env::temp_dir().join(format!(
        "oot-wave46-unix-hardlink-symlink-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    let input_root = base.join("in_root");
    let output_root = base.join("out_root");
    std::fs::create_dir_all(input_root.join("movies")).unwrap();
    std::fs::create_dir_all(output_root.join("sbs3d/full/movies")).unwrap();

    let src_file = input_root.join("movies/clip.mp4");
    let dst_hardlink = output_root.join("sbs3d/full/movies/clip.mp4");
    std::fs::write(&src_file, b"original-2d-video-bytes").unwrap();
    std::fs::hard_link(&src_file, &dst_hardlink).unwrap();

    let guard = OutputGuard::new(
        OutputGuardOs::current(),
        None,
        Some(input_root.clone()),
        None,
        Vec::new(),
    );
    let mut outside = git_outside;

    // Hardlinked input/output aliasing on the same Unix (dev, ino) MUST be refused.
    let hardlink_err = plan_sbs_video_conversion_with_guard(
        &input_root,
        &output_root,
        &["movies/clip.mp4"],
        &SbsVideoConversionParams::default(),
        &guard,
        &mut outside,
    )
    .unwrap_err();
    assert!(
        matches!(hardlink_err, SbsVideoError::UnsafeFilePath(_)),
        "expected UnsafeFilePath for Unix hardlink alias, got {hardlink_err:?}"
    );

    // Symlinked output_root MUST be refused before planning.
    let real_out = base.join("real_out");
    std::fs::create_dir_all(&real_out).unwrap();
    let symlink_out = base.join("symlink_out");
    symlink(&real_out, &symlink_out).unwrap();
    let symlink_err = plan_sbs_video_conversion_with_guard(
        &input_root,
        &symlink_out,
        &["movies/clip.mp4"],
        &SbsVideoConversionParams::default(),
        &guard,
        &mut outside,
    )
    .unwrap_err();
    assert!(
        matches!(
            symlink_err,
            SbsVideoError::InvalidRoot {
                role: "output_root",
                ..
            }
        ),
        "expected InvalidRoot for symlinked output_root, got {symlink_err:?}"
    );

    let _ = std::fs::remove_dir_all(&base);
}
