// SPDX-License-Identifier: MIT
// Copyright (c) 2026 iannitram
// Copyright (c) 2026 universal-libs contributors
// Adapted from iannitram/universal-libs templates/android/build_apk.sh
// (commit 3c544c4315b9d536cca45dd7652ce38d79566e42, MIT).
// See crates/platform-support/licenses/universal-libs-MIT.txt for the retained notice.

//! Pure-Rust shared Hangar Android release keystore resolver (`M10`).
//!
//! Priority order (matching `tools/android/build_apk.sh` from `universal-libs` `3c544c4`):
//! 1. `<SLUG>_ANDROID_KEYSTORE` environment variable override (must exist as a regular file).
//! 2. Shared Hangar release keystore at `<shared_config>/craft-launcher/keys/android-release.keystore`
//!    (reading non-secret metadata from companion `android-release.env` when present without
//!    executing shell code or exposing password values).
//! 3. Per-app fallback at `<config>/<slug>-universal/android.keystore`.
//!
//! All diagnostics, `Debug`, and `Display` implementations redact host filesystem paths
//! per `M10` and never emit keystore or key password contents.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::fmt;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use super::{is_symlink_or_reparse, redact_host_path};
use crate::fs_util::read_regular_bounded;

/// Default short port slug used by OOT-Universal (`OOT_ANDROID_*`, `oot-universal`).
pub const DEFAULT_ANDROID_KEYSTORE_SLUG: &str = "oot";

/// Subdirectory under the XDG/shared config root holding the Hangar release keystore.
pub const SHARED_HANGAR_KEY_SUBDIR: &str = "craft-launcher/keys";

/// Filename of the shared Hangar Android release keystore.
pub const SHARED_HANGAR_KEYSTORE_FILE: &str = "android-release.keystore";

/// Optional non-executed metadata env file beside the shared Hangar release keystore.
pub const SHARED_HANGAR_ENV_FILE: &str = "android-release.env";

/// Filename of the per-app fallback keystore under `<config>/<slug>-universal/`.
pub const PER_APP_KEYSTORE_FILE: &str = "android.keystore";

/// Shared Hangar env var overriding the release keystore path.
pub const HANGAR_KEYSTORE_ENV: &str = "HANGAR_ANDROID_KEYSTORE";

/// Shared Hangar env var naming the release keystore password (value never logged).
pub const HANGAR_KEYSTORE_PASS_ENV: &str = "HANGAR_ANDROID_KEYSTORE_PASS";

/// Shared Hangar env var naming the release key alias.
pub const HANGAR_KEY_ALIAS_ENV: &str = "HANGAR_ANDROID_KEY_ALIAS";

/// Default alias for slug override and per-app fallback debug keystores.
pub const DEFAULT_DEBUG_KEY_ALIAS: &str = "debug";

/// Default alias for shared Hangar release keystores.
pub const DEFAULT_HANGAR_RELEASE_ALIAS: &str = "hangar-release";

/// Maximum byte size accepted when reading `android-release.env` (16 KiB).
pub const MAX_KEYSTORE_ENV_FILE_BYTES: usize = 16 * 1024;

/// Maximum permitted byte length for a port keystore slug (`^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$`).
pub const MAX_KEYSTORE_SLUG_LEN: usize = 64;

/// Maximum permitted byte length for an Android keystore key alias.
pub const MAX_KEYSTORE_ALIAS_LEN: usize = 128;

/// Win32 reserved DOS device stems forbidden as `<slug>` (since `<slug>.apk` maps to a DOS device on Windows).
const WINDOWS_RESERVED_SLUGS: [&str; 24] = [
    "con", "prn", "aux", "nul", "com0", "com1", "com2", "com3", "com4", "com5", "com6", "com7",
    "com8", "com9", "lpt0", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Host OS config directory layout selector for pure deterministic testing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostConfigLayout {
    /// Linux / BSD (`$XDG_CONFIG_HOME` or `$HOME/.config`).
    Unix,
    /// macOS (`$HOME/Library/Application Support` for per-app, `$XDG_CONFIG_HOME` or `$HOME/.config` for shared Hangar).
    MacOs,
    /// Windows (`%APPDATA%` for per-app, `%XDG_CONFIG_HOME%` or `%APPDATA%` or `%USERPROFILE%/.config` for shared Hangar).
    Windows,
}

impl HostConfigLayout {
    /// Returns the layout matching the current compile-time target OS.
    pub const fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Unix
        }
    }
}

