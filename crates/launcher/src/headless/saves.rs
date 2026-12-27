#[cfg(target_os = "android")]
use super::layout::describe_android_layout_error;
#[cfg(target_os = "linux")]
use super::layout::describe_linux_layout_error;
#[cfg(target_os = "macos")]
use super::layout::describe_macos_layout_error;
#[cfg(windows)]
use super::layout::describe_windows_layout_error;
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
use super::layout::{is_symlink_or_reparse_meta, validate_user_dir_override};
use super::*;

/// Redacted result of executing a [`SavesEffect`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavesActionResult {
    pub sync_status: SaveSyncStatus,
    pub latest_mtime: Option<u64>,
    pub slots: Vec<SaveSlotSummary>,
    pub backups: Vec<SaveBackupSummary>,
    pub summary: String,
}

/// Resolved directory roots for built-in `save-relay` cloud sync, honoring hermetic test isolation.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct BuiltinRelayRoots {
    pub config_home: Option<PathBuf>,
    pub data_home: Option<PathBuf>,
    pub allow_host_ambient: bool,
}

/// Resolves built-in `save-relay` directory roots from explicit overrides while refusing to probe
/// ambient host `PathVars::current()` when `allow_host_ambient` is `false` or
/// `OOT_DISABLE_BUILTIN_RELAY=1` is set.
pub fn resolve_relay_app_dirs_for_config(
    config_home: Option<&Path>,
    data_home: Option<&Path>,
    allow_host_ambient: bool,
) -> Option<BuiltinRelayRoots> {
    if std::env::var_os(oot_saves::relay::builtin::ENV_DISABLE_BUILTIN_RELAY)
        .is_some_and(|v| v == "1")
    {
        return None;
    }
    if let (Some(cfg), Some(data)) = (config_home, data_home) {
        return Some(BuiltinRelayRoots {
            config_home: Some(cfg.to_path_buf()),
            data_home: Some(data.to_path_buf()),
            allow_host_ambient: false,
        });
    }
    if !allow_host_ambient {
        return None;
    }
    Some(BuiltinRelayRoots {
        config_home: config_home.map(Path::to_path_buf),
        data_home: data_home.map(Path::to_path_buf),
        allow_host_ambient: true,
    })
}

/// Resolves directory roots for an explicit `--relay-*` CLI or GUI management command,
/// keeping single-sided `--config-home` / `--data-home` overrides hermetic.
fn resolve_explicit_relay_roots(config: &HeadlessConfig) -> BuiltinRelayRoots {
    match (config.config_home.as_deref(), config.data_home.as_deref()) {
        (Some(cfg), Some(data)) => BuiltinRelayRoots {
            config_home: Some(cfg.to_path_buf()),
            data_home: Some(data.to_path_buf()),
            allow_host_ambient: false,
        },
        (Some(cfg), None) => BuiltinRelayRoots {
            config_home: Some(cfg.to_path_buf()),
            data_home: Some(cfg.to_path_buf()),
            allow_host_ambient: false,
        },
        (None, Some(data)) => BuiltinRelayRoots {
            config_home: Some(data.to_path_buf()),
            data_home: Some(data.to_path_buf()),
            allow_host_ambient: false,
        },
        (None, None) => BuiltinRelayRoots {
            config_home: None,
            data_home: None,
            allow_host_ambient: true,
        },
    }
}

/// Opens a [`oot_saves::SelectedRelayBackend`] from explicit CLI relay config or optional
/// built-in `save-relay` roots, falling back cleanly to `LocalOnlyBackend` when unconfigured.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub(super) fn open_selected_relay_backend(
    save_relay: Option<&oot_saves::RelayBackendConfig>,
    builtin_roots: Option<&BuiltinRelayRoots>,
    saves_dir: &Path,
    limits: oot_saves::BackupLimits,
) -> Result<oot_saves::SelectedRelayBackend, HeadlessError> {
    let app_dirs = match builtin_roots {
        Some(roots) => match (roots.config_home.as_deref(), roots.data_home.as_deref()) {
            (Some(cfg), Some(data)) => Some(
                oot_saves::resolve_builtin_app_dirs(Some(cfg), Some(data))
                    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?,
            ),
            (cfg, data) if roots.allow_host_ambient => {
                oot_saves::resolve_builtin_app_dirs(cfg, data).ok()
            }
            _ => None,
        },
        None => None,
    };
    oot_saves::SelectedRelayBackend::from_config_or_builtin(
        save_relay,
        app_dirs.as_ref(),
        saves_dir,
        limits,
    )
    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))
}

/// Inspects the configured built-in `save-relay` account for `config` without touching the network.
pub fn inspect_builtin_relay_for_config(
    config: &HeadlessConfig,
) -> Result<Option<oot_saves::BuiltinRelayAccountSummary>, HeadlessError> {
    let Some(roots) = resolve_relay_app_dirs_for_config(
        config.config_home.as_deref(),
        config.data_home.as_deref(),
        config.allow_host_autodiscover(),
    ) else {
        return Ok(None);
    };
    let app_dirs = match (roots.config_home.as_deref(), roots.data_home.as_deref()) {
        (Some(cfg), Some(data)) => oot_saves::resolve_builtin_app_dirs(Some(cfg), Some(data)),
        (cfg, data) if roots.allow_host_ambient => oot_saves::resolve_builtin_app_dirs(cfg, data),
        _ => return Ok(None),
    }
    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
    oot_saves::inspect_builtin_relay_account(&app_dirs)
        .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))
}

