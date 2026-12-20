// SPDX-License-Identifier: GPL-3.0-only
//! Hermetic integration tests for `oot_build_probe::job_budget`.

use oot_build_probe::job_budget::{
    bounded_jobs, build_py_job_args, make_game_py_job_args, parse_meminfo_available_mb,
    plan_build_jobs, MemorySource, MB_PER_COMPILE_JOB, MB_PER_RECOMP_JOB,
};

#[test]
fn linux_meminfo_and_msys2_fallback() {
    let linux = "MemTotal: 16384000 kB\nMemFree: 1024000 kB\nMemAvailable: 5222400 kB\n";
    let plan = plan_build_jobs(16, MemorySource::LinuxMeminfo(linux));
    assert_eq!(plan.available_mb, 5100);
    // (5100 - 1000) / 700 = 5 compile, (5100 - 1000) / 300 = 13 recomp
    assert_eq!(plan.compile_jobs, 5);
    assert_eq!(plan.recomp_jobs, 13);
    assert_eq!(build_py_job_args(plan), ["--jobs", "5"]);
    assert_eq!(make_game_py_job_args(plan), ["--jobs", "13"]);

    let msys2 = "MemFree: 3174400 kB\n";
    assert_eq!(parse_meminfo_available_mb(msys2), Some(3100));
    let msys2_plan = plan_build_jobs(8, MemorySource::LinuxMeminfo(msys2));
    assert_eq!(msys2_plan.compile_jobs, 3);
    assert_eq!(msys2_plan.recomp_jobs, 7);
}

#[test]
fn macos_windows_android_and_degenerate_inputs() {
    let mac = plan_build_jobs(12, MemorySource::MacosMemsizeBytes(16 * (1 << 30)));
    assert_eq!(mac.available_mb, 8192);
    assert_eq!(mac.compile_jobs, 10);
    assert_eq!(mac.recomp_jobs, 12);

    let win = plan_build_jobs(0, MemorySource::WindowsAvailableMb(500));
    assert_eq!(win.compile_jobs, 1);
    assert_eq!(win.recomp_jobs, 1);

    let android = plan_build_jobs(
        8,
        MemorySource::AndroidAvailableMb {
            available_mb: 12_000,
            worker_cap: 2,
        },
    );
    assert_eq!(android.compile_jobs, 2);
    assert_eq!(android.recomp_jobs, 2);

    assert_eq!(bounded_jobs(usize::MAX, 0, MB_PER_COMPILE_JOB), 1);
    assert_eq!(bounded_jobs(usize::MAX, 0, MB_PER_RECOMP_JOB), 1);
    assert_eq!(
        plan_build_jobs(8, MemorySource::LinuxMeminfo("malformed")).compile_jobs,
        1
    );
    assert_eq!(
        parse_meminfo_available_mb("MemAvailable: 999999999999999999999 kB\n"),
        None
    );
}