/// Which lookup rule selected the resolved Android keystore path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AndroidKeystoreSource {
    /// Explicit `<SLUG>_ANDROID_KEYSTORE` environment variable override.
    SlugEnvOverride,
    /// Shared Hangar release keystore (`craft-launcher/keys/android-release.keystore`).
    SharedHangarRelease,
    /// Per-app fallback (`<config>/<slug>-universal/android.keystore`).
    PerAppFallback,
}

/// Resolved Android signing keystore location and env-only alias/password metadata.
///
/// Raw password and key alias values are never rendered by [`fmt::Debug`] or [`fmt::Display`],
/// and host filesystem paths are redacted per `M10`.
#[derive(Clone, PartialEq, Eq)]
pub struct AndroidKeystoreConfig {
    /// Validated lowercase port slug (e.g. `"oot"`).
    pub slug: String,
    /// Resolved keystore path on disk.
    pub path: PathBuf,
    /// Lookup tier that produced [`Self::path`].
    pub source: AndroidKeystoreSource,
    /// Effective key alias (`<SLUG>_ANDROID_KEY_ALIAS` -> `HANGAR_ANDROID_KEY_ALIAS` -> default).
    pub key_alias: String,
    /// Environment variable name holding the keystore password (never the password value).
    pub password_env_var: String,
    /// Environment variable name for overriding the key alias.
    pub alias_env_var: String,
    /// `true` when a non-empty password value is configured in the environment or env file.
    pub password_present: bool,
    /// Companion `android-release.env` path when present for [`AndroidKeystoreSource::SharedHangarRelease`].
    pub env_file: Option<PathBuf>,
    /// `true` when [`Self::path`] currently exists on disk as a regular non-symlink file.
    pub exists: bool,
}

impl fmt::Debug for AndroidKeystoreConfig {
    /// Formats keystore metadata with `M10`-redacted paths and zero password/alias exposure.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_path = redact_host_path(&self.path, None, "keystore");
        let redacted_env = self
            .env_file
            .as_deref()
            .map(|p| redact_host_path(p, None, "keystore-env"));
        f.debug_struct("AndroidKeystoreConfig")
            .field("slug", &self.slug)
            .field("path", &redacted_path)
            .field("source", &self.source)
            .field("key_alias", &"<redacted>")
            .field("password_env_var", &self.password_env_var)
            .field("alias_env_var", &self.alias_env_var)
            .field("password_present", &self.password_present)
            .field("env_file", &redacted_env)
            .field("exists", &self.exists)
            .finish()
    }
}

impl fmt::Display for AndroidKeystoreConfig {
    /// Formats a compact, `M10`-redacted, secret-free summary of the resolved keystore config.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted_path = redact_host_path(&self.path, None, "keystore");
        write!(
            f,
            "Android keystore ({:?}) at {redacted_path} [alias=<redacted>, alias_env={}, pass_env={}, pass_set={}, exists={}]",
            self.source, self.alias_env_var, self.password_env_var, self.password_present, self.exists
        )
    }
}

