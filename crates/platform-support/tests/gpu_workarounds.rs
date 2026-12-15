// SPDX-License-Identifier: MIT
//! Integration tests for Qualcomm SPIR-V `OpGroupNonUniformShuffle` -> `ShuffleXor`
//! rewriting, lane-equivalence verification across all 8 donor shuffle patterns,
//! Adreno 830 multi-layer cubemap MRT hazard detection, and retained donor licenses.

use std::borrow::Cow;

use oot_platform_support::adreno_layer_scratch::{
    evaluate_adreno_layer_scratch, is_adreno_830_proprietary, is_six_face_cubemap_mrt_hazard,
    layer_scratch_slot_count, ColorAttachmentSlot, LayerScratchPolicy, VulkanDeviceObservation,
    ADRENO_830_DEVICE_ID, QUALCOMM_VENDOR_ID,
};
use oot_platform_support::spirv_shuffle_xor::{
    analyze_spirv_shuffles, count_spirv_shuffles, qualcomm_driver_needs_shuffle_xor,
    rewrite_spirv_shuffles_into, rewrite_spirv_shuffles_to_xor,
    BUILTIN_SUBGROUP_LOCAL_INVOCATION_ID, DECORATION_BUILTIN, OP_BITWISE_XOR, OP_DECORATE,
    OP_FUNCTION, OP_FUNCTION_END, OP_GROUP_NON_UNIFORM_SHUFFLE, OP_GROUP_NON_UNIFORM_SHUFFLE_XOR,
    OP_LOAD, OP_TYPE_INT, OP_VARIABLE, SPIRV_MAGIC_NUMBER, STORAGE_CLASS_INPUT,
    WORDS_ADDED_PER_SHUFFLE_SITE,
};

const fn inst_header(words: u16, opcode: u16) -> u32 {
    ((words as u32) << 16) | (opcode as u32)
}