/// Starts a built-in loopback OAuth sign-in flow for `provider` using `config`'s relay directories.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn start_builtin_oauth_signin_for_config(
    config: &HeadlessConfig,
    provider: oot_saves::CloudRelayProvider,
) -> Result<oot_saves::PendingBuiltinOauth, HeadlessError> {
    let roots = resolve_explicit_relay_roots(config);
    let app_dirs = oot_saves::resolve_builtin_app_dirs(
        roots.config_home.as_deref(),
        roots.data_home.as_deref(),
    )
    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
    oot_saves::start_builtin_oauth_signin(provider, &app_dirs, None)
        .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))
}

/// Signs out of the built-in `save-relay` account for `config`, clearing local config and keyring entries.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn sign_out_builtin_relay_for_config(config: &HeadlessConfig) -> Result<(), HeadlessError> {
    let roots = resolve_explicit_relay_roots(config);
    let app_dirs = oot_saves::resolve_builtin_app_dirs(
        roots.config_home.as_deref(),
        roots.data_home.as_deref(),
    )
    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
    oot_saves::sign_out_builtin_relay_at(&app_dirs)
        .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))
}

/// Runs built-in loopback OAuth sign-in for a provider slug (`"gdrive"` or `"dropbox"`),
/// invoking `on_auth_url` with the authorization URL before awaiting the loopback callback.
///
/// Returns `(provider_label, redacted_device)` on success.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub fn run_builtin_oauth_signin_for_slug(
    config: &HeadlessConfig,
    provider_slug: &str,
    timeout: std::time::Duration,
    on_auth_url: impl FnOnce(&str),
) -> Result<(String, String), HeadlessError> {
    let provider = match provider_slug {
        "gdrive" => oot_saves::CloudRelayProvider::GoogleDrive,
        "dropbox" => oot_saves::CloudRelayProvider::Dropbox,
        _ => {
            return Err(HeadlessError::Saves(
                "unsupported OAuth provider slug".to_owned(),
            ));
        }
    };
    let pending = start_builtin_oauth_signin_for_config(config, provider)?;
    on_auth_url(pending.auth_url());
    let summary = oot_saves::finish_builtin_oauth_signin(pending, timeout)
        .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
    Ok((
        summary.service_label().to_owned(),
        redact_host_paths(&summary.device),
    ))
}

/// Formats a path-free and token-free summary for a configured built-in `save-relay` account.
fn format_builtin_relay_summary(summary: &oot_saves::BuiltinRelayAccountSummary) -> String {
    let mut out = String::new();
    out.push_str(&format!("relay.provider={}\n", summary.service_label()));
    out.push_str("relay.status=Configured\n");
    out.push_str(&format!(
        "relay.device={}\n",
        redact_host_paths(&summary.device)
    ));
    out
}

