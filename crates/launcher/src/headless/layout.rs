use super::*;

/// Formats a [`LinuxLayoutError`](oot_platform_support::linux_paths::LinuxLayoutError) without host paths.
#[cfg(target_os = "linux")]
pub(super) fn describe_linux_layout_error(
    err: &oot_platform_support::linux_paths::LinuxLayoutError,
) -> String {
    use oot_platform_support::linux_paths::LinuxLayoutError;
    match err {
        LinuxLayoutError::Symlink(_) => "refused symlink in save layout".to_owned(),
        LinuxLayoutError::NotDirectory(_) => "save layout entry is not a directory".to_owned(),
        LinuxLayoutError::Io { kind, .. } => format!("save layout I/O error ({kind})"),
        other => redact_host_paths(&other.to_string()),
    }
}

/// Returns `true` when `meta` is a symlink or carries Win32 `FILE_ATTRIBUTE_REPARSE_POINT`.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    target_os = "ios",
    windows
))]
pub(super) fn is_symlink_or_reparse_meta(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use oot_platform_support::windows_paths::has_win32_reparse_attribute;
        use std::os::windows::fs::MetadataExt;
        if has_win32_reparse_attribute(meta.file_attributes()) {
            return true;
        }
    }
    meta.file_type().is_symlink()
}

/// Formats a [`WindowsSessionLayoutError`](oot_session::windows_lifecycle::WindowsSessionLayoutError)
/// without leaking host filesystem paths.
#[cfg(windows)]
pub(super) fn describe_windows_layout_error(
    err: &oot_session::windows_lifecycle::WindowsSessionLayoutError,
) -> String {
    use oot_session::windows_lifecycle::WindowsSessionLayoutError;
    match err {
        WindowsSessionLayoutError::SymlinkOrReparse(_) => {
            "refused symlink or reparse point in save layout".to_owned()
        }
        WindowsSessionLayoutError::NotDirectory(_) => {
            "save layout entry is not a directory".to_owned()
        }
        WindowsSessionLayoutError::NotRegularFile(_) => {
            "save layout state entry is not a regular file".to_owned()
        }
        WindowsSessionLayoutError::Io { kind, .. } => format!("save layout I/O error ({kind})"),
        other => redact_host_paths(&other.to_string()),
    }
}

/// Validates a programmatic or CLI directory override (`--user-dir`, `--data-home`, `--state-home`):
/// non-empty, non-root, absolute, free of `..` or control bytes, and free of symlinks or reparse points.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    target_os = "ios",
    windows
))]
fn validate_dir_override(dir: &Path, flag: &'static str) -> Result<(), HeadlessError> {
    let bytes = dir.as_os_str().as_encoded_bytes();
    if bytes.is_empty()
        || !dir.is_absolute()
        || dir.file_name().is_none()
        || dir.parent().filter(|p| !p.as_os_str().is_empty()).is_none()
    {
        return Err(HeadlessError::Layout(format!(
            "{flag} must be a non-root absolute path"
        )));
    }
    if bytes.iter().any(|b| matches!(b, 0 | b'\n' | b'\r'))
        || dir.components().any(|c| {
            matches!(c, Component::ParentDir) || matches!(c, Component::Normal(s) if s == "..")
        })
    {
        return Err(HeadlessError::Layout(format!(
            "{flag} must not contain `..` traversal or control bytes"
        )));
    }
    let mut cursor = PathBuf::new();
    for component in dir.components() {
        match component {
            Component::Prefix(prefix) => {
                cursor.push(prefix.as_os_str());
                continue;
            }
            Component::RootDir => {
                cursor.push(component.as_os_str());
                continue;
            }
            Component::CurDir => continue,
            Component::ParentDir => {
                return Err(HeadlessError::Layout(format!(
                    "{flag} must not contain `..` traversal or control bytes"
                )));
            }
            Component::Normal(seg) => cursor.push(seg),
        }
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if is_symlink_or_reparse_meta(&meta) || !meta.is_dir() {
                    return Err(HeadlessError::Layout(format!(
                        "{flag} and its parent directories must be real non-symlink directories"
                    )));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(err) => {
                return Err(HeadlessError::Layout(format!(
                    "{flag} metadata check failed ({})",
                    err.kind()
                )));
            }
        }
    }
    Ok(())
}