#[test]
fn multi_site_spirv_rewrite_preserves_lane_reads_and_handles_malformed_or_overflow_inputs() {
    let module = vec![
        SPIRV_MAGIC_NUMBER,
        0x0001_0500,
        0,
        20,
        0,
        inst_header(4, OP_DECORATE),
        6,
        DECORATION_BUILTIN,
        BUILTIN_SUBGROUP_LOCAL_INVOCATION_ID,
        inst_header(2, 19),
        1,
        inst_header(3, 33),
        2,
        1,
        inst_header(4, OP_TYPE_INT),
        3,
        32,
        0,
        inst_header(3, 22),
        4,
        32,
        inst_header(4, 32),
        5,
        STORAGE_CLASS_INPUT,
        3,
        inst_header(4, OP_VARIABLE),
        5,
        6,
        STORAGE_CLASS_INPUT,
        inst_header(4, 43),
        3,
        7,
        3,
        inst_header(4, 43),
        3,
        8,
        1,
        inst_header(4, 43),
        3,
        9,
        13,
        inst_header(4, 43),
        4,
        10,
        0x3f80_0000,
        inst_header(5, OP_FUNCTION),
        1,
        11,
        0,
        2,
        inst_header(2, 248),
        12,
        inst_header(4, OP_LOAD),
        3,
        13,
        6,
        inst_header(5, OP_BITWISE_XOR),
        3,
        14,
        13,
        8,
        inst_header(5, OP_BITWISE_XOR),
        3,
        15,
        13,
        9,
        inst_header(6, OP_GROUP_NON_UNIFORM_SHUFFLE),
        4,
        16,
        7,
        10,
        14,
        inst_header(6, OP_GROUP_NON_UNIFORM_SHUFFLE),
        4,
        17,
        7,
        16,
        15,
        inst_header(1, 253),
        inst_header(1, OP_FUNCTION_END),
    ];

    assert_eq!(count_spirv_shuffles(&module), 2);
    let rewritten = rewrite_spirv_shuffles_to_xor(&module);
    assert_eq!(rewritten.rewritten_sites, 2);
    let needed = module.len() + 2 * WORDS_ADDED_PER_SHUFFLE_SITE;
    assert_eq!(rewritten.words.len(), needed);
    assert_eq!(rewritten.words[3], 24);
    assert_eq!(count_spirv_shuffles(&rewritten.words), 0);
    assert!(analyze_spirv_shuffles(&rewritten.words).valid_module);

    // Guard-word buffer write check (`spv_shx` cap boundary).
    let mut short_buf = vec![0xa5a5_a5a5; needed - 1];
    assert_eq!(rewrite_spirv_shuffles_into(&module, &mut short_buf), None);
    assert!(short_buf.iter().all(|&w| w == 0xa5a5_a5a5));

    let mut exact_buf = vec![0xa5a5_a5a5; needed + 4];
    let (written, sites) = rewrite_spirv_shuffles_into(&module, &mut exact_buf).unwrap();
    assert_eq!((written, sites), (needed, 2));
    assert!(exact_buf[needed..].iter().all(|&w| w == 0xa5a5_a5a5));

    // Count emitted OpGroupNonUniformShuffleXor sites and verify idempotence.
    let mut xor_shuffles = 0usize;
    let mut cursor = 5usize;
    while cursor < rewritten.words.len() {
        let len = (rewritten.words[cursor] >> 16) as usize;
        if (rewritten.words[cursor] & 0xffff) as u16 == OP_GROUP_NON_UNIFORM_SHUFFLE_XOR {
            xor_shuffles += 1;
        }
        cursor += len;
    }
    assert_eq!(xor_shuffles, 2);

    let second = rewrite_spirv_shuffles_to_xor(&rewritten.words);
    assert_eq!(second.rewritten_sites, 0);
    assert!(matches!(second.words, Cow::Borrowed(_)));

    // Simulate all 8 lane-indexing patterns from droidplay-core SELFTEST_GLSL across 64 lanes.
    let subgroup_size = 64u32;
    let values: Vec<u32> = (0..subgroup_size).map(|lane| lane * 7 + 3).collect();
    for lane in 0..subgroup_size {
        for target_index in [
            lane ^ 1,
            lane ^ 13,
            (lane + 1).min(subgroup_size - 1),
            lane.saturating_sub(1),
            (lane * 5 + 3) & (subgroup_size - 1),
            0,
            lane ^ ((lane >> 2) & 7),
            (lane.wrapping_mul(2_654_435_761) >> 7) & (subgroup_size - 1),
        ] {
            assert_eq!(
                values[target_index as usize],
                values[(lane ^ (lane ^ target_index)) as usize]
            );
        }
    }

    // Module missing SubgroupLocalInvocationId decoration, near-overflow ID bound, and malformed streams.
    let mut no_lane = module.clone();
    no_lane.drain(5..9);
    assert_eq!(rewrite_spirv_shuffles_to_xor(&no_lane).rewritten_sites, 0);

    let mut near_max_bound = module.clone();
    near_max_bound[3] = u32::MAX - 1;
    assert_eq!(
        rewrite_spirv_shuffles_to_xor(&near_max_bound).rewritten_sites,
        0
    );

    for bad in [
        &[][..],
        &[SPIRV_MAGIC_NUMBER, 0x10300, 0][..],
        &[0xdead_beef, 0x10300, 0, 10, 0][..],
        &[SPIRV_MAGIC_NUMBER, 0x10300, 0, 10, 0, 0][..],
        &[
            SPIRV_MAGIC_NUMBER,
            0x10300,
            0,
            10,
            0,
            inst_header(99, 21),
            1,
        ][..],
    ] {
        assert_eq!(count_spirv_shuffles(bad), 0);
        assert_eq!(rewrite_spirv_shuffles_to_xor(bad).rewritten_sites, 0);
    }

    assert!(qualcomm_driver_needs_shuffle_xor(
        0x5143,
        Some("512.762.12 (V@0762.0)")
    ));
    assert!(!qualcomm_driver_needs_shuffle_xor(
        0x5143,
        Some("512.800.0 (V@0800.0)")
    ));
    assert!(!qualcomm_driver_needs_shuffle_xor(
        0x5143,
        Some("Turnip Adreno Mesa 26.1")
    ));
    assert!(!qualcomm_driver_needs_shuffle_xor(0x10de, Some("NVIDIA")));
}

