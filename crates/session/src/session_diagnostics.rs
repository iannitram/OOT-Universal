// SPDX-License-Identifier: GPL-3.0-only
//! Session run-log recording, `M10` redaction (host paths, usernames, and `@`-email
//! tokens), redacted panic hook helper, and bug-report ZIP export helpers backed by
//! `oot-platform-support::{run_logs, bug_report_zip}` (`Wave 28.2` / `#480`).
//!
//! All `oot_platform_support::*` usage is gated to the four active 1.0 platforms
//! (`linux`, `macos`, `android`, `windows`) with clean stubs elsewhere so Apple
//! cross-check targets compile cleanly.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::path::{Path, PathBuf};

/// Placeholder emitted in place of redacted email address tokens (`M10`).
pub const REDACTED_EMAIL_TOKEN: &str = "<redacted-email>";

/// Returns `true` when `c` can appear inside an unquoted email local/domain token.
fn is_email_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '%' | '@')
}

/// Scrubs any `local@domain` email token from `input` without regex dependencies.
pub fn redact_email_tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let chars: Vec<(usize, char)> = input.char_indices().collect();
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
            input.len()
        };
        let token = &input[start_byte..end_byte];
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
    out
}

/// Applies host-path, username, extra-token, and `@`-email redaction (`M10`).
pub fn redact_m10_diagnostics(
    text: &str,
    home_dir: Option<&str>,
    username: Option<&str>,
    extras: &[String],
) -> String {
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    let stage1 = {
        use oot_platform_support::bug_report_zip::{redact_report_text, RedactRules};
        let rules = RedactRules {
            home: home_dir.map(ToOwned::to_owned),
            username: username.map(ToOwned::to_owned),
            extras: extras.to_vec(),
        };
        redact_report_text(text, &rules)
    };
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    )))]
    let stage1 = {
        let mut s = text.to_owned();
        if let Some(h) = home_dir.filter(|v| !v.is_empty()) {
            s = s.replace(h, "~");
        }
        if let Some(u) = username.filter(|v| !v.is_empty()) {
            s = s.replace(u, "<user>");
        }
        for e in extras {
            if !e.is_empty() {
                s = s.replace(e, "<redacted>");
            }
        }
        s
    };

    redact_unix_and_windows_abs_paths(&redact_email_tokens(&stage1))
}

/// Scrubs remaining `/home/<user>/...`, `/Users/<user>/...`, and `<drive>:\Users\<user>\...`
/// or `<drive>:/Users/<user>/...` fragments when no explicit `home_dir` rule matched them.
fn redact_unix_and_windows_abs_paths(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let Some((idx, prefix_len, sep)) = find_next_user_home_prefix(rest) else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..idx]);
        let after_prefix = &rest[idx + prefix_len..];
        let user_end = after_prefix
            .find(|c: char| {
                c == sep
                    || c == '/'
                    || c == '\\'
                    || c.is_whitespace()
                    || matches!(c, '\'' | '"' | '`' | '(' | ')' | ',' | ';' | ':')
            })
            .unwrap_or(after_prefix.len());
        out.push('~');
        rest = &after_prefix[user_end..];
    }
    out
}

/// Finds the earliest `/home/`, `/Users/`, or `<drive>:\Users\` / `<drive>:/Users/` prefix.
fn find_next_user_home_prefix(text: &str) -> Option<(usize, usize, char)> {
    let mut best: Option<(usize, usize, char)> = None;
    for (prefix, sep) in [("/home/", '/'), ("/Users/", '/')] {
        if let Some(idx) = text.find(prefix) {
            if best.is_none_or(|(b, _, _)| idx < b) {
                best = Some((idx, prefix.len(), sep));
            }
        }
    }
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i + 9 <= bytes.len() {
        if bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
            && bytes[i + 3..i + 8].eq_ignore_ascii_case(b"users")
            && matches!(bytes[i + 8], b'\\' | b'/')
            && text.is_char_boundary(i)
        {
            let sep = bytes[i + 2] as char;
            if best.is_none_or(|(b, _, _)| i < b) {
                best = Some((i, 9, sep));
            }
            break;
        }
        i += 1;
    }
    best
}