/// Errors returned while resolving or validating an Android signing keystore location (`M10`).
pub enum AndroidKeystoreError {
    /// Port slug failed format, length, trailing-hyphen, or Win32 reserved-device validation.
    InvalidSlug(&'static str),
    /// Key alias contained forbidden control characters, CLI option prefix, or shell syntax.
    InvalidKeyAlias(&'static str),
    /// Required host config directory env vars were missing or empty.
    MissingConfigDir(&'static str),
    /// Candidate path contained `..` traversal or invalid relative drive syntax (`M10`-redacted).
    PathTraversal(String),
    /// Candidate path or existing ancestor was a symlink or Win32 reparse point (`M10`-redacted).
    ForbiddenLinkOrReparse(String),
    /// Candidate path existed on disk but was not a regular file (`M10`-redacted).
    NotARegularFile(String),
    /// Explicit `<SLUG>_ANDROID_KEYSTORE` or `HANGAR_ANDROID_KEYSTORE` override did not exist (`M10`-redacted).
    MissingKeystore {
        /// Lookup tier that requested the missing file.
        source: AndroidKeystoreSource,
        /// `M10`-redacted path label.
        path: String,
    },
    /// Companion `android-release.env` was oversized, non-UTF-8, or contained unsafe syntax.
    InvalidEnvFile(&'static str),
    /// Filesystem I/O failure (`io::ErrorKind` only; never raw host paths in `Debug` or `Display`).
    Io(io::Error),
}

impl fmt::Debug for AndroidKeystoreError {
    /// Formats an `M10`-redacted debug representation (`Io` emits `ErrorKind` only).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSlug(reason) => f.debug_tuple("InvalidSlug").field(reason).finish(),
            Self::InvalidKeyAlias(reason) => {
                f.debug_tuple("InvalidKeyAlias").field(reason).finish()
            }
            Self::MissingConfigDir(var) => f.debug_tuple("MissingConfigDir").field(var).finish(),
            Self::PathTraversal(p) => f.debug_tuple("PathTraversal").field(p).finish(),
            Self::ForbiddenLinkOrReparse(p) => {
                f.debug_tuple("ForbiddenLinkOrReparse").field(p).finish()
            }
            Self::NotARegularFile(p) => f.debug_tuple("NotARegularFile").field(p).finish(),
            Self::MissingKeystore { source, path } => f
                .debug_struct("MissingKeystore")
                .field("source", source)
                .field("path", path)
                .finish(),
            Self::InvalidEnvFile(reason) => f.debug_tuple("InvalidEnvFile").field(reason).finish(),
            Self::Io(e) => f.debug_tuple("Io").field(&e.kind()).finish(),
        }
    }
}

impl fmt::Display for AndroidKeystoreError {
    /// Formats an `M10`-redacted, secret-free keystore resolution error message.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSlug(reason) => write!(f, "invalid Android keystore slug: {reason}"),
            Self::InvalidKeyAlias(reason) => {
                write!(f, "invalid Android keystore key alias: {reason}")
            }
            Self::MissingConfigDir(var) => {
                write!(f, "missing config directory environment variable `{var}`")
            }
            Self::PathTraversal(p) => {
                write!(
                    f,
                    "refusing parent-directory traversal in keystore path {p}"
                )
            }
            Self::ForbiddenLinkOrReparse(p) => {
                write!(f, "refusing symlink or reparse point at {p}")
            }
            Self::NotARegularFile(p) => {
                write!(f, "expected regular file for Android keystore at {p}")
            }
            Self::MissingKeystore { source, path } => {
                write!(f, "missing Android keystore ({source:?}) at {path}")
            }
            Self::InvalidEnvFile(reason) => {
                write!(f, "invalid shared Hangar android-release.env: {reason}")
            }
            Self::Io(e) => write!(f, "Android keystore I/O error: {}", e.kind()),
        }
    }
}

impl std::error::Error for AndroidKeystoreError {
    /// Returns the underlying I/O error when wrapped.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for AndroidKeystoreError {
    /// Wraps a standard I/O error into [`AndroidKeystoreError::Io`].
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Validates a port slug (`^[a-z0-9](?:[a-z0-9-]*[a-z0-9])?$`, `<= 64` bytes, non-reserved on Windows).
pub fn validate_keystore_slug(slug: &str) -> Result<(), AndroidKeystoreError> {
    if slug.len() > MAX_KEYSTORE_SLUG_LEN {
        return Err(AndroidKeystoreError::InvalidSlug(
            "slug exceeds 64-byte maximum length",
        ));
    }
    let mut bytes = slug.bytes();
    let Some(first) = bytes.next() else {
        return Err(AndroidKeystoreError::InvalidSlug("slug must not be empty"));
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(AndroidKeystoreError::InvalidSlug(
            "slug must start with a lowercase ASCII letter or digit",
        ));
    }
    if slug.ends_with('-') {
        return Err(AndroidKeystoreError::InvalidSlug(
            "slug must not end with '-'",
        ));
    }
    if !bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
        return Err(AndroidKeystoreError::InvalidSlug(
            "slug must contain only lowercase ASCII letters, digits, or '-'",
        ));
    }
    if WINDOWS_RESERVED_SLUGS.contains(&slug) {
        return Err(AndroidKeystoreError::InvalidSlug(
            "slug must not be a reserved Windows device name",
        ));
    }
    Ok(())
}

