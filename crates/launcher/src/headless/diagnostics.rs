// SPDX-License-Identifier: GPL-3.0-only
//! Headless startup previous-crash detection, redacted panic hook installation,
//! and `--export-bug-report` CLI bundle export (`Wave 28.2` / `#480`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Placeholder emitted in place of redacted email address tokens (`M10`).
pub const REDACTED_EMAIL_TOKEN: &str = "<redacted-email>";

/// Detected crash summary from a previous session run log (`M10`-redacted).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviousCrashReport {
    /// Whether the previous run log triggered `previous_session_failed` / `session_failed`.
    pub failed: bool,
    /// Optional highest-priority redacted crash line from `run_logs::last_crash`.
    pub crash_line: Option<String>,
    /// Canonical run log filename (never a full host path, `M10`).
    pub log_filename: Option<String>,
}

/// Parsed `--export-bug-report` CLI request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BugReportCliRequest {
    /// Optional explicit destination directory for the generated ZIP archive.
    pub dest_dir: Option<PathBuf>,
}

/// Outcome of exporting a redacted bug-report ZIP archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BugReportExportOutcome {
    /// Created ZIP archive path (for programmatic callers; not printed raw to stdout).
    pub zip_path: PathBuf,
    /// Archive filename (safe for `M10` path-free stdout confirmation).
    pub archive_name: String,
    /// Number of log files inspected and passed to the report packer.
    pub log_count: usize,
    /// Whether a previous crash marker was detected and included in the report summary.
    pub crash_detected: bool,
}

/// Returns `true` when `c` can appear inside an unquoted email token.
fn is_email_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '%' | '@')
}

/// Redacts `local@domain` email tokens and delegates host-path scrubbing (`M10`).
pub fn redact_diagnostic_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let (start_byte, ch) = chars[i];
        if !is_email_token_char(ch) {
            out.push(ch);
            i += 1;
            continue;
        }
        let mut j = i;
        while j < chars.len() && is_email_token_char(chars[j].1) {
            j += 1;
        }
        let end_byte = if j < chars.len() {
            chars[j].0
        } else {
            text.len()
        };
        let token = &text[start_byte..end_byte];
        if let Some((local, domain)) = token.split_once('@') {
            if !local.is_empty()
                && !domain.is_empty()
                && !domain.contains('@')
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
            {
                out.push_str(REDACTED_EMAIL_TOKEN);
                i = j;
                continue;
            }
        }
        out.push_str(token);
        i = j;
    }
    super::redact_host_paths(&out)
}

/// Detects whether a previous session in `logs_dir` crashed, returning `M10`-redacted details.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub fn detect_startup_previous_crash(logs_dir: &Path, stem: &str) -> Option<PreviousCrashReport> {
    use oot_platform_support::bug_report_zip::{previous_session_failed, session_failed};
    use oot_platform_support::run_logs::{last_crash, newest_run_log, previous_run_log};

    let prev = previous_run_log(logs_dir, stem).ok().flatten();
    let newest = newest_run_log(logs_dir, stem).ok().flatten();
    let prev_failed = previous_session_failed(prev.as_deref());
    let newest_failed = newest.as_deref().is_some_and(session_failed);
    let crash_line = last_crash(logs_dir).map(|line| redact_diagnostic_text(&line));

    if !prev_failed && !newest_failed && crash_line.is_none() {
        return None;
    }
    let log_filename = prev
        .as_deref()
        .filter(|_| prev_failed)
        .or(newest.as_deref())
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(ToOwned::to_owned);
    Some(PreviousCrashReport {
        failed: prev_failed || newest_failed || crash_line.is_some(),
        crash_line,
        log_filename,
    })
}

/// Fallback stub outside the four 1.0 runtime platforms.
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
)))]
pub fn detect_startup_previous_crash(_logs_dir: &Path, _stem: &str) -> Option<PreviousCrashReport> {
    None
}

/// Installs the global `M10`-redacted panic hook backed by `oot_platform_support::run_logs`.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub fn install_launcher_panic_hook() {
    fn sink(line: &str) {
        eprintln!("{}", redact_diagnostic_text(line));
    }
    oot_platform_support::run_logs::install_panic_hook(sink);
}

/// Fallback no-op outside the four 1.0 runtime platforms.
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
)))]
pub fn install_launcher_panic_hook() {}

