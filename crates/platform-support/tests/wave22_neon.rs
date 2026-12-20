// SPDX-License-Identifier: MIT
//! Integration tests for Wave 22 Neon modules (`#435` + `#436`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use oot_platform_support::android_adpf::GameModeHint;
use oot_platform_support::android_game_mode::{
    GameMode, GameModeActionHint, GAME_MODE_BATTERY, GAME_MODE_PERFORMANCE, GAME_MODE_STANDARD,
};
use oot_platform_support::android_perf_hint::{
    parse_stat_ticks, session_target_ns, Config, ThreadScan,
};
use oot_platform_support::android_placement::{
    clusters_from_max_freqs, cpus_for_role, fallback_cpus, fill_unknown_as_little,
    last_cpu_from_stat, Role, REAPPLY_EVERY_FRAMES,
};
use oot_platform_support::android_proof::{
    adb_install_succeeded, classify_dlopen_error, elf_load_align_ok, game_modes_ok, is_known_noise,
    logcat_completion_matches, DlopenFailure, PAGE_ALIGN_16K,
};
use oot_platform_support::android_runtime::plan_android_thread_placement_and_adpf_target;

fn minimal_elf64_le(load_align: u64) -> Vec<u8> {
    let mut bytes = vec![0u8; 64 + 56];
    bytes[..4].copy_from_slice(b"\x7fELF");
    bytes[4] = 2; // ELFCLASS64
    bytes[5] = 1; // ELFDATA2LSB
    bytes[6] = 1; // EV_CURRENT
    bytes[0x10..0x12].copy_from_slice(&3u16.to_le_bytes()); // ET_DYN
    bytes[0x12..0x14].copy_from_slice(&183u16.to_le_bytes()); // EM_AARCH64
    bytes[0x20..0x28].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    bytes[0x34..0x36].copy_from_slice(&64u16.to_le_bytes()); // e_ehsize
    bytes[0x36..0x38].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    bytes[0x38..0x3a].copy_from_slice(&1u16.to_le_bytes()); // e_phnum
    bytes[64..68].copy_from_slice(&1u32.to_le_bytes()); // PT_LOAD
    bytes[64 + 48..64 + 56].copy_from_slice(&load_align.to_le_bytes());
    bytes
}

#[test]
fn placement_and_perf_hint_compose_on_heterogeneous_soc() {
    assert_eq!(REAPPLY_EVERY_FRAMES, 60);
    let raw = [
        Some(1_800_000),
        Some(1_800_000),
        Some(2_400_000),
        None,
        Some(3_200_000),
    ];
    let filled = fill_unknown_as_little(&raw);
    let clusters = clusters_from_max_freqs(&filled);
    assert_eq!(cpus_for_role(Role::Present, &clusters), vec![4]);
    assert_eq!(cpus_for_role(Role::GameMain, &clusters), vec![2]);
    assert_eq!(fallback_cpus(&clusters), vec![2, 4]);

    let mut fields = vec!["0"; 39];
    fields[0] = "500";
    fields[1] = "(render thread)";
    fields[2] = "R";
    fields[13] = "80";
    fields[14] = "20";
    fields[38] = "4";
    let stat = fields.join(" ");
    assert_eq!(parse_stat_ticks(&stat), Some(100));
    assert_eq!(last_cpu_from_stat(&stat), Some(4));

    let mut scan = ThreadScan::new(Config::default());
    assert!(scan.pin(500));
    assert_eq!(scan.rescan(0, &[(500, 100), (501, 10)]), None);
    assert_eq!(
        scan.rescan(2_000_000_000, &[(500, 140), (501, 60)]),
        Some(vec![500, 501])
    );
    assert_eq!(session_target_ns(16_666_666, Some(0.5), 60), 8_333_333);
}

#[test]
fn game_mode_and_proof_checks_work_end_to_end() {
    assert_eq!(GameMode::from_raw(GAME_MODE_STANDARD).hint(), None);
    assert_eq!(
        GameMode::from_raw(GAME_MODE_PERFORMANCE).hint(),
        Some(GameModeActionHint::Performance)
    );
    assert_eq!(
        GameMode::from_raw(GAME_MODE_BATTERY).to_adpf_hint(),
        GameModeHint::Battery
    );

    assert!(game_modes_ok(
        "package: com.example.app, available game modes: [standard,performance,battery,custom]"
    ));
    assert!(is_known_noise(
        "12-20 10:00:00.000 100 100 E perf_hint: Session ID too large, must fit 32-bit integer"
    ));
    assert!(adb_install_succeeded(
        "Performing Streamed Install\nSuccess\n"
    ));
    assert!(logcat_completion_matches(
        "12-20 10:00:00.123  4321  4350 I probe: ok nonce=abc123",
        4321,
        "abc123"
    ));
    assert_eq!(
        classify_dlopen_error("dlopen failed: library \"libgame.so\" not found"),
        DlopenFailure::NotFound("libgame.so".into())
    );
    assert_eq!(
        elf_load_align_ok(&minimal_elf64_le(PAGE_ALIGN_16K), PAGE_ALIGN_16K),
        Ok(true)
    );
}

#[test]
fn runtime_helper_plans_placement_adpf_target_and_game_mode() {
    let plan = plan_android_thread_placement_and_adpf_target(
        &[Some(1_800_000), Some(2_400_000), Some(3_200_000)],
        60,
        Some(16_000_000),
        GAME_MODE_PERFORMANCE,
    );
    assert_eq!(plan.present_cpus, vec![2]);
    assert_eq!(plan.game_main_cpus, vec![1]);
    assert_eq!(plan.fallback_cpus, vec![1, 2]);
    assert_eq!(plan.adpf_target_ns, 16_000_000);
    assert_eq!(plan.game_mode, GameMode::Performance);

    let fallback = plan_android_thread_placement_and_adpf_target(
        &[Some(2_000_000), Some(2_000_000)],
        60,
        None,
        GAME_MODE_BATTERY,
    );
    assert_eq!(fallback.present_cpus, vec![0, 1]);
    assert_eq!(fallback.game_main_cpus, vec![0, 1]);
    assert_eq!(fallback.fallback_cpus, vec![0, 1]);
    assert_eq!(fallback.adpf_target_ns, 16_666_666);
    assert_eq!(fallback.game_mode, GameMode::Battery);
}
