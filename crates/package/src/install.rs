// SPDX-License-Identifier: GPL-3.0-only
//! Per-user Linux install, update, and atomic rollback engine.

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use oot_platform_support::desktop_entry::{install_desktop_entry, DesktopEntryError};
use oot_platform_support::linux_install::{
    activate_version, current_version, validate_version, LinuxInstallError, LinuxInstallLayout,
    APP_DIR_NAME, ICON_SIZES,
};
use oot_platform_support::linux_paths::resolve_linux_save_root;
use oot_steam::AUTHORED_HICOLOR_ICONS;
use serde::{Deserialize, Serialize};

use crate::fs_util::{
    check_real_dir_if_present, ensure_real_dir_create, is_link_like, is_safe_relative_ascii_path,
    read_regular_bounded, write_atomic_regular, DirCheckFailure,
};
use crate::{
    icon_member_path, sha256_hex, PackageError, VerifiedPackage, EMBEDDED_NOTICE, LAUNCHER_MEMBER,
    MANIFEST_MEMBER, MAX_ARCHIVE_BYTES, MAX_MANIFEST_BYTES, NOTICE_MEMBER,
};

const STATE_FORMAT_VERSION: u32 = 1;
const MAX_STATE_BYTES: usize = 1024 * 1024;
static STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum InstallError {
    Package(PackageError),
    Layout(LinuxInstallError),
    Desktop(DesktopEntryError),
    Io(std::io::Error),
    InvalidState(&'static str),
    SymlinkedPath(PathBuf),
    NotADirectory(PathBuf),
    NoPreviousVersion,
    CorruptPreviousVersion {
        version: String,
        reason: &'static str,
    },
    SaveBackup(oot_saves::BackupError),
}

impl fmt::Display for InstallError {
    /// Formats a human-readable install or rollback failure message.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Package(e) => write!(f, "{e}"),
            Self::Layout(e) => write!(f, "{e}"),
            Self::Desktop(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "install I/O error: {e}"),
            Self::InvalidState(reason) => write!(f, "invalid install state: {reason}"),
            Self::SymlinkedPath(path) => {
                write!(f, "refusing symlinked install path {}", path.display())
            }
            Self::NotADirectory(path) => write!(f, "expected directory at {}", path.display()),
            Self::NoPreviousVersion => f.write_str("no previous verified version to roll back to"),
            Self::CorruptPreviousVersion { version, reason } => {
                write!(
                    f,
                    "previous version `{version}` failed verification: {reason}"
                )
            }
            Self::SaveBackup(e) => write!(f, "pre-switch save backup failed: {e}"),
        }
    }
}

impl std::error::Error for InstallError {
    /// Returns the underlying package, layout, desktop, or I/O error if wrapped.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Package(e) => Some(e),
            Self::Layout(e) => Some(e),
            Self::Desktop(e) => Some(e),
            Self::Io(e) => Some(e),
            Self::SaveBackup(e) => Some(e),
            _ => None,
        }
    }
}

impl From<PackageError> for InstallError {
    /// Wraps a `PackageError` in `InstallError::Package`.
    fn from(e: PackageError) -> Self {
        Self::Package(e)
    }
}

impl From<LinuxInstallError> for InstallError {
    /// Wraps a `LinuxInstallError` in `InstallError::Layout`.
    fn from(e: LinuxInstallError) -> Self {
        Self::Layout(e)
    }
}

impl From<DesktopEntryError> for InstallError {
    /// Wraps a `DesktopEntryError` in `InstallError::Desktop`.
    fn from(e: DesktopEntryError) -> Self {
        Self::Desktop(e)
    }
}

