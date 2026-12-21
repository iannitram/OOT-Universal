// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Per-run player logs, size-rotated logs, FFI `cannot-unwind` crash classification,
//! panic hook formatting, and FPS/hitch summarization.
//!
//! Adapted from `iannitram/universal-libs` `v0.4.0` @
//! `b9766eba18fad132cf24f34225b66f62abd141dc`:
//! - `crates/universal-core/src/logs/run_log.rs`,
//!   `crates/universal-core/src/logs/rotating.rs`,
//!   `crates/universal-core/src/time.rs`
//!   (commit `2b18fc6c8d4924a57c61aa35b9f066bfb93675cf`)
//! - `crates/universal-core/src/logs.rs`
//!   (commits `67d1856a2fcc89562e0f04e8e62eddbf3eeab2cb` &
//!   `fa78d7f1a8d0e010ec269049244d3c7cdb`)
//!
//! Lineage: `iannitram/ACNH-Universal` @ `b7cc8f74405e32454a227ebd36d80239091b688a`
//! and `5d403cb8482ff1f558d18790abf856a815b4292d`, `iannitram/Uncharted-Universal` @
//! `52e8ea74fdbd`, `iannitram/totk-universal`, and Howard Hinnant's public-domain
//! proleptic Gregorian `civil_from_days`.
//!
//! Pure `std`, zero `unsafe`, and `M10`-redacted panic locations.

use std::backtrace::{Backtrace, BacktraceStatus};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Default number of per-run logs retained in the logs directory.
pub const MAX_KEPT_RUN_LOGS: usize = 5;

/// Fallback stem used when a raw log stem contains no safe ASCII characters.
pub const FALLBACK_STEM: &str = "run";

/// Stable alias filename pointing at or mirroring the most recent run log.
pub const RUN_LOG: &str = "last_run.log";

/// User-facing fallback crash summary when a process hangs or exits abruptly.
pub const NOT_RESPONDING: &str = "The game stopped responding.";

/// Rust runtime message emitted when a panic crosses a non-unwinding FFI boundary.
pub const CANNOT_UNWIND: &str = "panic in a function that cannot unwind";

/// Prefix for structured panic lines emitted by [`panic_report`].
pub const PANIC_PREFIX: &str = "PANIC:";

/// Maximum number of backtrace lines retained in a formatted panic report.
pub const MAX_BACKTRACE_LINES: usize = 60;

/// Seconds in a standard UTC day.
const SECS_PER_DAY: u64 = 86_400;

/// Convert a Unix timestamp in seconds to proleptic Gregorian UTC
/// `(year, month, day, hour, minute, second)`.
///
/// Uses Howard Hinnant's public-domain `civil_from_days` algorithm.
pub fn civil_utc(unix: u64) -> (i64, u32, u32, u32, u32, u32) {
    let days = (unix / SECS_PER_DAY) as i64;
    let secs_of_day = unix % SECS_PER_DAY;
    let hour = (secs_of_day / 3_600) as u32;
    let minute = ((secs_of_day % 3_600) / 60) as u32;
    let second = (secs_of_day % 60) as u32;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = y + i64::from(month <= 2);

    (year, month, day, hour, minute, second)
}

/// Format a signed Unix timestamp as `YYYYmmdd-HHMMSS` in UTC.
///
/// Negative timestamps clamp to `0` (`"19700101-000000"`).
pub fn utc_stamp(unix_secs: i64) -> String {
    let secs = if unix_secs < 0 { 0 } else { unix_secs as u64 };
    let (year, month, day, hour, minute, second) = civil_utc(secs);
    format!("{year:04}{month:02}{day:02}-{hour:02}{minute:02}{second:02}")
}

/// Normalize a raw log stem to safe ASCII identifier characters.
///
/// Retains ASCII alphanumerics, `'-'`, and `'_'`, trims leading/trailing
/// separators, and returns [`FALLBACK_STEM`] if nothing remains.
pub fn stem(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches(|c| c == '-' || c == '_');
    if trimmed.is_empty() {
        FALLBACK_STEM.to_string()
    } else {
        trimmed.to_string()
    }
}

/// Build a canonical per-run log filename `<stem>-<YYYYmmdd-HHMMSS>-<pid>.log`.
pub fn run_log_name(raw_stem: &str, unix_secs: i64, pid: u32) -> String {
    let s = stem(raw_stem);
    let stamp = utc_stamp(unix_secs);
    format!("{s}-{stamp}-{pid}.log")
}

