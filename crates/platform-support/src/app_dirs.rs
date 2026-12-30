// SPDX-License-Identifier: MIT
//! Cross-platform application directory resolution for OOT-Universal's four
//! 1.0 operating systems (`Linux`, `Windows`, `Macos`, `Android`).
//!
//! Adapted from `iannitram/universal-libs` `v0.4.0`
//! (`b9766eba18fad132cf24f34225b66f62abd141dc`, MIT), commits
//! `58d6295c645ed35c263ff12659e37634fe58eccb`,
//! `c3d3763ba060b4d6d61c2c48bd0133d5218490c3`, and
//! `6667a5b64fefb5b578577559e9590c0a019f0042`
//! (`crates/universal-core/src/{app,platform}.rs`,
//! `crates/{linux,windows,macos,android}/src/lib.rs`,
//! `crates/universal-core/tests/mac_folder.rs`).
//! Lineage: `iannitram/ACNH-Universal` `crates/core/src/platform.rs`
//! (commit `b7cc8f74405e32454a227ebd36d80239091b688a`),
//! `iannitram/Uncharted-Universal` `crates/core/src/platform.rs`
//! (commit `52e8ea74fdbd`), and `iannitram/totk-native` (MIT).
//! Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
//! Copyright (c) 2026 ACNHRecomp contributors
//! Copyright (c) 2026 iannitram and universal-libs contributors

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fmt;
use std::path::{Path, PathBuf};

/// Error message returned when requesting environment-derived folders on Android.
pub const FOLDERS_FROM_APP_ANDROID: &str = "the app supplies its folders on android";

/// Active 1.0 operating system families for app directory layout (`M17`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AppOs {
    /// Linux desktop and SteamOS.
    Linux,
    /// Windows desktop and handhelds.
    Windows,
    /// macOS (Apple silicon).
    Macos,
    /// Android handhelds and foldables.
    Android,
}

impl AppOs {
    /// All four active 1.0 operating systems.
    pub const ALL: [AppOs; 4] = [AppOs::Linux, AppOs::Windows, AppOs::Macos, AppOs::Android];

    /// Returns the active [`AppOs`] for the compiled target, or `None` outside
    /// the 4-platform 1.0 scope.
    pub fn current() -> Option<AppOs> {
        if cfg!(target_os = "android") {
            Some(AppOs::Android)
        } else if cfg!(target_os = "linux") {
            Some(AppOs::Linux)
        } else if cfg!(target_os = "windows") {
            Some(AppOs::Windows)
        } else if cfg!(target_os = "macos") {
            Some(AppOs::Macos)
        } else {
            None
        }
    }

    /// Returns the canonical lowercase key for this platform.
    pub const fn key(self) -> &'static str {
        match self {
            AppOs::Linux => "linux",
            AppOs::Windows => "windows",
            AppOs::Macos => "mac",
            AppOs::Android => "android",
        }
    }

    /// Returns `true` for desktop/handheld computer platforms (`Linux`, `Windows`, `Macos`).
    pub const fn is_computer(self) -> bool {
        matches!(self, AppOs::Linux | AppOs::Windows | AppOs::Macos)
    }
}

/// Validates a lowercase ASCII hyphenated application slug.
///
/// Must be non-empty, must not start with `'-'`, and must contain only
/// lowercase ASCII letters, ASCII digits, or `'-'`.
pub fn is_valid_slug(slug: &str) -> bool {
    !slug.is_empty()
        && !slug.starts_with('-')
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Validates a single plain macOS folder name.
///
/// Rejects empty strings, `"."`, `".."`, path/volume separators, NULs, CR/LF,
/// and trailing dots or spaces.
pub fn is_plain_folder_name(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\', ':', '\0', '\r', '\n'])
        && !name.ends_with(['.', ' '])
}

/// Path-neutral error returned by app directory helpers (`M10`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppDirsError {
    /// Application slug failed [`is_valid_slug`].
    InvalidSlug,
    /// macOS folder override failed [`is_plain_folder_name`].
    InvalidMacFolder,
    /// Required environment variable is missing or empty.
    MissingEnv(&'static str),
    /// Android folders are supplied directly by the host app.
    FoldersFromApp,
}

impl fmt::Display for AppDirsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AppDirsError::InvalidSlug => write!(f, "invalid application slug"),
            AppDirsError::InvalidMacFolder => write!(f, "invalid macOS folder name"),
            AppDirsError::MissingEnv(name) => write!(f, "{name} is not set"),
            AppDirsError::FoldersFromApp => write!(f, "{FOLDERS_FROM_APP_ANDROID}"),
        }
    }
}

