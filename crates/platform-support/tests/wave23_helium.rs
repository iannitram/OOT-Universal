// SPDX-License-Identifier: GPL-3.0-only
//! Hermetic Wave 23 Helium integration tests covering `vblank_pacing`,
//! `windows_timing`, and `compile_budget`.

use std::path::PathBuf;

use oot_platform_support::compile_budget::{
    android_keystore_path, compile_jobs, mem_available_mb, parse_mem_available_mb,
    usable_memory_mb, BuildHostOs, CompileBudgetError, MB_PER_COMPILE_JOB, MB_PER_RECOMP_JOB,
};
use oot_platform_support::vblank_pacing::{
    vblanks_per_tick, VblankMeasure, VblankTicks, TICK_30_NS, TICK_60_NS,
};
use oot_platform_support::windows_timing::{
    counter_to_ns, elapsed_ns, power_throttling_state, sleep_timer_ns, vblank_lookup_needed,
    PROCESS_POWER_THROTTLING_CURRENT_VERSION, PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
    PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION, SLEEP_SPIN_ONLY_NS, SLEEP_SPIN_TAIL_NS,
    VBLANK_LOOKUP_MAX_AGE_NS,
};

#[test]
fn vblank_pacing_rejects_nan_inf_and_backward_clocks() {
    assert_eq!(vblanks_per_tick(f64::NAN, TICK_60_NS), 0);
    assert_eq!(vblanks_per_tick(f64::INFINITY, TICK_60_NS), 0);
    assert_eq!(vblanks_per_tick(TICK_60_NS, f64::NEG_INFINITY), 0);
    assert_eq!(vblanks_per_tick(0.0, TICK_30_NS), 0);
    assert_eq!(vblanks_per_tick(TICK_60_NS, TICK_30_NS), 2);
    assert_eq!(vblanks_per_tick(TICK_60_NS / 2.0, TICK_30_NS), 4);

    let mut ticks = VblankTicks::new(TICK_60_NS, 2, 500_000_000);
    assert!(!ticks.vblank(400_000_000));
    assert!(ticks.vblank(416_666_667));
    assert!(ticks.tick_period() > 0);

    let mut measure = VblankMeasure::new(120, 0.0);
    // Feed a backward timestamp mid-stream; must not lock early.
    assert!(!measure.vblank(1_000_000_000));
    assert!(!measure.vblank(900_000_000));
    for i in 1..=VblankMeasure::TIMES {
        let _ = measure.vblank(1_000_000_000 + i as u64 * 8_333_333);
    }
    assert!((measure.period() - 8_333_333.0).abs() < 10_000.0);
}

#[test]
fn windows_timing_overflow_and_throttling_policy() {
    assert_eq!(counter_to_ns(10, 0), 0);
    assert_eq!(counter_to_ns(-1, 10_000_000), 0);
    assert_eq!(counter_to_ns(i64::MAX, 1), u64::MAX);
    assert_eq!(elapsed_ns(1000, 900, 10_000_000), 0);
    assert_eq!(elapsed_ns(1_000, 1_001_000, 10_000_000), 100_000_000);

    assert_eq!(sleep_timer_ns(SLEEP_SPIN_ONLY_NS), None);
    assert_eq!(
        sleep_timer_ns(SLEEP_SPIN_ONLY_NS + 100),
        Some(SLEEP_SPIN_ONLY_NS + 100 - SLEEP_SPIN_TAIL_NS)
    );
    assert!(vblank_lookup_needed(
        true,
        VBLANK_LOOKUP_MAX_AGE_NS + 1,
        1,
        1
    ));
    assert!(!vblank_lookup_needed(true, VBLANK_LOOKUP_MAX_AGE_NS, 3, 3));

    let pt = power_throttling_state();
    assert_eq!(pt.version, PROCESS_POWER_THROTTLING_CURRENT_VERSION);
    assert_eq!(
        pt.control_mask,
        PROCESS_POWER_THROTTLING_EXECUTION_SPEED | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION
    );
    assert_eq!(pt.state_mask, 0);
}

#[test]
fn compile_budget_memory_starved_extreme_and_m10_errors() {
    assert_eq!(compile_jobs(0, 0, MB_PER_COMPILE_JOB), 1);
    assert_eq!(compile_jobs(usize::MAX, 3800, MB_PER_COMPILE_JOB), 4);
    assert_eq!(compile_jobs(usize::MAX, 2500, MB_PER_RECOMP_JOB), 5);
    assert_eq!(compile_jobs(8, usize::MAX, MB_PER_COMPILE_JOB), 8);
    assert_eq!(usable_memory_mb(32 * (1 << 30)), 16_384);

    assert_eq!(mem_available_mb("MemFree:   2048000 kB\n"), Some(2000));
    let err = parse_mem_available_mb("not-meminfo").unwrap_err();
    assert_eq!(err, CompileBudgetError::InvalidMeminfo);
    // M10: error text contains no host paths or sensitive prefixes.
    let rendered = err.to_string();
    assert!(!rendered.contains('/'));
    assert!(!rendered.contains('\\'));

    assert_eq!(
        android_keystore_path(BuildHostOs::Linux, "oot", |k| {
            (k == "XDG_CONFIG_HOME").then_some("/cfg")
        }),
        Some(PathBuf::from("/cfg/oot-universal/android.keystore"))
    );
    assert_eq!(
        android_keystore_path(BuildHostOs::Windows, "oot", |k| {
            (k == "APPDATA").then_some("C:\\Users\\demo\\AppData\\Roaming\\")
        }),
        Some(PathBuf::from(
            "C:\\Users\\demo\\AppData\\Roaming\\oot-universal\\android.keystore"
        ))
    );
    assert_eq!(
        mem_available_mb("MemAvailable: 999999999999999999999 kB\n"),
        None
    );
}
