use oot_platform_support::android_pad::{
    axis_wakes_pad, classify_face_button_preset, classify_pad_tier, resolve_face_button_layout,
    select_player_one, AndroidPadCandidate, FaceButtonMapping, FaceButtonPreset, LogicalFaceButton,
    PadArbiterError, PadLayoutOverride, PadTier, MAX_PAD_CANDIDATES, USB_VENDOR_HORI,
    USB_VENDOR_MICROSOFT, USB_VENDOR_NINTENDO, USB_VENDOR_PDP, USB_VENDOR_POWERA, USB_VENDOR_SONY,
};

fn candidate(
    device_id: i32,
    descriptor: &'static str,
    is_external: bool,
    is_virtual: bool,
    has_full_controls: bool,
    usb_id: (u16, u16),
    has_active_input: bool,
) -> AndroidPadCandidate<'static> {
    AndroidPadCandidate {
        device_id,
        descriptor,
        is_external,
        is_virtual,
        has_full_controls,
        vendor_id: usb_id.0,
        product_id: usb_id.1,
        has_active_input,
    }
}

#[test]
fn classifies_all_five_priority_tiers_and_demotes_virtual_devices() {
    let chosen = candidate(7, "usb-pad-a", false, false, true, (0x2DC8, 0x3106), false);
    let ext_full = candidate(
        3,
        "bt-pad",
        true,
        false,
        true,
        (USB_VENDOR_SONY, 0x0CE6),
        false,
    );
    let ext_partial = candidate(4, "bt-remote", true, false, false, (0x1234, 0x0001), false);
    let built_in = candidate(
        2,
        "handheld-pad",
        false,
        false,
        true,
        (0x2020, 0x0111),
        false,
    );
    let pseudo = candidate(1, "uinput-oem", false, false, true, (0, 0), false);
    let virtual_spoof = candidate(
        5,
        "usb-pad-a",
        true,
        true,
        true,
        (USB_VENDOR_MICROSOFT, 0x0B12),
        true,
    );

    assert_eq!(
        classify_pad_tier(&chosen, Some("usb-pad-a")),
        PadTier::Chosen
    );
    assert_eq!(
        classify_pad_tier(&ext_full, Some("usb-pad-a")),
        PadTier::ExternalController
    );
    assert_eq!(
        classify_pad_tier(&ext_partial, Some("usb-pad-a")),
        PadTier::ExternalGamepad
    );
    assert_eq!(
        classify_pad_tier(&built_in, Some("usb-pad-a")),
        PadTier::BuiltInController
    );
    assert_eq!(
        classify_pad_tier(&pseudo, Some("usb-pad-a")),
        PadTier::FallbackOther
    );
    assert_eq!(
        classify_pad_tier(&virtual_spoof, Some("usb-pad-a")),
        PadTier::FallbackOther
    );
    assert!(PadTier::Chosen.joins_at_connect());
    assert!(PadTier::ExternalController.joins_at_connect());
    assert!(PadTier::ExternalGamepad.joins_at_connect());
    assert!(!PadTier::BuiltInController.joins_at_connect());
    assert!(!PadTier::FallbackOther.joins_at_connect());
}

#[test]
fn idle_internal_pseudo_pads_do_not_steal_player_one_and_physical_controllers_win() {
    let idle_oem = candidate(1, "uinput-phone", false, false, true, (0, 0), false);
    let idle_builtin = candidate(2, "handheld", false, false, true, (0x1949, 0x0402), false);

    // Neither non-external device has sent input yet: touch controls stay active (`None`).
    assert_eq!(
        select_player_one(&[idle_oem, idle_builtin], None, PadLayoutOverride::Auto),
        Ok(None)
    );

    // Built-in handheld controller wakes on first button/stick press and beats active fallback.
    let active_oem = candidate(1, "uinput-phone", false, false, true, (0, 0), true);
    let active_builtin = candidate(2, "handheld", false, false, true, (0x1949, 0x0402), true);
    let picked = select_player_one(&[active_oem, active_builtin], None, PadLayoutOverride::Auto)
        .unwrap()
        .unwrap();
    assert_eq!(picked.device_id, 2);
    assert_eq!(picked.tier, PadTier::BuiltInController);

    // Connecting a Bluetooth DualSense immediately claims Player 1 ahead of active built-in/OEM devices.
    let dualsense = candidate(
        9,
        "bt-dualsense",
        true,
        false,
        true,
        (USB_VENDOR_SONY, 0x0CE6),
        false,
    );
    let picked_ext = select_player_one(
        &[active_oem, active_builtin, dualsense],
        None,
        PadLayoutOverride::Auto,
    )
    .unwrap()
    .unwrap();
    assert_eq!(picked_ext.device_id, 9);
    assert_eq!(picked_ext.tier, PadTier::ExternalController);
    assert_eq!(
        picked_ext.layout.detected_preset,
        FaceButtonPreset::PlayStation
    );

    // Explicit user-chosen descriptor promotes the chosen physical pad to Tier 0.
    let picked_chosen = select_player_one(
        &[active_oem, idle_builtin, dualsense],
        Some("handheld"),
        PadLayoutOverride::Auto,
    )
    .unwrap()
    .unwrap();
    assert_eq!(picked_chosen.device_id, 2);
    assert_eq!(picked_chosen.tier, PadTier::Chosen);
}

