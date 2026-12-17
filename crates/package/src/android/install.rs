// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Per-app-sandbox save-backup-gated Android installer, rollback, status, and uninstaller.
//!
//! ## Remaining / Implementation Guide (`U12`, `M18`, `M19`)
//! - **Implemented today:** Per-app-sandbox staged bundle install, version swap, rollback,
//!   status, and save-preserving uninstall (`--purge-builds`) gated on
//!   `oot_saves::run_after_verified_backup` (`M19`).
//! - **Missing:**
//!   1. **APK installation handoff (`U12`, `M18`):** Wire host-side `adb install -r` (for
//!      cable/dev sideloading) and on-device Android `PackageInstaller` session commits for
//!      signed `.apk` artifacts produced by `oot_package::android`.
//!   2. **Backup retention hook (`R14`):** Invoke `oot_saves::prune_backups` after verified
//!      update/rollback backups so `save-backups/` stays bounded inside the Android sandbox.
//! - **Invariants to preserve:** `M19` (always complete a verified save backup before
//!   mutating the active install), `M10` (host-path redaction in `AndroidInstallError`), and
//!   symlink refusal across `<files_dir>/oot-universal`.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;

use oot_platform_support::android_paths::{resolve_android_build_root, AndroidBuildPathError};
use oot_platform_support::linux_install::validate_version;
use serde::{Deserialize, Serialize};

use super::*;
use crate::fs_util::{read_regular_bounded, write_atomic_regular};

/// Resolved per-app-sandbox Android directory layout derived from `<files_dir>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidInstallLayout {
    /// App-private root `<files_dir>/oot-universal`.
    pub app_dir: PathBuf,
    /// Release installation root `<files_dir>/oot-universal/app`.
    pub install_root: PathBuf,
    /// Preserved user saves directory `<files_dir>/oot-universal/saves`.
    pub saves_dir: PathBuf,
    /// Preserved M19 save-backups directory `<files_dir>/oot-universal/save-backups`.
    pub save_backups_dir: PathBuf,
    /// On-device synthetic build root `<files_dir>/oot-universal/synthetic-build` (from `android_paths`).
    pub builds_dir: PathBuf,
    /// Preserved settings file `<files_dir>/oot-universal/settings.json`.
    pub settings_file: PathBuf,
}

impl AndroidInstallLayout {
    /// Returns `<install_root>/versions`.
    pub fn versions_dir(&self) -> PathBuf {
        self.install_root.join("versions")
    }

    /// Returns `<install_root>/versions/<version>`.
    pub fn version_dir(&self, version: &str) -> PathBuf {
        self.versions_dir().join(version)
    }

    /// Returns `<install_root>/current`.
    pub fn current_dir(&self) -> PathBuf {
        self.install_root.join("current")
    }

    /// Returns `<install_root>/install-state.json`.
    pub fn state_file(&self) -> PathBuf {
        self.install_root.join("install-state.json")
    }
}

/// Errors returned during per-app-sandbox Android install, update, rollback, status, or uninstall.
///
/// All filesystem paths embedded in error messages are redacted per M10 so host paths
/// and usernames are never exposed.
#[derive(Debug)]
pub enum AndroidInstallError {
    /// Staged APK bundle failed Android package verification.
    Package(AndroidPackageError),
    /// Android `<files_dir>` path validation failed (`android_paths`).
    PathLayout(AndroidBuildPathError),
    /// Invalid application version label.
    InvalidVersion(LinuxInstallError),
    /// Filesystem I/O failure.
    Io(std::io::Error),
    /// `install-state.json` was malformed, oversized, or had an unsupported schema.
    InvalidState(&'static str),
    /// A symlink or reparse point was encountered at an install or user-data path (M10-redacted).
    SymlinkedPath(String),
    /// Expected a real directory at the given path (M10-redacted).
    NotADirectory(String),
    /// Expected a regular file at the given path (M10-redacted).
    NotARegularFile(String),
    /// Rollback was requested when no previous verified version exists.
    NoPreviousVersion,
    /// Retained previous version bundle failed verification or disagreed with `install-state.json`.
    CorruptPreviousVersion {
        /// Version label that failed verification.
        version: String,
        /// Explanation of the verification failure.
        reason: String,
    },
    /// Pre-switch M19 verified save backup failed before modifying active installation state.
    SaveBackup(oot_saves::BackupError),
}

impl fmt::Display for AndroidInstallError {
    /// Formats a human-readable, M10-redacted Android install/rollback/status/uninstall diagnostic.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Package(e) => write!(f, "{e}"),
            Self::PathLayout(e) => write!(f, "{e}"),
            Self::InvalidVersion(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "Android install I/O error: {e}"),
            Self::InvalidState(reason) => write!(f, "invalid Android install state: {reason}"),
            Self::SymlinkedPath(p) => write!(f, "refusing symlink or reparse point at {p}"),
            Self::NotADirectory(p) => write!(f, "expected directory at {p}"),
            Self::NotARegularFile(p) => write!(f, "expected regular file at {p}"),
            Self::NoPreviousVersion => {
                f.write_str("no previous verified Android version to roll back to")
            }
            Self::CorruptPreviousVersion { version, reason } => {
                write!(
                    f,
                    "previous Android version `{version}` failed verification: {reason}"
                )
            }
            Self::SaveBackup(e) => write!(f, "pre-switch Android save backup failed: {e}"),
        }
    }
}

