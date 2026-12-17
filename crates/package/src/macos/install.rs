// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Per-user save-backup-gated macOS installer, rollback, status, and uninstaller.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use oot_platform_support::linux_install::validate_version;
use oot_platform_support::macos_paths::{
    resolve_macos_layout, MacosLayout, MacosPathError, MACOS_APP_BUNDLE_NAME,
};
use serde::{Deserialize, Serialize};

use super::*;
use crate::fs_util::{read_regular_bounded, write_atomic_regular};

/// Errors returned during per-user macOS install, update, rollback, status, or uninstall.
#[derive(Debug)]
pub enum MacosInstallError {
    /// Bundle failed macOS package verification.
    Package(MacosPackageError),
    /// macOS per-user home/layout resolution failed.
    PathLayout(MacosPathError),
    /// Invalid application version label.
    InvalidVersion(LinuxInstallError),
    /// Filesystem I/O failure.
    Io(std::io::Error),
    /// `install-state.json` was malformed, oversized, or had an unsupported schema.
    InvalidState(&'static str),
    /// A symlink or reparse point was encountered at an install or user-data path.
    SymlinkedPath(PathBuf),
    /// Expected a real directory at the given path.
    NotADirectory(PathBuf),
    /// Expected a regular file at the given path.
    NotARegularFile(PathBuf),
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

impl fmt::Display for MacosInstallError {
    /// Formats a human-readable macOS install, rollback, status, or uninstall diagnostic.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Package(e) => write!(f, "{e}"),
            Self::PathLayout(e) => write!(f, "{e}"),
            Self::InvalidVersion(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "macOS install I/O error: {e}"),
            Self::InvalidState(reason) => write!(f, "invalid macOS install state: {reason}"),
            Self::SymlinkedPath(p) => {
                write!(f, "refusing symlink or reparse point at {}", p.display())
            }
            Self::NotADirectory(p) => write!(f, "expected directory at {}", p.display()),
            Self::NotARegularFile(p) => write!(f, "expected regular file at {}", p.display()),
            Self::NoPreviousVersion => {
                f.write_str("no previous verified macOS version to roll back to")
            }
            Self::CorruptPreviousVersion { version, reason } => {
                write!(
                    f,
                    "previous macOS version `{version}` failed verification: {reason}"
                )
            }
            Self::SaveBackup(e) => write!(f, "pre-switch macOS save backup failed: {e}"),
        }
    }
}

impl std::error::Error for MacosInstallError {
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

impl From<MacosPackageError> for MacosInstallError {
    /// Wraps a `MacosPackageError` into `MacosInstallError::Package`.
    fn from(error: MacosPackageError) -> Self {
        Self::Package(error)
    }
}

impl From<MacosPathError> for MacosInstallError {
    /// Wraps a `MacosPathError` into `MacosInstallError::PathLayout`.
    fn from(error: MacosPathError) -> Self {
        Self::PathLayout(error)
    }
}

impl From<LinuxInstallError> for MacosInstallError {
    /// Wraps a `LinuxInstallError` version failure into `MacosInstallError::InvalidVersion`.
    fn from(error: LinuxInstallError) -> Self {
        Self::InvalidVersion(error)
    }
}

impl From<std::io::Error> for MacosInstallError {
    /// Wraps a standard I/O error into `MacosInstallError::Io`.
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

/// Options controlling a per-user macOS `.app` bundle installation or update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosInstallOptions {
    /// Per-user home directory (`~`).
    pub home_dir: PathBuf,
    /// When `true`, also mirrors the verified bundle to `<home>/Applications/OOT-Universal.app`.
    pub sync_applications_bundle: bool,
}

impl MacosInstallOptions {
    /// Creates default per-user macOS install options targeting `home_dir`.
    pub fn new(home_dir: impl Into<PathBuf>) -> Self {
        Self {
            home_dir: home_dir.into(),
            sync_applications_bundle: false,
        }
    }

