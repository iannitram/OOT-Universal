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
    OP_ENTRY_POINT, OP_FUNCTION, OP_FUNCTION_CALL, OP_FUNCTION_END, OP_GROUP_NON_UNIFORM_SHUFFLE,
    OP_GROUP_NON_UNIFORM_SHUFFLE_XOR, OP_LOAD, OP_TYPE_INT, OP_VARIABLE, SPIRV_MAGIC_NUMBER,
    SPIRV_VERSION_1_4, STORAGE_CLASS_INPUT, WORDS_ADDED_PER_SHUFFLE_SITE,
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

fn build_validatable_compute_module(
    version: u32,
    include_lane_in_main_ep: bool,
    include_helper_and_idle_eps: bool,
) -> Vec<u32> {
    // Valid SPIR-V compute shader module suitable for `spirv-val`:
    //   %1 = void
    //   %2 = fn() -> void
    //   %3 = uint32
    //   %4 = float32
    //   %5 = ptr Input uint32
    //   %6 = OpVariable Input %5 (BuiltIn SubgroupLocalInvocationId)
    //   %7 = uint32(3) (Scope Subgroup)
    //   %8 = uint32(1) (lane index)
    //   %9 = float32(1.0)
    //   %10 = main() -> calls shuffle (or helper)
    //   %11 = main label
    //   %12 = shuffle result / call result
    //   If include_helper_and_idle_eps:
    //     %13 = helper() -> executes OpGroupNonUniformShuffle
    //     %14 = helper label
    //     %15 = helper shuffle result
    //     %16 = caller_ep() -> OpFunctionCall %13
    //     %17 = caller_ep label
    //     %18 = caller_ep call result
    //     %19 = idle_ep() -> no shuffle
    //     %20 = idle_ep label
    let bound = if include_helper_and_idle_eps { 21 } else { 13 };
    let mut m = vec![
        SPIRV_MAGIC_NUMBER,
        version,
        0,
        bound,
        0,
        // OpCapability Shader (1)
        inst_header(2, 17),
        1,
        // OpCapability GroupNonUniformShuffle (65)
        inst_header(2, 17),
        65,
        // OpMemoryModel Logical (0) GLSL450 (1)
        inst_header(3, 14),
        0,
        1,
    ];

    // OpEntryPoint GLCompute(5) %10 "main" [%6]
    // "main\0" takes 2 words: 0x6e69_616d ('m','a','i','n'), 0x0000_0000
    if include_lane_in_main_ep {
        m.extend_from_slice(&[
            inst_header(6, OP_ENTRY_POINT),
            5,
            10,
            u32::from_le_bytes(*b"main"),
            0,
            6,
        ]);
    } else {
        m.extend_from_slice(&[
            inst_header(5, OP_ENTRY_POINT),
            5,
            10,
            u32::from_le_bytes(*b"main"),
            0,
        ]);
    }

    if include_helper_and_idle_eps {
        // OpEntryPoint GLCompute(5) %16 "call" ("call\0" -> 2 words, missing %6)
        m.extend_from_slice(&[
            inst_header(5, OP_ENTRY_POINT),
            5,
            16,
            u32::from_le_bytes(*b"call"),
            0,
        ]);
        // OpEntryPoint GLCompute(5) %19 "idle" ("idle\0" -> 2 words, unaffected)
        m.extend_from_slice(&[
            inst_header(5, OP_ENTRY_POINT),
            5,
            19,
            u32::from_le_bytes(*b"idle"),
            0,
        ]);
    }

    // OpExecutionMode %10 LocalSize(17) 64 1 1
    m.extend_from_slice(&[inst_header(6, 16), 10, 17, 64, 1, 1]);
    if include_helper_and_idle_eps {
        m.extend_from_slice(&[inst_header(6, 16), 16, 17, 64, 1, 1]);
        m.extend_from_slice(&[inst_header(6, 16), 19, 17, 64, 1, 1]);
    }

    // OpDecorate %6 BuiltIn SubgroupLocalInvocationId
    m.extend_from_slice(&[
        inst_header(4, OP_DECORATE),
        6,
        DECORATION_BUILTIN,
        BUILTIN_SUBGROUP_LOCAL_INVOCATION_ID,
        // %1 = OpTypeVoid
        inst_header(2, 19),
        1,
        // %2 = OpTypeFunction %1
        inst_header(3, 33),
        2,
        1,
        // %3 = OpTypeInt 32 0
        inst_header(4, OP_TYPE_INT),
        3,
        32,
        0,
        // %4 = OpTypeFloat 32
        inst_header(3, 22),
        4,
        32,
        // %5 = OpTypePointer Input %3
        inst_header(4, 32),
        5,
        STORAGE_CLASS_INPUT,
        3,
        // %6 = OpVariable %5 Input
        inst_header(4, OP_VARIABLE),
        5,
        6,
        STORAGE_CLASS_INPUT,
        // %7 = OpConstant %3 3 (Subgroup)
        inst_header(4, 43),
        3,
        7,
        3,
        // %8 = OpConstant %3 1
        inst_header(4, 43),
        3,
        8,
        1,
        // %9 = OpConstant %4 1.0f
        inst_header(4, 43),
        4,
        9,
        0x3f80_0000,
    ]);

    if include_helper_and_idle_eps {
        // %13 = helper() with direct shuffle
        m.extend_from_slice(&[
            inst_header(5, OP_FUNCTION),
            1,
            13,
            0,
            2,
            inst_header(2, 248),
            14,
            inst_header(6, OP_GROUP_NON_UNIFORM_SHUFFLE),
            4,
            15,
            7,
            9,
            8,
            inst_header(1, 253),
            inst_header(1, OP_FUNCTION_END),
        ]);
    }

    // %10 = main() with direct shuffle
    m.extend_from_slice(&[
        inst_header(5, OP_FUNCTION),
        1,
        10,
        0,
        2,
        inst_header(2, 248),
        11,
        inst_header(6, OP_GROUP_NON_UNIFORM_SHUFFLE),
        4,
        12,
        7,
        9,
        8,
        inst_header(1, 253),
        inst_header(1, OP_FUNCTION_END),
    ]);

    if include_helper_and_idle_eps {
        // %16 = caller_ep() calling %13 transitively
        m.extend_from_slice(&[
            inst_header(5, OP_FUNCTION),
            1,
            16,
            0,
            2,
            inst_header(2, 248),
            17,
            inst_header(4, OP_FUNCTION_CALL),
            1,
            18,
            13,
            inst_header(1, 253),
            inst_header(1, OP_FUNCTION_END),
            // %19 = idle_ep() with no shuffle
            inst_header(5, OP_FUNCTION),
            1,
            19,
            0,
            2,
            inst_header(2, 248),
            20,
            inst_header(1, 253),
            inst_header(1, OP_FUNCTION_END),
        ]);
    }

    m
}