impl std::error::Error for AppDirsError {}

/// Application directory identifiers derived from a validated slug.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppIds {
    slug: String,
    dir: String,
    mac_folder: Option<String>,
    data_dir_var: Option<String>,
}

impl AppIds {
    /// Creates [`AppIds`] for `slug`, deriving `dir` as `"{slug}-universal"`.
    pub fn new(slug: &str) -> Result<Self, AppDirsError> {
        if !is_valid_slug(slug) {
            return Err(AppDirsError::InvalidSlug);
        }
        Ok(Self {
            slug: slug.to_owned(),
            dir: format!("{slug}-universal"),
            mac_folder: None,
            data_dir_var: None,
        })
    }

    /// Sets a custom plain folder name used on [`AppOs::Macos`].
    pub fn with_mac_folder(mut self, name: &str) -> Result<Self, AppDirsError> {
        if !is_plain_folder_name(name) {
            return Err(AppDirsError::InvalidMacFolder);
        }
        self.mac_folder = Some(name.to_owned());
        Ok(self)
    }

    /// Sets an optional environment variable name that overrides the data directory.
    pub fn with_data_dir_var(mut self, var_name: &str) -> Self {
        let trimmed = var_name.trim();
        self.data_dir_var = (!trimmed.is_empty()).then(|| trimmed.to_owned());
        self
    }

    /// Returns the validated application slug.
    pub fn slug(&self) -> &str {
        &self.slug
    }

    /// Returns the default directory name (`"{slug}-universal"`).
    pub fn dir(&self) -> &str {
        &self.dir
    }

    /// Returns the custom macOS folder name when configured, else [`AppIds::dir`].
    pub fn mac_folder(&self) -> &str {
        self.mac_folder.as_deref().unwrap_or(&self.dir)
    }

    /// Returns the optional data-directory override environment variable name.
    pub fn data_dir_var(&self) -> Option<&str> {
        self.data_dir_var.as_deref()
    }
}

/// Joins `<home>/Library/Application Support/<name>` cleanly on all platforms.
pub fn mac_contained_folder(home: &Path, name: &str) -> PathBuf {
    home.join("Library").join("Application Support").join(name)
}

/// Environment-derived base directories for an operating system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vars {
    /// User home directory.
    pub home: PathBuf,
    /// Base data directory.
    pub data: PathBuf,
    /// Base configuration directory.
    pub config: PathBuf,
}