/// Reads a Nextcloud app password from `OOT_RELAY_PASSWORD` or a single bounded line on stdin.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn read_nextcloud_password() -> Result<String, HeadlessError> {
    use std::io::BufRead;

    const MAX_PASSWORD_BYTES: usize = 4096;

    if let Ok(env_pw) = std::env::var("OOT_RELAY_PASSWORD") {
        let trimmed = env_pw.trim_end_matches(['\r', '\n']);
        if !trimmed.is_empty() {
            return Ok(trimmed.to_owned());
        }
    }
    let stdin = io::stdin();
    let mut line = String::new();
    let read = stdin
        .lock()
        .read_line(&mut line)
        .map_err(HeadlessError::Io)?;
    if read == 0 || line.len() > MAX_PASSWORD_BYTES {
        return Err(HeadlessError::Usage(
            "Nextcloud app password is required via OOT_RELAY_PASSWORD or stdin".to_owned(),
        ));
    }
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.is_empty() {
        return Err(HeadlessError::Usage(
            "Nextcloud app password must not be empty".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Executes a `--relay-status`, `--relay-setup-nextcloud`, `--relay-signin`, or `--relay-signout`
/// CLI action and returns path-free, token-free output text.
pub fn execute_relay_cli_action(
    config: &HeadlessConfig,
    action: &RelayCliAction,
) -> Result<String, HeadlessError> {
    let roots = resolve_explicit_relay_roots(config);
    let app_dirs = oot_saves::resolve_builtin_app_dirs(
        roots.config_home.as_deref(),
        roots.data_home.as_deref(),
    )
    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;

    match action {
        RelayCliAction::Status => {
            let summary = oot_saves::inspect_builtin_relay_account(&app_dirs)
                .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
            match summary {
                Some(acct) => Ok(format_builtin_relay_summary(&acct)),
                None => Ok("relay.provider=Off\nrelay.status=Not configured\n".to_owned()),
            }
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        RelayCliAction::SetupNextcloud { server_url, user } => {
            let password = read_nextcloud_password()?;
            let summary =
                oot_saves::setup_builtin_nextcloud_at(&app_dirs, server_url, user, &password, None)
                    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
            Ok(format_builtin_relay_summary(&summary))
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        RelayCliAction::SignIn { provider } => {
            use std::io::Write;
            let pending = oot_saves::start_builtin_oauth_signin(*provider, &app_dirs, None)
                .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
            println!("relay.auth_url={}", pending.auth_url());
            let _ = io::stdout().flush();
            let summary = oot_saves::finish_builtin_oauth_signin(
                pending,
                std::time::Duration::from_secs(300),
            )
            .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
            Ok(format_builtin_relay_summary(&summary))
        }
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        RelayCliAction::SignOut => {
            oot_saves::sign_out_builtin_relay_at(&app_dirs)
                .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
            Ok("relay.provider=Off\nrelay.status=Signed out\n".to_owned())
        }
        #[cfg(any(target_os = "android", target_os = "ios"))]
        RelayCliAction::SetupNextcloud { .. }
        | RelayCliAction::SignIn { .. }
        | RelayCliAction::SignOut => Err(HeadlessError::Saves(
            "built-in desktop save-relay sign-in is not supported on mobile targets".to_owned(),
        )),
    }
}

/// Shared OS-agnostic core computing [`SaveSlotSummary`] and [`SaveBackupSummary`] lists.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn read_saves_slots_and_backups_core(
    user_dir: Option<&Path>,
    layout_saves: Option<&Path>,
    backups_dir: Option<&Path>,
) -> (Vec<SaveSlotSummary>, Vec<SaveBackupSummary>) {
    let backups = backups_dir.map_or_else(Vec::new, read_backup_summaries_at);
    let has_backup = !backups.is_empty();
    let mut slots = Vec::new();
    let saves_dir = user_dir.or(layout_saves);
    if let Some(dir) = saves_dir {
        if dir_has_regular_file(dir) {
            slots.push(SaveSlotSummary {
                slot_id: "local".to_owned(),
                display_name: "Local Save".to_owned(),
                progress_summary: String::new(),
                last_device: String::new(),
                updated_at_utc: String::new(),
                has_backup,
            });
        }
    }
    (slots, backups)
}

/// Shared OS-agnostic core constructing [`SavesViewModel`] from save/backup/state paths.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn build_saves_view_model_core(
    user_dir: Option<&Path>,
    layout_saves: Option<&Path>,
    backups_dir: Option<&Path>,
    state_file: Option<&Path>,
) -> SavesViewModel {
    let (slots, backups) = read_saves_slots_and_backups_core(user_dir, layout_saves, backups_dir);
    let sync_status = state_file
        .and_then(|path| oot_saves::read_session_state(path).ok())
        .filter(|s| s.pending_push)
        .map_or(SaveSyncStatus::Synced, |_| SaveSyncStatus::OfflineDeferred);
    SavesViewModel::new(slots, backups, sync_status)
}

/// Computes current [`SaveSlotSummary`] and [`SaveBackupSummary`] lists from local save files and backup receipts.
pub fn read_saves_slots_and_backups(
    user_dir: Option<&Path>,
    #[cfg(target_os = "linux")] linux_layout: Option<
        &oot_platform_support::linux_paths::LinuxSaveLayout,
    >,
    #[cfg(target_os = "macos")] macos_layout: Option<
        &oot_session::macos_lifecycle::MacosSessionLayout,
    >,
    #[cfg(target_os = "android")] android_layout: Option<
        &oot_session::android_lifecycle::AndroidSessionLayout,
    >,
    #[cfg(windows)] windows_layout: Option<&oot_session::windows_lifecycle::WindowsSessionLayout>,
) -> (Vec<SaveSlotSummary>, Vec<SaveBackupSummary>) {
    #[cfg(target_os = "linux")]
    {
        read_saves_slots_and_backups_core(
            user_dir,
            linux_layout.map(|l| l.saves.as_path()),
            linux_layout.map(|l| l.backups.as_path()),
        )
    }
    #[cfg(windows)]
    {
        read_saves_slots_and_backups_core(
            user_dir,
            windows_layout.map(|l| l.saves.as_path()),
            windows_layout.map(|l| l.backups.as_path()),
        )
    }
    #[cfg(target_os = "macos")]
    {
        read_saves_slots_and_backups_core(
            user_dir,
            macos_layout.map(|l| l.saves.as_path()),
            macos_layout.map(|l| l.backups.as_path()),
        )
    }
    #[cfg(target_os = "android")]
    {
        read_saves_slots_and_backups_core(
            user_dir,
            android_layout.map(|l| l.saves.as_path()),
            android_layout.map(|l| l.backups.as_path()),
        )
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    )))]
    {
        let _ = user_dir;
        (Vec::new(), Vec::new())
    }
}

