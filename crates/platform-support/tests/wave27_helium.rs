// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Integration tests for Wave 27 Helium modules: `device_profile` and
//! `bug_report_zip`.

use oot_platform_support::bug_report_zip::{
    crc32, create_report_zip, dos_time, linux_desktop_candidates, macos_desktop_candidates,
    macos_system_lines, pack_report, previous_session_failed, redact_report_text,
    report_destination, report_requested, safe_zip_name, session_failed,
    windows_desktop_candidates, xdg_desktop_dir, zip_data, zip_list, zip_write, RedactRules,
    ReportDetails, DEFLATED,
};
use oot_platform_support::device_profile::{
    builtin, by_id, detect, detect_with_os_release, for_device, is_handheld_cpu, is_steamos, RATES,
};
use oot_platform_support::device_targets::{DeviceClass, Signals, TargetOs};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEST_SEQ: AtomicU64 = AtomicU64::new(1);

fn fresh_temp_dir(label: &str) -> PathBuf {
    let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let dir = std::env::temp_dir().join(format!(
        "oot-w27-helium-{label}-{}-{seq}-{nanos}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

#[test]
fn device_profiles_cover_all_eight_1_0_entries() {
    let profiles = builtin();
    assert_eq!(profiles.len(), 8);
    let ids: Vec<&str> = profiles.iter().map(|p| p.id).collect();
    assert_eq!(
        ids,
        vec![
            "amd-handheld",
            "strix-halo-tablet",
            "desktop",
            "mac",
            "android",
            "android-phone",
            "android-tablet",
            "android-foldable",
        ]
    );
    assert!(by_id("ios").is_none());
    assert!(by_id("iphone").is_none());
    assert!(by_id("ipad").is_none());

    let handheld = by_id("amd-handheld").expect("amd-handheld profile");
    assert_eq!(handheld.os, TargetOs::Linux);
    assert_eq!(handheld.class, DeviceClass::Computer);
    assert_eq!(handheld.default_frame_rate(), 60);
    assert_eq!(handheld.render_height, 720);
    assert_eq!(handheld.window_size, Some((1280, 800)));
    assert_eq!(handheld.frame_rates, RATES);
    assert_eq!(handheld.power, "20 W");
    assert_eq!(handheld.target().fps, 60);
    assert_eq!(handheld.target().render_height, 720);

    let tablet = by_id("android-tablet").expect("android-tablet profile");
    assert_eq!(tablet.default_frame_rate(), 60);
    let foldable = by_id("android-foldable").expect("android-foldable profile");
    assert_eq!(foldable.default_frame_rate(), 30);

    assert!(is_steamos("NAME=\"SteamOS\"\nID=steamos\n"));
    assert!(!is_steamos("ID=fedora\n"));
    assert!(is_handheld_cpu("AMD Custom APU 0405"));
    assert!(is_handheld_cpu("AMD Ryzen Z1 Extreme"));
    assert!(!is_handheld_cpu("Intel Core i9"));

    assert_eq!(detect(TargetOs::Windows, "x86").id, "desktop");
    assert_eq!(detect(TargetOs::Mac, "Apple M3").id, "mac");
    assert_eq!(
        detect_with_os_release(TargetOs::Linux, "AMD Custom APU 0405", "ID=steamos").id,
        "amd-handheld"
    );
    assert_eq!(
        detect_with_os_release(TargetOs::Linux, "AMD Ryzen AI Max+ 395", "").id,
        "strix-halo-tablet"
    );
    assert_eq!(
        for_device(
            TargetOs::Android,
            "",
            "",
            Signals::Android {
                smallest_dp: 800,
                hinge: false,
            },
        )
        .id,
        "android-tablet"
    );
    assert_eq!(
        for_device(
            TargetOs::Android,
            "",
            "",
            Signals::Android {
                smallest_dp: 800,
                hinge: true,
            },
        )
        .id,
        "android-foldable"
    );
    assert_eq!(
        for_device(
            TargetOs::Android,
            "",
            "",
            Signals::Android {
                smallest_dp: 412,
                hinge: false,
            },
        )
        .id,
        "android-phone"
    );
}

#[test]
fn bug_report_zip_crc_dos_time_deflate_and_python_zipfile_check() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);

    // Whole-timestamp clamping: 1970 -> 1980-01-01 00:00:00; 2200 -> 2107-12-31 23:59:58
    let (t_min, d_min) = dos_time(0);
    assert_eq!(t_min, 0);
    assert_eq!(d_min, (1 << 5) | 1);
    let (t_max, d_max) = dos_time(9_000_000_000);
    assert_eq!(t_max, (23 << 11) | (59 << 5) | 29);
    assert_eq!(d_max, (127 << 9) | (12 << 5) | 31);

    assert!(safe_zip_name("logs/last_run.log"));
    assert!(!safe_zip_name("/etc/passwd"));
    assert!(!safe_zip_name("../escape.txt"));
    assert!(!safe_zip_name("a\\b.txt"));
    assert!(!safe_zip_name(""));

    let dir = fresh_temp_dir("zip");
    let src = dir.join("report");
    fs::create_dir_all(src.join("logs")).expect("mkdir report");
    let repetitive = "INFO frame ready ok steady 60fps pipeline warm\n".repeat(400);
    fs::write(src.join("logs/run.log"), repetitive.as_bytes()).expect("write log");
    fs::write(src.join("small.txt"), b"hi").expect("write small");

    #[cfg(unix)]
    {
        let target = dir.join("outside.txt");
        fs::write(&target, b"must-not-pack").expect("write outside");
        let _ = std::os::unix::fs::symlink(&target, src.join("link.txt"));
    }

    let zip_path = dir.join("out.zip");
    let count = zip_write(&src, &zip_path, 1_797_724_800).expect("zip_write");
    assert_eq!(count, 2, "symlink must be skipped");

    let entries = zip_list(&zip_path).expect("zip_list");
    assert_eq!(entries.len(), 2);
    let log_entry = entries
        .iter()
        .find(|e| e.name == "logs/run.log")
        .expect("logs/run.log entry");
    assert_eq!(log_entry.method, DEFLATED);
    assert!(
        log_entry.compressed_size * 10 < log_entry.uncompressed_size,
        "expected >10x compression on repetitive log ({} vs {})",
        log_entry.compressed_size,
        log_entry.uncompressed_size
    );
    let roundtrip = zip_data(&zip_path, log_entry).expect("zip_data deflate roundtrip");
    assert_eq!(roundtrip, repetitive.as_bytes());

    let small_entry = entries
        .iter()
        .find(|e| e.name == "small.txt")
        .expect("small.txt entry");
    assert_eq!(
        zip_data(&zip_path, small_entry).expect("zip_data small"),
        b"hi"
    );

    #[cfg(unix)]
    {
        if let Ok(output) = std::process::Command::new("python3")
            .args(["-I", "-m", "zipfile", "-t"])
            .arg(&zip_path)
            .output()
        {
            assert!(
                output.status.success(),
                "python3 zipfile -t failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn bug_report_pack_preserves_folder_on_failure_and_redacts_reports() {
    let dir = fresh_temp_dir("pack");
    let missing = dir.join("does-not-exist");
    assert!(pack_report(&missing, 1_797_724_800).is_err());

    let sample_home = PathBuf::from("/sample-home/player")
        .to_string_lossy()
        .into_owned();
    let fake_email = concat!("user", "\x40", "example.test");
    let rules = RedactRules {
        home: Some(sample_home.clone()),
        username: Some("player".to_string()),
        extras: vec![fake_email.to_string()],
    };
    let raw = format!("path={sample_home}/saves user=player mail={fake_email}");
    let redacted = redact_report_text(&raw, &rules);
    assert!(!redacted.contains(&sample_home));
    assert!(!redacted.contains("player"));
    assert!(!redacted.contains(fake_email));

    // Windows home path redaction must match both backslash and forward-slash forms.
    let win_rules = RedactRules {
        home: Some("C:\\Users\\demo".to_string()),
        username: None,
        extras: Vec::new(),
    };
    let win_redacted =
        redact_report_text("a=C:\\Users\\demo\\logs b=C:/Users/demo/saves", &win_rules);
    assert!(!win_redacted.contains("demo"));
    assert_eq!(win_redacted, "a=~\\logs b=~/saves");

    // 0-byte and >64 KiB pseudo-random payloads round-trip cleanly via zip_write/zip_data.
    let edge_src = dir.join("edge");
    fs::create_dir_all(&edge_src).expect("mkdir edge");
    fs::write(edge_src.join("empty.txt"), []).expect("write empty");
    let mut state = 0x1234_5678_9ABC_DEF0u64;
    let mut big = Vec::with_capacity(70_000);
    for _ in 0..70_000 {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        big.push((state >> 56) as u8);
    }
    fs::write(edge_src.join("noise.bin"), &big).expect("write noise");
    let edge_zip = dir.join("edge.zip");
    assert_eq!(
        zip_write(&edge_src, &edge_zip, 1_797_724_800).expect("zip edge"),
        2
    );
    let edge_entries = zip_list(&edge_zip).expect("list edge");
    let empty_e = edge_entries
        .iter()
        .find(|e| e.name == "empty.txt")
        .expect("empty entry");
    assert_eq!(zip_data(&edge_zip, empty_e).expect("read empty"), b"");
    let noise_e = edge_entries
        .iter()
        .find(|e| e.name == "noise.bin")
        .expect("noise entry");
    assert_eq!(zip_data(&edge_zip, noise_e).expect("read noise"), big);

    let log_file = dir.join("last_run.log");
    fs::write(
        &log_file,
        format!("start\nCrash: segfault at {sample_home}\n"),
    )
    .expect("write log");
    assert!(session_failed(&log_file));
    assert!(previous_session_failed(Some(&log_file)));
    assert!(!previous_session_failed(None));
    assert!(report_requested(&["--bug-report".to_string()], None));
    assert!(report_requested(&[], Some("1")));
    assert!(!report_requested(&[], Some("0")));

    let dest = dir.join("dest");
    fs::create_dir_all(&dest).expect("mkdir dest");
    let details = ReportDetails {
        app_name: "oot-universal".to_string(),
        version: "0.1.0".to_string(),
        os_name: "linux".to_string(),
        summary: Some(format!("Crash in {sample_home}")),
        system_lines: vec!["hw.model: test".to_string()],
        extra_files: vec![("info.txt".to_string(), format!("owner={fake_email}"))],
        log_paths: vec![log_file],
        redact: rules,
    };
    let zip = create_report_zip(&dest, &details, 1_797_724_800).expect("create_report_zip");
    assert!(zip.exists());
    let listed = zip_list(&zip).expect("list report zip");
    assert!(listed.iter().any(|e| e.name == "summary.txt"));
    assert!(listed.iter().any(|e| e.name == "info.txt"));
    assert!(listed.iter().any(|e| e.name == "last_run.log"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn bug_report_destinations_and_macos_system_lines() {
    let home = PathBuf::from("synthetic-home");
    assert_eq!(
        xdg_desktop_dir("XDG_DESKTOP_DIR=\"$HOME/MyDesktop\"\n", &home),
        Some(home.join("MyDesktop"))
    );
    assert_eq!(
        linux_desktop_candidates(|k| if k == "HOME" {
            Some("synthetic-home".to_string())
        } else {
            None
        }),
        vec![home.join("Desktop")]
    );
    assert_eq!(
        windows_desktop_candidates(|k| if k == "USERPROFILE" {
            Some("synthetic-win".to_string())
        } else {
            None
        }),
        vec![
            PathBuf::from("synthetic-win")
                .join("OneDrive")
                .join("Desktop"),
            PathBuf::from("synthetic-win").join("Desktop"),
        ]
    );
    assert_eq!(
        macos_desktop_candidates(|k| if k == "HOME" {
            Some("synthetic-mac".to_string())
        } else {
            None
        }),
        vec![PathBuf::from("synthetic-mac").join("Desktop")]
    );

    let fallback = Path::new("fallback-dir");
    assert_eq!(
        report_destination(TargetOs::Android, fallback, |_| None),
        fallback
    );

    let mut sys = BTreeMap::new();
    sys.insert("hw.model".to_string(), "Mac15,3".to_string());
    sys.insert("kern.osproductversion".to_string(), "15.0".to_string());
    let lines = macos_system_lines(&sys);
    assert_eq!(
        lines,
        vec![
            "hw.model: Mac15,3".to_string(),
            "kern.osproductversion: 15.0".to_string(),
        ]
    );
}