impl std::error::Error for AndroidInstallError {
    /// Returns the underlying wrapped error when available.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Package(e) => Some(e),
            Self::PathLayout(e) => Some(e),
            Self::InvalidVersion(e) => Some(e),
            Self::Io(e) => Some(e),
            Self::SaveBackup(e) => Some(e),
            _ => None,
        }
    }
}

impl From<AndroidPackageError> for AndroidInstallError {
    /// Wraps an [`AndroidPackageError`] into [`AndroidInstallError::Package`].
    fn from(error: AndroidPackageError) -> Self {
        Self::Package(error)
    }
}

impl From<AndroidBuildPathError> for AndroidInstallError {
    /// Wraps an [`AndroidBuildPathError`] into [`AndroidInstallError::PathLayout`].
    fn from(error: AndroidBuildPathError) -> Self {
        Self::PathLayout(error)
    }
}

impl From<LinuxInstallError> for AndroidInstallError {
    /// Wraps a [`LinuxInstallError`] into [`AndroidInstallError::InvalidVersion`].
    fn from(error: LinuxInstallError) -> Self {
        Self::InvalidVersion(error)
    }
}

impl From<std::io::Error> for AndroidInstallError {
    /// Wraps a standard I/O error into [`AndroidInstallError::Io`].
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Options controlling a per-app-sandbox Android bundle installation or update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidInstallOptions {
    /// App-private `<files_dir>` (e.g. `Context.getNoBackupFilesDir()` or `Context.getFilesDir()`).
    pub files_dir: PathBuf,
}

impl AndroidInstallOptions {
    /// Creates Android install options targeting `files_dir`.
    pub fn new(files_dir: impl Into<PathBuf>) -> Self {
        Self {
            files_dir: files_dir.into(),
        }
    }
}

/// Summary returned after installing or upgrading an Android ARM64 bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidInstallOutcome {
    /// Newly activated application version.
    pub installed_version: String,
    /// Retained previous version available for rollback, if any.
    pub previous_version: Option<String>,
    /// Versioned bundle directory `<install_root>/versions/<version>`.
    pub version_bundle: PathBuf,
    /// Active bundle directory `<install_root>/current`.
    pub active_bundle: PathBuf,
    /// Active launcher library `<install_root>/current/lib/arm64-v8a/liboot_launcher.so`.
    pub active_launcher_lib: PathBuf,
    /// Verified pre-update save backup directory under `save-backups/`, if an M19 backup ran.
    pub save_backup_root: Option<PathBuf>,
}

/// Summary returned after rolling back an Android installation to `previous_version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidRollbackOutcome {
    /// Restored active application version.
    pub active_version: String,
    /// Version that was active prior to rolling back.
    pub rolled_back_from: String,
    /// Active bundle directory `<install_root>/current`.
    pub active_bundle: PathBuf,
    /// Active launcher library `<install_root>/current/lib/arm64-v8a/liboot_launcher.so`.
    pub active_launcher_lib: PathBuf,
    /// Verified pre-rollback save backup directory under `save-backups/`, if an M19 backup ran.
    pub save_backup_root: Option<PathBuf>,
}

/// Options controlling a per-app-sandbox Android uninstallation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidUninstallOptions {
    /// App-private `<files_dir>`.
    pub files_dir: PathBuf,
    /// When `true`, also purges `<files_dir>/oot-universal/synthetic-build`; user saves and settings are always kept.
    pub purge_builds: bool,
}

impl AndroidUninstallOptions {
    /// Creates default Android uninstall options preserving `synthetic-build/`, saves, and settings.
    pub fn new(files_dir: impl Into<PathBuf>) -> Self {
        Self {
            files_dir: files_dir.into(),
            purge_builds: false,
        }
    }

    /// Configures whether `<files_dir>/oot-universal/synthetic-build` is removed during uninstall.
    pub fn with_purge_builds(mut self, purge_builds: bool) -> Self {
        self.purge_builds = purge_builds;
        self
    }
}

/// Summary of removed application/cache files and preserved user data after Android uninstall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidUninstallOutcome {
    /// Sorted version labels removed from `<install_root>/versions`.
    pub removed_versions: Vec<String>,
    /// Whether `<install_root>/current` existed and was removed.
    pub removed_current_dir: bool,
    /// Whether `<install_root>/install-state.json` existed and was removed.
    pub removed_state_file: bool,
    /// Cached build paths removed when `purge_builds` was enabled.
    pub removed_builds: Vec<PathBuf>,
    /// Preserved user save directory (`<files_dir>/oot-universal/saves`).
    pub saves_dir: PathBuf,
    /// Preserved save-backups directory (`<files_dir>/oot-universal/save-backups`).
    pub save_backups_dir: PathBuf,
    /// Preserved settings file path (`<files_dir>/oot-universal/settings.json`).
    pub settings_file: PathBuf,
    /// On-device synthetic build directory (`<files_dir>/oot-universal/synthetic-build`).
    pub builds_dir: PathBuf,
}

