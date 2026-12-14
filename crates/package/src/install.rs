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
    ICON_SIZES,
};
use oot_steam::AUTHORED_HICOLOR_ICONS;
use serde::{Deserialize, Serialize};

use crate::fs_util::{
    check_real_dir_if_present, ensure_real_dir_create, is_link_like, is_safe_relative_ascii_path,
    read_regular_bounded, write_atomic_regular, DirCheckFailure,
};
use crate::{
    icon_member_path, sha256_hex, PackageError, VerifiedPackage, EMBEDDED_NOTICE, LAUNCHER_MEMBER,
    MANIFEST_MEMBER, MAX_ARCHIVE_BYTES, NOTICE_MEMBER,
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
}

impl fmt::Display for InstallError {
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
        }
    }
}

impl std::error::Error for InstallError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Package(e) => Some(e),
            Self::Layout(e) => Some(e),
            Self::Desktop(e) => Some(e),
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<PackageError> for InstallError {
    fn from(e: PackageError) -> Self {
        Self::Package(e)
    }
}

impl From<LinuxInstallError> for InstallError {
    fn from(e: LinuxInstallError) -> Self {
        Self::Layout(e)
    }
}

impl From<DesktopEntryError> for InstallError {
    fn from(e: DesktopEntryError) -> Self {
        Self::Desktop(e)
    }
}

impl From<std::io::Error> for InstallError {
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollbackOutcome {
    pub active_version: String,
    pub rolled_back_from: String,
    pub exec_path: String,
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
    validate_version(&package.app_version)?;
    ensure_install_dirs(layout)?;
    check_current_link_usable(layout)?;

    let existing_state = read_state_optional(layout.state_file())?;
    let previous_active = match &existing_state {
        Some(state) => Some(state.active_version.clone()),
        None => current_version(layout)?,
    };

    let target_dir = layout.version_dir(&package.app_version)?;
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

    let pkg_icons = package.icons();
    let icon_refs: Vec<(u32, &[u8])> = if pkg_icons.is_empty() {
        AUTHORED_HICOLOR_ICONS.to_vec()
    } else {
        pkg_icons
    };
    let desktop_files = match install_desktop_entry(layout, &icon_refs) {
        Ok(files) => files,
        Err(err) => {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(err.into());
        }
    };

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

    if had_target {
        if let Err(err) = fs::rename(&target_dir, &backup_dir) {
            let _ = fs::remove_dir_all(&staging_dir);
            return Err(err.into());
        }
    }

    if let Err(err) = fs::rename(&staging_dir, &target_dir) {
        if had_target {
            let _ = fs::rename(&backup_dir, &target_dir);
        }
        let _ = fs::remove_dir_all(&staging_dir);
        return Err(err.into());
    }

    if let Err(err) = activate_version(layout, &package.app_version) {
        if had_target {
            let _ = fs::remove_dir_all(&target_dir);
            let _ = fs::rename(&backup_dir, &target_dir);
        } else {
            let _ = fs::remove_dir_all(&target_dir);
        }
        return Err(err.into());
    }

    let mut state = existing_state.unwrap_or_else(|| InstallState {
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

    write_state_atomic(layout.state_file(), &state)?;

    if had_target {
        let _ = fs::remove_dir_all(&backup_dir);
    }

    let reported_previous = state.history.last().cloned();
    Ok(InstallOutcome {
        installed_version: package.app_version.clone(),
        previous_version: reported_previous,
        version_dir: target_dir,
        exec_path: layout.exec_path().to_owned(),
        desktop_files,
    })
}

/// Atomically rolls `current` back to the previous verified version recorded in
/// `install-state.json`. Refuses if there is no previous version or if the
/// previous version directory fails on-disk verification.
pub fn rollback_version(layout: &LinuxInstallLayout) -> Result<RollbackOutcome, InstallError> {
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
    install_desktop_entry(layout, &icon_refs)?;
    activate_version(layout, &previous)?;

    state.active_version = previous.clone();
    write_state_atomic(layout.state_file(), &state)?;

    Ok(RollbackOutcome {
        active_version: previous,
        rolled_back_from,
        exec_path: layout.exec_path().to_owned(),
    })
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
    fn from(e: DirCheckFailure) -> Self {
        match e {
            DirCheckFailure::Symlink(p) => Self::SymlinkedPath(p),
            DirCheckFailure::NotDir(p) => Self::NotADirectory(p),
            DirCheckFailure::Io(e) => Self::Io(e),
        }
    }
}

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

fn stage_package_tree(staging_dir: &Path, package: &VerifiedPackage) -> Result<(), InstallError> {
    fs::create_dir_all(staging_dir)?;
    for member in package.members.values() {
        write_staged_member(staging_dir, &member.path, &member.bytes, member.mode)?;
    }
    write_staged_member(staging_dir, MANIFEST_MEMBER, &package.manifest_bytes, 0o644)?;
    Ok(())
}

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
    validate_version(&state.active_version)?;
    for hist in &state.history {
        validate_version(hist)?;
    }
    for key in state.versions.keys() {
        validate_version(key)?;
    }
    Ok(Some(state))
}

fn write_state_atomic(path: &Path, state: &InstallState) -> Result<(), InstallError> {
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|_| InstallError::InvalidState("failed to serialize install-state.json"))?;
    write_atomic_regular(path, &bytes, 0o644)?;
    Ok(())
}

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

    let mut has_launcher = false;
    let mut has_notice = false;
    for file in &record.files {
        if !is_safe_relative_ascii_path(&file.path) {
            return Err(InstallError::CorruptPreviousVersion {
                version: version.clone(),
                reason: "invalid recorded relative path",
            });
        }
        let mut cursor = dir.to_path_buf();
        let parts: Vec<&str> = file.path.split('/').collect();
        for dir_part in &parts[..parts.len() - 1] {
            cursor.push(dir_part);
            match fs::symlink_metadata(&cursor) {
                Ok(m) if !is_link_like(&m) && m.is_dir() => {}
                _ => {
                    return Err(InstallError::CorruptPreviousVersion {
                        version: version.clone(),
                        reason: "intermediate directory missing or symlinked",
                    })
                }
            }
        }
        let target = dir.join(&file.path);
        let meta =
            fs::symlink_metadata(&target).map_err(|_| InstallError::CorruptPreviousVersion {
                version: version.clone(),
                reason: "installed file is missing",
            })?;
        if is_link_like(&meta) || !meta.is_file() {
            return Err(InstallError::CorruptPreviousVersion {
                version: version.clone(),
                reason: "installed file is not a regular file",
            });
        }
        if meta.permissions().mode() & 0o777 != file.mode {
            return Err(InstallError::CorruptPreviousVersion {
                version: version.clone(),
                reason: "installed file permissions changed",
            });
        }
        let bytes = read_regular_bounded(&target, MAX_ARCHIVE_BYTES).map_err(|_| {
            InstallError::CorruptPreviousVersion {
                version: version.clone(),
                reason: "installed file unreadable or oversized",
            }
        })?;
        if bytes.len() as u64 != file.size || sha256_hex(&bytes) != file.sha256 {
            return Err(InstallError::CorruptPreviousVersion {
                version: version.clone(),
                reason: "installed file digest mismatch",
            });
        }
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
