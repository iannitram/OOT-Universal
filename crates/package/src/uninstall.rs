// SPDX-License-Identifier: GPL-3.0-only
//! Per-user Linux uninstall engine that always preserves saves.

use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use oot_platform_support::desktop_entry::{remove_desktop_entry, DesktopEntryError};
use oot_platform_support::linux_install::{
    validate_version, LinuxInstallError, LinuxInstallLayout, APP_DIR_NAME, ICON_SIZES,
};
use oot_platform_support::linux_paths::resolve_linux_save_root;
use oot_steam::{unregister, RegisterError, Registration, SteamProbe, UnregisterReport};

use crate::fs_util::{check_real_dir_if_present, is_link_like, DirCheckFailure};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamUninstallOptions {
    pub steam_root: PathBuf,
    pub user: Option<u32>,
    pub allow_running: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UninstallOptions {
    pub purge_builds: bool,
}

#[derive(Debug)]
pub enum UninstallError {
    Layout(LinuxInstallError),
    Desktop(DesktopEntryError),
    Steam(RegisterError),
    Io(std::io::Error),
    SymlinkedPath(PathBuf),
    NotADirectory(PathBuf),
    NotARegularFile(PathBuf),
    SaveLayoutOverlap,
}

impl fmt::Display for UninstallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Layout(e) => write!(f, "{e}"),
            Self::Desktop(e) => write!(f, "{e}"),
            Self::Steam(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "uninstall I/O error: {e}"),
            Self::SymlinkedPath(p) => write!(f, "refusing symlinked path {}", p.display()),
            Self::NotADirectory(p) => write!(f, "expected directory at {}", p.display()),
            Self::NotARegularFile(p) => write!(f, "expected regular file at {}", p.display()),
            Self::SaveLayoutOverlap => f.write_str("app root and save directory overlap"),
        }
    }
}

impl std::error::Error for UninstallError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Layout(e) => Some(e),
            Self::Desktop(e) => Some(e),
            Self::Steam(e) => Some(e),
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<LinuxInstallError> for UninstallError {
    fn from(e: LinuxInstallError) -> Self {
        Self::Layout(e)
    }
}

impl From<DesktopEntryError> for UninstallError {
    fn from(e: DesktopEntryError) -> Self {
        Self::Desktop(e)
    }
}

impl From<RegisterError> for UninstallError {
    fn from(e: RegisterError) -> Self {
        Self::Steam(e)
    }
}