/// Builds default [`RedactRules`] from the current host environment (`HOME`, `USERPROFILE`, `USER`, `USERNAME`).
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub fn default_redact_rules() -> oot_platform_support::bug_report_zip::RedactRules {
    let home = std::env::var("HOME")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var("USERPROFILE").ok().filter(|v| !v.is_empty()));
    let username = std::env::var("USER")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var("USERNAME").ok().filter(|v| !v.is_empty()));
    oot_platform_support::bug_report_zip::RedactRules {
        home,
        username,
        extras: Vec::new(),
    }
}

/// Redacts `text` using the host environment's home/user variables and email scrubbing.
pub fn redact_m10_host_text(text: &str) -> String {
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    {
        let rules = default_redact_rules();
        redact_m10_diagnostics(
            text,
            rules.home.as_deref(),
            rules.username.as_deref(),
            &rules.extras,
        )
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    )))]
    {
        redact_m10_diagnostics(text, None, None, &[])
    }
}

/// Inputs for [`SessionRunLogger::create_redacted_report_zip`].
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
#[derive(Debug, Clone)]
pub struct RedactedReportRequest<'a> {
    /// Destination directory for the output ZIP file.
    pub dest_dir: &'a Path,
    /// Short application name.
    pub app_name: &'a str,
    /// Build version string.
    pub version: &'a str,
    /// Target OS label.
    pub os_name: &'a str,
    /// Optional problem or crash summary.
    pub summary: Option<&'a str>,
    /// Run log files to include (tails up to `REPORT_LOG_BYTES`).
    pub log_paths: Vec<PathBuf>,
    /// Extra `(relative_name, text_content)` files to pack.
    pub extra_files: Vec<(String, String)>,
    /// UTC Unix timestamp recorded in ZIP headers.
    pub unix_time: u64,
}

/// Best-effort per-run session logger wrapping `oot_platform_support::run_logs::RunLog`.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub struct SessionRunLogger {
    inner: oot_platform_support::run_logs::RunLog,
}

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
impl SessionRunLogger {
    /// Default retention count for per-run logs (`5`).
    pub const MAX_KEPT: usize = oot_platform_support::run_logs::MAX_KEPT_RUN_LOGS;

    /// Canonical alias filename (`last_run.log`).
    pub const ALIAS_NAME: &'static str = oot_platform_support::run_logs::RUN_LOG;

    /// Opens a timestamped per-run log in `logs_dir` using the current clock and PID.
    pub fn open_now(logs_dir: &Path, stem: &str) -> Option<Self> {
        let inner = oot_platform_support::run_logs::RunLog::open_now(logs_dir, stem).ok()?;
        Some(Self { inner })
    }

    /// Returns the path to this session's timestamped run log file.
    pub fn run_path(&self) -> &Path {
        self.inner.run_path()
    }

    /// Returns the path to the `last_run.log` alias file.
    pub fn alias_path(&self) -> &Path {
        self.inner.alias_path()
    }

    /// Writes an `M10`-redacted informational line into the run log.
    pub fn log_line(&mut self, line: &str) {
        let safe = redact_m10_host_text(line);
        let _ = self.inner.write_line(&safe, &["Crash:", "PANIC:"]);
    }

    /// Writes an `M10`-redacted `"Crash: FATAL: <reason>"` marker so subsequent startup checks
    /// detect the failed session via both `last_crash` and `session_failed`.
    pub fn record_crash(&mut self, reason: &str) {
        let safe = redact_m10_host_text(reason);
        let _ = self.inner.write_line(
            &format!("Crash: FATAL: {safe}"),
            &["Crash:", "FATAL:", "PANIC:"],
        );
    }

    /// Flushes and closes the run log cleanly.
    pub fn finish(self) {
        let _ = self.inner.finish();
    }

    /// Returns the newest crash summary in `logs_dir` (redacted), if any.
    pub fn last_crash_redacted(logs_dir: &Path) -> Option<String> {
        oot_platform_support::run_logs::last_crash(logs_dir).map(|s| redact_m10_host_text(&s))
    }

    /// Returns the newest matching run log path in `logs_dir`.
    pub fn newest_log(logs_dir: &Path, stem: &str) -> Option<PathBuf> {
        oot_platform_support::run_logs::newest_run_log(logs_dir, stem)
            .ok()
            .flatten()
    }

    /// Returns the previous (second-newest) matching run log path in `logs_dir`.
    pub fn previous_log(logs_dir: &Path, stem: &str) -> Option<PathBuf> {
        oot_platform_support::run_logs::previous_run_log(logs_dir, stem)
            .ok()
            .flatten()
    }