fn non_empty_var<F: Fn(&str) -> Option<String>>(lookup: &F, name: &str) -> Option<PathBuf> {
    lookup(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

impl Vars {
    /// Resolves base directories using `lookup` without mutating process env.
    ///
    /// Empty string values (`""`) are treated as unset. On Windows, when
    /// `data_dir_var` yields a non-empty override, `LOCALAPPDATA` is not required.
    pub fn from_lookup<F: Fn(&str) -> Option<String>>(
        os: AppOs,
        data_dir_var: Option<&str>,
        lookup: F,
    ) -> Result<Vars, AppDirsError> {
        let data_override = data_dir_var.and_then(|name| non_empty_var(&lookup, name));
        match os {
            AppOs::Linux => {
                let home =
                    non_empty_var(&lookup, "HOME").ok_or(AppDirsError::MissingEnv("HOME"))?;
                let data = data_override
                    .or_else(|| non_empty_var(&lookup, "XDG_DATA_HOME"))
                    .unwrap_or_else(|| home.join(".local").join("share"));
                let config = non_empty_var(&lookup, "XDG_CONFIG_HOME")
                    .unwrap_or_else(|| home.join(".config"));
                Ok(Vars { home, data, config })
            }
            AppOs::Windows => {
                let home = non_empty_var(&lookup, "USERPROFILE")
                    .ok_or(AppDirsError::MissingEnv("USERPROFILE"))?;
                let data = match data_override {
                    Some(path) => path,
                    None => non_empty_var(&lookup, "LOCALAPPDATA")
                        .ok_or(AppDirsError::MissingEnv("LOCALAPPDATA"))?,
                };
                let config =
                    non_empty_var(&lookup, "APPDATA").ok_or(AppDirsError::MissingEnv("APPDATA"))?;
                Ok(Vars { home, data, config })
            }
            AppOs::Macos => {
                let home =
                    non_empty_var(&lookup, "HOME").ok_or(AppDirsError::MissingEnv("HOME"))?;
                let support = home.join("Library").join("Application Support");
                let data = data_override.unwrap_or_else(|| support.clone());
                let config = support;
                Ok(Vars { home, data, config })
            }
            AppOs::Android => Err(AppDirsError::FoldersFromApp),
        }
    }
}

/// Resolved per-application configuration and data directories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppDirs {
    /// Application configuration directory.
    pub config: PathBuf,
    /// Application data directory.
    pub data: PathBuf,
}

impl AppDirs {
    /// Joins the application folder name onto `vars.config` and `vars.data`.
    ///
    /// Uses [`AppIds::mac_folder`] on [`AppOs::Macos`] and [`AppIds::dir`] otherwise.
    pub fn for_os(os: AppOs, ids: &AppIds, vars: &Vars) -> Self {
        let folder = if os == AppOs::Macos {
            ids.mac_folder()
        } else {
            ids.dir()
        };
        Self {
            config: vars.config.join(folder),
            data: vars.data.join(folder),
        }
    }

    /// Returns `config/settings.json`.
    pub fn settings(&self) -> PathBuf {
        self.config.join("settings.json")
    }

    /// Returns `config/settings.ini`.
    pub fn settings_ini(&self) -> PathBuf {
        self.config.join("settings.ini")
    }

    /// Returns `data/logs`.
    pub fn logs(&self) -> PathBuf {
        self.data.join("logs")
    }

    /// Returns `data/backups`.
    pub fn backups(&self) -> PathBuf {
        self.data.join("backups")
    }
}

/// Canonical placeholder used by [`redact_host_paths`] for redacted home roots.
const REDACTED_HOME_PLACEHOLDER: &str = "~";

/// Returns `true` when `prefix` begins with an ASCII Windows drive-letter root (`X:\` or `X:/`).
fn is_windows_drive_prefix(prefix: &str) -> bool {
    let bytes = prefix.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/')
}

/// Replaces all occurrences of `needle` in `haystack` with `replacement`.
/// When `case_insensitive` is `true`, matches ASCII bytes case-insensitively while
/// preserving UTF-8 character boundaries.
fn replace_prefix_occurrences(
    haystack: &str,
    needle: &str,
    replacement: &str,
    case_insensitive: bool,
) -> String {
    if needle.is_empty() {
        return haystack.to_owned();
    }
    if !case_insensitive {
        return haystack.replace(needle, replacement);
    }
    let hay_bytes = haystack.as_bytes();
    let needle_bytes = needle.as_bytes();
    if needle_bytes.len() > hay_bytes.len() {
        return haystack.to_owned();
    }
    let mut out = String::with_capacity(haystack.len());
    let mut i = 0usize;
    let mut copy_from = 0usize;
    while i + needle_bytes.len() <= hay_bytes.len() {
        if haystack.is_char_boundary(i)
            && haystack.is_char_boundary(i + needle_bytes.len())
            && hay_bytes[i..i + needle_bytes.len()].eq_ignore_ascii_case(needle_bytes)
        {
            out.push_str(&haystack[copy_from..i]);
            out.push_str(replacement);
            i += needle_bytes.len();
            copy_from = i;
        } else {
            let ch_len = haystack[i..].chars().next().map_or(1, char::len_utf8);
            i += ch_len;
        }
    }
    out.push_str(&haystack[copy_from..]);
    out
}

/// Replaces `home` (and its `/` or `\` separator alternate) with `~`.
/// Windows drive-letter prefixes (`<Drive>:\...` / `<Drive>:/...`) match ASCII
/// case-insensitively.
pub(crate) fn redact_home_prefix(text: &str, home: &str) -> String {
    let trimmed = home.trim_end_matches(['/', '\\']);
    if trimmed.is_empty()
        || trimmed == "/"
        || (trimmed.len() == 2
            && trimmed.as_bytes()[0].is_ascii_alphabetic()
            && trimmed.as_bytes()[1] == b':')
    {
        return text.to_owned();
    }
    let mut variants = vec![trimmed.to_owned()];
    if trimmed.contains('\\') {
        variants.push(trimmed.replace('\\', "/"));
        variants.push(trimmed.replace('\\', "\\\\"));
    } else if trimmed.contains('/') {
        variants.push(trimmed.replace('/', "\\"));
        if is_windows_drive_prefix(trimmed) {
            variants.push(trimmed.replace('/', "\\\\"));
        }
    }
    variants.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    variants.dedup();
    let mut out = text.to_owned();
    for v in &variants {
        let ci = is_windows_drive_prefix(v);
        out = replace_prefix_occurrences(&out, v, REDACTED_HOME_PLACEHOLDER, ci);
    }
    out
}

/// Returns `true` when `b` terminates a `<user>` segment inside a host home path.
fn is_home_user_delimiter(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b'/' | b'\\'
                | b':'
                | b';'
                | b','
                | b')'
                | b']'
                | b'}'
                | b'"'
                | b'\''
                | b'>'
                | b'<'
                | b'|'
        )
}