/// Read-only inspection summary of a per-app-sandbox Android installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidInstallStatus {
    /// Active installed version recorded in `install-state.json`, if present.
    pub active_version: Option<String>,
    /// Retained previous rollback version recorded in `install-state.json`, if present.
    pub previous_version: Option<String>,
    /// Sorted list of all recorded installed versions.
    pub installed_versions: Vec<String>,
    /// Active bundle path `<install_root>/current`.
    pub active_bundle: PathBuf,
    /// Active launcher library path `<install_root>/current/lib/arm64-v8a/liboot_launcher.so`.
    pub active_launcher_lib: PathBuf,
    /// `true` when `current/` and its recorded digests verify cleanly.
    pub active_verified: bool,
}

/// Persisted JSON schema for `<install_root>/install-state.json` on Android.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AndroidInstallState {
    /// State schema version (`1`).
    pub format_version: u32,
    /// Currently active application version.
    pub active_version: String,
    /// Immediate previous rollback version, if available.
    pub previous_version: Option<String>,
    /// Stack of prior active versions for rollback tracking.
    #[serde(default)]
    pub history: Vec<String>,
    /// Per-version recorded manifest and file digests.
    pub versions: BTreeMap<String, AndroidVersionRecord>,
}

/// Recorded manifest and member digests for one installed Android version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AndroidVersionRecord {
    /// Application version string.
    pub version: String,
    /// Lowercase hex SHA-256 of `assets/manifest.json`.
    pub manifest_sha256: String,
    /// Sorted per-file size and SHA-256 records.
    pub files: Vec<AndroidFileRecord>,
}

/// Recorded size and SHA-256 digest for one installed regular file inside an Android bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AndroidFileRecord {
    /// Canonical `/`-separated relative path inside the bundle.
    pub path: String,
    /// Exact file size in bytes.
    pub size: u64,
    /// Lowercase hex SHA-256 digest.
    pub sha256: String,
}

