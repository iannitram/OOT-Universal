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

pub use oot_contracts::{
    ENV_SBS_VIDEO_SWAP, ENV_STEREO_MODE, ENV_XREAL_DETECTED, MANAGED_STEREO_ENV_KEYS,
    VALID_STEREO_MODE_TOKENS,
};

/// Returns `true` when `key` matches any managed stereoscopic 3D SBS / XREAL environment key.
pub fn is_managed_stereo_env_key(key: &str, case_insensitive: bool) -> bool {
    MANAGED_STEREO_ENV_KEYS.iter().any(|managed| {
        if case_insensitive {
            managed.eq_ignore_ascii_case(key)
        } else {
            *managed == key
        }
    })
}

/// Returns `true` when `(key, value)` is a validated stereo SBS / XREAL environment binding,
/// or when `key` is not one of [`MANAGED_STEREO_ENV_KEYS`].
pub fn is_valid_stereo_env_binding(key: &str, value: &str, case_insensitive: bool) -> bool {
    let matches_key = |expected: &str| {
        if case_insensitive {
            key.eq_ignore_ascii_case(expected)
        } else {
            key == expected
        }
    };
    if matches_key(ENV_STEREO_MODE) {
        VALID_STEREO_MODE_TOKENS.contains(&value)
    } else if matches_key(ENV_SBS_VIDEO_SWAP) || matches_key(ENV_XREAL_DETECTED) {
        matches!(value, "0" | "1")
    } else {
        true
    }
}

/// Strips all caller-supplied [`MANAGED_STEREO_ENV_KEYS`] from `env_pairs`.
pub fn scrub_stereo_env(env_pairs: &mut Vec<(String, String)>, case_insensitive: bool) {
    env_pairs.retain(|(key, _)| !is_managed_stereo_env_key(key, case_insensitive));
}