/// Returns `true` when a Unix `/home/<user>`, `/var/home/<user>`, or `/Users/<user>` prefix can begin after `prev`.
fn valid_unix_home_boundary(prev: Option<u8>) -> bool {
    !prev.is_some_and(|b| {
        b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b'\\')
    })
}

/// Returns `true` when a Windows `<Drive>:\Users\<user>` prefix can begin after `prev`.
fn valid_windows_home_boundary(prev: Option<u8>) -> bool {
    !prev.is_some_and(|b| b.is_ascii_alphanumeric())
}

/// Matches a Unix `/home/<user>`, `/var/home/<user>`, or `/Users/<user>` prefix at byte offset
/// `at`, returning the byte offset right after `<user>` (before any trailing separator/delimiter).
fn match_unix_home_at(bytes: &[u8], at: usize) -> Option<usize> {
    let rest = &bytes[at..];
    let after_root = if rest.starts_with(b"/var/home/") {
        at + 10
    } else if rest.starts_with(b"/home/") {
        at + 6
    } else if rest.starts_with(b"/Users/") {
        at + 7
    } else {
        return None;
    };
    let prev = at.checked_sub(1).map(|p| bytes[p]);
    if !valid_unix_home_boundary(prev) {
        return None;
    }
    let mut end = after_root;
    while end < bytes.len() && !is_home_user_delimiter(bytes[end]) {
        end += 1;
    }
    (end > after_root).then_some(end)
}

/// Matches a Windows `<Drive>:\Users\<user>`, `<Drive>:/Users/<user>`, or `Debug`-escaped
/// `<Drive>:\\Users\\<user>` prefix at byte offset `at` (case-insensitive `Users` segment and
/// ASCII drive letter), returning the byte offset right after `<user>`.
fn match_windows_home_at(bytes: &[u8], at: usize) -> Option<usize> {
    let rest = &bytes[at..];
    if rest.len() < 10 || !rest[0].is_ascii_alphabetic() || rest[1] != b':' {
        return None;
    }
    let prev = at.checked_sub(1).map(|p| bytes[p]);
    if !valid_windows_home_boundary(prev) {
        return None;
    }
    let sep1_len = if rest.get(2) == Some(&b'\\') && rest.get(3) == Some(&b'\\') {
        2
    } else if matches!(rest.get(2), Some(b'\\' | b'/')) {
        1
    } else {
        return None;
    };
    let users_start = 2 + sep1_len;
    let users_end = users_start + 5;
    if rest.len() <= users_end || !rest[users_start..users_end].eq_ignore_ascii_case(b"users") {
        return None;
    }
    let sep2_len = if rest.get(users_end) == Some(&b'\\') && rest.get(users_end + 1) == Some(&b'\\')
    {
        2
    } else if matches!(rest.get(users_end), Some(b'\\' | b'/')) {
        1
    } else {
        return None;
    };
    let after_root = at + users_end + sep2_len;
    let mut end = after_root;
    while end < bytes.len() && !is_home_user_delimiter(bytes[end]) {
        end += 1;
    }
    (end > after_root).then_some(end)
}