/// Validate a `YYYYmmdd-HHMMSS` 15-character UTC stamp slice.
fn is_valid_run_stamp(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 15 || b[8] != b'-' {
        return false;
    }
    if !b[..8].iter().all(u8::is_ascii_digit) || !b[9..].iter().all(u8::is_ascii_digit) {
        return false;
    }
    let month: u32 = match s[4..6].parse() {
        Ok(v) => v,
        Err(_) => return false,
    };
    let day: u32 = match s[6..8].parse() {
        Ok(v) => v,
        Err(_) => return false,
    };
    let hour: u32 = match s[9..11].parse() {
        Ok(v) => v,
        Err(_) => return false,
    };
    let minute: u32 = match s[11..13].parse() {
        Ok(v) => v,
        Err(_) => return false,
    };
    let second: u32 = match s[13..15].parse() {
        Ok(v) => v,
        Err(_) => return false,
    };
    (1..=12).contains(&month)
        && (1..=31).contains(&day)
        && hour <= 23
        && minute <= 59
        && second <= 60
}

/// Parse a canonical per-run log filename into `(utc_stamp, pid)`.
///
/// Validates the normalized stem prefix, calendar bounds of the timestamp, and
/// canonical ASCII decimal PID digits (no leading zeros except `"0"`).
pub fn parse_run_log_name<'a>(file_name: &'a str, raw_stem: &str) -> Option<(&'a str, u64)> {
    let s = stem(raw_stem);
    let rest = file_name.strip_prefix(s.as_str())?.strip_prefix('-')?;
    let body = rest.strip_suffix(".log")?;
    if body.len() < 17 {
        return None;
    }
    let (stamp, after_stamp) = body.split_at(15);
    if !is_valid_run_stamp(stamp) {
        return None;
    }
    let pid_str = after_stamp.strip_prefix('-')?;
    if pid_str.is_empty() || !pid_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if pid_str.len() > 1 && pid_str.starts_with('0') {
        return None;
    }
    let pid = pid_str.parse::<u64>().ok()?;
    Some((stamp, pid))
}

/// List matching per-run log files in `logs_dir`, sorted newest-first.
///
/// Returns `Ok(Vec::new())` if `logs_dir` does not exist.
pub fn run_logs_newest_first(logs_dir: &Path, raw_stem: &str) -> io::Result<Vec<PathBuf>> {
    if !logs_dir.exists() {
        return Ok(Vec::new());
    }
    let mut entries: Vec<(String, u64, String, PathBuf)> = Vec::new();
    for entry in fs::read_dir(logs_dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if let Some((stamp, pid)) = parse_run_log_name(name_str, raw_stem) {
            entries.push((stamp.to_string(), pid, name_str.to_string(), entry.path()));
        }
    }
    entries
        .sort_by(|a, b| (b.0.as_str(), b.1, b.2.as_str()).cmp(&(a.0.as_str(), a.1, a.2.as_str())));
    Ok(entries.into_iter().map(|(_, _, _, path)| path).collect())
}

/// Return the newest matching per-run log file in `logs_dir`, if any.
pub fn newest_run_log(logs_dir: &Path, raw_stem: &str) -> io::Result<Option<PathBuf>> {
    Ok(run_logs_newest_first(logs_dir, raw_stem)?
        .into_iter()
        .next())
}

/// Return the second-newest matching per-run log file in `logs_dir`, if any.
pub fn previous_run_log(logs_dir: &Path, raw_stem: &str) -> io::Result<Option<PathBuf>> {
    Ok(run_logs_newest_first(logs_dir, raw_stem)?
        .into_iter()
        .nth(1))
}

/// Return `true` when `line` contains a high-severity marker that warrants an
/// immediate `sync_data()` flush.
pub fn forces_sync(line: &str, also: &[&str]) -> bool {
    let upper = line.to_ascii_uppercase();
    if upper.contains("PANIC")
        || upper.contains("FATAL")
        || upper.contains("ERROR")
        || line.contains(CANNOT_UNWIND)
        || line.contains(PANIC_PREFIX)
    {
        return true;
    }
    also.iter()
        .any(|marker| !marker.is_empty() && line.contains(marker))
}

/// Open a file for appending, enabling shared read/write/delete on Windows.
fn open_append_shared(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE
        opts.share_mode(0x01 | 0x02 | 0x04);
    }
    opts.open(path)
}

