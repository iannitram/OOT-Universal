// SPDX-License-Identifier: GPL-3.0-only
//! Wave 28.2 (`#480`) integration tests for launcher startup previous-crash
//! detection, `--export-bug-report` CLI parsing, and redacted ZIP export.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use oot_launcher::headless::{
    detect_startup_previous_crash, export_bug_report_zip, parse_bug_report_cli,
    redact_diagnostic_text, render_bug_report_summary, REDACTED_EMAIL_TOKEN,
};
use oot_platform_support::bug_report_zip::{zip_data, zip_list};
use oot_platform_support::run_logs::RunLog;

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII temporary directory under `std::env::temp_dir()` removed on drop.
struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("oot-w28-cli-{label}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn parse_bug_report_cli_supports_flags_and_env() {
    let none = parse_bug_report_cli(&[], None).expect("parse empty");
    assert!(none.is_none());

    let args = vec![
        OsString::from("--export-bug-report"),
        OsString::from("--bug-report-dest"),
        OsString::from("out-dir"),
    ];
    let parsed = parse_bug_report_cli(&args, None)
        .expect("parse flags")
        .expect("some request");
    assert_eq!(parsed.dest_dir, Some(PathBuf::from("out-dir")));

    let eq_args = vec![OsString::from("--export-bug-report=bundle-out")];
    let eq_parsed = parse_bug_report_cli(&eq_args, None)
        .expect("parse eq flag")
        .expect("some request");
    assert_eq!(eq_parsed.dest_dir, Some(PathBuf::from("bundle-out")));

    let env_parsed = parse_bug_report_cli(&[], Some("1"))
        .expect("parse env")
        .expect("some request");
    assert!(env_parsed.dest_dir.is_none());

    assert!(parse_bug_report_cli(&[OsString::from("--export-bug-report=")], None).is_err());
}

#[test]
fn startup_crash_detection_and_export_redact_emails_and_paths() {
    let tmp = TempDirGuard::new("export");
    let logs = tmp.path().join("logs");
    let dest = tmp.path().join("dest");
    fs::create_dir_all(&dest).expect("mkdir dest");

    let synthetic_email = concat!("tester", "\x40", "example.net");
    let mut run = RunLog::open(&logs, "oot-session", 1_700_005_000, 4242, 5).expect("open run");
    run.write_line(
        &format!("FATAL: runtime fault for {synthetic_email}: /home/bob/save"),
        &["FATAL:"],
    )
    .expect("write crash");
    run.finish().expect("finish run");

    let crash = detect_startup_previous_crash(&logs, "oot-session").expect("crash detected");
    assert!(crash.failed);
    let line = crash.crash_line.expect("crash line");
    assert!(!line.contains(synthetic_email));
    assert!(line.contains(REDACTED_EMAIL_TOKEN));

    let outcome = export_bug_report_zip(&logs, &dest, "oot-session", None).expect("export zip");
    assert!(outcome.zip_path.is_file());
    assert!(outcome.crash_detected);
    assert!(outcome.log_count >= 1);

    let summary_line = render_bug_report_summary(&outcome);
    assert!(summary_line.contains("crash_detected=true"));
    assert!(!summary_line.contains(&dest.to_string_lossy().to_string()));

    let entries = zip_list(&outcome.zip_path).expect("zip list");
    assert!(!entries.is_empty());
    for entry in &entries {
        let data = zip_data(&outcome.zip_path, entry).expect("zip data");
        let text = String::from_utf8_lossy(&data);
        assert!(!text.contains(synthetic_email));
    }

    let cleaned = redact_diagnostic_text(&format!("mail {synthetic_email}"));
    assert_eq!(cleaned, format!("mail {REDACTED_EMAIL_TOKEN}"));
}