/// Validates an Android keystore key alias against control bytes, CLI flag prefixes, and shell expansion.
pub fn validate_keystore_alias(alias: &str) -> Result<(), &'static str> {
    if alias.is_empty() {
        return Err("key alias must not be empty");
    }
    if alias.len() > MAX_KEYSTORE_ALIAS_LEN {
        return Err("key alias exceeds 128-byte maximum length");
    }
    if alias.starts_with('-') {
        return Err("key alias must not start with '-'");
    }
    if alias.bytes().any(|b| b < 0x20 || b == 0x7F) {
        return Err("key alias must not contain control characters or NUL bytes");
    }
    if alias.contains(['$', '`', ';', '\\', '"', '\'']) {
        return Err("shell expansion or quote syntax is not permitted in key alias");
    }
    Ok(())
}

/// Computes the uppercase environment-variable prefix `<SLUG>_ANDROID` (e.g. `"oot"` -> `"OOT_ANDROID"`).
pub fn keystore_env_prefix(slug: &str) -> String {
    let upper: String = slug
        .chars()
        .map(|c| {
            if c == '-' {
                '_'
            } else {
                c.to_ascii_uppercase()
            }
        })
        .collect();
    format!("{upper}_ANDROID")
}

/// Returns the trimmed non-empty value for `var`, if present.
fn non_empty_env(lookup_env: &impl Fn(&str) -> Option<String>, var: &str) -> Option<String> {
    lookup_env(var).and_then(|v| {
        let trimmed = v.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_owned())
    })
}

/// Rejects `..` components (Unix `/` and Windows `\`), Windows drive-relative paths (`C:foo`),
/// empty paths, and embedded NUL/control bytes with `M10`-redacted diagnostics.
fn check_no_traversal(path: &Path, label: &str) -> Result<(), AndroidKeystoreError> {
    let raw = path.as_os_str();
    if raw.is_empty() {
        return Err(AndroidKeystoreError::PathTraversal(redact_host_path(
            path, None, label,
        )));
    }
    let lossy = path.to_string_lossy();
    let bytes = lossy.as_bytes();
    if bytes.iter().any(|&b| b < 0x20 || b == 0x7F) {
        return Err(AndroidKeystoreError::PathTraversal(format!("<{label}>")));
    }
    // Reject Windows drive-relative paths (`C:foo` without root slash), across all host OSes.
    if bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes.len() == 2 || !matches!(bytes[2], b'/' | b'\\'))
    {
        return Err(AndroidKeystoreError::PathTraversal(redact_host_path(
            path, None, label,
        )));
    }
    if lossy.split(['/', '\\']).any(|seg| seg == "..") {
        return Err(AndroidKeystoreError::PathTraversal(redact_host_path(
            path, None, label,
        )));
    }
    for component in path.components() {
        if matches!(component, Component::ParentDir) {
            return Err(AndroidKeystoreError::PathTraversal(redact_host_path(
                path, None, label,
            )));
        }
    }
    Ok(())
}