/// Refresh `alias_path` atomically using a temporary hard-link (preferred) or
/// copy+rename fallback so an already-open alias is never truncated.
fn refresh_alias(
    run_path: &Path,
    alias_path: &Path,
    logs_dir: &Path,
    pid: u32,
) -> io::Result<bool> {
    let tmp_alias = logs_dir.join(format!(".last_run.tmp-{pid}"));
    let _ = fs::remove_file(&tmp_alias);
    if fs::hard_link(run_path, &tmp_alias).is_ok() {
        if fs::rename(&tmp_alias, alias_path).is_ok() {
            return Ok(true);
        }
        let _ = fs::remove_file(&tmp_alias);
    }
    fs::copy(run_path, &tmp_alias)?;
    if let Err(err) = fs::rename(&tmp_alias, alias_path) {
        let _ = fs::remove_file(&tmp_alias);
        return Err(err);
    }
    Ok(false)
}

/// Per-run log file handle paired with the [`RUN_LOG`] alias path.
pub struct RunLog {
    file: File,
    run_path: PathBuf,
    alias_path: PathBuf,
    alias_linked: bool,
}

impl RunLog {
    /// Open a new per-run log in `logs_dir`, refresh the [`RUN_LOG`] alias, and
    /// prune older matching logs beyond `keep.max(1)`.
    ///
    /// Never prunes the newly opened `run_path`, even if the system clock jumped
    /// backward relative to existing log files.
    pub fn open(
        logs_dir: &Path,
        raw_stem: &str,
        unix_secs: i64,
        pid: u32,
        keep: usize,
    ) -> io::Result<Self> {
        fs::create_dir_all(logs_dir)?;
        let run_path = logs_dir.join(run_log_name(raw_stem, unix_secs, pid));
        let alias_path = logs_dir.join(RUN_LOG);
        let file = open_append_shared(&run_path)?;
        let alias_linked = refresh_alias(&run_path, &alias_path, logs_dir, pid)?;

        let keep = keep.max(1);
        let logs = run_logs_newest_first(logs_dir, raw_stem)?;
        let active_name = run_path.file_name();
        let mut kept = 0usize;
        let mut kept_active = false;
        for candidate in logs {
            let is_active = candidate.file_name() == active_name;
            if is_active {
                if !kept_active {
                    kept_active = true;
                    kept += 1;
                }
                continue;
            }
            if kept < keep {
                // Reserve one slot for the active log if we have not seen it yet.
                if !kept_active && kept + 1 >= keep {
                    let _ = fs::remove_file(&candidate);
                } else {
                    kept += 1;
                }
            } else {
                let _ = fs::remove_file(&candidate);
            }
        }

        Ok(Self {
            file,
            run_path,
            alias_path,
            alias_linked,
        })
    }

    /// Open a new per-run log using the current UTC time, process ID, and
    /// [`MAX_KEPT_RUN_LOGS`].
    pub fn open_now(logs_dir: &Path, raw_stem: &str) -> io::Result<Self> {
        let unix_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        Self::open(
            logs_dir,
            raw_stem,
            unix_secs,
            std::process::id(),
            MAX_KEPT_RUN_LOGS,
        )
    }

    /// Return the path to this run's timestamped log file.
    pub fn run_path(&self) -> &Path {
        &self.run_path
    }

    /// Return the path to the [`RUN_LOG`] alias file.
    pub fn alias_path(&self) -> &Path {
        &self.alias_path
    }

    /// Return `true` if [`RUN_LOG`] was hard-linked to [`Self::run_path`].
    pub fn alias_linked(&self) -> bool {
        self.alias_linked
    }

    /// Append a line (with trailing `\n`), flush, and call `sync_data()` when
    /// [`forces_sync`] matches.
    pub fn write_line(&mut self, line: &str, force_sync_markers: &[&str]) -> io::Result<()> {
        self.file.write_all(line.as_bytes())?;
        self.file.write_all(b"\n")?;
        self.file.flush()?;
        if forces_sync(line, force_sync_markers) {
            self.file.sync_data()?;
        }
        Ok(())
    }