/// Validates a programmatic or CLI `--user-dir` override (absolute, no `..` or control bytes, non-root, non-symlink).
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    target_os = "ios",
    windows
))]
pub(super) fn validate_user_dir_override(user_dir: &Path) -> Result<(), HeadlessError> {
    validate_dir_override(user_dir, "--user-dir")
}

/// Validates XDG data/state/user overrides and resolves the Linux save layout when configured.
#[cfg(target_os = "linux")]
pub fn resolve_linux_layout_for_config(
    config: &HeadlessConfig,
) -> Result<Option<oot_platform_support::linux_paths::LinuxSaveLayout>, HeadlessError> {
    use oot_platform_support::linux_paths::{
        resolve_linux_save_layout, resolve_linux_save_layout_from_env, resolve_linux_save_root,
    };

    if let Some(data_home) = config.data_home.as_deref() {
        resolve_linux_save_root(Some(data_home.as_os_str()), None)
            .map_err(|e| HeadlessError::Layout(redact_host_paths(&e.to_string())))?;
    }
    if let Some(state_home) = config.state_home.as_deref() {
        resolve_linux_save_layout(
            Some(OsStr::new("/oot-validate")),
            Some(state_home.as_os_str()),
            None,
        )
        .map_err(|e| HeadlessError::Layout(redact_host_paths(&e.to_string())))?;
    }

    let mut layout = if config.data_home.is_some() && config.state_home.is_some() {
        Some(
            resolve_linux_save_layout(
                config.data_home.as_deref().map(Path::as_os_str),
                config.state_home.as_deref().map(Path::as_os_str),
                None,
            )
            .map_err(|e| HeadlessError::Layout(redact_host_paths(&e.to_string())))?,
        )
    } else if config.data_home.is_some() || config.state_home.is_some() {
        if config.steam_action.is_some() && !config.trigger_continue && !config.import_legacy_saves
        {
            None
        } else {
            Some(
                resolve_linux_save_layout(
                    config.data_home.as_deref().map(Path::as_os_str),
                    config.state_home.as_deref().map(Path::as_os_str),
                    None,
                )
                .map_err(|e| HeadlessError::Layout(redact_host_paths(&e.to_string())))?,
            )
        }
    } else {
        resolve_linux_save_layout_from_env().ok()
    };

    if let Some(user_dir) = &config.user_dir {
        validate_user_dir_override(user_dir)?;
        if let Some(layout) = layout.as_mut() {
            layout.saves = user_dir.clone();
        }
    }

    Ok(layout)
}

/// Validates Windows `--data-home`, `--state-home`, and `--user-dir` overrides and resolves
/// the [`oot_session::windows_lifecycle::WindowsSessionLayout`] when configured or available in env.
#[cfg(windows)]
pub fn resolve_windows_layout_for_config(
    config: &HeadlessConfig,
) -> Result<Option<oot_session::windows_lifecycle::WindowsSessionLayout>, HeadlessError> {
    use oot_session::windows_lifecycle::WindowsSessionLayout;

    if let Some(data_home) = config.data_home.as_deref() {
        validate_dir_override(data_home, "--data-home")?;
    }
    if let Some(state_home) = config.state_home.as_deref() {
        validate_dir_override(state_home, "--state-home")?;
    }
    if let Some(user_dir) = config.user_dir.as_deref() {
        validate_user_dir_override(user_dir)?;
    }

    if let Some(data_home) = config.data_home.as_deref() {
        let saves = config
            .user_dir
            .clone()
            .unwrap_or_else(|| data_home.join(r"OOT-Universal\saves"));
        let backups = data_home.join(r"OOT-Universal\save-backups");
        let state_base = config.state_home.as_deref().unwrap_or(data_home);
        let state_dir = state_base.join(r"OOT-Universal\state");
        let layout = WindowsSessionLayout::from_roots(saves, backups, state_dir)
            .map_err(|e| HeadlessError::Layout(describe_windows_layout_error(&e)))?;
        return Ok(Some(layout));
    }

    if let Some(state_home) = config.state_home.as_deref() {
        return match WindowsSessionLayout::resolve_from_env() {
            Ok(base) => {
                let saves = config.user_dir.clone().unwrap_or(base.saves);
                let state_dir = state_home.join(r"OOT-Universal\state");
                let layout = WindowsSessionLayout::from_roots(saves, base.backups, state_dir)
                    .map_err(|e| HeadlessError::Layout(describe_windows_layout_error(&e)))?;
                Ok(Some(layout))
            }
            Err(err) => {
                if config.steam_action.is_some()
                    && !config.trigger_continue
                    && !config.import_legacy_saves
                {
                    Ok(None)
                } else {
                    Err(HeadlessError::Layout(describe_windows_layout_error(&err)))
                }
            }
        };
    }

    match WindowsSessionLayout::resolve_from_env().ok() {
        Some(base) => match &config.user_dir {
            Some(user_dir) => {
                let layout = WindowsSessionLayout::from_roots(
                    user_dir.clone(),
                    base.backups,
                    base.state_dir,
                )
                .map_err(|e| HeadlessError::Layout(describe_windows_layout_error(&e)))?;
                Ok(Some(layout))
            }
            None => Ok(Some(base)),
        },
        None => Ok(None),
    }
}