/// Builds a [`SavesViewModel`] reflecting local save presence, verified backup receipt, and session state.
pub fn build_saves_view_model(
    user_dir: Option<&Path>,
    #[cfg(target_os = "linux")] linux_layout: Option<
        &oot_platform_support::linux_paths::LinuxSaveLayout,
    >,
    #[cfg(target_os = "macos")] macos_layout: Option<
        &oot_session::macos_lifecycle::MacosSessionLayout,
    >,
    #[cfg(target_os = "android")] android_layout: Option<
        &oot_session::android_lifecycle::AndroidSessionLayout,
    >,
    #[cfg(windows)] windows_layout: Option<&oot_session::windows_lifecycle::WindowsSessionLayout>,
) -> SavesViewModel {
    #[cfg(target_os = "linux")]
    {
        build_saves_view_model_core(
            user_dir,
            linux_layout.map(|l| l.saves.as_path()),
            linux_layout.map(|l| l.backups.as_path()),
            linux_layout.map(|l| l.session_state.as_path()),
        )
    }
    #[cfg(windows)]
    {
        build_saves_view_model_core(
            user_dir,
            windows_layout.map(|l| l.saves.as_path()),
            windows_layout.map(|l| l.backups.as_path()),
            windows_layout.map(|l| l.session_state.as_path()),
        )
    }
    #[cfg(target_os = "macos")]
    {
        build_saves_view_model_core(
            user_dir,
            macos_layout.map(|l| l.saves.as_path()),
            macos_layout.map(|l| l.backups.as_path()),
            macos_layout.map(|l| l.session_state.as_path()),
        )
    }
    #[cfg(target_os = "android")]
    {
        build_saves_view_model_core(
            user_dir,
            android_layout.map(|l| l.saves.as_path()),
            android_layout.map(|l| l.backups.as_path()),
            android_layout.map(|l| l.session_state.as_path()),
        )
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    )))]
    {
        let _ = user_dir;
        SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::Synced)
    }
}

/// Traverses up to 16 directory levels and 1,024 entries in `dir` without following symlinks
/// or Win32 reparse points and returns `true` if any regular file exists.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn dir_has_regular_file(dir: &Path) -> bool {
    const MAX_SCAN_DEPTH: usize = 16;
    const MAX_SCAN_ENTRIES: usize = 1024;

    let Ok(meta) = std::fs::symlink_metadata(dir) else {
        return false;
    };
    if is_symlink_or_reparse_meta(&meta) || !meta.is_dir() {
        return false;
    }
    let mut visited = 0usize;
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((cur, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&cur) else {
            continue;
        };
        for entry in entries {
            if visited >= MAX_SCAN_ENTRIES {
                return false;
            }
            visited += 1;
            let Ok(entry) = entry else {
                continue;
            };
            let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if is_symlink_or_reparse_meta(&meta) {
                continue;
            }
            if meta.is_file() {
                return true;
            } else if meta.is_dir() && depth < MAX_SCAN_DEPTH {
                stack.push((entry.path(), depth + 1));
            }
        }
    }
    false
}

/// Reads verified backup receipt metadata from `backups_dir` into [`SaveBackupSummary`] entries.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn read_backup_summaries_at(backups_dir: &Path) -> Vec<SaveBackupSummary> {
    let Ok(receipt) = oot_saves::read_receipt(backups_dir, &oot_saves::BackupLimits::default())
    else {
        return Vec::new();
    };
    vec![SaveBackupSummary {
        backup_id: receipt.generation,
        slot_id: "local".to_owned(),
        created_at_utc: String::new(),
        verified: true,
    }]
}

/// Runs the one-time legacy ProjectReLink save import on Linux and returns a path-free summary.
#[cfg(target_os = "linux")]
pub fn run_legacy_save_import(
    linux_layout: Option<&oot_platform_support::linux_paths::LinuxSaveLayout>,
) -> Result<LegacyImportSummary, HeadlessError> {
    let Some(layout) = linux_layout else {
        return Err(HeadlessError::Layout(
            "missing XDG data/state layout for legacy save import".to_owned(),
        ));
    };
    let report = layout
        .import_legacy_saves()
        .map_err(|e| HeadlessError::Layout(describe_linux_layout_error(&e)))?;
    Ok(LegacyImportSummary {
        files: report.files,
        bytes: report.bytes,
        skipped: report.skipped,
    })
}

/// Rejects legacy save import on non-Linux hosts with [`HeadlessError::Layout`].
#[cfg(not(target_os = "linux"))]
pub fn run_legacy_save_import() -> Result<LegacyImportSummary, HeadlessError> {
    Err(HeadlessError::Layout(
        "legacy save import is only supported on Linux".to_owned(),
    ))
}