    /// Flush, sync, close the run log, and refresh the [`RUN_LOG`] copy if it
    /// was not hard-linked.
    pub fn finish(mut self) -> io::Result<()> {
        self.file.flush()?;
        let _ = self.file.sync_data();
        drop(self.file);
        if !self.alias_linked {
            if let Some(parent) = self.alias_path.parent() {
                let tmp_alias = parent.join(format!(".last_run.tmp-{}", std::process::id()));
                let _ = fs::remove_file(&tmp_alias);
                fs::copy(&self.run_path, &tmp_alias)?;
                if let Err(err) = fs::rename(&tmp_alias, &self.alias_path) {
                    let _ = fs::remove_file(&tmp_alias);
                    return Err(err);
                }
            }
        }
        Ok(())
    }
}

/// Compute the rotated backup path for `path` at 1-based `index`.
///
/// `foo.log` with index `1` becomes `foo.1.log`; `foo` with index `1` becomes `foo.1`.
pub fn rotated_log_path(path: &Path, index: usize) -> PathBuf {
    let parent = path.parent().unwrap_or_else(|| Path::new(""));
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let name = match path.extension().and_then(|e| e.to_str()) {
        Some(ext) if !ext.is_empty() => format!("{stem}.{index}.{ext}"),
        _ => format!("{stem}.{index}"),
    };
    if parent.as_os_str().is_empty() {
        PathBuf::from(name)
    } else {
        parent.join(name)
    }
}

/// Append `line` (with a single trailing `\n`) to `path`, rotating older
/// generations when adding `line` would exceed `max_bytes`.
pub fn append_line_rotating(
    path: &Path,
    line: &str,
    max_bytes: u64,
    keep: usize,
) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let line_trimmed = line.strip_suffix('\n').unwrap_or(line);
    let added = line_trimmed.len() as u64 + 1;
    let existing = fs::metadata(path).map(|m| m.len()).unwrap_or(0);

    if max_bytes > 0 && existing > 0 && existing.saturating_add(added) > max_bytes {
        if keep <= 1 {
            let _ = fs::remove_file(path);
        } else {
            for i in (2..keep).rev() {
                let from = rotated_log_path(path, i - 1);
                let to = rotated_log_path(path, i);
                if from.exists() {
                    let _ = fs::rename(&from, &to);
                }
            }
            let first = rotated_log_path(path, 1);
            let _ = fs::rename(path, &first);
        }
    }

    let mut file = open_append_shared(path)?;
    file.write_all(line_trimmed.as_bytes())?;
    file.write_all(b"\n")?;
    file.flush()
}

/// Extract the highest-priority crash summary line from a run log.
///
/// Priority order: explicit [`PANIC_PREFIX`] line, `"panicked at"` line,
/// [`CANNOT_UNWIND`] line, then `"FATAL"` / `"Segmentation fault"` /
/// [`NOT_RESPONDING`]. Returns `None` for clean logs.
pub fn crash_line(run_log: &str) -> Option<String> {
    let mut panicked_at = None;
    let mut cannot_unwind = None;
    let mut fatal = None;

    for raw in run_log.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with(PANIC_PREFIX) {
            return Some(line.to_string());
        }
        if panicked_at.is_none() && line.contains("panicked at") {
            panicked_at = Some(line.to_string());
        }
        if cannot_unwind.is_none() && line.contains(CANNOT_UNWIND) {
            cannot_unwind = Some(line.to_string());
        }
        if fatal.is_none()
            && (line.contains("FATAL")
                || line.contains("Segmentation fault")
                || line.contains("SIGSEGV")
                || line.contains("STATUS_ACCESS_VIOLATION")
                || line.contains(NOT_RESPONDING))
        {
            fatal = Some(line.to_string());
        }
    }

    panicked_at.or(cannot_unwind).or(fatal)
}

/// Read the latest crash line from `logs_dir/last_run.log` (or the newest `.log`
/// file if [`RUN_LOG`] is absent).
pub fn last_crash(logs_dir: &Path) -> Option<String> {
    let alias = logs_dir.join(RUN_LOG);
    if let Ok(text) = fs::read_to_string(&alias) {
        return crash_line(&text);
    }
    let mut newest: Option<(std::time::SystemTime, PathBuf)> = None;
    let entries = fs::read_dir(logs_dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("log") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(UNIX_EPOCH);
        if newest.as_ref().is_none_or(|(t, _)| modified > *t) {
            newest = Some((modified, path));
        }
    }
    let (_, path) = newest?;
    let text = fs::read_to_string(path).ok()?;
    crash_line(&text)
}