/// Formats a [`MacosSessionLayoutError`](oot_session::macos_lifecycle::MacosSessionLayoutError)
/// without leaking host filesystem paths.
#[cfg(target_os = "macos")]
pub(super) fn describe_macos_layout_error(
    err: &oot_session::macos_lifecycle::MacosSessionLayoutError,
) -> String {
    redact_host_paths(&err.to_string())
}

/// Validates macOS `--data-home`, `--state-home`, and `--user-dir` overrides and resolves
/// the [`oot_session::macos_lifecycle::MacosSessionLayout`] when configured or available in env.
#[cfg(target_os = "macos")]
pub fn resolve_macos_layout_for_config(
    config: &HeadlessConfig,
) -> Result<Option<oot_session::macos_lifecycle::MacosSessionLayout>, HeadlessError> {
    use oot_session::macos_lifecycle::MacosSessionLayout;

    if let Some(data_home) = config.data_home.as_deref() {
        validate_dir_override(data_home, "--data-home")?;
    }
    if let Some(state_home) = config.state_home.as_deref() {
        validate_dir_override(state_home, "--state-home")?;
    }
    if let Some(user_dir) = config.user_dir.as_deref() {
        validate_user_dir_override(user_dir)?;
    }

    if let Some(data_home) = config.data_home.as_deref() {
        let saves = config
            .user_dir
            .clone()
            .unwrap_or_else(|| data_home.join("OOT-Universal/saves"));
        let backups = data_home.join("OOT-Universal/save-backups");
        let state_base = config.state_home.as_deref().unwrap_or(data_home);
        let state_dir = state_base.join("OOT-Universal");
        let layout = MacosSessionLayout::from_roots(saves, backups, state_dir)
            .map_err(|e| HeadlessError::Layout(describe_macos_layout_error(&e)))?;
        return Ok(Some(layout));
    }

    if let Some(state_home) = config.state_home.as_deref() {
        return match MacosSessionLayout::resolve_from_env() {
            Ok(base) => {
                let saves = config.user_dir.clone().unwrap_or(base.saves);
                let state_dir = state_home.join("OOT-Universal");
                let layout = MacosSessionLayout::from_roots(saves, base.backups, state_dir)
                    .map_err(|e| HeadlessError::Layout(describe_macos_layout_error(&e)))?;
                Ok(Some(layout))
            }
            Err(err) => {
                if config.steam_action.is_some()
                    && !config.trigger_continue
                    && !config.import_legacy_saves
                {
                    Ok(None)
                } else {
                    Err(HeadlessError::Layout(describe_macos_layout_error(&err)))
                }
            }
        };
    }

    match MacosSessionLayout::resolve_from_env().ok() {
        Some(base) => match &config.user_dir {
            Some(user_dir) => {
                let layout = MacosSessionLayout::from_roots(
                    user_dir.clone(),
                    base.backups,
                    base.app_support,
                )
                .map_err(|e| HeadlessError::Layout(describe_macos_layout_error(&e)))?;
                Ok(Some(layout))
            }
            None => Ok(Some(base)),
        },
        None => Ok(None),
    }
}

