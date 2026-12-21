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

    let mut r2 = RunLog::open(&dir, "oot", 1_797_724_820, 11, 2).expect("open r2");
    r2.write_line("boot ok 2", &[]).expect("write r2");
    r2.finish().expect("finish r2");

    // Backward clock jump: must NEVER prune the newly opened active log!
    let mut r_old = RunLog::open(&dir, "oot", 1_797_724_000, 99, 2).expect("open r_old");
    assert!(r_old.run_path().exists());
    assert!(r_old.alias_path().ends_with(RUN_LOG));
    r_old.write_line("active line", &[]).expect("write r_old");
    assert!(forces_sync("ERROR: disk full", &[]));
    assert!(forces_sync("custom-sync-event", &["custom-sync-event"]));
    assert!(!forces_sync("info: frame ready", &[]));

    let active_path = r_old.run_path().to_path_buf();
    r_old.finish().expect("finish r_old");

    let listed = run_logs_newest_first(&dir, "oot").expect("list run logs");
    assert_eq!(listed.len(), 2);
    assert!(listed.contains(&active_path));
    assert_eq!(
        newest_run_log(&dir, "oot").expect("newest"),
        Some(listed[0].clone())
    );
    assert_eq!(
        previous_run_log(&dir, "oot").expect("previous"),
        Some(listed[1].clone())
    );
    assert_eq!(
        fs::read_to_string(dir.join(RUN_LOG)).expect("read alias"),
        "active line\n"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn run_logs_rotation_crash_classifier_panic_report_and_fps() {
    let dir = fresh_temp_dir("rotate");
    let with_ext = dir.join("player.log");
    assert_eq!(rotated_log_path(&with_ext, 1), dir.join("player.1.log"));
    let no_ext = dir.join("player");
    assert_eq!(rotated_log_path(&no_ext, 2), dir.join("player.2"));

    append_line_rotating(&with_ext, "aaaaaaaaaa", 20, 3).expect("write 1");
    append_line_rotating(&with_ext, "bbbbbbbbbb", 20, 3).expect("write 2 triggers rotate");
    append_line_rotating(&with_ext, "cccccccccc", 20, 3).expect("write 3 triggers rotate");
    assert_eq!(
        fs::read_to_string(&with_ext).expect("active"),
        "cccccccccc\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("player.1.log")).expect("rot 1"),
        "bbbbbbbbbb\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("player.2.log")).expect("rot 2"),
        "aaaaaaaaaa\n"
    );

    assert_eq!(crash_line("info: ok\ninfo: exit 0\n"), None);
    let cannot = format!("thread 'main' {CANNOT_UNWIND}");
    assert_eq!(crash_line(&cannot), Some(cannot));
    assert_eq!(
        crash_line("info: start\nPANIC: bad state\nFATAL: abort\n"),
        Some("PANIC: bad state".to_string())
    );
    assert_eq!(
        crash_line(&format!("info: start\n{NOT_RESPONDING}\n")),
        Some(NOT_RESPONDING.to_string())
    );

    fs::write(dir.join(RUN_LOG), "boot\nPANIC: saved crash\n").expect("write last_run");
    assert_eq!(last_crash(&dir), Some("PANIC: saved crash".to_string()));

    let long_bt = (0..(MAX_BACKTRACE_LINES + 5))
        .map(|i| format!("  {i}: frame_{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let report = panic_report(
        "boom",
        Some(("C:\\Users\\demo\\repo\\crates\\runtime\\src\\lib.rs", 12, 3)),
        Some("render"),
        Some(&long_bt),
    );
    assert!(report[0].starts_with(PANIC_PREFIX));
    assert!(!report[0].contains("Users"));
    assert!(report[0].contains("crates\\runtime\\src\\lib.rs:12:3"));
    assert_eq!(report.len(), 1 + MAX_BACKTRACE_LINES + 1);
    assert!(report.last().unwrap().contains("5 more lines truncated"));

    let perf =
        "fps: 60.0\nfps: 59.5\nfps: 30.0\nfps: 60.5\nfps: NaN\nHITCH: shader\nHITCH: pipeline\n";
    let samples = fps_samples(perf, "fps:");
    assert_eq!(samples.len(), 4);
    let summary = fps_summary(&samples, 55.0).expect("fps summary");
    assert_eq!(summary.count, 4);
    assert!(summary.p1 <= summary.p5 && summary.p5 <= summary.median);
    assert_eq!(summary.windows_under, 1);
    assert_eq!(fps_summary(&[], 60.0), None);
    assert_eq!(hitch_count(perf, "HITCH:"), 2);
    assert_eq!(hitch_count(perf, ""), 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn staged_backup_sorting_retention_and_scoped_restore() {
    assert_eq!(KEEP, 5);
    assert!(is_stamp("20261220-183000"));
    assert!(is_stamp("20261220T183000Z"));
    assert!(is_stamp("20261220-183000-2"));
    assert!(is_stamp("20261220T183000Z-pre"));
    assert!(!is_stamp("20261220-183000-"));
    assert!(!is_stamp("20261320-183000"));
    assert!(!is_stamp("20261220-250000"));
    assert!(!is_stamp("20261220.183000"));
    assert!(!is_stamp("../20261220-183000"));

    let root = fresh_temp_dir("backup");
    let saves = root.join("saves");
    let backups = root.join("backups");
    fs::create_dir_all(saves.join("slot1")).expect("create saves");
    fs::write(saves.join("slot1/save.dat"), b"v1-data").expect("write save");
    fs::write(saves.join("local.ini"), b"keep-local-config").expect("write local ini");

    // Stale staging dir should be removed by prune.
    let stale_staging = backups.join(".backup-staging-old");
    fs::create_dir_all(&stale_staging).expect("create stale staging");
    // Mix YYYYmmdd-HHMMSS and YYYYmmddTHHMMSSZ snapshots.
    let iso_snap = backups.join("20261220T000005Z");
    fs::create_dir_all(&iso_snap).expect("create iso snap");
    fs::write(
        iso_snap
            .join("slot1/save.dat")
            .parent()
            .unwrap()
            .join("dummy"),
        b"x",
    )
    .or_else(|_| {
        fs::create_dir_all(iso_snap.join("slot1"))?;
        fs::write(iso_snap.join("slot1/save.dat"), b"iso-data")
    })
    .expect("write iso snap file");

    let s1 = backup_saves(&saves, &backups, 1_797_724_801)
        .expect("backup s1")
        .expect("created");
    assert!(is_complete(&s1));
    assert!(
        same_contents(&saves.join("slot1/save.dat"), &s1.join("slot1/save.dat"))
            .expect("same_contents")
    );
    assert!(!stale_staging.exists());

    // Create additional snapshots to exceed KEEP = 5.
    for offset in [10u64, 20, 30, 40, 50] {
        fs::write(
            saves.join("slot1/save.dat"),
            format!("v-{offset}").as_bytes(),
        )
        .expect("update save");
        let _ =
            backup_saves_pruned(&saves, &backups, 1_797_724_800 + offset).expect("pruned backup");
    }
    let listed = list(&backups).expect("list backups");
    assert_eq!(listed.len(), KEEP);
    let names: Vec<String> = listed
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(names.last().unwrap(), &stamp(1_797_724_850));

    // Modify save and restore oldest kept snapshot while preserving non-synced local.ini.
    let target_stamp = names[0].clone();
    let expected_bytes =
        fs::read(backups.join(&target_stamp).join("slot1/save.dat")).expect("read target snapshot");
    fs::write(saves.join("slot1/save.dat"), b"pre-restore-live").expect("modify live");
    restore_with_keep(
        &backups,
        &target_stamp,
        &saves,
        1_797_724_900,
        KEEP,
        |rel| rel.extension() == Some(OsStr::new("dat")),
    )
    .expect("restore");
    assert_eq!(
        fs::read(saves.join("slot1/save.dat")).expect("restored save"),
        expected_bytes
    );
    assert_eq!(
        fs::read(saves.join("local.ini")).expect("local config preserved"),
        b"keep-local-config"
    );

    // Ensure M19 safety backup helper works and empty snapshot is rejected.
    let pre_replace = backup_before_replacing(&saves, &backups, 1_797_724_910)
        .expect("backup_before_replacing")
        .expect("created");
    assert!(is_complete(&pre_replace));
    let _ = prune(&backups, 2).expect("prune to 2");
    assert_eq!(list(&backups).expect("list").len(), 2);

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn buildtools_pins_manifest_discovery_and_windows_vs_parsing() {
    assert_eq!(executable("cmake", BuildToolOs::Windows), "cmake.exe");
    assert_eq!(executable("cmake.exe", BuildToolOs::Windows), "cmake.exe");
    assert_eq!(executable("cmake", BuildToolOs::Linux), "cmake");
    assert_eq!(curl_program(BuildToolOs::Windows), "curl.exe");
    assert_eq!(curl_program(BuildToolOs::Mac), "curl");

    let h1 = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let h2 = "fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
    let manifest = format!(
        "# comment line\n\n{h1}  https://example.test/cmake-linux-x86_64.tar.gz\n{h2}  https://example.test/ninja-macos-arm64.zip\n"
    );
    let pins = Pins::parse(&manifest).expect("parse valid manifest");
    assert_eq!(pins.len(), 2);
    assert!(!pins.is_empty());
    assert_eq!(
        pins.sha256("https://example.test/cmake-linux-x86_64.tar.gz"),
        Some(h1)
    );
    assert_eq!(
        build_tool_urls(&pins, BuildToolOs::Mac, "arm64"),
        vec!["https://example.test/ninja-macos-arm64.zip".to_string()]
    );
    assert!(Pins::parse(&format!("{h1} https://example.test/single-space")).is_err());
    assert!(Pins::parse(&format!(
        "{h1}  https://example.test/dup\n{h2}  https://example.test/dup\n"
    ))
    .is_err());

    let root = fresh_temp_dir("tools");
    let cmake_bin = root.join("CMake.app").join("Contents").join("bin");
    fs::create_dir_all(&cmake_bin).expect("create CMake.app bin");
    let cmake_exe = cmake_bin.join("cmake");
    fs::write(&cmake_exe, b"stub").expect("write stub cmake");
    assert_eq!(build_tool_dirs(&root, BuildToolOs::Mac).len(), 3);
    assert!(build_tools_present(&root, &["cmake"], BuildToolOs::Mac));
    assert!(!build_tools_present(&root, &["cmake"], BuildToolOs::Linux));
    assert_eq!(
        find_in(
            "cmake",
            &build_tool_dirs(&root, BuildToolOs::Mac),
            BuildToolOs::Mac
        ),
        Some(cmake_exe.clone())
    );
    assert_eq!(
        find_on_path("cmake", Some(cmake_bin.as_os_str()), BuildToolOs::Mac),
        Some(cmake_exe.clone())
    );

    let older = root.join("older.stamp");
    write_stamp(&older, "v1").expect("write older stamp");
    assert_eq!(read_stamp(&older).as_deref(), Some("v1"));
    assert!(stamp_matches(&older, "v1"));
    std::thread::sleep(Duration::from_millis(20));
    let newer = root.join("newer.stamp");
    write_stamp(&newer, "v2").expect("write newer stamp");
    assert!(mtime_newer(&newer, &older));
    assert!(!mtime_newer(&older, &newer));

    // Windows Visual Studio helpers and PLATFORM filtering.
    assert_eq!(
        vswhere_path(&program_files_x86(None)),
        PathBuf::from(r"C:\Program Files (x86)")
            .join("Microsoft Visual Studio")
            .join("Installer")
            .join("vswhere.exe")
    );
    assert_eq!(vc_tools_component("x86_64"), VC_TOOLS_X86_X64_COMPONENT);
    assert_eq!(vc_tools_component("arm64"), VC_TOOLS_ARM64_COMPONENT);
    assert!(vswhere_args("arm64")
        .iter()
        .any(|a| a == VC_TOOLS_ARM64_COMPONENT));
    assert_eq!(vcvars_script("x64"), "vcvars64.bat");
    assert_eq!(vcvars_script("aarch64"), "vcvarsarm64.bat");
    assert_eq!(vcvars_script("x86"), "vcvars32.bat");
    assert_eq!(
        vcvars_path(std::path::Path::new(r"C:\VS"), "x64"),
        PathBuf::from(r"C:\VS")
            .join("VC")
            .join("Auxiliary")
            .join("Build")
            .join("vcvars64.bat")
    );

    let set_out = "=C:=C:\\work\r\n=EMPTY=\r\nPlatform=x64\r\nplatform=Win32\r\nPath=C:\\bin;C:\\tools\r\nINCLUDE=C:\\inc\r\nLIB=C:\\lib\r\n";
    let parsed = parse_set_output(set_out);
    assert_eq!(parsed.path.as_deref(), Some(r"C:\bin;C:\tools"));
    assert_eq!(
        parsed.vars,
        vec![
            ("INCLUDE".to_string(), r"C:\inc".to_string()),
            ("LIB".to_string(), r"C:\lib".to_string()),
        ]
    );

    let _ = fs::remove_dir_all(&root);
}