/// Walks existing ancestors of `path` (anchoring relative paths against `current_dir()`) and
/// refuses any symlink or Win32 reparse point.
fn check_ancestors_no_symlinks(path: &Path, label: &str) -> Result<(), AndroidKeystoreError> {
    let mut cursor = PathBuf::new();
    if path.is_relative() {
        let cwd = std::env::current_dir()?;
        for component in cwd.components() {
            match component {
                Component::Prefix(prefix) => {
                    cursor.push(prefix.as_os_str());
                    continue;
                }
                Component::RootDir | Component::CurDir => {
                    cursor.push(component.as_os_str());
                    continue;
                }
                Component::ParentDir => {
                    return Err(AndroidKeystoreError::PathTraversal(redact_host_path(
                        &cwd, None, label,
                    )));
                }
                Component::Normal(seg) => cursor.push(seg),
            }
            match fs::symlink_metadata(&cursor) {
                Ok(meta) if is_symlink_or_reparse(&meta) => {
                    return Err(AndroidKeystoreError::ForbiddenLinkOrReparse(
                        redact_host_path(&cursor, None, label),
                    ));
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) => return Err(e.into()),
            }
        }
    }
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => {
                cursor.push(prefix.as_os_str());
                continue;
            }
            Component::RootDir | Component::CurDir => {
                cursor.push(component.as_os_str());
                continue;
            }
            Component::ParentDir => {
                return Err(AndroidKeystoreError::PathTraversal(redact_host_path(
                    path, None, label,
                )));
            }
            Component::Normal(seg) => cursor.push(seg),
        }
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if is_symlink_or_reparse(&meta) => {
                return Err(AndroidKeystoreError::ForbiddenLinkOrReparse(
                    redact_host_path(&cursor, None, label),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Validates that `path` has no traversal or symlink/reparse ancestors, and returns whether it
/// currently exists as a regular file (`Err` if it exists as a directory/special file/symlink).
fn inspect_candidate_keystore(path: &Path, label: &str) -> Result<bool, AndroidKeystoreError> {
    check_no_traversal(path, label)?;
    check_ancestors_no_symlinks(path, label)?;
    match fs::symlink_metadata(path) {
        Ok(meta) if is_symlink_or_reparse(&meta) => Err(
            AndroidKeystoreError::ForbiddenLinkOrReparse(redact_host_path(path, None, label)),
        ),
        Ok(meta) if !meta.is_file() => Err(AndroidKeystoreError::NotARegularFile(
            redact_host_path(path, None, label),
        )),
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Non-secret metadata extracted from a companion `android-release.env` file.
#[derive(Default)]
struct HangarEnvMetadata {
    keystore_path: Option<PathBuf>,
    key_alias: Option<String>,
    has_password: bool,
}

/// Safely parses `KEY=VALUE` lines from `android-release.env` without shell execution.
fn parse_hangar_env_metadata(path: &Path) -> Result<HangarEnvMetadata, AndroidKeystoreError> {
    let bytes = read_regular_bounded(path, MAX_KEYSTORE_ENV_FILE_BYTES)
        .map_err(|_| AndroidKeystoreError::InvalidEnvFile("unreadable or oversized env file"))?;
    if bytes.contains(&0) {
        return Err(AndroidKeystoreError::InvalidEnvFile(
            "env file must not contain NUL bytes",
        ));
    }
    let raw_text = std::str::from_utf8(&bytes)
        .map_err(|_| AndroidKeystoreError::InvalidEnvFile("env file must be valid UTF-8"))?;
    let text = raw_text.strip_prefix('\u{feff}').unwrap_or(raw_text);

    let mut meta = HangarEnvMetadata::default();
    for line in text.lines() {
        if line.contains('\r') {
            return Err(AndroidKeystoreError::InvalidEnvFile(
                "bare carriage return is not permitted in env file",
            ));
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = match trimmed.strip_prefix("export") {
            Some(rest) if rest.starts_with(|c: char| c.is_ascii_whitespace()) => rest.trim_start(),
            _ => trimmed,
        };
        let Some((raw_key, raw_val)) = body.split_once('=') else {
            return Err(AndroidKeystoreError::InvalidEnvFile(
                "expected KEY=VALUE assignment in env file",
            ));
        };
        let key = raw_key.trim();
        if !is_valid_env_identifier(key) {
            return Err(AndroidKeystoreError::InvalidEnvFile(
                "invalid variable identifier in env file",
            ));
        }
        let val = parse_env_value(raw_val.trim())?;
        match key {
            HANGAR_KEYSTORE_ENV => {
                if val.is_empty() {
                    meta.keystore_path = None;
                } else {
                    if val.contains(['$', '`', ';', '|', '&', '<', '>']) {
                        return Err(AndroidKeystoreError::InvalidEnvFile(
                            "shell expansion syntax is not permitted in HANGAR_ANDROID_KEYSTORE",
                        ));
                    }
                    let p = PathBuf::from(&val);
                    check_no_traversal(&p, "hangar-keystore")?;
                    meta.keystore_path = Some(p);
                }
            }
            HANGAR_KEY_ALIAS_ENV => {
                if val.is_empty() {
                    meta.key_alias = None;
                } else {
                    validate_keystore_alias(&val).map_err(AndroidKeystoreError::InvalidEnvFile)?;
                    meta.key_alias = Some(val);
                }
            }
            HANGAR_KEYSTORE_PASS_ENV => {
                // Record presence only; never retain or format the password value.
                meta.has_password = !val.is_empty();
            }
            _ => {}
        }
    }
    Ok(meta)
}

/// Checks whether `name` is a valid POSIX shell variable identifier (`^[A-Za-z_][A-Za-z0-9_]*$`).
fn is_valid_env_identifier(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Parses a single-quoted, double-quoted, or unquoted `.env` value with inline `#` comment support,
/// rejecting unterminated quotes and shell command expansion.
fn parse_env_value(raw: &str) -> Result<String, AndroidKeystoreError> {
    if raw.is_empty() || raw.starts_with('#') {
        return Ok(String::new());
    }
    if let Some(after_open) = raw.strip_prefix('\'') {
        let Some(close_idx) = after_open.find('\'') else {
            return Err(AndroidKeystoreError::InvalidEnvFile(
                "unterminated single-quoted value in env file",
            ));
        };
        let inner = &after_open[..close_idx];
        let tail = after_open[close_idx + 1..].trim();
        if !tail.is_empty() && !tail.starts_with('#') {
            return Err(AndroidKeystoreError::InvalidEnvFile(
                "unexpected trailing characters after single-quoted value",
            ));
        }
        return Ok(inner.to_owned());
    }
    if let Some(after_open) = raw.strip_prefix('"') {
        let mut out = String::with_capacity(after_open.len());
        let mut chars = after_open.char_indices();
        let mut closed_at = None;
        while let Some((idx, ch)) = chars.next() {
            match ch {
                '"' => {
                    closed_at = Some(idx);
                    break;
                }
                '\\' => {
                    let Some((_, esc)) = chars.next() else {
                        return Err(AndroidKeystoreError::InvalidEnvFile(
                            "unterminated escape in double-quoted env value",
                        ));
                    };
                    match esc {
                        '"' | '\\' => out.push(esc),
                        '$' | '`' => {
                            return Err(AndroidKeystoreError::InvalidEnvFile(
                                "shell expansion syntax is not permitted in double-quoted env value",
                            ));
                        }
                        other => {
                            out.push('\\');
                            out.push(other);
                        }
                    }
                }
                '`' => {
                    return Err(AndroidKeystoreError::InvalidEnvFile(
                        "backtick command substitution is not permitted in env file",
                    ));
                }
                '$' => {
                    return Err(AndroidKeystoreError::InvalidEnvFile(
                        "shell expansion syntax is not permitted in double-quoted env value",
                    ));
                }
                other => out.push(other),
            }
        }
        let Some(end_idx) = closed_at else {
            return Err(AndroidKeystoreError::InvalidEnvFile(
                "unterminated double-quoted value in env file",
            ));
        };
        let tail = after_open[end_idx + 1..].trim();
        if !tail.is_empty() && !tail.starts_with('#') {
            return Err(AndroidKeystoreError::InvalidEnvFile(
                "unexpected trailing characters after double-quoted value",
            ));
        }
        return Ok(out);
    }

    // Unquoted value: strip trailing `#` comment when `#` is preceded by ASCII whitespace.
    let mut unquoted_end = raw.len();
    let raw_bytes = raw.as_bytes();
    for i in 1..raw_bytes.len() {
        if raw_bytes[i] == b'#' && raw_bytes[i - 1].is_ascii_whitespace() {
            unquoted_end = i;
            break;
        }
    }
    let val = raw[..unquoted_end].trim();
    if val.contains(['"', '\'', '$', '`', ';', '|', '&', '<', '>']) {
        return Err(AndroidKeystoreError::InvalidEnvFile(
            "unescaped quote or shell expansion syntax in unquoted env value",
        ));
    }
    Ok(val.to_owned())
}

/// Resolves ordered, deduplicated shared Hangar config roots for `os`.
///
/// When `XDG_CONFIG_HOME` is unset:
/// - `Unix`: `[$HOME/.config]`
/// - `MacOs`: `[$HOME/.config, $HOME/Library/Application Support]`
/// - `Windows`: `[%APPDATA%, %USERPROFILE%/.config, $HOME/.config]`
fn resolve_shared_hangar_config_roots(
    os: HostConfigLayout,
    lookup_env: &impl Fn(&str) -> Option<String>,
) -> Vec<PathBuf> {
    if let Some(xdg) = non_empty_env(lookup_env, "XDG_CONFIG_HOME") {
        return vec![PathBuf::from(xdg)];
    }
    let mut roots = Vec::new();
    let mut push_unique = |p: PathBuf| {
        if !roots.contains(&p) {
            roots.push(p);
        }
    };
    match os {
        HostConfigLayout::Windows => {
            if let Some(appdata) = non_empty_env(lookup_env, "APPDATA") {
                push_unique(PathBuf::from(appdata));
            }
            if let Some(profile) = non_empty_env(lookup_env, "USERPROFILE") {
                push_unique(PathBuf::from(profile).join(".config"));
            }
            if let Some(home) = non_empty_env(lookup_env, "HOME") {
                push_unique(PathBuf::from(home).join(".config"));
            }
        }
        HostConfigLayout::MacOs => {
            if let Some(home) = non_empty_env(lookup_env, "HOME") {
                let h = PathBuf::from(home);
                push_unique(h.join(".config"));
                push_unique(h.join("Library/Application Support"));
            }
        }
        HostConfigLayout::Unix => {
            if let Some(home) = non_empty_env(lookup_env, "HOME") {
                push_unique(PathBuf::from(home).join(".config"));
            }
        }
    }
    roots
}

/// Resolves the per-app fallback config directory (`<config>/<slug>-universal`).
fn resolve_per_app_config_dir(
    slug: &str,
    os: HostConfigLayout,
    lookup_env: &impl Fn(&str) -> Option<String>,
) -> Result<PathBuf, AndroidKeystoreError> {
    let base = match os {
        HostConfigLayout::MacOs => {
            let home = non_empty_env(lookup_env, "HOME")
                .ok_or(AndroidKeystoreError::MissingConfigDir("HOME"))?;
            PathBuf::from(home).join("Library/Application Support")
        }
        HostConfigLayout::Windows => {
            let appdata = non_empty_env(lookup_env, "APPDATA")
                .ok_or(AndroidKeystoreError::MissingConfigDir("APPDATA"))?;
            PathBuf::from(appdata)
        }
        HostConfigLayout::Unix => {
            if let Some(xdg) = non_empty_env(lookup_env, "XDG_CONFIG_HOME") {
                PathBuf::from(xdg)
            } else {
                let home = non_empty_env(lookup_env, "HOME").ok_or(
                    AndroidKeystoreError::MissingConfigDir("XDG_CONFIG_HOME/HOME"),
                )?;
                PathBuf::from(home).join(".config")
            }
        }
    };
    Ok(base.join(format!("{slug}-universal")))
}

/// Resolves the Android release/debug signing keystore config for `slug` using an explicit
/// host layout and environment lookup function (deterministic and test-friendly).
///
/// Precedence (matching `tools/android/build_apk.sh` from `universal-libs` `3c544c4`):
/// 1. `<SLUG>_ANDROID_KEYSTORE` override (must exist and be a regular non-symlink file).
/// 2. Shared Hangar release keystore at `<shared_config>/craft-launcher/keys/android-release.keystore`
///    (reading non-secret metadata from companion `android-release.env` if present).
/// 3. Per-app fallback `<config>/<slug>-universal/android.keystore`.
pub fn resolve_android_keystore_for_os(
    slug: &str,
    os: HostConfigLayout,
    lookup_env: impl Fn(&str) -> Option<String>,
) -> Result<AndroidKeystoreConfig, AndroidKeystoreError> {
    validate_keystore_slug(slug)?;
    let prefix = keystore_env_prefix(slug);
    let key_var = format!("{prefix}_KEYSTORE");
    let pass_var = format!("{prefix}_KEYSTORE_PASS");
    let alias_var = format!("{prefix}_KEY_ALIAS");

    let slug_alias = match non_empty_env(&lookup_env, &alias_var) {
        Some(alias) => {
            validate_keystore_alias(&alias).map_err(AndroidKeystoreError::InvalidKeyAlias)?;
            Some(alias)
        }
        None => None,
    };
    let slug_pass_present = non_empty_env(&lookup_env, &pass_var).is_some();

    // 1. Explicit <SLUG>_ANDROID_KEYSTORE override.
    if let Some(override_raw) = non_empty_env(&lookup_env, &key_var) {
        let path = PathBuf::from(override_raw);
        let exists = inspect_candidate_keystore(&path, "keystore")?;
        if !exists {
            return Err(AndroidKeystoreError::MissingKeystore {
                source: AndroidKeystoreSource::SlugEnvOverride,
                path: redact_host_path(&path, None, "keystore"),
            });
        }
        return Ok(AndroidKeystoreConfig {
            slug: slug.to_owned(),
            path,
            source: AndroidKeystoreSource::SlugEnvOverride,
            key_alias: slug_alias.unwrap_or_else(|| DEFAULT_DEBUG_KEY_ALIAS.to_owned()),
            password_env_var: pass_var,
            alias_env_var: alias_var,
            password_present: slug_pass_present,
            env_file: None,
            exists: true,
        });
    }

    // 2. Shared Hangar release keystore.
    for shared_root in resolve_shared_hangar_config_roots(os, &lookup_env) {
        let shared_dir = shared_root.join(SHARED_HANGAR_KEY_SUBDIR);
        check_no_traversal(&shared_dir, "shared-keys")?;
        let shared_key = shared_dir.join(SHARED_HANGAR_KEYSTORE_FILE);
        if inspect_candidate_keystore(&shared_key, "shared-keystore")? {
            let env_path = shared_dir.join(SHARED_HANGAR_ENV_FILE);
            let env_exists = inspect_candidate_keystore(&env_path, "shared-keystore-env")?;
            let meta = if env_exists {
                parse_hangar_env_metadata(&env_path)?
            } else {
                HangarEnvMetadata::default()
            };

            let env_override_key = non_empty_env(&lookup_env, HANGAR_KEYSTORE_ENV)
                .map(PathBuf::from)
                .or(meta.keystore_path);
            let resolved_key = if let Some(custom_key) = env_override_key {
                let custom_exists = inspect_candidate_keystore(&custom_key, "shared-keystore")?;
                if !custom_exists {
                    return Err(AndroidKeystoreError::MissingKeystore {
                        source: AndroidKeystoreSource::SharedHangarRelease,
                        path: redact_host_path(&custom_key, None, "shared-keystore"),
                    });
                }
                custom_key
            } else {
                shared_key
            };

            let hangar_env_alias = match non_empty_env(&lookup_env, HANGAR_KEY_ALIAS_ENV) {
                Some(alias) => {
                    validate_keystore_alias(&alias)
                        .map_err(AndroidKeystoreError::InvalidKeyAlias)?;
                    Some(alias)
                }
                None => None,
            };
            let hangar_alias = hangar_env_alias.or(meta.key_alias);
            let hangar_pass_present =
                non_empty_env(&lookup_env, HANGAR_KEYSTORE_PASS_ENV).is_some() || meta.has_password;

            let (password_env_var, password_present) = if slug_pass_present {
                (pass_var, true)
            } else {
                (HANGAR_KEYSTORE_PASS_ENV.to_owned(), hangar_pass_present)
            };

            return Ok(AndroidKeystoreConfig {
                slug: slug.to_owned(),
                path: resolved_key,
                source: AndroidKeystoreSource::SharedHangarRelease,
                key_alias: slug_alias
                    .or(hangar_alias)
                    .unwrap_or_else(|| DEFAULT_HANGAR_RELEASE_ALIAS.to_owned()),
                password_env_var,
                alias_env_var: alias_var,
                password_present,
                env_file: env_exists.then_some(env_path),
                exists: true,
            });
        }
    }

    // 3. Per-app fallback (<config>/<slug>-universal/android.keystore).
    let per_app_dir = resolve_per_app_config_dir(slug, os, &lookup_env)?;
    let fallback_path = per_app_dir.join(PER_APP_KEYSTORE_FILE);
    let exists = inspect_candidate_keystore(&fallback_path, "keystore")?;
    Ok(AndroidKeystoreConfig {
        slug: slug.to_owned(),
        path: fallback_path,
        source: AndroidKeystoreSource::PerAppFallback,
        key_alias: slug_alias.unwrap_or_else(|| DEFAULT_DEBUG_KEY_ALIAS.to_owned()),
        password_env_var: pass_var,
        alias_env_var: alias_var,
        password_present: slug_pass_present,
        env_file: None,
        exists,
    })
}

/// Resolves the Android signing keystore config for `slug` using the current host OS and process environment.
pub fn resolve_android_keystore(slug: &str) -> Result<AndroidKeystoreConfig, AndroidKeystoreError> {
    resolve_android_keystore_for_os(slug, HostConfigLayout::current(), |k| std::env::var(k).ok())
}

/// Resolves the Android signing keystore path for `slug` using the current host OS and process environment.
pub fn resolve_android_keystore_path(slug: &str) -> Result<PathBuf, AndroidKeystoreError> {
    resolve_android_keystore(slug).map(|cfg| cfg.path)
}