    /// Enables or disables mirroring the active bundle to `~/Applications/OOT-Universal.app`.
    pub fn with_sync_applications_bundle(mut self, sync: bool) -> Self {
        self.sync_applications_bundle = sync;
        self
    }
}

/// Summary returned after installing or upgrading a macOS `.app` bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosInstallOutcome {
    /// Newly activated application version.
    pub installed_version: String,
    /// Retained previous version available for rollback, if any.
    pub previous_version: Option<String>,
    /// Versioned bundle directory `<install_root>/versions/<version>/OOT-Universal.app`.
    pub version_bundle: PathBuf,
    /// Active bundle directory `<install_root>/current/OOT-Universal.app`.
    pub active_bundle: PathBuf,
    /// Active launcher binary `<install_root>/current/OOT-Universal.app/Contents/MacOS/oot-universal`.
    pub active_launcher_bin: PathBuf,
    /// Verified pre-update save backup directory under `save-backups/`, if an M19 backup ran.
    pub save_backup_root: Option<PathBuf>,
}

/// Summary returned after rolling back a macOS installation to `previous_version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosRollbackOutcome {
    /// Restored active application version.
    pub active_version: String,
    /// Version that was active prior to rolling back.
    pub rolled_back_from: String,
    /// Active bundle directory `<install_root>/current/OOT-Universal.app`.
    pub active_bundle: PathBuf,
    /// Active launcher binary `<install_root>/current/OOT-Universal.app/Contents/MacOS/oot-universal`.
    pub active_launcher_bin: PathBuf,
    /// Verified pre-rollback save backup directory under `save-backups/`, if an M19 backup ran.
    pub save_backup_root: Option<PathBuf>,
}

/// Options controlling a per-user macOS uninstallation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosUninstallOptions {
    /// Per-user home directory (`~`).
    pub home_dir: PathBuf,
    /// When `true`, also purges `<app_support_dir>/builds`; user saves and settings are always kept.
    pub purge_builds: bool,
}

impl MacosUninstallOptions {
    /// Creates default per-user macOS uninstall options preserving `builds/`, saves, and settings.
    pub fn new(home_dir: impl Into<PathBuf>) -> Self {
        Self {
            home_dir: home_dir.into(),
            purge_builds: false,
        }
    }

    /// Configures whether `<app_support_dir>/builds` is removed during uninstall.
    pub fn with_purge_builds(mut self, purge_builds: bool) -> Self {
        self.purge_builds = purge_builds;
        self
    }
}

/// Summary of removed application/cache files and preserved user data after macOS uninstall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosUninstallOutcome {
    /// Sorted version labels removed from `<install_root>/versions`.
    pub removed_versions: Vec<String>,
    /// Whether `<install_root>/current` existed and was removed.
    pub removed_current_dir: bool,
    /// Whether `<install_root>/install-state.json` existed and was removed.
    pub removed_state_file: bool,
    /// Whether `<home>/Applications/OOT-Universal.app` existed and was removed.
    pub removed_applications_bundle: bool,
    /// Cached build paths removed when `purge_builds` was enabled.
    pub removed_builds: Vec<PathBuf>,
    /// Preserved user save directory (`<app_support_dir>/saves`).
    pub saves_dir: PathBuf,
    /// Preserved save-backups directory (`<app_support_dir>/save-backups`).
    pub save_backups_dir: PathBuf,
    /// Preserved settings file path (`<app_support_dir>/settings.json`).
    pub settings_file: PathBuf,
    /// Builds directory path (`<app_support_dir>/builds`).
    pub builds_dir: PathBuf,
}

/// Read-only inspection summary of a per-user macOS installation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MacosInstallStatus {
    /// Active installed version recorded in `install-state.json`, if present.
    pub active_version: Option<String>,
    /// Retained previous rollback version recorded in `install-state.json`, if present.
    pub previous_version: Option<String>,
    /// Sorted list of all recorded installed versions.
    pub installed_versions: Vec<String>,
    /// Active bundle path `<install_root>/current/OOT-Universal.app`.
    pub active_bundle: PathBuf,
    /// Active launcher binary path inside `current/OOT-Universal.app`.
    pub active_launcher_bin: PathBuf,
    /// `true` when `current/OOT-Universal.app` and its recorded digests verify cleanly.
    pub active_verified: bool,
}

/// Persisted JSON schema for `<install_root>/install-state.json` on macOS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacosInstallState {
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
    pub versions: BTreeMap<String, MacosVersionRecord>,
}

/// Recorded manifest and member digests for one installed macOS version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacosVersionRecord {
    /// Application version string.
    pub version: String,
    /// Lowercase hex SHA-256 of `Contents/Resources/package.manifest`.
    pub manifest_sha256: String,
    /// Sorted per-file size and SHA-256 records.
    pub files: Vec<MacosFileRecord>,
}