    /// Returns `true` when `log_path` contains a crash marker (`"Crash:"`).
    pub fn session_failed(log_path: &Path) -> bool {
        oot_platform_support::bug_report_zip::session_failed(log_path)
    }

    /// Returns `true` when `previous_log` exists and indicates a crash.
    pub fn previous_session_failed(previous_log: Option<&Path>) -> bool {
        oot_platform_support::bug_report_zip::previous_session_failed(previous_log)
    }

    /// Summarizes FPS samples matching `prefix` in `log_text` (`(count, p1, p5, median, under)`).
    pub fn summarize_fps(
        log_text: &str,
        prefix: &str,
        under: f32,
    ) -> Option<(usize, f32, f32, f32, usize)> {
        let samples = oot_platform_support::run_logs::fps_samples(log_text, prefix);
        let summary = oot_platform_support::run_logs::fps_summary(&samples, under)?;
        Some((
            summary.count,
            summary.p1,
            summary.p5,
            summary.median,
            summary.windows_under,
        ))
    }

    /// Counts hitch marker occurrences in `log_text`.
    pub fn count_hitches(log_text: &str, marker: &str) -> usize {
        oot_platform_support::run_logs::hitch_count(log_text, marker)
    }

    /// Formats an `M10`-redacted panic report via `run_logs::panic_report`.
    pub fn format_panic_report(
        message: &str,
        location: Option<(&str, u32, u32)>,
        thread: Option<&str>,
        backtrace: Option<&str>,
    ) -> Vec<String> {
        oot_platform_support::run_logs::panic_report(message, location, thread, backtrace)
            .into_iter()
            .map(|line| redact_m10_host_text(&line))
            .collect()
    }

    /// Installs a global panic hook that prints `M10`-redacted panic lines to stderr
    /// and chains to the previous hook.
    pub fn install_redacted_panic_hook() {
        fn sink(line: &str) {
            eprintln!("{}", redact_m10_host_text(line));
        }
        oot_platform_support::run_logs::install_panic_hook(sink);
    }

    /// Creates an `M10`-redacted bug-report ZIP bundle containing `log_paths` and
    /// caller-provided metadata.
    pub fn create_redacted_report_zip(req: RedactedReportRequest<'_>) -> Result<PathBuf, String> {
        let rules = default_redact_rules();
        let redacted_summary = req.summary.map(|s| {
            redact_m10_diagnostics(
                s,
                rules.home.as_deref(),
                rules.username.as_deref(),
                &rules.extras,
            )
        });
        let redacted_extras = req
            .extra_files
            .into_iter()
            .map(|(k, v)| {
                let rv = redact_m10_diagnostics(
                    &v,
                    rules.home.as_deref(),
                    rules.username.as_deref(),
                    &rules.extras,
                );
                (k, rv)
            })
            .collect();
        let details = oot_platform_support::bug_report_zip::ReportDetails {
            app_name: req.app_name.to_owned(),
            version: req.version.to_owned(),
            os_name: req.os_name.to_owned(),
            summary: redacted_summary,
            system_lines: Vec::new(),
            extra_files: redacted_extras,
            log_paths: req.log_paths,
            redact: rules,
        };
        oot_platform_support::bug_report_zip::create_report_zip(
            req.dest_dir,
            &details,
            req.unix_time,
        )
        .map_err(|e| e.to_string())
    }
}

/// Non-1.0 stub for [`SessionRunLogger`] so Apple cross-check targets compile cleanly.
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
)))]
pub struct SessionRunLogger;

#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
)))]
impl SessionRunLogger {
    /// Returns `None` outside the four 1.0 runtime platforms.
    pub fn open_now(_logs_dir: &Path, _stem: &str) -> Option<Self> {
        None
    }

    /// No-op outside the four 1.0 runtime platforms.
    pub fn log_line(&mut self, _line: &str) {}

    /// No-op outside the four 1.0 runtime platforms.
    pub fn record_crash(&mut self, _reason: &str) {}

    /// No-op outside the four 1.0 runtime platforms.
    pub fn finish(self) {}

    /// Returns `None` outside the four 1.0 runtime platforms.
    pub fn last_crash_redacted(_logs_dir: &Path) -> Option<String> {
        None
    }

    /// Returns `false` outside the four 1.0 runtime platforms.
    pub fn previous_session_failed(_previous_log: Option<&Path>) -> bool {
        false
    }

    /// No-op outside the four 1.0 runtime platforms.
    pub fn install_redacted_panic_hook() {}
}