/// Parses `--export-bug-report` (or `--export-bug-report=<DIR>`), optional
/// `--bug-report-dest <DIR>`, and `bug_report_zip::report_requested` env flag.
pub fn parse_bug_report_cli(
    raw_args: &[OsString],
    env_flag: Option<&str>,
) -> Result<Option<BugReportCliRequest>, super::HeadlessError> {
    let args: Vec<String> = raw_args
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let mut requested = false;
    let mut dest_dir: Option<PathBuf> = None;
    let mut i = 0usize;
    while i < args.len() {
        let arg = &args[i];
        if arg == "--export-bug-report" {
            requested = true;
        } else if let Some(val) = arg.strip_prefix("--export-bug-report=") {
            requested = true;
            if val.trim().is_empty() {
                return Err(super::HeadlessError::Usage(
                    "--export-bug-report requires a non-empty destination directory".to_owned(),
                ));
            }
            dest_dir = Some(PathBuf::from(val));
        } else if arg == "--bug-report-dest" {
            let Some(next) = args.get(i + 1) else {
                return Err(super::HeadlessError::Usage(
                    "--bug-report-dest requires a directory argument".to_owned(),
                ));
            };
            if next.trim().is_empty() {
                return Err(super::HeadlessError::Usage(
                    "--bug-report-dest requires a non-empty directory argument".to_owned(),
                ));
            }
            dest_dir = Some(PathBuf::from(next));
            i += 1;
        } else if let Some(val) = arg.strip_prefix("--bug-report-dest=") {
            if val.trim().is_empty() {
                return Err(super::HeadlessError::Usage(
                    "--bug-report-dest requires a non-empty directory argument".to_owned(),
                ));
            }
            dest_dir = Some(PathBuf::from(val));
        }
        i += 1;
    }

    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    if !requested && oot_platform_support::bug_report_zip::report_requested(&args, env_flag) {
        requested = true;
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    )))]
    let _ = env_flag;

    Ok(requested.then_some(BugReportCliRequest { dest_dir }))
}

/// Exports an `M10`-redacted bug-report ZIP bundle from `logs_dir` into `dest_dir`.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub fn export_bug_report_zip(
    logs_dir: &Path,
    dest_dir: &Path,
    stem: &str,
    summary_override: Option<&str>,
) -> Result<BugReportExportOutcome, super::HeadlessError> {
    use oot_platform_support::bug_report_zip::{create_report_zip, RedactRules, ReportDetails};
    use oot_platform_support::run_logs::{newest_run_log, previous_run_log};

    let crash = detect_startup_previous_crash(logs_dir, stem);
    let mut log_paths = Vec::new();
    if let Some(p) = newest_run_log(logs_dir, stem).ok().flatten() {
        log_paths.push(p);
    }
    if let Some(p) = previous_run_log(logs_dir, stem).ok().flatten() {
        if !log_paths.contains(&p) {
            log_paths.push(p);
        }
    }
    let alias = logs_dir.join(oot_platform_support::run_logs::RUN_LOG);
    if alias.is_file() && !log_paths.contains(&alias) {
        log_paths.push(alias);
    }

    let home = std::env::var("HOME")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var("USERPROFILE").ok().filter(|v| !v.is_empty()));
    let username = std::env::var("USER")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var("USERNAME").ok().filter(|v| !v.is_empty()));

    let summary_text = summary_override
        .map(redact_diagnostic_text)
        .or_else(|| crash.as_ref().and_then(|c| c.crash_line.clone()));

    let mut email_extras = Vec::new();
    for log_path in &log_paths {
        if let Ok(text) = std::fs::read_to_string(log_path) {
            for word in text.split(|c: char| !is_email_token_char(c)) {
                if let Some((local, domain)) = word.split_once('@') {
                    if !local.is_empty()
                        && !domain.is_empty()
                        && !domain.contains('@')
                        && domain.contains('.')
                        && !domain.starts_with('.')
                        && !domain.ends_with('.')
                        && !email_extras
                            .iter()
                            .any(|existing: &String| existing == word)
                    {
                        email_extras.push(word.to_owned());
                    }
                }
            }
        }
    }

    let details = ReportDetails {
        app_name: "oot-universal".to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        os_name: std::env::consts::OS.to_owned(),
        summary: summary_text,
        system_lines: Vec::new(),
        extra_files: Vec::new(),
        log_paths: log_paths.clone(),
        redact: RedactRules {
            home,
            username,
            extras: email_extras,
        },
    };

    let unix_time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let zip_path = create_report_zip(dest_dir, &details, unix_time)
        .map_err(|e| super::HeadlessError::Layout(format!("bug report export failed: {e}")))?;
    let archive_name = zip_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("bug-report.zip")
        .to_owned();

    Ok(BugReportExportOutcome {
        zip_path,
        archive_name,
        log_count: log_paths.len(),
        crash_detected: crash.is_some_and(|c| c.failed || c.crash_line.is_some()),
    })
}

/// Fallback stub outside the four 1.0 runtime platforms.
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
)))]
pub fn export_bug_report_zip(
    _logs_dir: &Path,
    _dest_dir: &Path,
    _stem: &str,
    _summary_override: Option<&str>,
) -> Result<BugReportExportOutcome, super::HeadlessError> {
    Err(super::HeadlessError::Layout(
        "bug report export is only enabled on Linux, macOS, Android, and Windows".to_owned(),
    ))
}

/// Formats a path-free confirmation line for `--export-bug-report` (`M10`).
pub fn render_bug_report_summary(outcome: &BugReportExportOutcome) -> String {
    format!(
        "bug_report_archive={} logs={} crash_detected={}",
        outcome.archive_name, outcome.log_count, outcome.crash_detected
    )
}