/// Recorded size and SHA-256 digest for one installed regular file inside a `.app` bundle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacosFileRecord {
    /// Canonical `/`-separated relative path inside the `.app` bundle.
    pub path: String,
    /// Exact file size in bytes.
    pub size: u64,
    /// Lowercase hex SHA-256 digest.
    pub sha256: String,
}

/// Checks that `path`, if present on disk, is a real directory (not a symlink or file).
fn check_real_dir_if_present(path: &Path) -> Result<(), MacosInstallError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            Err(MacosInstallError::SymlinkedPath(path.to_path_buf()))
        }
        Ok(meta) if !meta.is_dir() => Err(MacosInstallError::NotADirectory(path.to_path_buf())),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Checks that `path`, if present on disk, is a regular file (not a symlink or directory).
fn check_regular_file_if_present(path: &Path) -> Result<(), MacosInstallError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            Err(MacosInstallError::SymlinkedPath(path.to_path_buf()))
        }
        Ok(meta) if !meta.is_file() => Err(MacosInstallError::NotARegularFile(path.to_path_buf())),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Ensures `dir` exists as a real non-symlink directory, creating missing components.
fn ensure_real_dir_install(dir: &Path) -> Result<(), MacosInstallError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(MacosInstallError::SymlinkedPath(dir.to_path_buf()));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(MacosInstallError::NotADirectory(dir.to_path_buf()));
        }
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    if let Some(parent) = dir.parent() {
        if !parent.as_os_str().is_empty() && parent != dir {
            check_real_dir_if_present(parent)?;
        }
    }
    fs::create_dir_all(dir)?;
    let meta = fs::symlink_metadata(dir)?;
    if is_symlink_or_reparse(&meta) {
        return Err(MacosInstallError::SymlinkedPath(dir.to_path_buf()));
    }
    if !meta.is_dir() {
        return Err(MacosInstallError::NotADirectory(dir.to_path_buf()));
    }
    Ok(())
}

/// Recursively verifies that an existing directory tree contains no symlinks or reparse points.
fn check_tree_no_links_install(dir: &Path) -> Result<(), MacosInstallError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_symlink_or_reparse(&meta) {
            return Err(MacosInstallError::SymlinkedPath(path));
        }
        if meta.is_dir() {
            check_tree_no_links_install(&path)?;
        }
    }
    Ok(())
}

/// Pre-validates core macOS install and protected user paths against symlinks.
fn validate_layout_safety(layout: &MacosLayout) -> Result<(), MacosInstallError> {
    check_real_dir_if_present(&layout.app_support_dir)?;
    check_real_dir_if_present(&layout.install_root)?;
    check_real_dir_if_present(&layout.versions_dir())?;
    check_real_dir_if_present(&layout.current_dir())?;
    check_real_dir_if_present(&layout.current_bundle())?;
    check_regular_file_if_present(&layout.state_file())?;
    check_real_dir_if_present(&layout.saves_dir)?;
    check_real_dir_if_present(&layout.save_backups_dir)?;
    check_regular_file_if_present(&layout.settings_file)?;
    if let Some(apps_dir) = layout.applications_bundle.parent() {
        check_real_dir_if_present(apps_dir)?;
    }
    check_real_dir_if_present(&layout.applications_bundle)?;
    Ok(())
}

/// Converts a [`VerifiedMacosBundle`] into the persisted [`MacosVersionRecord`].
fn build_macos_version_record(bundle: &VerifiedMacosBundle) -> MacosVersionRecord {
    let files = bundle
        .members
        .values()
        .map(|m| MacosFileRecord {
            path: m.path.clone(),
            size: m.size,
            sha256: m.sha256.clone(),
        })
        .collect();
    MacosVersionRecord {
        version: bundle.app_version.clone(),
        manifest_sha256: bundle.manifest_sha256.clone(),
        files,
    }
}

