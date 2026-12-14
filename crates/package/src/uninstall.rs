// SPDX-License-Identifier: GPL-3.0-only
//! Per-user Linux uninstall engine that always preserves saves.

use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

use oot_platform_support::desktop_entry::{remove_desktop_entry, DesktopEntryError};
use oot_platform_support::linux_install::{
    validate_version, LinuxInstallError, LinuxInstallLayout, APP_DIR_NAME, ICON_SIZES,
};
use oot_platform_support::linux_paths::resolve_linux_save_root;
use oot_steam::{unregister, RegisterError, Registration, SteamProbe, UnregisterReport};

use crate::fs_util::{check_real_dir_if_present, is_link_like, DirCheckFailure};

/// Steam shortcut removal configuration for [`uninstall`] and [`uninstall_with_options`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamUninstallOptions {
    pub steam_root: PathBuf,
    pub user: Option<u32>,
    pub allow_running: bool,
}

/// Additional per-user uninstall options, including opt-in build-cache removal and explicit
/// XDG/home directory overrides.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UninstallOptions {
    pub purge_builds: bool,
    pub xdg_config_home: Option<PathBuf>,
    pub home: Option<PathBuf>,
}

/// Errors returned while validating or executing a per-user Linux uninstall.
#[derive(Debug)]
pub enum UninstallError {
    Layout(LinuxInstallError),
    Desktop(DesktopEntryError),
    Steam(RegisterError),
    Io(std::io::Error),
    InvalidPath(PathBuf),
    SymlinkedPath(PathBuf),
    NotADirectory(PathBuf),
    NotARegularFile(PathBuf),
    SaveLayoutOverlap,
}

impl fmt::Display for UninstallError {
    /// Formats a human-readable uninstall failure message.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Layout(e) => write!(f, "{e}"),
            Self::Desktop(e) => write!(f, "{e}"),
            Self::Steam(e) => write!(f, "{e}"),
            Self::Io(e) => write!(f, "uninstall I/O error: {e}"),
            Self::InvalidPath(p) => {
                write!(
                    f,
                    "refusing invalid or parent-traversing path {}",
                    p.display()
                )
            }
            Self::SymlinkedPath(p) => write!(f, "refusing symlinked path {}", p.display()),
            Self::NotADirectory(p) => write!(f, "expected directory at {}", p.display()),
            Self::NotARegularFile(p) => write!(f, "expected regular file at {}", p.display()),
            Self::SaveLayoutOverlap => {
                f.write_str("app/build root and protected user data overlap")
            }
        }
    }
}

impl std::error::Error for UninstallError {
    /// Returns the underlying layout, desktop, Steam, or I/O error if wrapped.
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
    /// Wraps a `LinuxInstallError` in `UninstallError::Layout`.
    fn from(e: LinuxInstallError) -> Self {
        Self::Layout(e)
    }
}

impl From<DesktopEntryError> for UninstallError {
    /// Wraps a `DesktopEntryError` in `UninstallError::Desktop`.
    fn from(e: DesktopEntryError) -> Self {
        Self::Desktop(e)
    }
}

impl From<RegisterError> for UninstallError {
    /// Wraps a Steam `RegisterError` in `UninstallError::Steam`.
    fn from(e: RegisterError) -> Self {
        Self::Steam(e)
    }
}

