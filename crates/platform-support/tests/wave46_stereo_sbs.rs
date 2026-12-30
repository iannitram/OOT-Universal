// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! Wave 46 integration tests for XREAL AR glasses detection, Full/Half SBS policy,
//! per-eye viewports, owner-side 3D SBS video conversion planning, and automatic
//! 2D/3D video asset swapping.

use std::path::{Path, PathBuf};

use oot_platform_support::output_guard::{OutputGuard, OutputGuardOs};
use oot_platform_support::sbs_video::{
    plan_sbs_video_conversion, plan_sbs_video_conversion_with_guard,
    select_video_asset_for_display, AvailableVideoVariants, SbsVideoConversionParams,
    SbsVideoError, SbsVideoVariant, VideoSwapFallbackReason, VideoVariantStatus,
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
        corrupt.fallback_reason,
        Some(VideoSwapFallbackReason::VariantCorruptOrUnverified)
    );
}