/// Verifies that a [`VerifiedMacosBundle`] matches a stored [`MacosVersionRecord`] byte-for-byte.
fn bundle_matches_version_record(
    bundle: &VerifiedMacosBundle,
    record: &MacosVersionRecord,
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
fn read_macos_state_optional(
    state_path: &Path,
) -> Result<Option<MacosInstallState>, MacosInstallError> {
    match fs::symlink_metadata(state_path) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(MacosInstallError::SymlinkedPath(state_path.to_path_buf()));
        }
        Ok(meta) if !meta.is_file() => {
            return Err(MacosInstallError::NotARegularFile(state_path.to_path_buf()));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }

    let bytes = read_regular_bounded(state_path, MAX_MACOS_STATE_BYTES).map_err(|_| {
        MacosInstallError::InvalidState("install-state.json is unreadable or oversized")
    })?;
    let state: MacosInstallState = serde_json::from_slice(&bytes)
        .map_err(|_| MacosInstallError::InvalidState("install-state.json is not valid JSON"))?;
    if state.format_version != MACOS_STATE_FORMAT_VERSION {
        return Err(MacosInstallError::InvalidState(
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
            return Err(MacosInstallError::InvalidState(
                "corrupt version record in install-state.json",
            ));
        }
        for file in &rec.files {
            if !is_safe_relative_ascii_path(&file.path) || !is_lower_hex_sha256(&file.sha256) {
                return Err(MacosInstallError::InvalidState(
                    "corrupt file digest entry in install-state.json",
                ));
            }
        }
    }
    Ok(Some(state))
}

/// Serializes `state` as pretty JSON and writes it atomically via temp file + rename.
fn write_macos_state_atomic(
    state_path: &Path,
    state: &MacosInstallState,
) -> Result<(), MacosInstallError> {
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|_| MacosInstallError::InvalidState("failed to serialize install-state.json"))?;
    write_atomic_regular(state_path, &bytes, 0o644)?;
    Ok(())
}