/// Extracts a cross-key-validated set of canonical [`MANAGED_STEREO_ENV_KEYS`] bindings from
/// `invocation`.
///
/// Enforces that `OOT_XREAL_DETECTED` and `OOT_SBS_VIDEO_SWAP` can **only** be emitted when
/// `OOT_STEREO_MODE` is actively enabled (`"auto"`, `"full_sbs"`, or `"half_sbs"`) and not listed
/// in `invocation.env_remove`. When `OOT_STEREO_MODE` is absent, `"off"`, removed, or malformed,
/// returns an empty vector so all stereo/XREAL variables remain completely scrubbed.
pub fn validated_stereo_env_from_invocation(
    invocation: &oot_contracts::relink_invocation::RuntimeInvocation,
    case_insensitive: bool,
) -> Vec<(&'static str, String)> {
    let key_eq = |a: &str, b: &str| {
        if case_insensitive {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };
    let is_removed = |target: &str| invocation.env_remove.iter().any(|rem| key_eq(rem, target));

    if is_removed(ENV_STEREO_MODE) {
        return Vec::new();
    }

    let mut raw_mode: Option<&str> = None;
    let mut raw_swap: Option<&str> = None;
    let mut raw_xreal: Option<&str> = None;
    for (k, v) in &invocation.env {
        if key_eq(k, ENV_STEREO_MODE) {
            raw_mode = Some(v.as_str());
        } else if key_eq(k, ENV_SBS_VIDEO_SWAP) {
            raw_swap = Some(v.as_str());
        } else if key_eq(k, ENV_XREAL_DETECTED) {
            raw_xreal = Some(v.as_str());
        }
    }

    let Some(mode) = raw_mode.filter(|m| matches!(*m, "auto" | "full_sbs" | "half_sbs")) else {
        return Vec::new();
    };

    let mut out = vec![(ENV_STEREO_MODE, mode.to_owned())];
    if !is_removed(ENV_SBS_VIDEO_SWAP) {
        if let Some(swap) = raw_swap.filter(|v| matches!(*v, "0" | "1")) {
            out.push((ENV_SBS_VIDEO_SWAP, swap.to_owned()));
        }
    }
    if !is_removed(ENV_XREAL_DETECTED) {
        if let Some(det) = raw_xreal.filter(|v| matches!(*v, "0" | "1")) {
            out.push((ENV_XREAL_DETECTED, det.to_owned()));
        }
    }
    out
}

/// Builds a scrubbed cross-OS child environment by stripping dynamic-linker variables
/// (`LD_*` / `DYLD_*`), untrusted caller [`MANAGED_STEREO_ENV_KEYS`], and
/// `invocation.env_remove`, then applying validated `invocation.env` bindings and forcing
/// `RELINK_NO_UPDATE_CHECK=1` (`R11`) last.
pub fn build_scrubbed_child_env<K, V>(
    inherited_env: &[(K, V)],
    invocation: &oot_contracts::relink_invocation::RuntimeInvocation,
    case_insensitive: bool,
) -> Vec<(String, String)>
where
    K: AsRef<str>,
    V: AsRef<str>,
{
    let key_eq = |a: &str, b: &str| {
        if case_insensitive {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    };

    let mut env_pairs: Vec<(String, String)> =
        Vec::with_capacity(inherited_env.len() + invocation.env.len() + 1);

    for (k, v) in inherited_env {
        let key = k.as_ref();
        if is_scrubbed_loader_var(key)
            || is_managed_stereo_env_key(key, case_insensitive)
            || key_eq(key, ENV_RELINK_NO_UPDATE_CHECK)
            || invocation.env_remove.iter().any(|rem| key_eq(rem, key))
            || invocation.env.iter().any(|(ov_k, _)| key_eq(ov_k, key))
        {
            continue;
        }
        if let Some(existing) = env_pairs.iter_mut().find(|(ek, _)| key_eq(ek, key)) {
            *existing = (key.to_owned(), v.as_ref().to_owned());
        } else {
            env_pairs.push((key.to_owned(), v.as_ref().to_owned()));
        }
    }

    for (key, value) in &invocation.env {
        if key_eq(key, ENV_RELINK_NO_UPDATE_CHECK)
            || is_managed_stereo_env_key(key, case_insensitive)
        {
            continue;
        }
        if let Some(existing) = env_pairs.iter_mut().find(|(ek, _)| key_eq(ek, key)) {
            *existing = (key.clone(), value.clone());
        } else {
            env_pairs.push((key.clone(), value.clone()));
        }
    }

    for (stereo_key, stereo_val) in
        validated_stereo_env_from_invocation(invocation, case_insensitive)
    {
        env_pairs.push((stereo_key.to_owned(), stereo_val));
    }

    enforce_no_update_check(&mut env_pairs, case_insensitive);
    env_pairs
}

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

#[cfg(test)]
mod stereo_env_tests {
    use super::*;
    use oot_contracts::relink_invocation::{RuntimeInvocation, StereoInvocationConfig};
    use oot_contracts::{RuntimeLaunchConfig, Settings, StereoMode};
    use std::path::PathBuf;

    fn test_paths() -> (PathBuf, PathBuf) {
        #[cfg(windows)]
        {
            (
                PathBuf::from(r"C:\oot-test\relink-game.exe"),
                PathBuf::from(r"C:\oot-test\saves"),
            )
        }
        #[cfg(not(windows))]
        {
            (
                PathBuf::from("/oot-test/relink-game"),
                PathBuf::from("/oot-test/saves"),
            )
        }
    }

    #[test]
    fn build_scrubbed_child_env_strips_untrusted_stereo_keys_and_sets_validated_values() {
        let (exe, saves) = test_paths();
        let settings = Settings::default()
            .with_stereo_mode(StereoMode::FullSbs)
            .with_sbs_video_swap(true);
        let cfg = RuntimeLaunchConfig::from_settings(&settings).unwrap();
        let inv = RuntimeInvocation::new(&cfg, &exe, &saves)
            .unwrap()
            .with_stereo_env(&StereoInvocationConfig {
                stereo_mode: StereoMode::FullSbs,
                sbs_video_swap: true,
                xreal_detected: Some(true),
            });

        let inherited = [
            ("LD_PRELOAD", "/tmp/evil.so"),
            ("OOT_STEREO_MODE", "spoofed_mode"),
            ("oot_sbs_video_swap", "0"),
            ("OOT_XREAL_DETECTED", "0"),
            ("RELINK_NO_UPDATE_CHECK", "0"),
            ("SAFE_VAR", "keep"),
        ];

        let child = build_scrubbed_child_env(&inherited, &inv, true);
        assert!(child.iter().any(|(k, v)| k == "SAFE_VAR" && v == "keep"));
        assert!(!child.iter().any(|(k, _)| k == "LD_PRELOAD"));
        assert!(child
            .iter()
            .any(|(k, v)| k == ENV_STEREO_MODE && v == "full_sbs"));
        assert!(child
            .iter()
            .any(|(k, v)| k == ENV_SBS_VIDEO_SWAP && v == "1"));
        assert!(child
            .iter()
            .any(|(k, v)| k == ENV_XREAL_DETECTED && v == "1"));
        assert!(child
            .iter()
            .any(|(k, v)| k == ENV_RELINK_NO_UPDATE_CHECK && v == "1"));
        assert_eq!(
            child
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case(ENV_SBS_VIDEO_SWAP))
                .count(),
            1
        );
    }

    #[test]
    fn build_scrubbed_child_env_rejects_malformed_stereo_values_and_scrubs_when_off() {
        let (exe, saves) = test_paths();
        let mut inv =
            RuntimeInvocation::new(&RuntimeLaunchConfig::default(), &exe, &saves).unwrap();
        // Inject spoofed malformed stereo bindings directly into invocation.env.
        inv.env
            .push((ENV_STEREO_MODE.to_owned(), "invalid_token".to_owned()));
        inv.env
            .push((ENV_SBS_VIDEO_SWAP.to_owned(), "yes".to_owned()));
        inv.env
            .push((ENV_XREAL_DETECTED.to_owned(), "2".to_owned()));

        let inherited = [
            (ENV_STEREO_MODE, "full_sbs"),
            (ENV_SBS_VIDEO_SWAP, "1"),
            (ENV_XREAL_DETECTED, "1"),
        ];

        let child = build_scrubbed_child_env(&inherited, &inv, false);
        for key in MANAGED_STEREO_ENV_KEYS {
            assert!(
                !child.iter().any(|(k, _)| k == key),
                "untrusted/malformed stereo key {key} leaked into child env"
            );
        }
        assert!(child
            .iter()
            .any(|(k, v)| k == ENV_RELINK_NO_UPDATE_CHECK && v == "1"));
        assert_eq!(
            child.last(),
            Some(&(ENV_RELINK_NO_UPDATE_CHECK.to_owned(), "1".to_owned()))
        );

        // Attempt to spoof OOT_XREAL_DETECTED=1 and OOT_SBS_VIDEO_SWAP=1 while stereo is Off / invalid.
        let mut spoof_inv =
            RuntimeInvocation::new(&RuntimeLaunchConfig::default(), &exe, &saves).unwrap();
        spoof_inv
            .env_remove
            .retain(|k| !MANAGED_STEREO_ENV_KEYS.contains(&k.as_str()));
        spoof_inv
            .env
            .push((ENV_STEREO_MODE.to_owned(), "off".to_owned()));
        spoof_inv
            .env
            .push((ENV_XREAL_DETECTED.to_owned(), "1".to_owned()));
        spoof_inv
            .env
            .push((ENV_SBS_VIDEO_SWAP.to_owned(), "1".to_owned()));
        let spoof_child = build_scrubbed_child_env(&inherited, &spoof_inv, true);
        for key in MANAGED_STEREO_ENV_KEYS {
            assert!(
                !spoof_child.iter().any(|(k, _)| k.eq_ignore_ascii_case(key)),
                "spoofed stereo key {key} leaked when stereo_mode is off"
            );
        }
        assert_eq!(
            spoof_child.last(),
            Some(&(ENV_RELINK_NO_UPDATE_CHECK.to_owned(), "1".to_owned()))
        );
    }
}