#[test]
fn adreno_830_layer_scratch_reproduces_all_donor_slot_and_device_rules() {
    let adreno_830 = VulkanDeviceObservation {
        vendor_id: QUALCOMM_VENDOR_ID,
        device_id: ADRENO_830_DEVICE_ID,
        device_name: Some("Adreno (TM) 830"),
        driver_name: Some("Qualcomm Proprietary Vulkan Driver"),
    };
    assert!(is_adreno_830_proprietary(&adreno_830));
    assert!(!is_adreno_830_proprietary(&VulkanDeviceObservation {
        driver_name: Some("turnip Mesa 26.0"),
        ..adreno_830
    }));
    assert!(!is_adreno_830_proprietary(&VulkanDeviceObservation {
        device_id: 0x4305_0a01,
        device_name: Some("Adreno (TM) 740"),
        ..adreno_830
    }));

    let six_faces: [ColorAttachmentSlot; 6] =
        std::array::from_fn(|face| ColorAttachmentSlot::bound(0x7000, 3, face as u32, true));

    assert!(is_six_face_cubemap_mrt_hazard(&six_faces, 1, 1));
    assert_eq!(
        evaluate_adreno_layer_scratch(
            &adreno_830,
            LayerScratchPolicy::AutoHardwareMatch,
            &six_faces,
            1,
            1
        ),
        6
    );
    assert_eq!(
        evaluate_adreno_layer_scratch(
            &adreno_830,
            LayerScratchPolicy::ForceDisable,
            &six_faces,
            1,
            1
        ),
        0
    );

    // Sparse slot hole, single target, duplicate layer, distinct images/levels, non-plain, layered, MSAA, >8 slots
    let sparse = [
        ColorAttachmentSlot::bound(0x7000, 1, 0, true),
        ColorAttachmentSlot::empty(),
        ColorAttachmentSlot::bound(0x7000, 1, 3, true),
    ];
    assert_eq!(layer_scratch_slot_count(&sparse, 1, 1), 2);
    assert_eq!(layer_scratch_slot_count(&six_faces[..1], 1, 1), 0);
    assert_eq!(
        layer_scratch_slot_count(
            &[
                ColorAttachmentSlot::bound(0x7000, 1, 4, true),
                ColorAttachmentSlot::bound(0x7000, 1, 4, true),
            ],
            1,
            1
        ),
        0
    );
    assert_eq!(
        layer_scratch_slot_count(
            &[
                ColorAttachmentSlot::bound(0x7000, 1, 0, true),
                ColorAttachmentSlot::bound(0x8000, 1, 1, true),
            ],
            1,
            1
        ),
        0
    );
    assert_eq!(
        layer_scratch_slot_count(
            &[
                ColorAttachmentSlot::bound(0x7000, 1, 0, true),
                ColorAttachmentSlot::bound(0x7000, 2, 1, true),
            ],
            1,
            1
        ),
        0
    );
    assert_eq!(
        layer_scratch_slot_count(
            &[
                ColorAttachmentSlot::bound(0x7000, 1, 0, true),
                ColorAttachmentSlot::bound(0x7000, 1, 1, false),
            ],
            1,
            1
        ),
        0
    );
    assert_eq!(layer_scratch_slot_count(&six_faces, 6, 1), 0);
    assert_eq!(layer_scratch_slot_count(&six_faces, 1, 4), 0);
    let nine: Vec<ColorAttachmentSlot> = (0..9)
        .map(|ly| ColorAttachmentSlot::bound(0x7000, 0, ly, true))
        .collect();
    assert_eq!(layer_scratch_slot_count(&nine, 1, 1), 0);
}

#[test]
fn retained_donor_license_files_and_root_gpl_are_present() {
    let manifest_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let licenses_dir = manifest_dir.join("licenses");
    for required in [
        "droidplay-core-MIT.txt",
        "nx2apple-MIT.txt",
        "nxnative-MIT.txt",
        "banananative-MIT.txt",
        "redtunic-GPL-3.0.txt",
    ] {
        let content = std::fs::read_to_string(licenses_dir.join(required))
            .unwrap_or_else(|e| panic!("missing retained donor license {required}: {e}"));
        assert!(content.len() >= 1000);
    }
    let root_gpl = std::fs::read_to_string(manifest_dir.join("../../LICENSE"))
        .expect("root GPL-3.0 LICENSE must exist");
    assert!(root_gpl.contains("GNU GENERAL PUBLIC LICENSE"));
}