/// Formats an [`AndroidSessionLayoutError`](oot_session::android_lifecycle::AndroidSessionLayoutError)
/// without leaking host filesystem paths.
#[cfg(target_os = "android")]
pub(super) fn describe_android_layout_error(
    err: &oot_session::android_lifecycle::AndroidSessionLayoutError,
) -> String {
    redact_host_paths(&err.to_string())
}

/// Validates Android `--data-home`, `--state-home`, and `--user-dir` overrides and resolves
/// the [`oot_session::android_lifecycle::AndroidSessionLayout`] when configured or available in env.
#[cfg(target_os = "android")]
pub fn resolve_android_layout_for_config(
    config: &HeadlessConfig,
) -> Result<Option<oot_session::android_lifecycle::AndroidSessionLayout>, HeadlessError> {
    use oot_session::android_lifecycle::AndroidSessionLayout;

    if let Some(data_home) = config.data_home.as_deref() {
        validate_dir_override(data_home, "--data-home")?;
    }
    if let Some(state_home) = config.state_home.as_deref() {
        validate_dir_override(state_home, "--state-home")?;
    }
    if let Some(user_dir) = config.user_dir.as_deref() {
        validate_user_dir_override(user_dir)?;
    }

    if let Some(data_home) = config.data_home.as_deref() {
        let saves = config
            .user_dir
            .clone()
            .unwrap_or_else(|| data_home.join("oot-universal/saves"));
        let backups = data_home.join("oot-universal/save-backups");
        let state_base = config.state_home.as_deref().unwrap_or(data_home);
        let state_dir = state_base.join("oot-universal");
        let shader_cache = state_dir.join("vulkan-shader-cache");
        let layout = AndroidSessionLayout::from_roots(saves, backups, state_dir, shader_cache)
            .map_err(|e| HeadlessError::Layout(describe_android_layout_error(&e)))?;
        return Ok(Some(layout));
    }

    if let Some(state_home) = config.state_home.as_deref() {
        return match AndroidSessionLayout::resolve_from_env() {
            Ok(base) => {
                let saves = config.user_dir.clone().unwrap_or(base.saves);
                let state_dir = state_home.join("oot-universal");
                let layout = AndroidSessionLayout::from_roots(
                    saves,
                    base.backups,
                    state_dir,
                    base.shader_cache,
                )
                .map_err(|e| HeadlessError::Layout(describe_android_layout_error(&e)))?;
                Ok(Some(layout))
            }
            Err(err) => {
                if config.steam_action.is_some()
                    && !config.trigger_continue
                    && !config.import_legacy_saves
                {
                    Ok(None)
                } else {
                    Err(HeadlessError::Layout(describe_android_layout_error(&err)))
                }
            }
        };
    }

    match AndroidSessionLayout::resolve_from_env().ok() {
        Some(base) => match &config.user_dir {
            Some(user_dir) => {
                let layout = AndroidSessionLayout::from_roots(
                    user_dir.clone(),
                    base.backups,
                    base.state_dir,
                    base.shader_cache,
                )
                .map_err(|e| HeadlessError::Layout(describe_android_layout_error(&e)))?;
                Ok(Some(layout))
            }
            None => Ok(Some(base)),
        },
        None => Ok(None),
    }
}

/// Formats an [`IosSessionLayoutError`](oot_session::ios_lifecycle::IosSessionLayoutError)
/// without leaking host filesystem paths (`M10`).
#[cfg(target_os = "ios")]
pub(super) fn describe_ios_layout_error(
    err: &oot_session::ios_lifecycle::IosSessionLayoutError,
) -> String {
    redact_host_paths(&err.to_string())
}