/// Executes a [`SavesEffect`] (`BackupSlot`, `RestoreBackup`, `RetrySync`, or `ExitToContinue`) cleanly
/// using the default offline [`oot_saves::LocalOnlyBackend`] selection.
pub fn execute_saves_effect(
    effect: SavesEffect,
    current_status: SaveSyncStatus,
    #[cfg(target_os = "linux")] linux_layout: Option<
        &oot_platform_support::linux_paths::LinuxSaveLayout,
    >,
    #[cfg(target_os = "macos")] macos_layout: Option<
        &oot_session::macos_lifecycle::MacosSessionLayout,
    >,
    #[cfg(target_os = "android")] android_layout: Option<
        &oot_session::android_lifecycle::AndroidSessionLayout,
    >,
    #[cfg(windows)] windows_layout: Option<&oot_session::windows_lifecycle::WindowsSessionLayout>,
) -> Result<SavesActionResult, HeadlessError> {
    execute_saves_effect_with_relay_and_builtin(
        effect,
        current_status,
        None,
        None,
        #[cfg(target_os = "linux")]
        linux_layout,
        #[cfg(target_os = "macos")]
        macos_layout,
        #[cfg(target_os = "android")]
        android_layout,
        #[cfg(windows)]
        windows_layout,
    )
}

/// Executes a [`SavesEffect`] (`BackupSlot`, `RestoreBackup`, `RetrySync`, or `ExitToContinue`) cleanly
/// using [`oot_saves::SelectedRelayBackend`] built from optional `save_relay` configuration.
pub fn execute_saves_effect_with_relay(
    effect: SavesEffect,
    current_status: SaveSyncStatus,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
    #[cfg(target_os = "linux")] linux_layout: Option<
        &oot_platform_support::linux_paths::LinuxSaveLayout,
    >,
    #[cfg(target_os = "macos")] macos_layout: Option<
        &oot_session::macos_lifecycle::MacosSessionLayout,
    >,
    #[cfg(target_os = "android")] android_layout: Option<
        &oot_session::android_lifecycle::AndroidSessionLayout,
    >,
    #[cfg(windows)] windows_layout: Option<&oot_session::windows_lifecycle::WindowsSessionLayout>,
) -> Result<SavesActionResult, HeadlessError> {
    execute_saves_effect_with_relay_and_builtin(
        effect,
        current_status,
        save_relay,
        None,
        #[cfg(target_os = "linux")]
        linux_layout,
        #[cfg(target_os = "macos")]
        macos_layout,
        #[cfg(target_os = "android")]
        android_layout,
        #[cfg(windows)]
        windows_layout,
    )
}

/// Executes a [`SavesEffect`] using [`oot_saves::SelectedRelayBackend`] built from optional CLI
/// `save_relay` configuration or built-in `save-relay` account roots.
pub fn execute_saves_effect_with_relay_and_builtin(
    effect: SavesEffect,
    current_status: SaveSyncStatus,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
    builtin_roots: Option<&BuiltinRelayRoots>,
    #[cfg(target_os = "linux")] linux_layout: Option<
        &oot_platform_support::linux_paths::LinuxSaveLayout,
    >,
    #[cfg(target_os = "macos")] macos_layout: Option<
        &oot_session::macos_lifecycle::MacosSessionLayout,
    >,
    #[cfg(target_os = "android")] android_layout: Option<
        &oot_session::android_lifecycle::AndroidSessionLayout,
    >,
    #[cfg(windows)] windows_layout: Option<&oot_session::windows_lifecycle::WindowsSessionLayout>,
) -> Result<SavesActionResult, HeadlessError> {
    #[cfg(target_os = "linux")]
    {
        let Some(layout) = linux_layout else {
            return Err(HeadlessError::Layout(
                "missing XDG data/state layout for save action".to_owned(),
            ));
        };
        validate_user_dir_override(&layout.saves)?;
        layout
            .ensure_layout()
            .map_err(|e| HeadlessError::Layout(describe_linux_layout_error(&e)))?;
        execute_saves_effect_core(
            &layout.saves,
            &layout.backups,
            &layout.session_state,
            &layout.lock,
            effect,
            current_status,
            save_relay,
            builtin_roots,
        )
    }
    #[cfg(windows)]
    {
        let Some(layout) = windows_layout else {
            return Err(HeadlessError::Layout(
                "missing Windows AppData layout for save action".to_owned(),
            ));
        };
        validate_user_dir_override(&layout.saves)?;
        layout
            .ensure_layout()
            .map_err(|e| HeadlessError::Layout(describe_windows_layout_error(&e)))?;
        execute_saves_effect_core(
            &layout.saves,
            &layout.backups,
            &layout.session_state,
            &layout.lock,
            effect,
            current_status,
            save_relay,
            builtin_roots,
        )
    }
    #[cfg(target_os = "macos")]
    {
        let Some(layout) = macos_layout else {
            return Err(HeadlessError::Layout(
                "missing macOS Application Support layout for save action".to_owned(),
            ));
        };
        validate_user_dir_override(&layout.saves)?;
        layout
            .ensure_layout()
            .map_err(|e| HeadlessError::Layout(describe_macos_layout_error(&e)))?;
        execute_saves_effect_core(
            &layout.saves,
            &layout.backups,
            &layout.session_state,
            &layout.lock,
            effect,
            current_status,
            save_relay,
            builtin_roots,
        )
    }
    #[cfg(target_os = "android")]
    {
        let Some(layout) = android_layout else {
            return Err(HeadlessError::Layout(
                "missing Android app-private layout for save action".to_owned(),
            ));
        };
        validate_user_dir_override(&layout.saves)?;
        layout
            .ensure_layout()
            .map_err(|e| HeadlessError::Layout(describe_android_layout_error(&e)))?;
        execute_saves_effect_core(
            &layout.saves,
            &layout.backups,
            &layout.session_state,
            &layout.lock,
            effect,
            current_status,
            save_relay,
            builtin_roots,
        )
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    )))]
    {
        let _ = (effect, current_status, save_relay, builtin_roots);
        Err(HeadlessError::Saves(
            "save actions are only wired on Linux, macOS, Android, and Windows".to_owned(),
        ))
    }
}

