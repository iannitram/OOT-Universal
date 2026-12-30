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
const MAX_KEYSTORE_ENV_FILE_BYTES: usize = 16 * 1024;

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
/// Raw password values are never stored or rendered by [`fmt::Debug`] or [`fmt::Display`],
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
    /// Formats keystore metadata with `M10`-redacted paths and zero secret exposure.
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
            .field("key_alias", &self.key_alias)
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
            "Android keystore ({:?}) at {redacted_path} [alias={}, pass_env={}, pass_set={}, exists={}]",
            self.source, self.key_alias, self.password_env_var, self.password_present, self.exists
        )
    }
}

/// Errors returned while resolving or validating an Android signing keystore location (`M10`).
#[derive(Debug)]
pub enum AndroidKeystoreError {
    /// Port slug did not match `^[a-z0-9][a-z0-9-]*$`.
    InvalidSlug(&'static str),
    /// Required host config directory env vars were missing or empty.
    MissingConfigDir(&'static str),
    /// Candidate path contained `..` traversal (`M10`-redacted).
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
    /// Filesystem I/O failure (`io::ErrorKind` only; never raw host paths).
    Io(io::Error),
}

impl fmt::Display for AndroidKeystoreError {
    /// Formats an `M10`-redacted, secret-free keystore resolution error message.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSlug(reason) => write!(f, "invalid Android keystore slug: {reason}"),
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

/// Validates a port slug using the same rule as `tools/android/build_apk.sh` (`^[a-z0-9][a-z0-9-]*$`).
pub fn validate_keystore_slug(slug: &str) -> Result<(), AndroidKeystoreError> {
    let mut bytes = slug.bytes();
    let Some(first) = bytes.next() else {
        return Err(AndroidKeystoreError::InvalidSlug("slug must not be empty"));
    };
    if !first.is_ascii_lowercase() && !first.is_ascii_digit() {
        return Err(AndroidKeystoreError::InvalidSlug(
            "slug must start with a lowercase ASCII letter or digit",
        ));
    }
    if !bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-') {
        return Err(AndroidKeystoreError::InvalidSlug(
            "slug must contain only lowercase ASCII letters, digits, or '-'",
        ));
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

/// Rejects `..` components, empty paths, and embedded NUL bytes with `M10`-redacted diagnostics.
fn check_no_traversal(path: &Path, label: &str) -> Result<(), AndroidKeystoreError> {
    let raw = path.as_os_str();
    if raw.is_empty() {
        return Err(AndroidKeystoreError::PathTraversal(redact_host_path(
            path, None, label,
        )));
    }
    if path.to_string_lossy().as_bytes().contains(&0) {
        return Err(AndroidKeystoreError::PathTraversal(format!("<{label}>")));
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

/// Walks existing ancestors of `path` and refuses any symlink or Win32 reparse point.
fn check_ancestors_no_symlinks(path: &Path, label: &str) -> Result<(), AndroidKeystoreError> {
    let mut cursor = PathBuf::new();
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
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| AndroidKeystoreError::InvalidEnvFile("env file must be valid UTF-8"))?;

    let mut meta = HangarEnvMetadata::default();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
        let Some((raw_key, raw_val)) = body.split_once('=') else {
            continue;
        };
        let key = raw_key.trim();
        let val = strip_matching_quotes(raw_val.trim());
        match key {
            HANGAR_KEYSTORE_ENV => {
                if !val.is_empty() {
                    if val.contains('$') || val.contains('`') || val.contains(';') {
                        return Err(AndroidKeystoreError::InvalidEnvFile(
                            "shell expansion syntax is not permitted in HANGAR_ANDROID_KEYSTORE",
                        ));
                    }
                    let p = PathBuf::from(val);
                    check_no_traversal(&p, "hangar-keystore")?;
                    meta.keystore_path = Some(p);
                }
            }
            HANGAR_KEY_ALIAS_ENV => {
                if !val.is_empty() {
                    if val.contains('$') || val.contains('`') || val.contains(';') {
                        return Err(AndroidKeystoreError::InvalidEnvFile(
                            "shell expansion syntax is not permitted in HANGAR_ANDROID_KEY_ALIAS",
                        ));
                    }
                    meta.key_alias = Some(val.to_owned());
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

/// Strips one pair of matching ASCII single or double quotes around `s`.
fn strip_matching_quotes(s: &str) -> &str {
    let bytes = s.as_bytes();
    if bytes.len() >= 2
        && ((bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\''))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

/// Resolves the shared Hangar config root (`$XDG_CONFIG_HOME` or `$HOME/.config`).
fn resolve_shared_hangar_config_root(
    os: HostConfigLayout,
    lookup_env: &impl Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    if let Some(xdg) = non_empty_env(lookup_env, "XDG_CONFIG_HOME") {
        return Some(PathBuf::from(xdg));
    }
    match os {
        HostConfigLayout::Windows => non_empty_env(lookup_env, "APPDATA")
            .or_else(|| {
                non_empty_env(lookup_env, "USERPROFILE").map(|p| {
                    PathBuf::from(p)
                        .join(".config")
                        .to_string_lossy()
                        .into_owned()
                })
            })
            .map(PathBuf::from),
        HostConfigLayout::Unix | HostConfigLayout::MacOs => {
            non_empty_env(lookup_env, "HOME").map(|h| PathBuf::from(h).join(".config"))
        }
    }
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

    let slug_alias = non_empty_env(&lookup_env, &alias_var);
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
    if let Some(shared_root) = resolve_shared_hangar_config_root(os, &lookup_env) {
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

            let hangar_alias = non_empty_env(&lookup_env, HANGAR_KEY_ALIAS_ENV).or(meta.key_alias);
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