/// Redacts host home-directory prefixes in `raw` using the canonical `~` placeholder (`M10`).
///
/// Handles:
/// - Current `HOME` and `USERPROFILE` environment variable prefixes (both `/` and `\` forms,
///   plus `Debug`-escaped `\\`, longest-prefix-first, ASCII case-insensitive for Windows
///   drive-letter prefixes);
/// - Unix `/home/<user>`, `/var/home/<user>`, and `/Users/<user>` prefixes;
/// - Windows `<Drive>:\Users\<user>`, `<Drive>:/Users/<user>`, and `<Drive>:\\Users\\<user>`
///   prefixes (case-insensitive `Users` segment and ASCII drive letter `A-Z`/`a-z`).
pub fn redact_host_paths(raw: &str) -> String {
    let mut env_prefixes = Vec::new();
    for key in ["HOME", "USERPROFILE"] {
        if let Some(val) = std::env::var(key).ok().filter(|v| !v.is_empty()) {
            let trimmed = val.trim_end_matches(['/', '\\']);
            if trimmed.is_empty()
                || trimmed == "/"
                || (trimmed.len() == 2
                    && trimmed.as_bytes()[0].is_ascii_alphabetic()
                    && trimmed.as_bytes()[1] == b':')
            {
                continue;
            }
            env_prefixes.push(trimmed.to_owned());
            if trimmed.contains('\\') {
                env_prefixes.push(trimmed.replace('\\', "/"));
                env_prefixes.push(trimmed.replace('\\', "\\\\"));
            } else if trimmed.contains('/') {
                env_prefixes.push(trimmed.replace('/', "\\"));
                if is_windows_drive_prefix(trimmed) {
                    env_prefixes.push(trimmed.replace('/', "\\\\"));
                }
            }
        }
    }
    env_prefixes.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
    env_prefixes.dedup();

    let mut out = raw.to_owned();
    for prefix in &env_prefixes {
        let ci = is_windows_drive_prefix(prefix);
        out = replace_prefix_occurrences(&out, prefix, REDACTED_HOME_PLACEHOLDER, ci);
    }

    let bytes = out.as_bytes();
    let mut result = String::with_capacity(out.len());
    let mut i = 0usize;
    let mut copy_from = 0usize;
    while i < bytes.len() {
        let matched_end = match_windows_home_at(bytes, i).or_else(|| match_unix_home_at(bytes, i));
        if let Some(end) = matched_end {
            if out.is_char_boundary(i) && out.is_char_boundary(end) {
                result.push_str(&out[copy_from..i]);
                result.push_str(REDACTED_HOME_PLACEHOLDER);
                i = end;
                copy_from = end;
                continue;
            }
        }
        let ch_len = out[i..].chars().next().map_or(1, char::len_utf8);
        i += ch_len;
    }
    result.push_str(&out[copy_from..]);
    result
}

#[cfg(test)]
mod redact_tests {
    use super::*;

    #[test]
    fn redact_host_paths_handles_unix_and_windows_profiles() {
        assert_eq!(
            redact_host_paths("a=/home/demo/.config b=/Users/demo/Library c=/var/home/demo/data"),
            "a=~/.config b=~/Library c=~/data"
        );
        assert_eq!(
            redact_host_paths(concat!(
                "win=C:",
                "\\Users\\demo\\AppData alt=d:",
                "/users/demo/saves"
            )),
            "win=~\\AppData alt=~/saves"
        );
        assert_eq!(
            redact_host_paths("nested=/opt/home/demo bare=/home/"),
            "nested=/opt/home/demo bare=/home/"
        );
        assert_eq!(
            redact_home_prefix(
                concat!("a=c:", "/users/Demo/logs b=C:", "\\Users\\demo\\saves"),
                concat!("C:", "\\Users\\demo")
            ),
            "a=~/logs b=~\\saves"
        );
        assert_eq!(
            redact_host_paths(concat!("dbg=\"C:", "\\\\Users\\\\demo\\\\AppData\"")),
            "dbg=\"~\\\\AppData\""
        );
    }
}