/// Removes a stale staging or rollback entry without entering symlinks or Win32 reparse points.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn remove_stale_restore_entry(path: &Path) -> Result<(), HeadlessError> {
    match std::fs::symlink_metadata(path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(HeadlessError::Io(err)),
        Ok(meta) if is_symlink_or_reparse_meta(&meta) => {
            #[cfg(windows)]
            {
                std::fs::remove_dir(path)
                    .or_else(|_| std::fs::remove_file(path))
                    .map_err(HeadlessError::Io)
            }
            #[cfg(not(windows))]
            {
                std::fs::remove_file(path).map_err(HeadlessError::Io)
            }
        }
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path).map_err(HeadlessError::Io),
        Ok(_) => std::fs::remove_file(path).map_err(HeadlessError::Io),
    }
}

/// Verifies `path` is a real non-symlink, non-reparse directory.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn verify_real_non_symlink_dir(path: &Path, err_msg: &'static str) -> Result<(), HeadlessError> {
    let meta = std::fs::symlink_metadata(path).map_err(HeadlessError::Io)?;
    if is_symlink_or_reparse_meta(&meta) || !meta.is_dir() {
        return Err(HeadlessError::Layout(err_msg.to_owned()));
    }
    Ok(())
}

/// Platform-specific staging directory verification token (`(dev, ino)` on Linux; unit elsewhere).
#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
struct StagingDirToken((u64, u64));

/// Platform-specific staging directory verification token (zero-sized outside Linux).
#[cfg(any(target_os = "macos", target_os = "android", windows))]
#[derive(Clone, Copy)]
struct StagingDirToken;

/// Verifies `path` is a real non-symlink directory owned by the current effective UID on Linux,
/// matching `expected_id` when provided, and enforces mode `0700` via `fchmod(2)`.
#[cfg(target_os = "linux")]
fn verify_and_chmod_owned_staging_dir(
    path: &Path,
    expected_id: Option<(u64, u64)>,
) -> Result<(u64, u64), HeadlessError> {
    use std::os::unix::fs::MetadataExt;
    use std::os::unix::io::AsRawFd;

    extern "C" {
        fn geteuid() -> u32;
        fn fchmod(fd: i32, mode: u32) -> i32;
    }

    let euid = unsafe { geteuid() };
    let meta = std::fs::symlink_metadata(path).map_err(HeadlessError::Io)?;
    if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
        return Err(HeadlessError::Layout(
            "restore staging path must be a real non-symlink directory".to_owned(),
        ));
    }
    if meta.uid() != euid {
        return Err(HeadlessError::Layout(
            "restore staging directory must be owned by current user".to_owned(),
        ));
    }
    let id = (meta.dev(), meta.ino());
    if let Some(exp) = expected_id {
        if id != exp {
            return Err(HeadlessError::Layout(
                "restore staging directory identity changed unexpectedly".to_owned(),
            ));
        }
    }
    let dir_file = std::fs::File::open(path).map_err(HeadlessError::Io)?;
    let open_meta = dir_file.metadata().map_err(HeadlessError::Io)?;
    if !open_meta.is_dir() || (open_meta.dev(), open_meta.ino()) != id || open_meta.uid() != euid {
        return Err(HeadlessError::Layout(
            "restore staging descriptor did not match verified directory".to_owned(),
        ));
    }
    if open_meta.mode() & 0o777 != 0o700 && unsafe { fchmod(dir_file.as_raw_fd(), 0o700) } != 0 {
        return Err(HeadlessError::Io(io::Error::last_os_error()));
    }
    Ok(id)
}

/// Creates a private non-recursive restore staging directory and returns its verification token.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn create_restore_staging_dir(staging: &Path) -> Result<StagingDirToken, HeadlessError> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(staging)?;
    #[cfg(target_os = "linux")]
    {
        verify_and_chmod_owned_staging_dir(staging, None).map(StagingDirToken)
    }
    #[cfg(not(target_os = "linux"))]
    {
        verify_real_non_symlink_dir(
            staging,
            "restore staging path must be a real non-symlink directory",
        )?;
        Ok(StagingDirToken)
    }
}

/// Re-verifies an existing restore staging directory against `token` before rename/swap.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
fn verify_restore_staging_dir(staging: &Path, token: StagingDirToken) -> Result<(), HeadlessError> {
    #[cfg(target_os = "linux")]
    {
        let _ = verify_and_chmod_owned_staging_dir(staging, Some(token.0))?;
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let StagingDirToken = token;
        verify_real_non_symlink_dir(
            staging,
            "restore staging path must be a real non-symlink directory",
        )
    }
}

