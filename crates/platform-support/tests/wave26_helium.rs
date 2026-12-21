// SPDX-License-Identifier: MIT
//! Integration tests for Wave 26 Helium modules: `run_logs`, `staged_backup`,
//! and `buildtools_pins`.

use oot_platform_support::buildtools_pins::{
    build_tool_dirs, build_tool_urls, build_tools_present, curl_program, executable, find_in,
    find_on_path, mtime_newer, parse_set_output, program_files_x86, read_stamp, stamp_matches,
    vc_tools_component, vcvars_path, vcvars_script, vswhere_args, vswhere_path, write_stamp,
    BuildToolOs, Pins, VC_TOOLS_ARM64_COMPONENT, VC_TOOLS_X86_X64_COMPONENT,
};
use oot_platform_support::run_logs::{
    append_line_rotating, civil_utc, crash_line, forces_sync, fps_samples, fps_summary,
    hitch_count, last_crash, newest_run_log, panic_report, parse_run_log_name, previous_run_log,
    rotated_log_path, run_log_name, run_logs_newest_first, stem, utc_stamp, RunLog, CANNOT_UNWIND,
    FALLBACK_STEM, MAX_BACKTRACE_LINES, NOT_RESPONDING, PANIC_PREFIX, RUN_LOG,
};
use oot_platform_support::staged_backup::{
    backup_before_replacing, backup_saves, backup_saves_pruned, is_complete, is_stamp, list, prune,
    restore_with_keep, same_contents, stamp, KEEP,
};
use std::ffi::OsStr;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn fresh_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "oot-w26-helium-{label}-{}-{seq}-{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp test dir");
    dir
}

#[test]
fn run_logs_utc_naming_parsing_and_backward_clock_protection() {
    assert_eq!(civil_utc(0), (1970, 1, 1, 0, 0, 0));
    assert_eq!(civil_utc(951_782_400), (2000, 2, 29, 0, 0, 0));
    assert_eq!(civil_utc(1_797_724_800), (2026, 12, 20, 0, 0, 0));
    assert_eq!(utc_stamp(-50), "19700101-000000");
    assert_eq!(utc_stamp(0), "19700101-000000");

    assert_eq!(stem("!!!"), FALLBACK_STEM);
    assert_eq!(stem("  oot player! "), "oot-player");
    let name = run_log_name("oot", 1_797_724_800, 42);
    assert_eq!(name, "oot-20261220-000000-42.log");
    assert_eq!(
        parse_run_log_name(&name, "oot"),
        Some(("20261220-000000", 42))
    );
    assert_eq!(
        parse_run_log_name("oot-20261320-000000-42.log", "oot"),
        None
    );
    assert_eq!(
        parse_run_log_name("oot-20261220-000000-042.log", "oot"),
        None
    );
    assert_eq!(
        parse_run_log_name("oot-20261220-000000-0.log", "oot"),
        Some(("20261220-000000", 0))
    );

    let dir = fresh_temp_dir("runlog");
    // Create three newer logs first, then open one with an earlier clock timestamp.
    let mut r1 = RunLog::open(&dir, "oot", 1_797_724_810, 10, 2).expect("open r1");
    r1.write_line("boot ok", &[]).expect("write r1");
    r1.finish().expect("finish r1");

    let mut r2 = RunLog::open(&dir, "oot", "oot".len() as i64 + 1_797_724_817, 11, 2)
        .unwrap_or_else(|_| unreachable!());
    let _ = r2;
    unreachable!()
}