/// Validates iOS `--data-home`, `--state-home`, and `--user-dir` overrides and resolves
/// the [`oot_session::ios_lifecycle::IosSessionLayout`] when configured or available in env.
///
/// Physical iPhone/iPad container provisioning and `AppGroup` entitlement validation remain
/// gated on `M17` hardware verification.
#[cfg(target_os = "ios")]
pub fn resolve_ios_layout_for_config(
    config: &HeadlessConfig,
) -> Result<Option<oot_session::ios_lifecycle::IosSessionLayout>, HeadlessError> {
    use oot_session::ios_lifecycle::IosSessionLayout;

    if let Some(data_home) = config.data_home.as_deref() {
        validate_dir_override(data_home, "--data-home")?;
    }
    if let Some(state_home) = config.state_home.as_deref() {
        validate_dir_override(state_home, "--state-home")?;
    }
    if let Some(user_dir) = config.user_dir.as_deref() {
        validate_user_dir_override(user_dir)?;
    }

    if let Some(data_home) = config.data_home.as_deref() {
        let saves = config
            .user_dir
            .clone()
            .unwrap_or_else(|| data_home.join("OOT-Universal/saves"));
        let backups = data_home.join("OOT-Universal/save-backups");
        let state_base = config.state_home.as_deref().unwrap_or(data_home);
        let state_dir = state_base.join("OOT-Universal");
        let layout = IosSessionLayout::from_roots(saves, backups, state_dir)
            .map_err(|e| HeadlessError::Layout(describe_ios_layout_error(&e)))?;
        return Ok(Some(layout));
    }

    if let Some(state_home) = config.state_home.as_deref() {
        return match IosSessionLayout::resolve_from_env() {
            Ok(base) => {
                let saves = config.user_dir.clone().unwrap_or(base.saves);
                let state_dir = state_home.join("OOT-Universal");
                let layout = IosSessionLayout::from_roots(saves, base.backups, state_dir)
                    .map_err(|e| HeadlessError::Layout(describe_ios_layout_error(&e)))?;
                Ok(Some(layout))
            }
            Err(err) => {
                if config.steam_action.is_some()
                    && !config.trigger_continue
                    && !config.import_legacy_saves
                {
                    Ok(None)
                } else {
                    Err(HeadlessError::Layout(describe_ios_layout_error(&err)))
                }
            }
        };
    }

    match IosSessionLayout::resolve_from_env().ok() {
        Some(base) => match &config.user_dir {
            Some(user_dir) => {
                let layout =
                    IosSessionLayout::from_roots(user_dir.clone(), base.backups, base.app_support)
                        .map_err(|e| HeadlessError::Layout(describe_ios_layout_error(&e)))?;
                Ok(Some(layout))
            }
            None => Ok(Some(base)),
        },
        None => Ok(None),
    }
}

/// Resolves the effective saves directory from `--user-dir` or the active platform save layout.
pub fn resolve_user_dir_for_config(
    config: &HeadlessConfig,
    #[cfg(target_os = "linux")] linux_layout: Option<
        &oot_platform_support::linux_paths::LinuxSaveLayout,
    >,
    #[cfg(target_os = "macos")] macos_layout: Option<
        &oot_session::macos_lifecycle::MacosSessionLayout,
    >,
    #[cfg(target_os = "android")] android_layout: Option<
        &oot_session::android_lifecycle::AndroidSessionLayout,
    >,
    #[cfg(target_os = "ios")] ios_layout: Option<&oot_session::ios_lifecycle::IosSessionLayout>,
    #[cfg(windows)] windows_layout: Option<&oot_session::windows_lifecycle::WindowsSessionLayout>,
) -> Option<PathBuf> {
    if let Some(dir) = &config.user_dir {
        return Some(dir.clone());
    }
    #[cfg(target_os = "linux")]
    if let Some(layout) = linux_layout {
        return Some(layout.saves.clone());
    }
    #[cfg(target_os = "macos")]
    if let Some(layout) = macos_layout {
        return Some(layout.saves.clone());
    }
    #[cfg(target_os = "android")]
    if let Some(layout) = android_layout {
        return Some(layout.saves.clone());
    }
    #[cfg(target_os = "ios")]
    if let Some(layout) = ios_layout {
        return Some(layout.saves.clone());
    }
    #[cfg(windows)]
    if let Some(layout) = windows_layout {
        return Some(layout.saves.clone());
    }
    None
}