/// Redact absolute host path prefixes from panic location filenames (`M10`).
fn redact_location_file(file: &str) -> &str {
    for marker in ["crates/", "crates\\", "src/", "src\\", "tests/", "tests\\"] {
        if let Some(idx) = file.find(marker) {
            return &file[idx..];
        }
    }
    if file.starts_with('/') || (file.len() >= 3 && file.as_bytes()[1] == b':') {
        file.rsplit(['/', '\\']).next().unwrap_or(file)
    } else {
        file
    }
}

/// Format a structured panic report with an `M10`-redacted location and a
/// backtrace capped at [`MAX_BACKTRACE_LINES`].
pub fn panic_report(
    message: &str,
    location: Option<(&str, u32, u32)>,
    thread: Option<&str>,
    backtrace: Option<&str>,
) -> Vec<String> {
    let mut header = String::from(PANIC_PREFIX);
    if let Some(name) = thread {
        if !name.is_empty() {
            header.push_str(" [thread ");
            header.push_str(name);
            header.push(']');
        }
    }
    header.push(' ');
    header.push_str(message.trim());
    if let Some((file, line, col)) = location {
        header.push_str(" (at ");
        header.push_str(redact_location_file(file));
        header.push(':');
        header.push_str(&line.to_string());
        header.push(':');
        header.push_str(&col.to_string());
        header.push(')');
    }

    let mut lines = vec![header];
    if let Some(bt) = backtrace {
        let trimmed = bt.trim();
        if !trimmed.is_empty() && trimmed != "disabled backtrace" {
            let bt_lines: Vec<&str> = trimmed.lines().collect();
            let shown = bt_lines.len().min(MAX_BACKTRACE_LINES);
            for line in &bt_lines[..shown] {
                lines.push((*line).to_string());
            }
            if bt_lines.len() > MAX_BACKTRACE_LINES {
                let omitted = bt_lines.len() - MAX_BACKTRACE_LINES;
                lines.push(format!("... ({omitted} more lines truncated)"));
            }
        }
    }
    lines
}

/// Install a panic hook that forwards formatted [`panic_report`] lines to
/// `sink` and then chains to the previously registered hook.
pub fn install_panic_hook(sink: fn(&str)) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("box<any>");
        let loc = info.location().map(|l| (l.file(), l.line(), l.column()));
        let thread = std::thread::current();
        let bt = Backtrace::capture();
        let bt_text = if bt.status() == BacktraceStatus::Captured {
            Some(bt.to_string())
        } else {
            None
        };
        for line in panic_report(payload, loc, thread.name(), bt_text.as_deref()) {
            sink(&line);
        }
        prev(info);
    }));
}

/// Summary percentiles for a set of FPS sample windows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FpsSummary {
    /// Total number of finite samples summarized.
    pub count: usize,
    /// 1st-percentile low FPS.
    pub p1: f32,
    /// 5th-percentile low FPS.
    pub p5: f32,
    /// Median (50th-percentile) FPS.
    pub median: f32,
    /// Number of samples strictly below the requested threshold.
    pub windows_under: usize,
}

/// Extract finite, non-negative FPS samples from lines containing `prefix`.
pub fn fps_samples(log: &str, prefix: &str) -> Vec<f32> {
    if prefix.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for line in log.lines() {
        let Some(pos) = line.find(prefix) else {
            continue;
        };
        let rest = line[pos + prefix.len()..].trim_start();
        let token = rest
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .next()
            .unwrap_or("");
        if let Ok(value) = token.parse::<f32>() {
            if value.is_finite() && value >= 0.0 {
                out.push(value);
            }
        }
    }
    out
}

/// Summarize finite FPS samples into `p1`, `p5`, `median`, and count strictly
/// below `under`. Returns `None` if no finite samples are present.
pub fn fps_summary(samples: &[f32], under: f32) -> Option<FpsSummary> {
    let mut sorted: Vec<f32> = samples.iter().copied().filter(|v| v.is_finite()).collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(f32::total_cmp);
    let n = sorted.len();
    let p1 = sorted[(n - 1) / 100];
    let p5 = sorted[((n - 1) * 5) / 100];
    let median = if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) * 0.5
    };
    let windows_under = sorted.iter().filter(|&&v| v < under).count();
    Some(FpsSummary {
        count: n,
        p1,
        p5,
        median,
        windows_under,
    })
}

/// Count lines in `log` containing `marker` (returns `0` if `marker` is empty).
pub fn hitch_count(log: &str, marker: &str) -> usize {
    if marker.is_empty() {
        return 0;
    }
    log.lines().filter(|line| line.contains(marker)).count()
}
