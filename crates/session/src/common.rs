// SPDX-License-Identifier: GPL-3.0-only
//! Shared cross-OS session helpers consolidated across the Linux, macOS, Android, and Windows
//! lifecycle runners.

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
use oot_saves::{prune_backups, BackupLimits, PersistedSaveRelaySession, RetentionPolicy};
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
use std::path::{Path, PathBuf};
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
use std::time::SystemTime;

/// Environment variable always forced to `"1"` on runtime launch (`R11`).
pub const ENV_RELINK_NO_UPDATE_CHECK: &str = "RELINK_NO_UPDATE_CHECK";

/// Returns `true` for dynamic-linker / loader environment variables scrubbed before launch.
#[allow(dead_code)]
pub(crate) fn is_scrubbed_loader_var(key: &str) -> bool {
    key.starts_with("LD_") || key.starts_with("DYLD_")
}

/// Removes all `LD_*` and `DYLD_*` loader variables and forces `RELINK_NO_UPDATE_CHECK=1` (`R11`).
#[allow(dead_code)]
pub(crate) fn scrub_loader_env(env_pairs: &mut Vec<(String, String)>) {
    env_pairs.retain(|(key, _)| !is_scrubbed_loader_var(key));
    enforce_no_update_check(env_pairs, false);
}

/// Ensures exactly one `RELINK_NO_UPDATE_CHECK=1` binding is present in `env_pairs` (`R11`).
#[allow(dead_code)]
pub(crate) fn enforce_no_update_check(
    env_pairs: &mut Vec<(String, String)>,
    case_insensitive: bool,
) {
    env_pairs.retain(|(key, _)| {
        if case_insensitive {
            !key.eq_ignore_ascii_case(ENV_RELINK_NO_UPDATE_CHECK)
        } else {
            key != ENV_RELINK_NO_UPDATE_CHECK
        }
    });
    env_pairs.push((ENV_RELINK_NO_UPDATE_CHECK.to_owned(), "1".to_owned()));
}

/// Returns `true` when `text` contains path separators, `~`, control bytes, or drive prefixes.
#[allow(dead_code)]
pub(crate) fn contains_host_path_syntax(text: &str) -> bool {
    if text
        .chars()
        .any(|c| matches!(c, '/' | '\\' | '~' | '\0' | '\r' | '\n'))
    {
        return true;
    }
    text.split_whitespace().any(|word| {
        let trimmed = word.trim_matches(|c: char| matches!(c, '\'' | '"' | '`' | '(' | ')'));
        let b = trimmed.as_bytes();
        b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
    })
}

/// Redacts any host filesystem paths from `raw` while preserving path-free diagnostic prefixes (`M10`).
#[allow(dead_code)]
pub fn redact_host_paths(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if !contains_host_path_syntax(trimmed) {
        return trimmed.to_owned();
    }
    let mut safe_prefixes = Vec::new();
    for segment in trimmed.split(": ") {
        if contains_host_path_syntax(segment) || segment.len() > 96 {
            break;
        }
        safe_prefixes.push(segment);
    }
    if safe_prefixes.is_empty() {
        "<redacted path>".to_owned()
    } else {
        format!("{}: <redacted path>", safe_prefixes.join(": "))
    }
}

/// Returns `true` when `meta` is a real directory (not a symlink or Windows reparse point).
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn is_real_non_symlink_dir(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use oot_platform_support::windows_paths::has_win32_reparse_attribute;
        use std::os::windows::fs::MetadataExt;
        !has_win32_reparse_attribute(meta.file_attributes())
            && !meta.file_type().is_symlink()
            && meta.is_dir()
    }
    #[cfg(not(windows))]
    {
        !meta.file_type().is_symlink() && meta.is_dir()
    }
}

/// Runs best-effort `R14` retention (keep 5 newest verified backups) under the held
/// [`oot_saves::SaveRootLock`]; never follows symlinks/reparse points or hides save errors.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub(crate) fn best_effort_prune_backups(
    saves: &PersistedSaveRelaySession,
    backups_root: &Path,
    just_created: Option<&Path>,
    protected: &[PathBuf],
    limits: &BackupLimits,
) {
    let Some(lock) = saves.lock() else {
        return;
    };
    let is_real_dir =
        std::fs::symlink_metadata(backups_root).is_ok_and(|meta| is_real_non_symlink_dir(&meta));
    if !is_real_dir {
        return;
    }
    let policy = RetentionPolicy::default();
    let now = SystemTime::now();
    for _ in 0..8 {
        match prune_backups(
            lock,
            backups_root,
            just_created,
            protected,
            &policy,
            limits,
            now,
        ) {
            Ok(report) if report.truncated => continue,
            _ => break,
        }
    }
}