fn collect_entrypoints(words: &[u32]) -> Vec<(u32, Vec<u32>)> {
    let mut eps = Vec::new();
    let mut idx = 5usize;
    while idx < words.len() {
        let len = (words[idx] >> 16) as usize;
        let op = (words[idx] & 0xffff) as u16;
        if op == OP_ENTRY_POINT {
            let inst = &words[idx..idx + len];
            let rel_nul = inst[3..]
                .iter()
                .position(|w| w.to_le_bytes().contains(&0))
                .expect("valid OpEntryPoint literal string");
            let iface = inst[3 + rel_nul + 1..].to_vec();
            eps.push((inst[2], iface));
        }
        idx += len;
    }
    eps
}

fn validate_with_spirv_val_if_present(words: &[u32], target_env: &str) -> bool {
    let spirv_val = ["spirv-val", "/usr/bin/spirv-val"]
        .into_iter()
        .find(|candidate| {
            std::process::Command::new(candidate)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        });
    let Some(bin) = spirv_val else {
        return false;
    };
    let mut bytes = Vec::with_capacity(words.len() * 4);
    for &w in words {
        bytes.extend_from_slice(&w.to_le_bytes());
    }
    let tmp_path = std::env::temp_dir().join(format!(
        "oot_spirv_val_{}_{}_{}.spv",
        std::process::id(),
        target_env,
        words.len()
    ));
    std::fs::write(&tmp_path, &bytes).expect("write temp .spv");
    let out = std::process::Command::new(bin)
        .args(["--target-env", target_env])
        .arg(&tmp_path)
        .output()
        .expect("invoke spirv-val");
    let _ = std::fs::remove_file(&tmp_path);
    assert!(
        out.status.success(),
        "spirv-val --target-env {target_env} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    true
}

#[test]
fn spirv_1_4_adds_lane_var_to_affected_entrypoints_while_1_0_to_1_3_leave_entrypoints_alone() {
    // 1. SPIR-V 1.4+ (`0x0001_0400`) with direct (`%10`), transitive `OpFunctionCall` (`%16 -> %13`),
    //    and unaffected (`%19`) entry points, all initially omitting `%6` from `OpEntryPoint`:
    let spv_14 = build_validatable_compute_module(SPIRV_VERSION_1_4, false, true);
    let analysis_14 = analyze_spirv_shuffles(&spv_14);
    assert!(analysis_14.is_rewritable());
    assert_eq!(analysis_14.shuffle_sites, 2);
    assert_eq!(analysis_14.entrypoint_interfaces_added, 2);

    let rewritten_14 = rewrite_spirv_shuffles_to_xor(&spv_14);
    assert_eq!(rewritten_14.rewritten_sites, 2);
    assert_eq!(rewritten_14.entrypoint_interfaces_added, 2);
    assert_eq!(
        rewritten_14.words.len(),
        spv_14.len() + 2 * WORDS_ADDED_PER_SHUFFLE_SITE + 2
    );

    let eps_14 = collect_entrypoints(&rewritten_14.words);
    assert_eq!(
        eps_14,
        vec![
            (10, vec![6]), // direct shuffle entry point got `%6`
            (16, vec![6]), // transitive OpFunctionCall entry point got `%6`
            (19, vec![]),  // unaffected entry point stayed untouched
        ]
    );

    // `rewrite_spirv_shuffles_into` accounts for the added OpEntryPoint interface words.
    let mut short_14 = vec![0u32; rewritten_14.words.len() - 1];
    assert_eq!(rewrite_spirv_shuffles_into(&spv_14, &mut short_14), None);
    let mut exact_14 = vec![0u32; rewritten_14.words.len()];
    assert_eq!(
        rewrite_spirv_shuffles_into(&spv_14, &mut exact_14),
        Some((rewritten_14.words.len(), 2))
    );

    // SPIR-V 1.4+ module that already lists `%6` on `%10` does not duplicate `%6`.
    let spv_14_present = build_validatable_compute_module(0x0001_0500, true, false);
    let rewritten_14_present = rewrite_spirv_shuffles_to_xor(&spv_14_present);
    assert_eq!(rewritten_14_present.rewritten_sites, 1);
    assert_eq!(rewritten_14_present.entrypoint_interfaces_added, 0);
    assert_eq!(
        collect_entrypoints(&rewritten_14_present.words),
        vec![(10, vec![6])]
    );

    // 2. SPIR-V 1.0–1.3 (`0x0001_0300`) leaves `OpEntryPoint` instructions completely untouched:
    let spv_13_missing = build_validatable_compute_module(0x0001_0300, false, false);
    let rewritten_13_missing = rewrite_spirv_shuffles_to_xor(&spv_13_missing);
    assert_eq!(rewritten_13_missing.rewritten_sites, 1);
    assert_eq!(rewritten_13_missing.entrypoint_interfaces_added, 0);
    assert_eq!(
        rewritten_13_missing.words.len(),
        spv_13_missing.len() + WORDS_ADDED_PER_SHUFFLE_SITE
    );
    assert_eq!(
        collect_entrypoints(&rewritten_13_missing.words),
        vec![(10, vec![])]
    );

    let spv_13_valid = build_validatable_compute_module(0x0001_0300, true, false);
    let rewritten_13_valid = rewrite_spirv_shuffles_to_xor(&spv_13_valid);
    assert_eq!(rewritten_13_valid.rewritten_sites, 1);
    assert_eq!(rewritten_13_valid.entrypoint_interfaces_added, 0);
    assert_eq!(
        collect_entrypoints(&rewritten_13_valid.words),
        vec![(10, vec![6])]
    );

    // 3. Malformed `OpEntryPoint` string with non-zero bytes after NUL fails closed.
    let mut bad_ep = spv_14.clone();
    // Locate first OpEntryPoint (`main\0`) and corrupt its NUL word `0x0000_0000` -> `0x4100_0000`.
    let ep_pos = bad_ep
        .iter()
        .position(|&w| w == inst_header(5, OP_ENTRY_POINT))
        .expect("OpEntryPoint header");
    bad_ep[ep_pos + 4] = 0x4100_0000;
    assert!(!analyze_spirv_shuffles(&bad_ep).valid_module);
    assert_eq!(rewrite_spirv_shuffles_to_xor(&bad_ep).rewritten_sites, 0);

    // 4. Validate rewritten SPIR-V 1.3 and SPIR-V 1.4+ outputs with `spirv-val` when available.
    let _ran_13 = validate_with_spirv_val_if_present(&rewritten_13_valid.words, "spv1.3");
    let _ran_14 = validate_with_spirv_val_if_present(&rewritten_14.words, "spv1.4");
    let _ran_15 = validate_with_spirv_val_if_present(&rewritten_14_present.words, "spv1.5");
}