impl From<std::io::Error> for UninstallError {
    /// Wraps a standard I/O error in `UninstallError::Io`.
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<DirCheckFailure> for UninstallError {
    /// Maps a directory safety-check failure into the corresponding `UninstallError`.
    fn from(e: DirCheckFailure) -> Self {
        match e {
            DirCheckFailure::Symlink(p) => Self::SymlinkedPath(p),
            DirCheckFailure::NotDir(p) => Self::NotADirectory(p),
            DirCheckFailure::Io(e) => Self::Io(e),
        }
    }
}

/// Summary of removed application files and preserved user data directories after uninstall.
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

/// Returns `true` if `path` contains NUL bytes or any `..` (`ParentDir`) component.
fn has_forbidden_path_components(path: &Path) -> bool {
    path.as_os_str().as_encoded_bytes().contains(&0)
        || path.components().any(|c| {
            matches!(c, Component::ParentDir) || matches!(c, Component::Normal(s) if s == "..")
        })
}

/// Resolves the Linux XDG settings file path (`$XDG_CONFIG_HOME/oot-universal/settings.json`
/// or `$HOME/.config/oot-universal/settings.json`), returning `None` if neither is usable or
/// if the selected base contains `..` traversal or NUL bytes.
pub fn resolve_linux_settings_path(
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Option<PathBuf> {
    let base = match xdg_config_home.map(Path::new) {
        Some(path) if path.is_absolute() => {
            if has_forbidden_path_components(path) {
                return None;
            }
            path.to_path_buf()
        }
        _ => {
            let home = Path::new(home?);
            if !home.is_absolute() || has_forbidden_path_components(home) {
                return None;
            }
            home.join(".config")
        }
    };
    Some(base.join(APP_DIR_NAME).join("settings.json"))
}

/// Resolves the XDG settings file path while rejecting `..` or NUL bytes in any explicitly
/// active `XDG_CONFIG_HOME` or `HOME` root with [`UninstallError::InvalidPath`].
fn resolve_validated_settings_path(
    xdg_config_home: Option<&OsStr>,
    home: Option<&OsStr>,
) -> Result<Option<PathBuf>, UninstallError> {
    let base = match xdg_config_home.map(Path::new) {
        Some(path) if path.is_absolute() => {
            if has_forbidden_path_components(path) {
                return Err(UninstallError::InvalidPath(path.to_path_buf()));
            }
            path.to_path_buf()
        }
        _ => {
            let Some(raw_home) = home else {
                return Ok(None);
            };
            let home_path = Path::new(raw_home);
            if !home_path.is_absolute() {
                return Ok(None);
            }
            if has_forbidden_path_components(home_path) {
                return Err(UninstallError::InvalidPath(home_path.to_path_buf()));
            }
            home_path.join(".config")
        }
    };
    Ok(Some(base.join(APP_DIR_NAME).join("settings.json")))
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

/// Like [`uninstall`], with opt-in [`UninstallOptions::purge_builds`] support and explicit
/// XDG config / home path propagation.
pub fn uninstall_with_options(
    layout: &LinuxInstallLayout,
    steam: Option<(&SteamUninstallOptions, &dyn SteamProbe)>,
    options: &UninstallOptions,
) -> Result<UninstallOutcome, UninstallError> {
    if !layout.data_home().is_absolute() || has_forbidden_path_components(layout.data_home()) {
        return Err(UninstallError::InvalidPath(
            layout.data_home().to_path_buf(),
        ));
    }
    if let Some(cfg_override) = &options.xdg_config_home {
        if cfg_override.is_absolute() && has_forbidden_path_components(cfg_override) {
            return Err(UninstallError::InvalidPath(cfg_override.clone()));
        }
    }
    if let Some(home_override) = &options.home {
        if !home_override.is_absolute() || has_forbidden_path_components(home_override) {
            return Err(UninstallError::InvalidPath(home_override.clone()));
        }
    }

    let env_xdg_config = std::env::var_os("XDG_CONFIG_HOME");
    let env_home = std::env::var_os("HOME");
    let effective_xdg_config: Option<&OsStr> = options
        .xdg_config_home
        .as_deref()
        .map(Path::as_os_str)
        .or(env_xdg_config.as_deref());
    let effective_home: Option<&OsStr> = options
        .home
        .as_deref()
        .map(Path::as_os_str)
        .or(env_home.as_deref());

    let saves_dir = resolve_linux_save_root(Some(layout.data_home().as_os_str()), effective_home)
        .map_err(LinuxInstallError::DataHome)?;
    let oot_data_dir = layout.data_home().join(APP_DIR_NAME);
    let backups_dir = oot_data_dir.join("save-backups");
    let settings_path = resolve_validated_settings_path(effective_xdg_config, effective_home)?;

    // Pre-validate data_home, oot_data_dir, and protected user paths against symlinks before
    // canonicalizing and testing for overlap.
    check_real_dir_if_present(layout.data_home())?;
    check_real_dir_if_present(&oot_data_dir)?;
    check_real_dir_if_present(&saves_dir)?;
    check_real_dir_if_present(&backups_dir)?;
    if let Some(settings) = &settings_path {
        check_protected_settings_not_symlinked(settings)?;
    }

    let canon_app_root = canonicalize_for_overlap(layout.app_root())?;
    let canon_saves = canonicalize_for_overlap(&saves_dir)?;
    let canon_backups = canonicalize_for_overlap(&backups_dir)?;
    let canon_settings = match &settings_path {
        Some(s) => Some(canonicalize_for_overlap(s)?),
        None => None,
    };

    // Guard against misconfigured or symlink-aliased layouts where `app_root` overlaps protected paths.
    if paths_overlap(&canon_app_root, &canon_saves)
        || paths_overlap(&canon_app_root, &canon_backups)
        || canon_settings
            .as_ref()
            .is_some_and(|s| paths_overlap(&canon_app_root, s))
    {
        return Err(UninstallError::SaveLayoutOverlap);
    }

    // Pre-validate every path to be removed so symlinked or unexpected entries fail before edits.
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
            check_build_root_removable(root)?;
            let canon_root = canonicalize_for_overlap(root)?;
            if paths_overlap(&canon_root, &canon_saves)
                || paths_overlap(&canon_root, &canon_backups)
                || canon_settings
                    .as_ref()
                    .is_some_and(|s| paths_overlap(&canon_root, s))
            {
                return Err(UninstallError::SaveLayoutOverlap);
            }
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

/// Returns `true` when `a` is an ancestor of `b` or `b` is an ancestor of `a`.
fn paths_overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Rejects symlinks at `settings.json` or its `oot-universal` config directory when present.
fn check_protected_settings_not_symlinked(settings: &Path) -> Result<(), UninstallError> {
    if let Some(app_cfg_dir) = settings.parent() {
        check_real_dir_if_present(app_cfg_dir)?;
    }
    match fs::symlink_metadata(settings) {
        Ok(meta) if is_link_like(&meta) => {
            Err(UninstallError::SymlinkedPath(settings.to_path_buf()))
        }
        Ok(meta) if !meta.is_file() => Err(UninstallError::NotARegularFile(settings.to_path_buf())),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Resolves the deepest existing ancestor of `path` via `fs::canonicalize` (after verifying
/// `path` itself is not a symlink if it exists) and appends any non-existent trailing components.
fn canonicalize_for_overlap(path: &Path) -> Result<PathBuf, UninstallError> {
    if has_forbidden_path_components(path) || !path.is_absolute() {
        return Err(UninstallError::InvalidPath(path.to_path_buf()));
    }
    let mut tail = Vec::new();
    let mut cur = path;
    loop {
        match fs::symlink_metadata(cur) {
            Ok(meta) => {
                if is_link_like(&meta) {
                    return Err(UninstallError::SymlinkedPath(cur.to_path_buf()));
                }
                let mut resolved = fs::canonicalize(cur)?;
                for comp in tail.into_iter().rev() {
                    resolved.push(comp);
                }
                return Ok(resolved);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(name) = cur.file_name() {
                    tail.push(name.to_os_string());
                }
                match cur.parent() {
                    Some(parent) => cur = parent,
                    None => return Ok(path.to_path_buf()),
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// Recursively checks that `dir` contains no symlinks before `--purge-builds` deletes it.
fn check_tree_no_symlinks(dir: &Path) -> Result<(), UninstallError> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if is_link_like(&meta) {
            return Err(UninstallError::SymlinkedPath(path));
        }
        if meta.is_dir() {
            check_tree_no_symlinks(&path)?;
        }
    }
    Ok(())
}

/// Validates that `root`, if present, is a real directory whose descendants contain no symlinks.
fn check_build_root_removable(root: &Path) -> Result<(), UninstallError> {
    match fs::symlink_metadata(root) {
        Ok(meta) if is_link_like(&meta) => Err(UninstallError::SymlinkedPath(root.to_path_buf())),
        Ok(meta) if !meta.is_dir() => Err(UninstallError::NotADirectory(root.to_path_buf())),
        Ok(_) => check_tree_no_symlinks(root),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Removes direct build-generation subdirectories under `root` after verifying no symlinks exist.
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
            check_tree_no_symlinks(&path)?;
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

/// Verifies that `path`, if present, is a symlink (used for the `current` link).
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

/// Verifies that `path`, if present, is a real regular file rather than a symlink or directory.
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

/// Removes the `current` symlink if present, returning whether a link was deleted.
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

/// Removes a regular file if present without following symlinks, returning whether it existed.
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

/// Removes `versions/` recursively after checking it is a real directory, returning sorted
/// valid version names that were present.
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

/// Pre-checks that `.desktop` and hicolor icon paths are either absent or removable regular files.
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

/// Removes leftover atomic temp symlinks/files created under `app_root` by interrupted installs.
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

/// Removes `dir` only if it is empty, ignoring `NotFound`.
fn remove_dir_if_empty(dir: &Path) -> Result<(), UninstallError> {
    match fs::remove_dir(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}