impl From<std::io::Error> for UninstallError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<DirCheckFailure> for UninstallError {
    fn from(e: DirCheckFailure) -> Self {
        match e {
            DirCheckFailure::Symlink(p) => Self::SymlinkedPath(p),
            DirCheckFailure::NotDir(p) => Self::NotADirectory(p),
            DirCheckFailure::Io(e) => Self::Io(e),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UninstallOutcome {
    pub removed_versions: Vec<String>,
    pub removed_current_link: bool,
    pub removed_state_file: bool,
    pub removed_desktop_files: Vec<PathBuf>,
    pub removed_builds: Vec<PathBuf>,
    pub steam_report: Option<UnregisterReport>,
    pub saves_dir: PathBuf,
    pub backups_dir: PathBuf,
    pub settings_path: Option<PathBuf>,
}

/// Resolves the Linux XDG settings file path (`$XDG_CONFIG_HOME/oot-universal/settings.json`
/// or `$HOME/.config/oot-universal/settings.json`), returning `None` if neither is usable.
pub fn resolve_linux_settings_path(
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    let base = match xdg_config_home.map(Path::new) {
        Some(path) if path.is_absolute() && !path.as_os_str().as_encoded_bytes().contains(&0) => {
            path.to_path_buf()
        }
        _ => {
            let home = Path::new(home?);
            if !home.is_absolute() || home.as_os_str().as_encoded_bytes().contains(&0) {
                return None;
            }
            home.join(".config")
        }
    };
    Some(base.join(APP_DIR_NAME).join("settings.json"))
}

/// Removes installed application versions, `current` symlink,
/// `install-state.json`, Desktop Entry & hicolor icons, and optionally the
/// Steam non-Steam shortcut via `oot-steam` (with an explicit `--steam-root`),
/// while preserving `saves/`, settings, and backups.
pub fn uninstall(
    layout: &LinuxInstallLayout,
    steam: Option<(&SteamUninstallOptions, &dyn SteamProbe)>,
) -> Result<UninstallOutcome, UninstallError> {
    uninstall_with_options(layout, steam, &UninstallOptions::default())
}

/// Like [`uninstall`], with opt-in [`UninstallOptions::purge_builds`] support.
pub fn uninstall_with_options(
    layout: &LinuxInstallLayout,
    steam: Option<(&SteamUninstallOptions, &dyn SteamProbe)>,
    options: &UninstallOptions,
) -> Result<UninstallOutcome, UninstallError> {
    let saves_dir = resolve_linux_save_root(Some(layout.data_home().as_os_str()), None)
        .map_err(LinuxInstallError::DataHome)?;
    let oot_data_dir = layout.data_home().join(APP_DIR_NAME);
    let backups_dir = oot_data_dir.join("save-backups");
    let settings_path = resolve_linux_settings_path(
        std::env::var_os("XDG_CONFIG_HOME").as_deref(),
        std::env::var_os("HOME").as_deref(),
    );
    if saves_dir.starts_with(layout.app_root()) || layout.app_root().starts_with(&saves_dir) {
        return Err(UninstallError::SaveLayoutOverlap);
    }

    if let Some(oot_dir) = layout.app_root().parent() {
        check_real_dir_if_present(oot_dir)?;
    }
    check_real_dir_if_present(layout.app_root())?;
    check_real_dir_if_present(layout.versions_dir())?;
    check_symlink_if_present(layout.current_link())?;
    check_regular_file_if_present(layout.state_file())?;
    check_desktop_paths_removable(layout)?;

    let build_roots = [
        oot_data_dir.join("builds"),
        oot_data_dir.join("generations"),
    ];
    if options.purge_builds {
        for root in &build_roots {
            if root.starts_with(&saves_dir)
                || saves_dir.starts_with(root)
                || root.starts_with(&backups_dir)
                || backups_dir.starts_with(root)
                || settings_path
                    .as_ref()
                    .is_some_and(|s| root.starts_with(s) || s.starts_with(root))
            {
                return Err(UninstallError::SaveLayoutOverlap);
            }
            check_build_root_removable(root)?;
        }
    }

    // Run Steam unregistration first so a running-Steam refusal or corrupt VDF
    // aborts before removing desktop or app files.
    let steam_report = match steam {
        Some((opts, probe)) => {
            let mut reg = Registration::new(&opts.steam_root, layout.exec_path());
            reg.user = opts.user;
            Some(unregister(&reg, probe, opts.allow_running)?)
        }
        None => None,
    };

    let removed_desktop_files = remove_desktop_entry(layout)?;

    let removed_current_link = remove_symlink_if_present(layout.current_link())?;
    let removed_state_file = remove_file_if_present(layout.state_file())?;
    let removed_versions = remove_versions_dir(layout.versions_dir())?;
    cleanup_app_root_temps(layout.app_root())?;
    remove_dir_if_empty(layout.app_root())?;

    let mut removed_builds = Vec::new();
    if options.purge_builds {
        for root in &build_roots {
            remove_build_generations(root, &mut removed_builds)?;
        }
        removed_builds.sort();
    }

    Ok(UninstallOutcome {
        removed_versions,
        removed_current_link,
        removed_state_file,
        removed_desktop_files,
        removed_builds,
        steam_report,
        saves_dir,
        backups_dir,
        settings_path,
    })
}

fn check_build_root_removable(root: &Path) -> Result<(), UninstallError> {
    check_real_dir_if_present(root)?;
    if !root.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_link_like(&meta) {
            return Err(UninstallError::SymlinkedPath(path));
        }
    }
    Ok(())
}

fn remove_build_generations(root: &Path, removed: &mut Vec<PathBuf>) -> Result<(), UninstallError> {
    match fs::symlink_metadata(root) {
        Ok(meta) if is_link_like(&meta) => {
            return Err(UninstallError::SymlinkedPath(root.to_path_buf()))
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(UninstallError::NotADirectory(root.to_path_buf()))
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_link_like(&meta) {
            return Err(UninstallError::SymlinkedPath(path));
        }
        if meta.is_dir() {
            fs::remove_dir_all(&path)?;
            removed.push(path);
        }
    }
    match fs::remove_dir(root) {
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

fn check_symlink_if_present(path: &Path) -> Result<(), UninstallError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_symlink() => {
            Err(UninstallError::Layout(LinuxInstallError::CurrentNotSymlink))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn check_regular_file_if_present(path: &Path) -> Result<(), UninstallError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if is_link_like(&meta) || !meta.is_file() => {
            Err(UninstallError::NotARegularFile(path.to_path_buf()))
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn remove_symlink_if_present(path: &Path) -> Result<bool, UninstallError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            fs::remove_file(path)?;
            Ok(true)
        }
        Ok(_) => Err(UninstallError::Layout(LinuxInstallError::CurrentNotSymlink)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn remove_file_if_present(path: &Path) -> Result<bool, UninstallError> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !is_link_like(&meta) && meta.is_file() => {
            fs::remove_file(path)?;
            Ok(true)
        }
        Ok(_) => Err(UninstallError::NotARegularFile(path.to_path_buf())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn remove_versions_dir(versions_dir: &Path) -> Result<Vec<String>, UninstallError> {
    match fs::symlink_metadata(versions_dir) {
        Ok(meta) if is_link_like(&meta) => {
            return Err(UninstallError::SymlinkedPath(versions_dir.to_path_buf()));
        }
        Ok(meta) if !meta.is_dir() => {
            return Err(UninstallError::NotADirectory(versions_dir.to_path_buf()));
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    }

    let mut versions = Vec::new();
    for entry in fs::read_dir(versions_dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if let Some(name_str) = name.to_str() {
            if validate_version(name_str).is_ok() {
                versions.push(name_str.to_owned());
            }
        }
    }
    versions.sort();
    fs::remove_dir_all(versions_dir)?;
    Ok(versions)
}

fn check_desktop_paths_removable(layout: &LinuxInstallLayout) -> Result<(), UninstallError> {
    let mut owned = vec![layout.desktop_file().to_path_buf()];
    for size in ICON_SIZES {
        owned.push(layout.icon_path(size)?);
    }
    for path in owned {
        match fs::symlink_metadata(&path) {
            Ok(meta) if !is_link_like(&meta) && meta.is_file() => {}
            Ok(_) => return Err(DesktopEntryError::NotARegularFile(path).into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

fn cleanup_app_root_temps(app_root: &Path) -> Result<(), UninstallError> {
    match fs::symlink_metadata(app_root) {
        Ok(meta) if !is_link_like(&meta) && meta.is_dir() => {}
        Ok(_) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    for entry in fs::read_dir(app_root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if name_str.starts_with(".current.") && name_str.ends_with(".tmp") {
            if meta.file_type().is_symlink() {
                fs::remove_file(&path)?;
            }
        } else if name_str.starts_with(".install-state.json.")
            && name_str.ends_with(".tmp")
            && !is_link_like(&meta)
            && meta.is_file()
        {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

fn remove_dir_if_empty(dir: &Path) -> Result<(), UninstallError> {
    match fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