/// Shared OS-agnostic core executing [`SavesEffect`] on validated `saves`, `backups`, `state_file`,
/// and `lock_file` paths.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
#[allow(clippy::too_many_arguments)]
fn execute_saves_effect_core(
    saves_dir: &Path,
    backups_dir: &Path,
    state_file: &Path,
    lock_file: &Path,
    effect: SavesEffect,
    current_status: SaveSyncStatus,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
    builtin_roots: Option<&BuiltinRelayRoots>,
) -> Result<SavesActionResult, HeadlessError> {
    use oot_saves::{
        back_up, restore, BackupLimits, EntryKind, PersistedSaveRelaySession, RetryOutcome,
        SaveRootLock,
    };
    use std::sync::atomic::{AtomicU64, Ordering};

    static RESTORE_SEQ: AtomicU64 = AtomicU64::new(0);
    let limits = BackupLimits::default();

    match effect {
        SavesEffect::BackupSlot { .. } => {
            let _lock = SaveRootLock::acquire(lock_file, saves_dir)
                .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
            let receipt = back_up(saves_dir, backups_dir, &limits)
                .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
            let files = receipt
                .entries
                .iter()
                .filter(|e| matches!(e.kind, EntryKind::File { .. }))
                .count();
            let mtime = read_latest_save_mtime_unix_secs(saves_dir)?;
            let (slots, backups) = read_saves_slots_and_backups_core(
                Some(saves_dir),
                Some(saves_dir),
                Some(backups_dir),
            );
            Ok(SavesActionResult {
                sync_status: current_status,
                latest_mtime: mtime,
                slots,
                backups,
                summary: format!("backup:{files}"),
            })
        }
        SavesEffect::RestoreBackup { .. } => {
            let _lock = SaveRootLock::acquire(lock_file, saves_dir)
                .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
            let saves_parent = saves_dir
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .ok_or_else(|| {
                    HeadlessError::Layout(
                        "saves directory must have a non-empty parent directory".to_owned(),
                    )
                })?;
            verify_real_non_symlink_dir(
                saves_parent,
                "saves parent must be a real non-symlink directory",
            )?;

            let seq = RESTORE_SEQ.fetch_add(1, Ordering::Relaxed);
            let pid = std::process::id();
            // Stage directly beside `saves_dir` so `rename` never crosses filesystems (`EXDEV`).
            let staging = saves_parent.join(format!(".restore-staging-{pid}-{seq}"));
            let prev = saves_parent.join(format!(".restore-prev-{pid}-{seq}"));
            remove_stale_restore_entry(&staging)?;
            remove_stale_restore_entry(&prev)?;

            let staging_token = match create_restore_staging_dir(&staging) {
                Ok(token) => token,
                Err(err) => {
                    let _ = remove_stale_restore_entry(&staging);
                    return Err(err);
                }
            };

            let receipt = match restore(backups_dir, &staging, &limits) {
                Ok(r) => r,
                Err(err) => {
                    let _ = remove_stale_restore_entry(&staging);
                    return Err(HeadlessError::Saves(redact_host_paths(&err.to_string())));
                }
            };
            if let Err(err) = verify_restore_staging_dir(&staging, staging_token) {
                let _ = remove_stale_restore_entry(&staging);
                return Err(err);
            }

            let had_saves = match std::fs::symlink_metadata(saves_dir) {
                Ok(meta) => {
                    if is_symlink_or_reparse_meta(&meta) || !meta.is_dir() {
                        let _ = remove_stale_restore_entry(&staging);
                        return Err(HeadlessError::Layout(
                            "saves target must be a real non-symlink directory".to_owned(),
                        ));
                    }
                    true
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => false,
                Err(err) => {
                    let _ = remove_stale_restore_entry(&staging);
                    return Err(HeadlessError::Io(err));
                }
            };
            if had_saves {
                match std::fs::symlink_metadata(&prev) {
                    Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                    Ok(_) => {
                        let _ = remove_stale_restore_entry(&staging);
                        return Err(HeadlessError::Layout(
                            "restore backup staging target already exists".to_owned(),
                        ));
                    }
                    Err(err) => {
                        let _ = remove_stale_restore_entry(&staging);
                        return Err(HeadlessError::Io(err));
                    }
                }
                if let Err(err) = std::fs::rename(saves_dir, &prev) {
                    let _ = remove_stale_restore_entry(&staging);
                    return Err(HeadlessError::Io(err));
                }
            }
            if let Err(err) = verify_restore_staging_dir(&staging, staging_token) {
                if had_saves {
                    let _ = std::fs::rename(&prev, saves_dir);
                }
                let _ = remove_stale_restore_entry(&staging);
                return Err(err);
            }
            if let Err(err) = std::fs::rename(&staging, saves_dir) {
                if had_saves {
                    let _ = std::fs::rename(&prev, saves_dir);
                }
                let _ = remove_stale_restore_entry(&staging);
                return Err(HeadlessError::Io(err));
            }
            if had_saves {
                let _ = remove_stale_restore_entry(&prev);
            }

            let files = receipt
                .entries
                .iter()
                .filter(|e| matches!(e.kind, EntryKind::File { .. }))
                .count();
            let mtime = read_latest_save_mtime_unix_secs(saves_dir)?;
            let (slots, backups) = read_saves_slots_and_backups_core(
                Some(saves_dir),
                Some(saves_dir),
                Some(backups_dir),
            );
            Ok(SavesActionResult {
                sync_status: current_status,
                latest_mtime: mtime,
                slots,
                backups,
                summary: format!("restore:{files}"),
            })
        }
        SavesEffect::RetrySync => {
            let lock = SaveRootLock::acquire(lock_file, saves_dir)
                .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
            let mut sess = PersistedSaveRelaySession::open_locked(
                lock,
                saves_dir.to_path_buf(),
                backups_dir.to_path_buf(),
                state_file.to_path_buf(),
                limits,
            )
            .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
            let mut backend =
                open_selected_relay_backend(save_relay, builtin_roots, saves_dir, limits)?;
            let outcome = sess
                .retry_pending_push(&mut backend)
                .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
            let next_status = match outcome {
                RetryOutcome::NothingPending
                | RetryOutcome::AlreadySynced { .. }
                | RetryOutcome::Pushed { .. } => SaveSyncStatus::Synced,
                RetryOutcome::DeferredDirtySession => SaveSyncStatus::PendingPush,
                RetryOutcome::StillOffline => SaveSyncStatus::OfflineDeferred,
                RetryOutcome::PushFailedDeferred => {
                    SaveSyncStatus::Failed(oot_contracts::SaveSyncFailure::RelayUnavailable)
                }
                RetryOutcome::Conflict { .. } => SaveSyncStatus::Conflict,
            };
            let mtime = read_latest_save_mtime_unix_secs(saves_dir)?;
            let (slots, backups) = read_saves_slots_and_backups_core(
                Some(saves_dir),
                Some(saves_dir),
                Some(backups_dir),
            );
            Ok(SavesActionResult {
                sync_status: next_status,
                latest_mtime: mtime,
                slots,
                backups,
                summary: format!("retry:{next_status:?}"),
            })
        }
        SavesEffect::ExitToContinue => {
            let (slots, backups) = read_saves_slots_and_backups_core(
                Some(saves_dir),
                Some(saves_dir),
                Some(backups_dir),
            );
            Ok(SavesActionResult {
                sync_status: current_status,
                latest_mtime: read_latest_save_mtime_unix_secs(saves_dir)?,
                slots,
                backups,
                summary: "exit".to_owned(),
            })
        }
    }
}

/// Runs a save-mutating closure under `R14`/`M19` staged backup protection with automatic restore on failure.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub fn run_save_mutation_with_staged_backup<T, F>(
    save_root: &Path,
    backup_root: &Path,
    unix_secs: u64,
    mutate: F,
) -> Result<T, HeadlessError>
where
    F: FnOnce(&Path) -> Result<T, HeadlessError>,
{
    let guard = crate::services::app_dirs_settings::StagedSaveBackupGuard::new(
        save_root.to_path_buf(),
        backup_root.to_path_buf(),
    );
    guard
        .run_with_backup(unix_secs, mutate)
        .map_err(|e| HeadlessError::Saves(e.to_string()))
}

