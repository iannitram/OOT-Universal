// SPDX-License-Identifier: GPL-3.0-only
//! Wave 28.2 (`#480`) integration tests for `SessionRunLogger`, `M10` redaction
//! (paths, usernames, `@`-email tokens), panic report formatting, FPS/hitch
//! summaries, and bug-report ZIP export.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use oot_platform_support::bug_report_zip::{zip_data, zip_list};
use oot_session::session_diagnostics::{
    redact_email_tokens, redact_m10_diagnostics, RedactedReportRequest, SessionRunLogger,
    REDACTED_EMAIL_TOKEN,
};

static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII temporary directory under `std::env::temp_dir()` removed on drop.
struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let seq = SCRATCH_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("oot-w28-sess-{label}-{}-{seq}", std::process::id()));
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
fn redact_m10_scrubs_unix_windows_paths_username_and_emails() {
    let synthetic_email = concat!("player", "\x40", "example.com");
    let raw = format!(
        "opened /home/alice/saves/slot1.sav and C:\\Users\\alice\\AppData\\Local\\oot and D:\\Users\\bob\\cfg and C:/Users/carol/logs for {synthetic_email}"
    );
    let cleaned = redact_m10_diagnostics(&raw, Some("/home/alice"), Some("alice"), &[]);
    assert!(!cleaned.contains("alice"));
    assert!(!cleaned.contains("bob"));
    assert!(!cleaned.contains("carol"));
    assert!(!cleaned.contains(synthetic_email));
    assert!(cleaned.contains(REDACTED_EMAIL_TOKEN));
    assert!(cleaned.contains("~/saves/slot1.sav"));

    let email_only = redact_email_tokens(&format!("contact {synthetic_email} now"));
    assert_eq!(email_only, format!("contact {REDACTED_EMAIL_TOKEN} now"));
}

#[test]
fn session_run_logger_records_crash_and_exports_redacted_zip() {
    let tmp = TempDirGuard::new("zip");
    let logs = tmp.path().join("logs");
    let out = tmp.path().join("out");
    fs::create_dir_all(&out).expect("mkdir out");

    let synthetic_email = concat!("user", "\x40", "domain.test");
    let mut logger = SessionRunLogger::open_now(&logs, "oot-session").expect("open logger");
    logger.log_line(&format!("FPS: 59.5 email={synthetic_email}"));
    logger.log_line("FPS: 30.0");
    logger.log_line("HITCH frame drop");
    logger.record_crash(&format!(
        "segfault near /home/alice/game for {synthetic_email}"
    ));
    let run_path = logger.run_path().to_path_buf();
    logger.finish();

    assert!(SessionRunLogger::session_failed(&run_path));
    let crash = SessionRunLogger::last_crash_redacted(&logs).expect("crash line");
    assert!(!crash.contains("alice"));
    assert!(!crash.contains(synthetic_email));

    let log_text = fs::read_to_string(&run_path).expect("read log");
    let (count, _p1, _p5, _med, under) =
        SessionRunLogger::summarize_fps(&log_text, "FPS:", 45.0).expect("fps summary");
    assert_eq!(count, 2);
    assert_eq!(under, 1);
    assert_eq!(SessionRunLogger::count_hitches(&log_text, "HITCH"), 1);

    let summary_text = format!("crash for {synthetic_email}");
    let zip_path = SessionRunLogger::create_redacted_report_zip(RedactedReportRequest {
        dest_dir: &out,
        app_name: "oot-universal",
        version: "0.1.0",
        os_name: "linux",
        summary: Some(&summary_text),
        log_paths: vec![run_path],
        extra_files: vec![(
            "notes.txt".to_owned(),
            format!("home=/home/alice {synthetic_email}"),
        )],
        unix_time: 1_700_004_000,
    })
    .expect("create zip");
    assert!(zip_path.is_file());

    let entries = zip_list(&zip_path).expect("list zip");
    assert!(!entries.is_empty());
    for entry in &entries {
        let data = zip_data(&zip_path, entry).expect("read zip entry");
        let text = String::from_utf8_lossy(&data);
        assert!(!text.contains(synthetic_email));
        assert!(!text.contains("/home/alice"));
    }
}

#[test]
fn panic_report_redacts_host_path_and_email() {
    let synthetic_email = concat!("dev", "\x40", "example.org");
    let lines = SessionRunLogger::format_panic_report(
        &format!("bad state for {synthetic_email}"),
        Some(("/home/alice/repo/crates/session/src/lib.rs", 42, 7)),
        Some("main"),
        None,
    );
    assert!(!lines.is_empty());
    let joined = lines.join("\n");
    assert!(!joined.contains("/home/alice"));
    assert!(!joined.contains(synthetic_email));
    assert!(joined.contains("crates/session/src/lib.rs:42:7"));
    assert!(joined.contains(REDACTED_EMAIL_TOKEN));
}

#[test]
fn panic_report_redacts_mixed_separator_windows_home_paths() {
    for sample in [
        r"C:\Users/alice\repo\crates\session\src\lib.rs",
        r"C:/Users\bob\repo\crates\session\src\lib.rs",
    ] {
        let lines = SessionRunLogger::format_panic_report(
            &format!("path={sample}"),
            None,
            Some("main"),
            None,
        );
        let joined = lines.join("\n");
        assert!(!joined.contains("alice"), "leaked alice in {joined}");
        assert!(!joined.contains("bob"), "leaked bob in {joined}");
    }
}