impl From<std::io::Error> for InstallError {
    /// Wraps a standard I/O error in `InstallError::Io`.
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOutcome {
    pub installed_version: String,
    pub previous_version: Option<String>,
    pub version_dir: PathBuf,
    pub exec_path: String,
    pub desktop_files: Vec<PathBuf>,
    pub save_backup: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackOutcome {
    pub active_version: String,
    pub rolled_back_from: String,
    pub exec_path: String,
    pub save_backup: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallStatus {
    pub active_version: Option<String>,
    pub previous_version: Option<String>,
    pub installed_versions: Vec<String>,
    pub exec_path: String,
    pub desktop_entry_present: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct InstallState {
    format_version: u32,
    active_version: String,
    history: Vec<String>,
    versions: BTreeMap<String, InstalledVersionRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct InstalledVersionRecord {
    version: String,
    manifest_sha256: String,
    files: Vec<InstalledFileRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct InstalledFileRecord {
    path: String,
    mode: u32,
    size: u64,
    sha256: String,
}

/// Verifies an on-disk package archive (without executing it) and installs or
/// updates into `layout`.
pub fn install_package_file(
    layout: &LinuxInstallLayout,
    archive: &Path,
) -> Result<InstallOutcome, InstallError> {
    let verified = crate::verify_package_file(archive)?;
    install_verified_package(layout, &verified)
}

/// Installs or updates a previously verified package into `layout`.
pub fn install_verified_package(
    layout: &LinuxInstallLayout,
    package: &VerifiedPackage,
) -> Result<InstallOutcome, InstallError> {
    install_verified_package_with_state_writer(layout, package, write_state_atomic)
}

/// Stages `package` into a hidden directory, swaps it into place (backing up any existing
/// version directory), flips the `current` symlink, persists install state via `write_state`,
/// and writes desktop/icon entries, rolling back on any failure.
fn install_verified_package_with_state_writer<F>(
    layout: &LinuxInstallLayout,
    package: &VerifiedPackage,
    write_state: F,
) -> Result<InstallOutcome, InstallError>
where
    F: FnOnce(&Path, &InstallState) -> Result<(), InstallError>,
{
    validate_version(&package.app_version)?;
    ensure_install_dirs(layout)?;
    check_current_link_usable(layout)?;

    let existing_state = read_state_optional(layout.state_file())?;
    let previous_active = match &existing_state {
        Some(state) => Some(state.active_version.clone()),
        None => current_version(layout)?,
    };

    let target_dir = layout.version_dir(&package.app_version)?;
    // Use PID + monotonic sequence for per-attempt staging/backup directories under `versions/`.
    let seq = STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging_dir = layout.versions_dir().join(format!(
        ".staging-{}-{}-{seq}",
        package.app_version,
        std::process::id()
    ));
    let backup_dir = layout.versions_dir().join(format!(
        ".backup-{}-{}-{seq}",
        package.app_version,
        std::process::id()
    ));

    if let Err(err) = stage_package_tree(&staging_dir, package) {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(err);
    }

    // Fail before mutating `target_dir` if a desktop or icon destination is a directory.
    if let Err(err) = check_desktop_targets_replaceable(layout) {
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(err);
    }

    // Reject symlinks or regular files at `target_dir` before moving any existing install aside.
    let had_target = match fs::symlink_metadata(&target_dir) {
        Ok(meta) if is_link_like(&meta) => {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(InstallError::SymlinkedPath(target_dir));
        }
        Ok(meta) if !meta.is_dir() => {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(InstallError::NotADirectory(target_dir));
        }
        Ok(_) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(e.into());
        }
    };

    let mut state = existing_state.clone().unwrap_or_else(|| InstallState {
        format_version: STATE_FORMAT_VERSION,
        active_version: package.app_version.clone(),
        history: Vec::new(),
        versions: BTreeMap::new(),
    });
    if let Some(prev) = &previous_active {
        if prev != &package.app_version {
            state.history.push(prev.clone());
        }
    }
    state.active_version = package.app_version.clone();
    state
        .versions
        .insert(package.app_version.clone(), build_version_record(package));

    let is_update = previous_active.is_some();
    let switch_and_commit = || -> Result<Vec<PathBuf>, InstallError> {
        if had_target {
            if let Err(err) = fs::rename(&target_dir, &backup_dir) {
                return Err(err.into());
            }
        }

        if let Err(err) = fs::rename(&staging_dir, &target_dir) {
            if had_target {
                let _ = fs::rename(&backup_dir, &target_dir);
            }
            return Err(err.into());
        }

        if let Err(err) = activate_version(layout, &package.app_version) {
            restore_target_dir(&target_dir, &backup_dir, had_target);
            return Err(err.into());
        }

        if let Err(err) = write_state(layout.state_file(), &state) {
            rollback_activation_and_target(
                layout,
                previous_active.as_deref(),
                &target_dir,
                &backup_dir,
                had_target,
            );
            return Err(err);
        }

        let pkg_icons = package.icons();
        let icon_refs: Vec<(u32, &[u8])> = if pkg_icons.is_empty() {
            AUTHORED_HICOLOR_ICONS.to_vec()
        } else {
            pkg_icons
        };
        let desktop_files = match install_desktop_entry(layout, &icon_refs) {
            Ok(files) => files,
            Err(err) => {
                match &existing_state {
                    Some(prev_state) => {
                        let _ = write_state_atomic(layout.state_file(), prev_state);
                    }
                    None => {
                        let _ = fs::remove_file(layout.state_file());
                    }
                }
                rollback_activation_and_target(
                    layout,
                    previous_active.as_deref(),
                    &target_dir,
                    &backup_dir,
                    had_target,
                );
                return Err(err.into());
            }
        };

        if had_target {
            let _ = fs::remove_dir_all(&backup_dir);
        }
        Ok(desktop_files)
    };

    let switch_result = if is_update {
        gate_with_save_backup(layout, switch_and_commit)
    } else {
        switch_and_commit().map(|desktop_files| (desktop_files, None))
    };

    let (desktop_files, save_backup) = match switch_result {
        Ok(res) => res,
        Err(err) => {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(err);
        }
    };

    let reported_previous = state.history.last().cloned();
    Ok(InstallOutcome {
        installed_version: package.app_version.clone(),
        previous_version: reported_previous,
        version_dir: target_dir,
        exec_path: layout.exec_path().to_owned(),
        desktop_files,
        save_backup,
    })
}

/// Pre-checks that `.desktop` and hicolor icon destination paths are not directories so
/// desktop integration will not fail after activating a version.
fn check_desktop_targets_replaceable(layout: &LinuxInstallLayout) -> Result<(), InstallError> {
    let mut paths = vec![layout.desktop_file().to_path_buf()];
    for size in ICON_SIZES {
        paths.push(layout.icon_path(size)?);
    }
    for path in paths {
        match fs::symlink_metadata(&path) {
            Ok(meta) if meta.is_dir() => {
                return Err(DesktopEntryError::NotARegularFile(path).into());
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Best-effort cleanup/restore of `target_dir` from `backup_dir` during a failed install.
fn restore_target_dir(target_dir: &Path, backup_dir: &Path, had_target: bool) {
    if had_target {
        let _ = fs::remove_dir_all(target_dir);
        let _ = fs::rename(backup_dir, target_dir);
    } else {
        let _ = fs::remove_dir_all(target_dir);
    }
}

/// Best-effort rollback of both the `current` symlink and `target_dir` after state or desktop
/// installation fails.
fn rollback_activation_and_target(
    layout: &LinuxInstallLayout,
    previous_active: Option<&str>,
    target_dir: &Path,
    backup_dir: &Path,
    had_target: bool,
) {
    if had_target {
        restore_target_dir(target_dir, backup_dir, true);
    }
    match previous_active {
        Some(prev) => {
            let _ = activate_version(layout, prev);
        }
        None => {
            let _ = fs::remove_file(layout.current_link());
        }
    }
    if !had_target {
        let _ = fs::remove_dir_all(target_dir);
    }
}

/// Atomically rolls `current` back to the previous verified version recorded in
/// `install-state.json`. Refuses if there is no previous version or if the
/// previous version directory fails on-disk verification.
pub fn rollback_version(layout: &LinuxInstallLayout) -> Result<RollbackOutcome, InstallError> {
    check_real_dir_if_present(layout.data_home())?;
    if let Some(oot_dir) = layout.app_root().parent() {
        check_real_dir_if_present(oot_dir)?;
    }
    check_real_dir_if_present(layout.app_root())?;
    check_real_dir_if_present(layout.versions_dir())?;
    check_current_link_usable(layout)?;

    let mut state =
        read_state_optional(layout.state_file())?.ok_or(InstallError::NoPreviousVersion)?;
    let previous = state.history.pop().ok_or(InstallError::NoPreviousVersion)?;
    let rolled_back_from = state.active_version.clone();

    let record =
        state
            .versions
            .get(&previous)
            .ok_or_else(|| InstallError::CorruptPreviousVersion {
                version: previous.clone(),
                reason: "previous version has no recorded manifest",
            })?;

    let prev_dir = layout.version_dir(&previous)?;
    verify_installed_version_dir(&prev_dir, record)?;

    let loaded_icons = load_version_icons(&prev_dir);
    let icon_refs: Vec<(u32, &[u8])> = if loaded_icons.is_empty() {
        AUTHORED_HICOLOR_ICONS.to_vec()
    } else {
        loaded_icons
            .iter()
            .map(|(size, bytes)| (*size, bytes.as_slice()))
            .collect()
    };
    state.active_version = previous.clone();
    let ((), save_backup) = gate_with_save_backup(layout, || {
        install_desktop_entry(layout, &icon_refs)?;
        activate_version(layout, &previous)?;
        write_state_atomic(layout.state_file(), &state)?;
        Ok(())
    })?;

    Ok(RollbackOutcome {
        active_version: previous,
        rolled_back_from,
        exec_path: layout.exec_path().to_owned(),
        save_backup,
    })
}

/// Returns `true` when `dir` exists as a non-symlink directory containing at least one entry.
fn dir_has_entries(dir: &Path) -> Result<bool, InstallError> {
    match fs::symlink_metadata(dir) {
        Ok(meta) if is_link_like(&meta) => Err(InstallError::SymlinkedPath(dir.to_path_buf())),
        Ok(meta) if !meta.is_dir() => Err(InstallError::NotADirectory(dir.to_path_buf())),
        Ok(_) => Ok(fs::read_dir(dir)?.next().is_some()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Gates a version switch on a verified save backup when `saves/` is present
/// and non-empty (SPEC M19).
fn gate_with_save_backup<T>(
    layout: &LinuxInstallLayout,
    op: impl FnOnce() -> Result<T, InstallError>,
) -> Result<(T, Option<PathBuf>), InstallError> {
    check_real_dir_if_present(layout.data_home())?;
    let oot_dir = layout.data_home().join(APP_DIR_NAME);
    check_real_dir_if_present(&oot_dir)?;
    let saves_dir = resolve_linux_save_root(Some(layout.data_home().as_os_str()), None)
        .map_err(LinuxInstallError::DataHome)?;
    if !dir_has_entries(&saves_dir)? {
        return Ok((op()?, None));
    }
    ensure_real_dir_create(&oot_dir)?;
    let backups_dir = oot_dir.join("save-backups");
    ensure_real_dir_create(&backups_dir)?;
    match oot_saves::run_after_verified_backup(
        &saves_dir,
        &backups_dir,
        &oot_saves::BackupLimits::default(),
        op,
    ) {
        Ok(success) => Ok((success.value, Some(success.backup_root))),
        Err(oot_saves::UpdateError::Backup(err)) => Err(InstallError::SaveBackup(err)),
        Err(oot_saves::UpdateError::Update { error, .. }) => Err(error),
    }
}

/// Reads the current installation status without modifying the filesystem.
pub fn read_install_status(layout: &LinuxInstallLayout) -> Result<InstallStatus, InstallError> {
    let active_version = current_version(layout)?;
    let state = read_state_optional(layout.state_file())?;
    let previous_version = state.as_ref().and_then(|s| s.history.last().cloned());
    let installed_versions = match state {
        Some(s) => s.versions.keys().cloned().collect(),
        None => Vec::new(),
    };
    let desktop_entry_present = fs::symlink_metadata(layout.desktop_file())
        .map(|m| !is_link_like(&m) && m.is_file())
        .unwrap_or(false);
    Ok(InstallStatus {
        active_version,
        previous_version,
        installed_versions,
        exec_path: layout.exec_path().to_owned(),
        desktop_entry_present,
    })
}

impl From<DirCheckFailure> for InstallError {
    /// Maps a directory safety-check failure into the corresponding `InstallError`.
    fn from(e: DirCheckFailure) -> Self {
        match e {
            DirCheckFailure::Symlink(p) => Self::SymlinkedPath(p),
            DirCheckFailure::NotDir(p) => Self::NotADirectory(p),
            DirCheckFailure::Io(e) => Self::Io(e),
        }
    }
}

/// Ensures the parent app directory, `app_root`, and `versions/` exist as real directories.
fn ensure_install_dirs(layout: &LinuxInstallLayout) -> Result<(), InstallError> {
    let oot_dir = layout
        .app_root()
        .parent()
        .expect("app_root has oot-universal parent");
    ensure_real_dir_create(oot_dir)?;
    ensure_real_dir_create(layout.app_root())?;
    ensure_real_dir_create(layout.versions_dir())?;
    Ok(())
}

/// Verifies that if `current` already exists it is a symlink rather than a directory or file.
fn check_current_link_usable(layout: &LinuxInstallLayout) -> Result<(), InstallError> {
    match fs::symlink_metadata(layout.current_link()) {
        Ok(meta) if !meta.file_type().is_symlink() => {
            Err(InstallError::Layout(LinuxInstallError::CurrentNotSymlink))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Writes all verified package members and `package.manifest` into `staging_dir`.
fn stage_package_tree(staging_dir: &Path, package: &VerifiedPackage) -> Result<(), InstallError> {
    fs::create_dir_all(staging_dir)?;
    for member in package.members.values() {
        write_staged_member(staging_dir, &member.path, &member.bytes, member.mode)?;
    }
    write_staged_member(staging_dir, MANIFEST_MEMBER, &package.manifest_bytes, 0o644)?;
    Ok(())
}

/// Creates parent subdirectories and atomically writes one staged member file with `mode`.
fn write_staged_member(
    root: &Path,
    rel_path: &str,
    bytes: &[u8],
    mode: u32,
) -> Result<(), InstallError> {
    let dest = root.join(rel_path);
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    write_atomic_regular(&dest, bytes, mode)?;
    Ok(())
}

/// Converts a `VerifiedPackage` into the `InstalledVersionRecord` persisted in `install-state.json`.
fn build_version_record(package: &VerifiedPackage) -> InstalledVersionRecord {
    let files = package
        .members
        .values()
        .map(|m| InstalledFileRecord {
            path: m.path.clone(),
            mode: m.mode,
            size: m.bytes.len() as u64,
            sha256: m.sha256.clone(),
        })
        .collect();
    InstalledVersionRecord {
        version: package.app_version.clone(),
        manifest_sha256: package.manifest_sha256.clone(),
        files,
    }
}

/// Reads and validates `install-state.json` if present, returning `None` when missing.
fn read_state_optional(path: &Path) -> Result<Option<InstallState>, InstallError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_link_like(&meta) => {
            return Err(InstallError::SymlinkedPath(path.to_path_buf()));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let bytes = read_regular_bounded(path, MAX_STATE_BYTES)
        .map_err(|_| InstallError::InvalidState("install-state.json is unreadable or too large"))?;
    let state: InstallState = serde_json::from_slice(&bytes)
        .map_err(|_| InstallError::InvalidState("install-state.json is not valid JSON"))?;
    if state.format_version != STATE_FORMAT_VERSION {
        return Err(InstallError::InvalidState(
            "unsupported install-state.json format_version",
        ));
    }
    // Validate every recorded version string before trusting them in filesystem paths.
    validate_version(&state.active_version)?;
    for hist in &state.history {
        validate_version(hist)?;
    }
    for key in state.versions.keys() {
        validate_version(key)?;
    }
    Ok(Some(state))
}

/// Serializes `state` as pretty JSON and atomically replaces `path`.
fn write_state_atomic(path: &Path, state: &InstallState) -> Result<(), InstallError> {
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|_| InstallError::InvalidState("failed to serialize install-state.json"))?;
    write_atomic_regular(path, &bytes, 0o644)?;
    Ok(())
}

/// Verifies one installed file on disk without following symlinks in intermediate directories or
/// the target file, checking permissions, byte size, and SHA-256 digest.
fn verify_installed_file(
    dir: &Path,
    rel_path: &str,
    expected_mode: u32,
    expected_size: Option<u64>,
    expected_sha256: &str,
    max_bytes: usize,
    version: &str,
) -> Result<Vec<u8>, InstallError> {
    if !is_safe_relative_ascii_path(rel_path) {
        return Err(InstallError::CorruptPreviousVersion {
            version: version.to_owned(),
            reason: "invalid recorded relative path",
        });
    }
    // Walk each intermediate directory with `symlink_metadata` so symlinks cannot escape `dir`.
    let mut cursor = dir.to_path_buf();
    let parts: Vec<&str> = rel_path.split('/').collect();
    for dir_part in &parts[..parts.len() - 1] {
        cursor.push(dir_part);
        match fs::symlink_metadata(&cursor) {
            Ok(m) if !is_link_like(&m) && m.is_dir() => {}
            _ => {
                return Err(InstallError::CorruptPreviousVersion {
                    version: version.to_owned(),
                    reason: "intermediate directory missing or symlinked",
                })
            }
        }
    }
    let target = dir.join(rel_path);
    let meta = fs::symlink_metadata(&target).map_err(|_| InstallError::CorruptPreviousVersion {
        version: version.to_owned(),
        reason: "installed file is missing",
    })?;
    if is_link_like(&meta) || !meta.is_file() {
        return Err(InstallError::CorruptPreviousVersion {
            version: version.to_owned(),
            reason: "installed file is not a regular file",
        });
    }
    if meta.permissions().mode() & 0o777 != expected_mode {
        return Err(InstallError::CorruptPreviousVersion {
            version: version.to_owned(),
            reason: "installed file permissions changed",
        });
    }
    let bytes = read_regular_bounded(&target, max_bytes).map_err(|_| {
        InstallError::CorruptPreviousVersion {
            version: version.to_owned(),
            reason: "installed file unreadable or oversized",
        }
    })?;
    if let Some(size) = expected_size {
        if bytes.len() as u64 != size {
            return Err(InstallError::CorruptPreviousVersion {
                version: version.to_owned(),
                reason: "installed file size mismatch",
            });
        }
    }
    if sha256_hex(&bytes) != expected_sha256 {
        return Err(InstallError::CorruptPreviousVersion {
            version: version.to_owned(),
            reason: "installed file digest mismatch",
        });
    }
    Ok(bytes)
}

/// Verifies a previously installed version directory against its recorded manifest and file hashes
/// before allowing a rollback to activate it.
fn verify_installed_version_dir(
    dir: &Path,
    record: &InstalledVersionRecord,
) -> Result<(), InstallError> {
    let version = &record.version;
    match fs::symlink_metadata(dir) {
        Ok(meta) if !is_link_like(&meta) && meta.is_dir() => {}
        _ => {
            return Err(InstallError::CorruptPreviousVersion {
                version: version.clone(),
                reason: "previous version directory is missing or is a symlink",
            })
        }
    }

    verify_installed_file(
        dir,
        MANIFEST_MEMBER,
        0o644,
        None,
        &record.manifest_sha256,
        MAX_MANIFEST_BYTES,
        version,
    )?;

    let mut has_launcher = false;
    let mut has_notice = false;
    for file in &record.files {
        let bytes = verify_installed_file(
            dir,
            &file.path,
            file.mode,
            Some(file.size),
            &file.sha256,
            MAX_ARCHIVE_BYTES,
            version,
        )?;
        if file.path == LAUNCHER_MEMBER {
            has_launcher = true;
        }
        if file.path == NOTICE_MEMBER {
            if bytes.as_slice() != EMBEDDED_NOTICE.as_bytes() {
                return Err(InstallError::CorruptPreviousVersion {
                    version: version.clone(),
                    reason: "NOTICE.txt mismatch",
                });
            }
            has_notice = true;
        }
    }

    if !has_launcher || !has_notice {
        return Err(InstallError::CorruptPreviousVersion {
            version: version.clone(),
            reason: "missing required launcher or NOTICE.txt",
        });
    }
    Ok(())
}

/// Loads valid hicolor PNG icons from an installed version directory `dir`.
fn load_version_icons(dir: &Path) -> Vec<(u32, Vec<u8>)> {
    let mut out = Vec::new();
    for size in ICON_SIZES {
        let path = dir.join(icon_member_path(size));
        if let Ok(bytes) = read_regular_bounded(&path, crate::MAX_ICON_BYTES) {
            if crate::is_square_png(&bytes, size) {
                out.push((size, bytes));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{build_package_bytes, verify_package_bytes, PackageInput};
    use std::sync::atomic::AtomicUsize;

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    struct TempRoot(PathBuf);
    impl TempRoot {
        fn new(tag: &str) -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "oot-install-unit-{tag}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn layout(&self) -> LinuxInstallLayout {
            LinuxInstallLayout::resolve(Some(self.0.as_os_str()), None).unwrap()
        }
    }
    impl Drop for TempRoot {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn verified_pkg(version: &str, body: &[u8]) -> VerifiedPackage {
        let bytes = build_package_bytes(&PackageInput::new(version, body.to_vec())).unwrap();
        verify_package_bytes(&bytes).unwrap()
    }

    fn has_hidden_temp_entries(dir: &Path) -> bool {
        fs::read_dir(dir).unwrap().filter_map(|e| e.ok()).any(|e| {
            let name = e.file_name();
            let s = name.to_string_lossy();
            s.starts_with(".staging-") || s.starts_with(".backup-")
        })
    }

    #[test]
    fn state_write_failure_rolls_back_fresh_install_and_update_without_leaks() {
        let fail_state = |_: &Path, _: &InstallState| -> Result<(), InstallError> {
            Err(InstallError::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "injected state write failure",
            )))
        };

        // Case 1: fresh install state write failure cleans up current, version dir, and desktop.
        let s1 = TempRoot::new("fresh-state-fail");
        let l1 = s1.layout();
        let pkg_v1 = verified_pkg("0.1.0", b"v1");
        assert!(install_verified_package_with_state_writer(&l1, &pkg_v1, fail_state).is_err());
        assert!(fs::symlink_metadata(l1.current_link()).is_err());
        assert!(!l1.version_dir("0.1.0").unwrap().exists());
        assert!(!l1.desktop_file().exists());
        assert!(!has_hidden_temp_entries(l1.versions_dir()));

        // Case 2: update state write failure restores previous current, removes v2, keeps desktop untouched.
        let s2 = TempRoot::new("update-state-fail");
        let l2 = s2.layout();
        install_verified_package(&l2, &pkg_v1).unwrap();
        let pkg_v2 = verified_pkg("0.2.0", b"v2");
        assert!(install_verified_package_with_state_writer(&l2, &pkg_v2, fail_state).is_err());
        assert_eq!(current_version(&l2).unwrap().as_deref(), Some("0.1.0"));
        assert_eq!(fs::read(l2.exec_path()).unwrap(), b"v1");
        assert!(!l2.version_dir("0.2.0").unwrap().exists());
        assert!(!has_hidden_temp_entries(l2.versions_dir()));
        assert_eq!(
            read_install_status(&l2).unwrap().active_version.as_deref(),
            Some("0.1.0")
        );

        // Case 3: reinstall of same version restores backup_dir and leaves no .backup-* dir.
        let pkg_v1_new = verified_pkg("0.1.0", b"v1-corrupt-new");
        assert!(install_verified_package_with_state_writer(&l2, &pkg_v1_new, fail_state).is_err());
        assert_eq!(current_version(&l2).unwrap().as_deref(), Some("0.1.0"));
        assert_eq!(fs::read(l2.exec_path()).unwrap(), b"v1");
        assert!(!has_hidden_temp_entries(l2.versions_dir()));
    }

    #[test]
    fn update_gates_current_switch_on_verified_backup_and_cleans_staging_on_backup_failure() {
        let s = TempRoot::new("gate-order");
        let l = s.layout();
        let pkg_v1 = verified_pkg("0.1.0", b"v1");
        install_verified_package(&l, &pkg_v1).unwrap();

        let saves_dir = l.data_home().join(APP_DIR_NAME).join("saves");
        fs::create_dir_all(&saves_dir).unwrap();
        fs::write(saves_dir.join("slot0.sav"), b"save-v1").unwrap();

        let backups_dir = l.data_home().join(APP_DIR_NAME).join("save-backups");
        let pkg_v2 = verified_pkg("0.2.0", b"v2");

        // During `write_state`, the verified save backup must already exist on disk.
        let observe_backup_before_commit = |path: &Path, state: &InstallState| {
            let children: Vec<PathBuf> = fs::read_dir(&backups_dir)
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("update-"))
                })
                .collect();
            assert_eq!(children.len(), 1, "backup must exist before state commit");
            oot_saves::read_receipt(&children[0], &oot_saves::BackupLimits::default()).unwrap();
            write_state_atomic(path, state)
        };
        let outcome =
            install_verified_package_with_state_writer(&l, &pkg_v2, observe_backup_before_commit)
                .unwrap();
        assert!(outcome.save_backup.is_some());
        assert!(!has_hidden_temp_entries(l.versions_dir()));

        // If backup fails (symlink in saves/), `write_state` is never called, `current` stays 0.2.0,
        // and no `.staging-*` temp directory leaks.
        let outside = s.0.join("outside.txt");
        fs::write(&outside, b"x").unwrap();
        std::os::unix::fs::symlink(&outside, saves_dir.join("bad-link")).unwrap();
        let pkg_v3 = verified_pkg("0.3.0", b"v3");
        let must_not_run = |_: &Path, _: &InstallState| -> Result<(), InstallError> {
            panic!("state writer must not run when save backup fails");
        };
        let err =
            install_verified_package_with_state_writer(&l, &pkg_v3, must_not_run).unwrap_err();
        assert!(matches!(err, InstallError::SaveBackup(_)), "{err:?}");
        assert_eq!(current_version(&l).unwrap().as_deref(), Some("0.2.0"));
        assert!(!has_hidden_temp_entries(l.versions_dir()));
    }
}