/// Resolves and validates the per-app-sandbox Android layout below `files_dir` using
/// `android_paths::resolve_android_build_root` and verifying that no existing ancestor
/// of `files_dir` is a symlink or reparse point.
pub fn resolve_android_layout(
    files_dir: &Path,
) -> Result<AndroidInstallLayout, AndroidInstallError> {
    let builds_dir = resolve_android_build_root(files_dir)?;

    let mut cursor = PathBuf::new();
    for component in files_dir.components() {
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
                return Err(AndroidInstallError::PathLayout(
                    AndroidBuildPathError::Traversal,
                ));
            }
            Component::Normal(seg) => cursor.push(seg),
        }
        match fs::symlink_metadata(&cursor) {
            Ok(meta) if is_symlink_or_reparse(&meta) => {
                return Err(AndroidInstallError::SymlinkedPath(redact_host_path(
                    &cursor,
                    Some(files_dir),
                    "files_dir",
                )));
            }
            Ok(meta) if !meta.is_dir() => {
                return Err(AndroidInstallError::NotADirectory(redact_host_path(
                    &cursor,
                    Some(files_dir),
                    "files_dir",
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
            Err(e) => return Err(e.into()),
        }
    }

    let app_dir = files_dir.join("oot-universal");
    Ok(AndroidInstallLayout {
        install_root: app_dir.join("app"),
        saves_dir: app_dir.join("saves"),
        save_backups_dir: app_dir.join("save-backups"),
        builds_dir,
        settings_file: app_dir.join("settings.json"),
        app_dir,
    })
}

/// Checks that `path`, if present on disk, is a real directory (not a symlink or file).
fn check_real_dir_if_present(path: &Path, anchor: &Path) -> Result<(), AndroidInstallError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_symlink_or_reparse(&meta) => Err(AndroidInstallError::SymlinkedPath(
            redact_host_path(path, Some(anchor), "files_dir"),
        )),
        Ok(meta) if !meta.is_dir() => Err(AndroidInstallError::NotADirectory(redact_host_path(
            path,
            Some(anchor),
            "files_dir",
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Checks that `path`, if present on disk, is a regular file (not a symlink or directory).
fn check_regular_file_if_present(path: &Path, anchor: &Path) -> Result<(), AndroidInstallError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_symlink_or_reparse(&meta) => Err(AndroidInstallError::SymlinkedPath(
            redact_host_path(path, Some(anchor), "files_dir"),
        )),
        Ok(meta) if !meta.is_file() => Err(AndroidInstallError::NotARegularFile(redact_host_path(
            path,
            Some(anchor),
            "files_dir",
        ))),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Ensures `dir` exists as a real non-symlink directory, creating missing components.
fn ensure_real_dir_install(dir: &Path, anchor: &Path) -> Result<(), AndroidInstallError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(AndroidInstallError::SymlinkedPath(redact_host_path(
                dir,
                Some(anchor),
                "files_dir",
            )));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(AndroidInstallError::NotADirectory(redact_host_path(
                dir,
                Some(anchor),
                "files_dir",
            )));
        }
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    if let Some(parent) = dir.parent() {
        if !parent.as_os_str().is_empty() && parent != dir {
            check_real_dir_if_present(parent, anchor)?;
        }
    }
    fs::create_dir_all(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if is_symlink_or_reparse(&meta) {
        return Err(AndroidInstallError::SymlinkedPath(redact_host_path(
            dir,
            Some(anchor),
            "files_dir",
        )));
    }
    if !meta.is_dir() {
        return Err(AndroidInstallError::NotADirectory(redact_host_path(
            dir,
            Some(anchor),
            "files_dir",
        )));
    }
    Ok(())
}

/// Recursively verifies that an existing directory tree contains no symlinks or reparse points.
fn check_tree_no_links_install(dir: &Path, anchor: &Path) -> Result<(), AndroidInstallError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse(&meta) {
            return Err(AndroidInstallError::SymlinkedPath(redact_host_path(
                &path,
                Some(anchor),
                "files_dir",
            )));
        }
        if meta.is_dir() {
            check_tree_no_links_install(&path, anchor)?;
        }
    }
    Ok(())
}

/// Pre-validates core Android sandbox install and protected user paths against symlinks.
fn validate_layout_safety(
    layout: &AndroidInstallLayout,
    anchor: &Path,
) -> Result<(), AndroidInstallError> {
    check_real_dir_if_present(&layout.app_dir, anchor)?;
    check_real_dir_if_present(&layout.install_root, anchor)?;
    check_real_dir_if_present(&layout.versions_dir(), anchor)?;
    check_real_dir_if_present(&layout.current_dir(), anchor)?;
    check_regular_file_if_present(&layout.state_file(), anchor)?;
    check_real_dir_if_present(&layout.saves_dir, anchor)?;
    check_real_dir_if_present(&layout.save_backups_dir, anchor)?;
    check_regular_file_if_present(&layout.settings_file, anchor)?;
    Ok(())
}

/// Converts a [`VerifiedAndroidBundle`] into the persisted [`AndroidVersionRecord`].
fn build_android_version_record(bundle: &VerifiedAndroidBundle) -> AndroidVersionRecord {
    let files = bundle
        .members
        .values()
        .map(|m| AndroidFileRecord {
            path: m.path.clone(),
            size: m.size,
            sha256: m.sha256.clone(),
        })
        .collect();
    AndroidVersionRecord {
        version: bundle.app_version.clone(),
        manifest_sha256: bundle.manifest_sha256.clone(),
        files,
    }
}

/// Verifies that a [`VerifiedAndroidBundle`] matches a stored [`AndroidVersionRecord`] byte-for-byte.
fn bundle_matches_version_record(
    bundle: &VerifiedAndroidBundle,
    record: &AndroidVersionRecord,
) -> bool {
    if bundle.app_version != record.version
        || bundle.manifest_sha256 != record.manifest_sha256
        || bundle.members.len() != record.files.len()
    {
        return false;
    }
    for file in &record.files {
        let Some(member) = bundle.members.get(&file.path) else {
            return false;
        };
        if member.size != file.size || member.sha256 != file.sha256 {
            return false;
        }
    }
    true
}

/// Reads and validates `<install_root>/install-state.json` if present.
fn read_android_state_optional(
    state_path: &Path,
    anchor: &Path,
) -> Result<Option<AndroidInstallState>, AndroidInstallError> {
    match fs::symlink_metadata(state_path) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(AndroidInstallError::SymlinkedPath(redact_host_path(
                state_path,
                Some(anchor),
                "files_dir",
            )));
        }
        Ok(meta) if !meta.is_file() => {
            return Err(AndroidInstallError::NotARegularFile(redact_host_path(
                state_path,
                Some(anchor),
                "files_dir",
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }

    let bytes = read_regular_bounded(state_path, MAX_ANDROID_STATE_BYTES).map_err(|_| {
        AndroidInstallError::InvalidState("install-state.json is unreadable or oversized")
    })?;
    let state: AndroidInstallState = serde_json::from_slice(&bytes)
        .map_err(|_| AndroidInstallError::InvalidState("install-state.json is not valid JSON"))?;
    if state.format_version != ANDROID_STATE_FORMAT_VERSION {
        return Err(AndroidInstallError::InvalidState(
            "unsupported install-state.json format_version",
        ));
    }
    validate_version(&state.active_version)?;
    if let Some(prev) = &state.previous_version {
        validate_version(prev)?;
    }
    for hist in &state.history {
        validate_version(hist)?;
    }
    for (ver, rec) in &state.versions {
        validate_version(ver)?;
        if ver != &rec.version || !is_lower_hex_sha256(&rec.manifest_sha256) {
            return Err(AndroidInstallError::InvalidState(
                "corrupt version record in install-state.json",
            ));
        }
        for file in &rec.files {
            if !is_safe_relative_ascii_path(&file.path) || !is_lower_hex_sha256(&file.sha256) {
                return Err(AndroidInstallError::InvalidState(
                    "corrupt file digest entry in install-state.json",
                ));
            }
        }
    }
    Ok(Some(state))
}

/// Serializes `state` as pretty JSON and writes it atomically via temp file + rename.
fn write_android_state_atomic(
    state_path: &Path,
    state: &AndroidInstallState,
) -> Result<(), AndroidInstallError> {
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|_| AndroidInstallError::InvalidState("failed to serialize install-state.json"))?;
    write_atomic_regular(state_path, &bytes, 0o644)?;
    Ok(())
}

/// Stages all verified members and `assets/manifest.json` from `bundle` into a fresh `stage_dir`.
fn stage_verified_android_bundle_copy(
    stage_dir: &Path,
    bundle: &VerifiedAndroidBundle,
) -> Result<(), AndroidInstallError> {
    fs::create_dir(stage_dir)?;
    let write_res = (|| -> Result<(), AndroidPackageError> {
        create_required_android_bundle_dirs(stage_dir)?;
        for member in bundle.members.values() {
            let mode = if member.path.starts_with("lib/") {
                0o755
            } else {
                0o644
            };
            write_staged_android_file(stage_dir, &member.path, &member.bytes, mode)?;
        }
        write_staged_android_file(
            stage_dir,
            ANDROID_MANIFEST_JSON_MEMBER,
            &bundle.manifest_bytes,
            0o644,
        )?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_dir_all(stage_dir);
        return Err(err.into());
    }
    Ok(())
}

/// Recursively inspects `saves_dir` without following symlinks to determine whether it contains
/// at least one regular save file (or a forbidden non-regular entry that `oot_saves` must reject).
fn saves_tree_needs_backup(
    dir: &Path,
    anchor: &Path,
    depth: usize,
    seen: &mut usize,
) -> Result<bool, AndroidInstallError> {
    let limits = oot_saves::BackupLimits::default();
    if depth > limits.max_depth || *seen > limits.max_entries {
        return Ok(true);
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        *seen += 1;
        if *seen > limits.max_entries {
            return Ok(true);
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse(&meta) {
            return Err(AndroidInstallError::SaveBackup(
                oot_saves::BackupError::Unsupported {
                    path: redact_host_path(&path, Some(anchor), "files_dir"),
                    kind: "symlink or reparse point",
                },
            ));
        }
        let ft = meta.file_type();
        if ft.is_file() {
            return Ok(true);
        }
        if ft.is_dir() {
            if saves_tree_needs_backup(&path, anchor, depth + 1, seen)? {
                return Ok(true);
            }
        } else {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Returns `true` when `saves_dir` exists and contains at least one regular save file.
fn saves_dir_requires_m19_backup(
    saves_dir: &Path,
    anchor: &Path,
) -> Result<bool, AndroidInstallError> {
    match fs::symlink_metadata(saves_dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => Err(AndroidInstallError::SymlinkedPath(
            redact_host_path(saves_dir, Some(anchor), "files_dir"),
        )),
        Ok(meta) if !meta.is_dir() => Err(AndroidInstallError::NotADirectory(redact_host_path(
            saves_dir,
            Some(anchor),
            "files_dir",
        ))),
        Ok(_) => {
            let mut seen = 0usize;
            saves_tree_needs_backup(saves_dir, anchor, 1, &mut seen)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Executes `op` behind [`oot_saves::run_after_verified_backup`] whenever `saves_dir` exists and
/// holds at least one regular save file (SPEC M19).
fn gate_with_android_save_backup<T>(
    layout: &AndroidInstallLayout,
    anchor: &Path,
    op: impl FnOnce() -> Result<T, AndroidInstallError>,
) -> Result<(T, Option<PathBuf>), AndroidInstallError> {
    if !saves_dir_requires_m19_backup(&layout.saves_dir, anchor)? {
        return Ok((op()?, None));
    }
    ensure_real_dir_install(&layout.app_dir, anchor)?;
    ensure_real_dir_install(&layout.save_backups_dir, anchor)?;

    match oot_saves::run_after_verified_backup(
        &layout.saves_dir,
        &layout.save_backups_dir,
        &oot_saves::BackupLimits::default(),
        op,
    ) {
        Ok(success) => Ok((success.value, Some(success.backup_root))),
        Err(oot_saves::UpdateError::Backup(err)) => Err(AndroidInstallError::SaveBackup(err)),
        Err(oot_saves::UpdateError::Update { error, .. }) => Err(error),
    }
}

/// Restores `target_dir` from `prev_dir` (or removes `target_dir` if newly created) on error.
fn restore_swapped_dir(target_dir: &Path, prev_dir: &Path, had_prev: bool) {
    let _ = fs::remove_dir_all(target_dir);
    if had_prev {
        let _ = fs::rename(prev_dir, target_dir);
    }
}

/// Verifies `bundle_dir` and installs or upgrades it inside `options.files_dir`, gating
/// updates on a verified M19 save backup when user saves are present.
pub fn install_android(
    options: &AndroidInstallOptions,
    bundle_dir: &Path,
) -> Result<AndroidInstallOutcome, AndroidInstallError> {
    let verified = verify_android_apk_bundle(bundle_dir)?;
    install_verified_android_bundle(options, &verified)
}

/// Installs or upgrades an already verified Android ARM64 bundle inside `options.files_dir`.
pub fn install_verified_android_bundle(
    options: &AndroidInstallOptions,
    bundle: &VerifiedAndroidBundle,
) -> Result<AndroidInstallOutcome, AndroidInstallError> {
    validate_version(&bundle.app_version)?;
    let anchor = &options.files_dir;
    let layout = resolve_android_layout(anchor)?;
    validate_layout_safety(&layout, anchor)?;

    ensure_real_dir_install(&layout.app_dir, anchor)?;
    ensure_real_dir_install(&layout.install_root, anchor)?;
    ensure_real_dir_install(&layout.versions_dir(), anchor)?;

    let state_file = layout.state_file();
    let current_dir = layout.current_dir();
    let existing_state = read_android_state_optional(&state_file, anchor)?;
    let had_current = fs::symlink_metadata(&current_dir).is_ok();
    if had_current {
        check_real_dir_if_present(&current_dir, anchor)?;
        check_tree_no_links_install(&current_dir, anchor)?;
    }

    let target_version_dir = layout.version_dir(&bundle.app_version);
    let had_target_version = match fs::symlink_metadata(&target_version_dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(AndroidInstallError::SymlinkedPath(redact_host_path(
                &target_version_dir,
                Some(anchor),
                "files_dir",
            )));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(AndroidInstallError::NotADirectory(redact_host_path(
                &target_version_dir,
                Some(anchor),
                "files_dir",
            )));
        }
        Ok(_) => {
            check_tree_no_links_install(&target_version_dir, anchor)?;
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };

    let seq = ANDROID_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let version_stage_dir = layout
        .versions_dir()
        .join(format!(".version-stage-{}-{pid}-{seq}", bundle.app_version));
    let version_prev_dir = layout
        .versions_dir()
        .join(format!(".version-prev-{}-{pid}-{seq}", bundle.app_version));
    let current_stage_dir = layout
        .install_root
        .join(format!(".current-stage-{pid}-{seq}"));
    let current_prev_dir = layout
        .install_root
        .join(format!(".current-prev-{pid}-{seq}"));

    stage_verified_android_bundle_copy(&version_stage_dir, bundle)?;
    if let Err(err) = stage_verified_android_bundle_copy(&current_stage_dir, bundle) {
        let _ = fs::remove_dir_all(&version_stage_dir);
        return Err(err);
    }

    let previous_active = existing_state.as_ref().map(|s| s.active_version.clone());
    let mut new_state = existing_state
        .clone()
        .unwrap_or_else(|| AndroidInstallState {
            format_version: ANDROID_STATE_FORMAT_VERSION,
            active_version: bundle.app_version.clone(),
            previous_version: None,
            history: Vec::new(),
            versions: BTreeMap::new(),
        });
    if let Some(prev) = &previous_active {
        if prev != &bundle.app_version {
            new_state.history.push(prev.clone());
            new_state.previous_version = Some(prev.clone());
        }
    }
    new_state.active_version = bundle.app_version.clone();
    new_state.versions.insert(
        bundle.app_version.clone(),
        build_android_version_record(bundle),
    );

    let is_update = existing_state.is_some() || had_current;
    let commit_switch = || -> Result<(), AndroidInstallError> {
        if had_target_version {
            fs::rename(&target_version_dir, &version_prev_dir)?;
        }
        if let Err(err) = fs::rename(&version_stage_dir, &target_version_dir) {
            if had_target_version {
                let _ = fs::rename(&version_prev_dir, &target_version_dir);
            }
            return Err(err.into());
        }

        if had_current {
            if let Err(err) = fs::rename(&current_dir, &current_prev_dir) {
                restore_swapped_dir(&target_version_dir, &version_prev_dir, had_target_version);
                return Err(err.into());
            }
        }
        if let Err(err) = fs::rename(&current_stage_dir, &current_dir) {
            if had_current {
                let _ = fs::rename(&current_prev_dir, &current_dir);
            }
            restore_swapped_dir(&target_version_dir, &version_prev_dir, had_target_version);
            return Err(err.into());
        }

        if let Err(err) = write_android_state_atomic(&state_file, &new_state) {
            restore_swapped_dir(&current_dir, &current_prev_dir, had_current);
            restore_swapped_dir(&target_version_dir, &version_prev_dir, had_target_version);
            return Err(err);
        }

        if had_current {
            let _ = fs::remove_dir_all(&current_prev_dir);
        }
        if had_target_version {
            let _ = fs::remove_dir_all(&version_prev_dir);
        }
        Ok(())
    };

    let switch_res = if is_update {
        gate_with_android_save_backup(&layout, anchor, commit_switch)
    } else {
        commit_switch().map(|()| ((), None))
    };

    let ((), save_backup_root) = match switch_res {
        Ok(ok) => ok,
        Err(err) => {
            let _ = fs::remove_dir_all(&version_stage_dir);
            let _ = fs::remove_dir_all(&current_stage_dir);
            return Err(err);
        }
    };

    let active_bundle = layout.current_dir();
    let active_launcher_lib = active_bundle.join(ANDROID_LAUNCHER_LIB_MEMBER);

    Ok(AndroidInstallOutcome {
        installed_version: bundle.app_version.clone(),
        previous_version: new_state.previous_version,
        version_bundle: target_version_dir,
        active_bundle,
        active_launcher_lib,
        save_backup_root,
    })
}

/// Atomically rolls a per-app-sandbox Android installation back to `previous_version` after
/// re-verifying `<install_root>/versions/<previous_version>`, cross-checking digests in
/// `install-state.json`, and gating the switch on a verified M19 save backup when user saves exist.
pub fn rollback_android(files_dir: &Path) -> Result<AndroidRollbackOutcome, AndroidInstallError> {
    let layout = resolve_android_layout(files_dir)?;
    validate_layout_safety(&layout, files_dir)?;

    let state_file = layout.state_file();
    let mut state = read_android_state_optional(&state_file, files_dir)?
        .ok_or(AndroidInstallError::NoPreviousVersion)?;
    let previous = match state.previous_version.take() {
        Some(prev) => {
            if state.history.last().map(String::as_str) == Some(prev.as_str()) {
                state.history.pop();
            }
            prev
        }
        None => state
            .history
            .pop()
            .ok_or(AndroidInstallError::NoPreviousVersion)?,
    };
    let rolled_back_from = state.active_version.clone();

    let record = state.versions.get(&previous).ok_or_else(|| {
        AndroidInstallError::CorruptPreviousVersion {
            version: previous.clone(),
            reason: "previous version has no recorded digests in install-state.json".to_owned(),
        }
    })?;

    let prev_bundle_dir = layout.version_dir(&previous);
    let verified_prev = verify_android_apk_bundle(&prev_bundle_dir).map_err(|err| {
        AndroidInstallError::CorruptPreviousVersion {
            version: previous.clone(),
            reason: err.to_string(),
        }
    })?;
    if !bundle_matches_version_record(&verified_prev, record) {
        return Err(AndroidInstallError::CorruptPreviousVersion {
            version: previous,
            reason: "verified bundle files do not match digests recorded in install-state.json"
                .to_owned(),
        });
    }

    let current_dir = layout.current_dir();
    let had_current = fs::symlink_metadata(&current_dir).is_ok();
    if had_current {
        check_real_dir_if_present(&current_dir, files_dir)?;
        check_tree_no_links_install(&current_dir, files_dir)?;
    }

    let seq = ANDROID_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let current_stage_dir = layout
        .install_root
        .join(format!(".current-stage-{pid}-{seq}"));
    let current_prev_dir = layout
        .install_root
        .join(format!(".current-prev-{pid}-{seq}"));

    stage_verified_android_bundle_copy(&current_stage_dir, &verified_prev)?;

    state.active_version = previous.clone();
    state.previous_version = state.history.last().cloned();

    let switch_res = gate_with_android_save_backup(&layout, files_dir, || {
        if had_current {
            fs::rename(&current_dir, &current_prev_dir)?;
        }
        if let Err(err) = fs::rename(&current_stage_dir, &current_dir) {
            if had_current {
                let _ = fs::rename(&current_prev_dir, &current_dir);
            }
            return Err(err.into());
        }
        if let Err(err) = write_android_state_atomic(&state_file, &state) {
            restore_swapped_dir(&current_dir, &current_prev_dir, had_current);
            return Err(err);
        }
        if had_current {
            let _ = fs::remove_dir_all(&current_prev_dir);
        }
        Ok(())
    });

    let ((), save_backup_root) = match switch_res {
        Ok(ok) => ok,
        Err(err) => {
            let _ = fs::remove_dir_all(&current_stage_dir);
            return Err(err);
        }
    };

    let active_bundle = layout.current_dir();
    let active_launcher_lib = active_bundle.join(ANDROID_LAUNCHER_LIB_MEMBER);

    Ok(AndroidRollbackOutcome {
        active_version: previous,
        rolled_back_from,
        active_bundle,
        active_launcher_lib,
        save_backup_root,
    })
}

/// Inspects the current per-app-sandbox Android installation status and verifies
/// `<install_root>/current` without mutating the filesystem.
pub fn status_android(files_dir: &Path) -> Result<AndroidInstallStatus, AndroidInstallError> {
    let layout = resolve_android_layout(files_dir)?;
    validate_layout_safety(&layout, files_dir)?;

    let state = read_android_state_optional(&layout.state_file(), files_dir)?;
    let active_bundle = layout.current_dir();
    let active_launcher_lib = active_bundle.join(ANDROID_LAUNCHER_LIB_MEMBER);

    let Some(state) = state else {
        return Ok(AndroidInstallStatus {
            active_version: None,
            previous_version: None,
            installed_versions: Vec::new(),
            active_bundle,
            active_launcher_lib,
            active_verified: false,
        });
    };

    let previous_version = state
        .previous_version
        .clone()
        .or_else(|| state.history.last().cloned());
    let installed_versions: Vec<String> = state.versions.keys().cloned().collect();

    let active_verified = match (
        state.versions.get(&state.active_version),
        verify_android_apk_bundle(&active_bundle),
    ) {
        (Some(record), Ok(verified)) => {
            bundle_matches_version_record(&verified, record)
                && fs::symlink_metadata(&active_launcher_lib)
                    .map(|m| !is_symlink_or_reparse(&m) && m.is_file())
                    .unwrap_or(false)
        }
        _ => false,
    };

    Ok(AndroidInstallStatus {
        active_version: Some(state.active_version),
        previous_version,
        installed_versions,
        active_bundle,
        active_launcher_lib,
        active_verified,
    })
}

/// Removes `<install_root>/current`, `<install_root>/versions`, `install-state.json`, and
/// optionally `<files_dir>/oot-universal/synthetic-build` when `options.purge_builds == true`,
/// while strictly preserving `saves/`, `save-backups/`, and `settings.json`.
pub fn uninstall_android(
    options: &AndroidUninstallOptions,
) -> Result<AndroidUninstallOutcome, AndroidInstallError> {
    let anchor = &options.files_dir;
    let layout = resolve_android_layout(anchor)?;
    validate_layout_safety(&layout, anchor)?;

    let current_dir = layout.current_dir();
    let versions_dir = layout.versions_dir();
    let state_file = layout.state_file();

    if fs::symlink_metadata(&current_dir).is_ok() {
        check_tree_no_links_install(&current_dir, anchor)?;
    }
    if fs::symlink_metadata(&versions_dir).is_ok() {
        check_tree_no_links_install(&versions_dir, anchor)?;
    }
    if options.purge_builds {
        check_real_dir_if_present(&layout.builds_dir, anchor)?;
        if fs::symlink_metadata(&layout.builds_dir).is_ok() {
            check_tree_no_links_install(&layout.builds_dir, anchor)?;
        }
    }

    let removed_current_dir = match fs::symlink_metadata(&current_dir) {
        Ok(_) => {
            fs::remove_dir_all(&current_dir)?;
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };

    let removed_state_file = match fs::symlink_metadata(&state_file) {
        Ok(_) => {
            fs::remove_file(&state_file)?;
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };

    let removed_versions = remove_android_versions_dir(&versions_dir, anchor)?;
    cleanup_android_install_temps(&layout.install_root, anchor)?;
    remove_empty_dir_ignore_missing(&layout.install_root)?;

    let mut removed_builds = Vec::new();
    if options.purge_builds {
        purge_android_builds_dir(&layout.builds_dir, anchor, &mut removed_builds)?;
        removed_builds.sort();
    }

    Ok(AndroidUninstallOutcome {
        removed_versions,
        removed_current_dir,
        removed_state_file,
        removed_builds,
        saves_dir: layout.saves_dir,
        save_backups_dir: layout.save_backups_dir,
        settings_file: layout.settings_file,
        builds_dir: layout.builds_dir,
    })
}

/// Removes `<install_root>/versions` and returns the sorted list of valid version labels removed.
fn remove_android_versions_dir(
    versions_dir: &Path,
    anchor: &Path,
) -> Result<Vec<String>, AndroidInstallError> {
    match fs::symlink_metadata(versions_dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(AndroidInstallError::SymlinkedPath(redact_host_path(
                versions_dir,
                Some(anchor),
                "files_dir",
            )));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(AndroidInstallError::NotADirectory(redact_host_path(
                versions_dir,
                Some(anchor),
                "files_dir",
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    }

    let mut versions = Vec::new();
    for entry in fs::read_dir(versions_dir)? {
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str() {
            if validate_version(name).is_ok() {
                versions.push(name.to_owned());
            }
        }
    }
    versions.sort();
    fs::remove_dir_all(versions_dir)?;
    Ok(versions)
}

/// Removes leftover staging or atomic-write temp entries inside `<install_root>`.
fn cleanup_android_install_temps(
    install_root: &Path,
    anchor: &Path,
) -> Result<(), AndroidInstallError> {
    match fs::symlink_metadata(install_root) {
        Ok(meta) if !is_symlink_or_reparse(&meta) && meta.is_dir() => {}
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    for entry in fs::read_dir(install_root)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse(&meta) {
            continue;
        }
        if (name.starts_with(".current-stage-") || name.starts_with(".current-prev-"))
            && meta.is_dir()
        {
            check_tree_no_links_install(&path, anchor)?;
            fs::remove_dir_all(&path)?;
        } else if name.starts_with(".install-state.json.")
            && name.ends_with(".tmp")
            && meta.is_file()
        {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// Removes all entries inside `<files_dir>/oot-universal/synthetic-build` and removes the directory itself.
fn purge_android_builds_dir(
    builds_dir: &Path,
    anchor: &Path,
    removed: &mut Vec<PathBuf>,
) -> Result<(), AndroidInstallError> {
    match fs::symlink_metadata(builds_dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(AndroidInstallError::SymlinkedPath(redact_host_path(
                builds_dir,
                Some(anchor),
                "files_dir",
            )));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(AndroidInstallError::NotADirectory(redact_host_path(
                builds_dir,
                Some(anchor),
                "files_dir",
            )));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }

    for entry in fs::read_dir(builds_dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse(&meta) {
            return Err(AndroidInstallError::SymlinkedPath(redact_host_path(
                &path,
                Some(anchor),
                "files_dir",
            )));
        }
        if meta.is_dir() {
            check_tree_no_links_install(&path, anchor)?;
            fs::remove_dir_all(&path)?;
            removed.push(path);
        } else if meta.is_file() {
            fs::remove_file(&path)?;
            removed.push(path);
        }
    }
    remove_empty_dir_ignore_missing(builds_dir)?;
    Ok(())
}

/// Removes `dir` only if empty, ignoring `NotFound` and `DirectoryNotEmpty`.
fn remove_empty_dir_ignore_missing(dir: &Path) -> Result<(), AndroidInstallError> {
    match fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::DirectoryNotEmpty
            ) =>
        {
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}