#[test]
fn breaks_same_tier_ties_deterministically_by_active_input_then_lowest_device_id() {
    let ext_high_id = candidate(
        12,
        "pad-12",
        true,
        false,
        true,
        (USB_VENDOR_MICROSOFT, 0x0B12),
        false,
    );
    let ext_low_id = candidate(
        4,
        "pad-4",
        true,
        false,
        true,
        (USB_VENDOR_MICROSOFT, 0x0B12),
        false,
    );
    let picked = select_player_one(&[ext_high_id, ext_low_id], None, PadLayoutOverride::Auto)
        .unwrap()
        .unwrap();
    assert_eq!(picked.device_id, 4);

    let ext_active = candidate(
        12,
        "pad-12",
        true,
        false,
        true,
        (USB_VENDOR_MICROSOFT, 0x0B12),
        true,
    );
    let picked_active = select_player_one(&[ext_low_id, ext_active], None, PadLayoutOverride::Auto)
        .unwrap()
        .unwrap();
    assert_eq!(picked_active.device_id, 12);
}

#[test]
fn axis_wake_threshold_ignores_drift_and_nan() {
    assert!(!axis_wakes_pad(&[]));
    assert!(!axis_wakes_pad(&[0.0, -0.5, 0.5, f32::NAN]));
    assert!(axis_wakes_pad(&[0.0, -0.51]));
    assert!(axis_wakes_pad(&[0.75]));
}

#[test]
fn classifies_nintendo_xbox_and_playstation_presets_and_applies_caller_overrides() {
    assert_eq!(
        classify_face_button_preset(USB_VENDOR_NINTENDO, 0x2009),
        FaceButtonPreset::Nintendo
    );
    assert_eq!(
        classify_face_button_preset(USB_VENDOR_HORI, 0x00C1),
        FaceButtonPreset::Nintendo
    );
    assert_eq!(
        classify_face_button_preset(USB_VENDOR_POWERA, 0xA711),
        FaceButtonPreset::Nintendo
    );
    assert_eq!(
        classify_face_button_preset(USB_VENDOR_PDP, 0x0185),
        FaceButtonPreset::Nintendo
    );
    assert_eq!(
        classify_face_button_preset(USB_VENDOR_SONY, 0x0CE6),
        FaceButtonPreset::PlayStation
    );
    assert_eq!(
        classify_face_button_preset(USB_VENDOR_HORI, 0x0150),
        FaceButtonPreset::PlayStation
    );
    assert_eq!(
        classify_face_button_preset(USB_VENDOR_MICROSOFT, 0x0B12),
        FaceButtonPreset::XboxStandard
    );
    assert_eq!(
        classify_face_button_preset(0x2DC8, 0x3106),
        FaceButtonPreset::XboxStandard
    );

    let nintendo = resolve_face_button_layout(USB_VENDOR_NINTENDO, 0x2009, PadLayoutOverride::Auto);
    assert_eq!(nintendo.labels.south, "B");
    assert_eq!(nintendo.labels.east, "A");
    assert_eq!(nintendo.labels.west, "Y");
    assert_eq!(nintendo.labels.north, "X");
    assert_eq!(nintendo.mapping.south, LogicalFaceButton::B);
    assert_eq!(nintendo.mapping.east, LogicalFaceButton::A);

    let swapped_xbox = resolve_face_button_layout(
        USB_VENDOR_MICROSOFT,
        0x0B12,
        PadLayoutOverride::SwapSouthEast,
    );
    assert_eq!(swapped_xbox.detected_preset, FaceButtonPreset::XboxStandard);
    assert_eq!(swapped_xbox.labels.south, "A");
    assert_eq!(swapped_xbox.mapping.south, LogicalFaceButton::B);
    assert_eq!(swapped_xbox.mapping.east, LogicalFaceButton::A);
    assert_eq!(swapped_xbox.mapping.west, LogicalFaceButton::X);
    assert_eq!(swapped_xbox.mapping.north, LogicalFaceButton::Y);

    let forced_ps = resolve_face_button_layout(
        0x2DC8,
        0x3106,
        PadLayoutOverride::Preset(FaceButtonPreset::PlayStation),
    );
    assert_eq!(forced_ps.detected_preset, FaceButtonPreset::XboxStandard);
    assert_eq!(forced_ps.effective_preset, FaceButtonPreset::PlayStation);
    assert_eq!(forced_ps.labels.south, "Cross");
    assert_eq!(forced_ps.labels.east, "Circle");

    let custom = FaceButtonMapping {
        south: LogicalFaceButton::Y,
        east: LogicalFaceButton::X,
        west: LogicalFaceButton::B,
        north: LogicalFaceButton::A,
    };
    let custom_resolved =
        resolve_face_button_layout(USB_VENDOR_SONY, 0x09CC, PadLayoutOverride::Custom(custom));
    assert_eq!(
        custom_resolved.detected_preset,
        FaceButtonPreset::PlayStation
    );
    assert_eq!(custom_resolved.mapping, custom);
}

#[test]
fn rejects_duplicate_device_ids_and_candidate_budget_overflow() {
    let dup_a = candidate(
        10,
        "a",
        true,
        false,
        true,
        (USB_VENDOR_MICROSOFT, 0x028E),
        false,
    );
    let dup_b = candidate(10, "b", true, false, true, (USB_VENDOR_SONY, 0x05C4), false);
    assert_eq!(
        select_player_one(&[dup_a, dup_b], None, PadLayoutOverride::Auto),
        Err(PadArbiterError::DuplicateDeviceId { device_id: 10 })
    );

    let over_budget: Vec<_> = (0..=MAX_PAD_CANDIDATES as i32)
        .map(|id| {
            candidate(
                id,
                "pad",
                true,
                false,
                true,
                (USB_VENDOR_MICROSOFT, 0x028E),
                false,
            )
        })
        .collect();
    assert_eq!(
        select_player_one(&over_budget, None, PadLayoutOverride::Auto),
        Err(PadArbiterError::TooManyCandidates {
            count: MAX_PAD_CANDIDATES + 1,
            max: MAX_PAD_CANDIDATES,
        })
    );
}