/// Stages all verified members and `package.manifest` from `bundle` into a fresh `stage_bundle_dir`.
fn stage_verified_bundle_copy(
    stage_bundle_dir: &Path,
    bundle: &VerifiedMacosBundle,
) -> Result<(), MacosInstallError> {
    fs::create_dir(stage_bundle_dir)?;
    let write_res = (|| -> Result<(), MacosPackageError> {
        create_required_bundle_dirs(stage_bundle_dir)?;
        for member in bundle.members.values() {
            let mode = if member.path.starts_with("Contents/MacOS/") {
                0o755
            } else {
                0o644
            };
            write_staged_bundle_file(stage_bundle_dir, &member.path, &member.bytes, mode)?;
        }
        write_staged_bundle_file(
            stage_bundle_dir,
            MACOS_MANIFEST_MEMBER,
            &bundle.manifest_bytes,
            0o644,
        )?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_dir_all(stage_bundle_dir);
        return Err(err.into());
    }
    Ok(())
}

/// Stages a wrapper directory containing `OOT-Universal.app` inside `stage_dir`.
fn stage_wrapper_with_bundle(
    stage_dir: &Path,
    bundle: &VerifiedMacosBundle,
) -> Result<(), MacosInstallError> {
    fs::create_dir(stage_dir)?;
    let inner = stage_dir.join(MACOS_APP_BUNDLE_NAME);
    if let Err(err) = stage_verified_bundle_copy(&inner, bundle) {
        let _ = fs::remove_dir_all(stage_dir);
        return Err(err);
    }
    Ok(())
}

/// Recursively inspects `saves_dir` without following symlinks to determine whether it contains
/// at least one regular save file (or a forbidden non-regular entry that `oot_saves` must reject).
fn saves_tree_needs_backup(
    dir: &Path,
    depth: usize,
    seen: &mut usize,
) -> Result<bool, MacosInstallError> {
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
            return Err(MacosInstallError::SaveBackup(
                oot_saves::BackupError::Unsupported {
                    path: path.display().to_string(),
                    kind: "symlink or reparse point",
                },
            ));
        }
        let ft = meta.file_type();
        if ft.is_file() {
            return Ok(true);
        }
        if ft.is_dir() {
            if saves_tree_needs_backup(&path, depth + 1, seen)? {
                return Ok(true);
            }
        } else {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Returns `true` when `saves_dir` exists and contains at least one regular save file.
fn saves_dir_requires_m19_backup(saves_dir: &Path) -> Result<bool, MacosInstallError> {
    match fs::symlink_metadata(saves_dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            Err(MacosInstallError::SymlinkedPath(saves_dir.to_path_buf()))
        }
        Ok(meta) if !meta.is_dir() => {
            Err(MacosInstallError::NotADirectory(saves_dir.to_path_buf()))
        }
        Ok(_) => {
            let mut seen = 0usize;
            saves_tree_needs_backup(saves_dir, 1, &mut seen)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Executes `op` behind [`oot_saves::run_after_verified_backup`] whenever `saves_dir` exists and
/// holds at least one regular save file (SPEC M19).
fn gate_with_macos_save_backup<T>(
    layout: &MacosLayout,
    op: impl FnOnce() -> Result<T, MacosInstallError>,
) -> Result<(T, Option<PathBuf>), MacosInstallError> {
    if !saves_dir_requires_m19_backup(&layout.saves_dir)? {
        return Ok((op()?, None));
    }
    ensure_real_dir_install(&layout.app_support_dir)?;
    ensure_real_dir_install(&layout.save_backups_dir)?;

    match oot_saves::run_after_verified_backup(
        &layout.saves_dir,
        &layout.save_backups_dir,
        &oot_saves::BackupLimits::default(),
        op,
    ) {
        Ok(success) => Ok((success.value, Some(success.backup_root))),
        Err(oot_saves::UpdateError::Backup(err)) => Err(MacosInstallError::SaveBackup(err)),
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

/// Verifies `bundle_dir` and installs or upgrades it per-user under `options.home_dir`, gating
/// updates on a verified M19 save backup when user saves are present.
pub fn install_macos(
    options: &MacosInstallOptions,
    bundle_dir: &Path,
) -> Result<MacosInstallOutcome, MacosInstallError> {
    let verified = verify_macos_app_bundle(bundle_dir)?;
    install_verified_macos_bundle(options, &verified)
}

/// Installs or upgrades an already verified macOS `.app` bundle under `options.home_dir`.
pub fn install_verified_macos_bundle(
    options: &MacosInstallOptions,
    bundle: &VerifiedMacosBundle,
) -> Result<MacosInstallOutcome, MacosInstallError> {
    validate_version(&bundle.app_version)?;
    let layout = resolve_macos_layout(&options.home_dir)?;
    validate_layout_safety(&layout)?;

    ensure_real_dir_install(&layout.app_support_dir)?;
    ensure_real_dir_install(&layout.install_root)?;
    ensure_real_dir_install(&layout.versions_dir())?;

    let state_file = layout.state_file();
    let current_dir = layout.current_dir();
    let existing_state = read_macos_state_optional(&state_file)?;
    let had_current = fs::symlink_metadata(&current_dir).is_ok();
    if had_current {
        check_real_dir_if_present(&current_dir)?;
        check_tree_no_links_install(&current_dir)?;
    }

    let target_version_dir = layout.version_dir(&bundle.app_version);
    let had_target_version = match fs::symlink_metadata(&target_version_dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(MacosInstallError::SymlinkedPath(target_version_dir));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(MacosInstallError::NotADirectory(target_version_dir));
        }
        Ok(_) => {
            check_tree_no_links_install(&target_version_dir)?;
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };

    let seq = MACOS_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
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

    stage_wrapper_with_bundle(&version_stage_dir, bundle)?;
    if let Err(err) = stage_wrapper_with_bundle(&current_stage_dir, bundle) {
        let _ = fs::remove_dir_all(&version_stage_dir);
        return Err(err);
    }

    let apps_sync = if options.sync_applications_bundle {
        let apps_parent = layout
            .applications_bundle
            .parent()
            .ok_or_else(|| MacosInstallError::NotADirectory(layout.applications_bundle.clone()))?;
        ensure_real_dir_install(apps_parent)?;
        let had_apps = fs::symlink_metadata(&layout.applications_bundle).is_ok();
        if had_apps {
            check_real_dir_if_present(&layout.applications_bundle)?;
            check_tree_no_links_install(&layout.applications_bundle)?;
        }
        let apps_stage = apps_parent.join(format!(".oot-app-stage-{pid}-{seq}"));
        let apps_prev = apps_parent.join(format!(".oot-app-prev-{pid}-{seq}"));
        if let Err(err) = stage_verified_bundle_copy(&apps_stage, bundle) {
            let _ = fs::remove_dir_all(&version_stage_dir);
            let _ = fs::remove_dir_all(&current_stage_dir);
            return Err(err);
        }
        Some((apps_stage, apps_prev, had_apps))
    } else {
        None
    };

    let previous_active = existing_state.as_ref().map(|s| s.active_version.clone());
    let mut new_state = existing_state.clone().unwrap_or_else(|| MacosInstallState {
        format_version: MACOS_STATE_FORMAT_VERSION,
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
        build_macos_version_record(bundle),
    );

    let is_update = existing_state.is_some() || had_current;
    let commit_switch = || -> Result<(), MacosInstallError> {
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

        if let Some((ref apps_stage, ref apps_prev, had_apps)) = apps_sync {
            if had_apps {
                if let Err(err) = fs::rename(&layout.applications_bundle, apps_prev) {
                    restore_swapped_dir(&current_dir, &current_prev_dir, had_current);
                    restore_swapped_dir(&target_version_dir, &version_prev_dir, had_target_version);
                    return Err(err.into());
                }
            }
            if let Err(err) = fs::rename(apps_stage, &layout.applications_bundle) {
                if had_apps {
                    let _ = fs::rename(apps_prev, &layout.applications_bundle);
                }
                restore_swapped_dir(&current_dir, &current_prev_dir, had_current);
                restore_swapped_dir(&target_version_dir, &version_prev_dir, had_target_version);
                return Err(err.into());
            }
        }

        if let Err(err) = write_macos_state_atomic(&state_file, &new_state) {
            if let Some((_, ref apps_prev, had_apps)) = apps_sync {
                restore_swapped_dir(&layout.applications_bundle, apps_prev, had_apps);
            }
            restore_swapped_dir(&current_dir, &current_prev_dir, had_current);
            restore_swapped_dir(&target_version_dir, &version_prev_dir, had_target_version);
            return Err(err);
        }

        if let Some((_, ref apps_prev, had_apps)) = apps_sync {
            if had_apps {
                let _ = fs::remove_dir_all(apps_prev);
            }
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
        gate_with_macos_save_backup(&layout, commit_switch)
    } else {
        commit_switch().map(|()| ((), None))
    };

    let ((), save_backup_root) = match switch_res {
        Ok(ok) => ok,
        Err(err) => {
            let _ = fs::remove_dir_all(&version_stage_dir);
            let _ = fs::remove_dir_all(&current_stage_dir);
            if let Some((apps_stage, _, _)) = apps_sync {
                let _ = fs::remove_dir_all(apps_stage);
            }
            return Err(err);
        }
    };

    let active_bundle = layout.current_bundle();
    let active_launcher_bin = active_bundle.join(MACOS_LAUNCHER_MEMBER);

    Ok(MacosInstallOutcome {
        installed_version: bundle.app_version.clone(),
        previous_version: new_state.previous_version,
        version_bundle: layout.version_bundle(&bundle.app_version),
        active_bundle,
        active_launcher_bin,
        save_backup_root,
    })
}

/// Atomically rolls a per-user macOS installation back to `previous_version` after re-verifying
/// `<install_root>/versions/<previous_version>/OOT-Universal.app`, cross-checking digests in
/// `install-state.json`, and gating the switch on a verified M19 save backup when user saves exist.
pub fn rollback_macos(home_dir: &Path) -> Result<MacosRollbackOutcome, MacosInstallError> {
    let layout = resolve_macos_layout(home_dir)?;
    validate_layout_safety(&layout)?;

    let state_file = layout.state_file();
    let mut state =
        read_macos_state_optional(&state_file)?.ok_or(MacosInstallError::NoPreviousVersion)?;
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
            .ok_or(MacosInstallError::NoPreviousVersion)?,
    };
    let rolled_back_from = state.active_version.clone();

    let record =
        state
            .versions
            .get(&previous)
            .ok_or_else(|| MacosInstallError::CorruptPreviousVersion {
                version: previous.clone(),
                reason: "previous version has no recorded digests in install-state.json".to_owned(),
            })?;

    let prev_bundle_dir = layout.version_bundle(&previous);
    let verified_prev = verify_macos_app_bundle(&prev_bundle_dir).map_err(|err| {
        MacosInstallError::CorruptPreviousVersion {
            version: previous.clone(),
            reason: err.to_string(),
        }
    })?;
    if !bundle_matches_version_record(&verified_prev, record) {
        return Err(MacosInstallError::CorruptPreviousVersion {
            version: previous,
            reason: "verified bundle files do not match digests recorded in install-state.json"
                .to_owned(),
        });
    }

    let current_dir = layout.current_dir();
    let had_current = fs::symlink_metadata(&current_dir).is_ok();
    if had_current {
        check_real_dir_if_present(&current_dir)?;
        check_tree_no_links_install(&current_dir)?;
    }

    let seq = MACOS_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let current_stage_dir = layout
        .install_root
        .join(format!(".current-stage-{pid}-{seq}"));
    let current_prev_dir = layout
        .install_root
        .join(format!(".current-prev-{pid}-{seq}"));

    stage_wrapper_with_bundle(&current_stage_dir, &verified_prev)?;

    // Also update `~/Applications/OOT-Universal.app` if it was previously synced.
    let apps_sync = if fs::symlink_metadata(&layout.applications_bundle).is_ok() {
        check_real_dir_if_present(&layout.applications_bundle)?;
        check_tree_no_links_install(&layout.applications_bundle)?;
        let apps_parent = layout
            .applications_bundle
            .parent()
            .ok_or_else(|| MacosInstallError::NotADirectory(layout.applications_bundle.clone()))?;
        let apps_stage = apps_parent.join(format!(".oot-app-stage-{pid}-{seq}"));
        let apps_prev = apps_parent.join(format!(".oot-app-prev-{pid}-{seq}"));
        if let Err(err) = stage_verified_bundle_copy(&apps_stage, &verified_prev) {
            let _ = fs::remove_dir_all(&current_stage_dir);
            return Err(err);
        }
        Some((apps_stage, apps_prev))
    } else {
        None
    };

    state.active_version = previous.clone();
    state.previous_version = state.history.last().cloned();

    let switch_res = gate_with_macos_save_backup(&layout, || {
        if had_current {
            fs::rename(&current_dir, &current_prev_dir)?;
        }
        if let Err(err) = fs::rename(&current_stage_dir, &current_dir) {
            if had_current {
                let _ = fs::rename(&current_prev_dir, &current_dir);
            }
            return Err(err.into());
        }
        if let Some((ref apps_stage, ref apps_prev)) = apps_sync {
            if let Err(err) = fs::rename(&layout.applications_bundle, apps_prev) {
                restore_swapped_dir(&current_dir, &current_prev_dir, had_current);
                return Err(err.into());
            }
            if let Err(err) = fs::rename(apps_stage, &layout.applications_bundle) {
                let _ = fs::rename(apps_prev, &layout.applications_bundle);
                restore_swapped_dir(&current_dir, &current_prev_dir, had_current);
                return Err(err.into());
            }
        }
        if let Err(err) = write_macos_state_atomic(&state_file, &state) {
            if let Some((_, ref apps_prev)) = apps_sync {
                restore_swapped_dir(&layout.applications_bundle, apps_prev, true);
            }
            restore_swapped_dir(&current_dir, &current_prev_dir, had_current);
            return Err(err);
        }
        if let Some((_, ref apps_prev)) = apps_sync {
            let _ = fs::remove_dir_all(apps_prev);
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
            if let Some((apps_stage, _)) = apps_sync {
                let _ = fs::remove_dir_all(apps_stage);
            }
            return Err(err);
        }
    };

    let active_bundle = layout.current_bundle();
    let active_launcher_bin = active_bundle.join(MACOS_LAUNCHER_MEMBER);

    Ok(MacosRollbackOutcome {
        active_version: previous,
        rolled_back_from,
        active_bundle,
        active_launcher_bin,
        save_backup_root,
    })
}

/// Inspects the current per-user macOS installation status and verifies
/// `<install_root>/current/OOT-Universal.app` without mutating the filesystem.
pub fn status_macos(home_dir: &Path) -> Result<MacosInstallStatus, MacosInstallError> {
    let layout = resolve_macos_layout(home_dir)?;
    validate_layout_safety(&layout)?;

    let state = read_macos_state_optional(&layout.state_file())?;
    let active_bundle = layout.current_bundle();
    let active_launcher_bin = active_bundle.join(MACOS_LAUNCHER_MEMBER);

    let Some(state) = state else {
        return Ok(MacosInstallStatus {
            active_version: None,
            previous_version: None,
            installed_versions: Vec::new(),
            active_bundle,
            active_launcher_bin,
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
        verify_macos_app_bundle(&active_bundle),
    ) {
        (Some(record), Ok(verified)) => {
            bundle_matches_version_record(&verified, record)
                && fs::symlink_metadata(&active_launcher_bin)
                    .map(|m| !is_symlink_or_reparse(&m) && m.is_file())
                    .unwrap_or(false)
        }
        _ => false,
    };

    Ok(MacosInstallStatus {
        active_version: Some(state.active_version),
        previous_version,
        installed_versions,
        active_bundle,
        active_launcher_bin,
        active_verified,
    })
}

/// Removes `<install_root>/current`, `<install_root>/versions`, `install-state.json`, any mirrored
/// `~/Applications/OOT-Universal.app`, and optionally `builds/` when `options.purge_builds == true`,
/// while strictly preserving `saves/`, `save-backups/`, and `settings.json`.
pub fn uninstall_macos(
    options: &MacosUninstallOptions,
) -> Result<MacosUninstallOutcome, MacosInstallError> {
    let layout = resolve_macos_layout(&options.home_dir)?;
    validate_layout_safety(&layout)?;

    let current_dir = layout.current_dir();
    let versions_dir = layout.versions_dir();
    let state_file = layout.state_file();

    if fs::symlink_metadata(&current_dir).is_ok() {
        check_tree_no_links_install(&current_dir)?;
    }
    if fs::symlink_metadata(&versions_dir).is_ok() {
        check_tree_no_links_install(&versions_dir)?;
    }
    if fs::symlink_metadata(&layout.applications_bundle).is_ok() {
        check_tree_no_links_install(&layout.applications_bundle)?;
    }
    if options.purge_builds {
        check_real_dir_if_present(&layout.builds_dir)?;
        if fs::symlink_metadata(&layout.builds_dir).is_ok() {
            check_tree_no_links_install(&layout.builds_dir)?;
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

    let removed_applications_bundle = match fs::symlink_metadata(&layout.applications_bundle) {
        Ok(_) => {
            fs::remove_dir_all(&layout.applications_bundle)?;
            true
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };

    let removed_versions = remove_macos_versions_dir(&versions_dir)?;
    cleanup_macos_install_temps(&layout.install_root)?;
    remove_empty_dir_ignore_missing(&layout.install_root)?;

    let mut removed_builds = Vec::new();
    if options.purge_builds {
        purge_macos_builds_dir(&layout.builds_dir, &mut removed_builds)?;
        removed_builds.sort();
    }

    Ok(MacosUninstallOutcome {
        removed_versions,
        removed_current_dir,
        removed_state_file,
        removed_applications_bundle,
        removed_builds,
        saves_dir: layout.saves_dir,
        save_backups_dir: layout.save_backups_dir,
        settings_file: layout.settings_file,
        builds_dir: layout.builds_dir,
    })
}

/// Removes `<install_root>/versions` and returns the sorted list of valid version labels removed.
fn remove_macos_versions_dir(versions_dir: &Path) -> Result<Vec<String>, MacosInstallError> {
    match fs::symlink_metadata(versions_dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(MacosInstallError::SymlinkedPath(versions_dir.to_path_buf()));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(MacosInstallError::NotADirectory(versions_dir.to_path_buf()));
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
fn cleanup_macos_install_temps(install_root: &Path) -> Result<(), MacosInstallError> {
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
            check_tree_no_links_install(&path)?;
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

/// Removes all entries inside `<app_support_dir>/builds` and removes the directory itself.
fn purge_macos_builds_dir(
    builds_dir: &Path,
    removed: &mut Vec<PathBuf>,
) -> Result<(), MacosInstallError> {
    match fs::symlink_metadata(builds_dir) {
        Ok(meta) if is_symlink_or_reparse(&meta) => {
            return Err(MacosInstallError::SymlinkedPath(builds_dir.to_path_buf()));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(MacosInstallError::NotADirectory(builds_dir.to_path_buf()));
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
            return Err(MacosInstallError::SymlinkedPath(path));
        }
        if meta.is_dir() {
            check_tree_no_links_install(&path)?;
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
fn remove_empty_dir_ignore_missing(dir: &Path) -> Result<(), MacosInstallError> {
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