/// Non-1.0 fallback stub for `run_save_mutation_with_staged_backup`.
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
)))]
pub fn run_save_mutation_with_staged_backup<T, F>(
    save_root: &Path,
    _backup_root: &Path,
    _unix_secs: u64,
    mutate: F,
) -> Result<T, HeadlessError>
where
    F: FnOnce(&Path) -> Result<T, HeadlessError>,
{
    mutate(save_root)
}

/// Restores the most recent staged backup snapshot into `save_root`, returning its path when present.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
))]
pub fn restore_latest_staged_backup(
    save_root: &Path,
    backup_root: &Path,
    unix_secs: u64,
) -> Result<Option<PathBuf>, HeadlessError> {
    let guard = crate::services::app_dirs_settings::StagedSaveBackupGuard::new(
        save_root.to_path_buf(),
        backup_root.to_path_buf(),
    );
    let backups = guard
        .list_backups()
        .map_err(|e| HeadlessError::Saves(e.to_string()))?;
    let Some(latest) = backups.into_iter().last() else {
        return Ok(None);
    };
    let Some(stamp_name) = latest.file_name().and_then(|n| n.to_str()) else {
        return Err(HeadlessError::Saves(
            "latest backup directory has a non-UTF-8 name".to_owned(),
        ));
    };
    let restored = guard
        .restore_snapshot(stamp_name, unix_secs)
        .map_err(|e| HeadlessError::Saves(e.to_string()))?;
    Ok(Some(restored))
}

/// Non-1.0 fallback stub for `restore_latest_staged_backup`.
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    windows
)))]
pub fn restore_latest_staged_backup(
    _save_root: &Path,
    _backup_root: &Path,
    _unix_secs: u64,
) -> Result<Option<PathBuf>, HeadlessError> {
    Ok(None)
}
