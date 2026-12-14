//! Headless driver for `oot-launcher` (E5, F12).
//!
//! Supports `--continue`, `--print-state`, `--game-mode`, Steam shortcut
//! management (`--add-to-steam`, `--remove-from-steam`, `--steam-status`), and
//! scripted [`Nav`] commands on stdin. On Linux (`#[cfg(target_os = "linux")]`),
//! wires Continue execution to [`oot_session::run_continue`] and
//! [`oot_saves::LocalOnlyBackend`], and Steam integration to
//! [`crate::services::SteamService`].

use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

use oot_contracts::continue_session::{Effect as SessionEffect, OperationId};
use oot_contracts::launcher_focus::Focus;
use oot_contracts::setup_progress::SetupEvent;
use oot_contracts::{
    AboutSummary, Architecture, CopyIdentity, LaunchMode, LauncherPage, LicenseInfo,
    SaveSyncStatus, SavesViewModel, Settings, SteamAction, SteamShortcutState, TargetPlatform,
    TargetProfile, ToolchainConsent,
};

use crate::services::{
    SettingsService, SettingsServiceError, SettingsStore, SetupRequest, SetupService,
    SetupServiceError, SteamActionOutcome, SteamConfig, SteamService, SteamServiceError,
    SyntheticSetupService,
};
use crate::{read_latest_save_mtime_unix_secs, App, AppEffect, AppEvent, Nav, Snapshot};

/// Configuration for one headless run.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HeadlessConfig {
    pub trigger_continue: bool,
    pub print_state: bool,
    pub read_stdin: bool,
    pub verified: bool,
    pub auto_setup: bool,
    pub game_mode: bool,
    pub steam_action: Option<SteamAction>,
    pub steam_root: Option<PathBuf>,
    pub steam_home: Option<PathBuf>,
    pub steam_proc_root: Option<PathBuf>,
    pub steam_user: Option<u32>,
    pub steam_exe: Option<PathBuf>,
    pub allow_running_steam: bool,
    pub settings_path: Option<PathBuf>,
    pub config_home: Option<PathBuf>,
    pub data_home: Option<PathBuf>,
    pub state_home: Option<PathBuf>,
    pub runtime: Option<PathBuf>,
    pub user_dir: Option<PathBuf>,
    pub cli_navs: Vec<Nav>,
}

/// Summary of a Linux session run, redacted of host paths.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionSummary {
    pub exit: String,
    pub sync_status: SaveSyncStatus,
    pub error: Option<String>,
}

/// Summary of a Steam shortcut action, redacted of host paths.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteamSummary {
    pub action: &'static str,
    pub app_name: &'static str,
    pub app_id: u32,
    pub game_id: u64,
    pub steam_running: Option<bool>,
    pub restart_required: Option<bool>,
    pub state: SteamShortcutState,
    pub artwork_complete: bool,
    pub user_count: usize,
}

/// Result of running the headless launcher driver.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeadlessOutcome {
    pub snapshot: Snapshot,
    pub session_summary: Option<SessionSummary>,
    pub steam_summary: Option<SteamSummary>,
}

/// Errors returned by CLI parsing or headless execution.
#[derive(Debug)]
pub enum HeadlessError {
    Usage(String),
    UnknownNavCommand(String),
    Settings(SettingsServiceError),
    Setup(SetupServiceError),
    Steam(SteamServiceError),
    MissingRuntimePath,
    ContinueNotLaunched,
    Io(io::Error),
    #[cfg(target_os = "linux")]
    Layout(String),
    SessionUnsupportedOnHost,
}

impl fmt::Display for HeadlessError {
    /// Formats a user-facing description of the headless CLI or execution failure.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(msg) => f.write_str(msg),
            Self::UnknownNavCommand(cmd) => write!(f, "unknown Nav command: {cmd}"),
            Self::Settings(err) => write!(f, "settings service error: {err}"),
            Self::Setup(err) => write!(f, "setup service error: {err}"),
            Self::Steam(err) => write!(f, "Steam service error: {err}"),
            Self::MissingRuntimePath => {
                f.write_str("--runtime <path> is required to launch a Continue session")
            }
            Self::ContinueNotLaunched => {
                f.write_str("--continue requested but Continue did not start a session")
            }
            Self::Io(err) => write!(f, "I/O error: {err}"),
            #[cfg(target_os = "linux")]
            Self::Layout(msg) => write!(f, "save layout error: {msg}"),
            Self::SessionUnsupportedOnHost => {
                f.write_str("live session execution is only wired on Linux")
            }
        }
    }
}

impl std::error::Error for HeadlessError {}

impl From<io::Error> for HeadlessError {
    /// Wraps an I/O error into [`HeadlessError::Io`].
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<SettingsServiceError> for HeadlessError {
    /// Wraps a settings service error into [`HeadlessError::Settings`].
    fn from(err: SettingsServiceError) -> Self {
        Self::Settings(err)
    }
}

impl From<SetupServiceError> for HeadlessError {
    /// Wraps a setup service error into [`HeadlessError::Setup`].
    fn from(err: SetupServiceError) -> Self {
        Self::Setup(err)
    }
}

impl From<SteamServiceError> for HeadlessError {
    /// Wraps a Steam service error into [`HeadlessError::Steam`].
    fn from(err: SteamServiceError) -> Self {
        Self::Steam(err)
    }
}

/// Parses one scripted [`Nav`] token (case-insensitive).
pub fn parse_nav_command(token: &str) -> Result<Nav, HeadlessError> {
    let normalized = token.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "up" => Ok(Nav::Up),
        "down" => Ok(Nav::Down),
        "left" => Ok(Nav::Left),
        "right" => Ok(Nav::Right),
        "confirm" | "a" | "enter" => Ok(Nav::Confirm),
        "back" | "b" => Ok(Nav::Back),
        "menu" | "start" => Ok(Nav::Menu),
        "pagenext" | "page-next" | "page_next" | "r1" => Ok(Nav::PageNext),
        "pageprev" | "page-prev" | "page_prev" | "l1" => Ok(Nav::PagePrev),
        _ => Err(HeadlessError::UnknownNavCommand(token.trim().to_owned())),
    }
}

/// Parses newline-separated [`Nav`] commands, skipping blanks and `#` comments.
pub fn parse_nav_script(input: &str) -> Result<Vec<Nav>, HeadlessError> {
    let mut commands = Vec::new();
    for line in input.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        commands.push(parse_nav_command(trimmed)?);
    }
    Ok(commands)
}

/// Parses CLI arguments for `oot-launcher`.
pub fn parse_args<I>(args: I) -> Result<HeadlessConfig, HeadlessError>
where
    I: IntoIterator<Item = String>,
{
    let mut cfg = HeadlessConfig::default();
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--continue" => cfg.trigger_continue = true,
            "--print-state" => cfg.print_state = true,
            "--stdin" => cfg.read_stdin = true,
            "--verified" => cfg.verified = true,
            "--auto-setup" => cfg.auto_setup = true,
            "--game-mode" => cfg.game_mode = true,
            "--add-to-steam" => set_steam_action(&mut cfg.steam_action, SteamAction::AddToSteam)?,
            "--remove-from-steam" => {
                set_steam_action(&mut cfg.steam_action, SteamAction::RemoveFromSteam)?
            }
            "--steam-status" => {
                set_steam_action(&mut cfg.steam_action, SteamAction::RefreshStatus)?
            }
            "--allow-running-steam" => cfg.allow_running_steam = true,
            "--steam-root" => {
                cfg.steam_root = Some(next_path_value(&mut iter, "--steam-root", false)?);
            }
            "--steam-home" => {
                cfg.steam_home = Some(next_path_value(&mut iter, "--steam-home", false)?);
            }
            "--steam-user" => {
                let raw = next_value(&mut iter, "--steam-user")?;
                let id = raw.parse::<u32>().map_err(|_| {
                    HeadlessError::Usage(format!("invalid --steam-user value: {raw}"))
                })?;
                cfg.steam_user = Some(id);
            }
            "--steam-exe" => {
                cfg.steam_exe = Some(next_path_value(&mut iter, "--steam-exe", true)?);
            }
            "--settings-path" => {
                cfg.settings_path = Some(PathBuf::from(next_value(&mut iter, "--settings-path")?));
            }
            "--config-home" => {
                cfg.config_home = Some(PathBuf::from(next_value(&mut iter, "--config-home")?));
            }
            "--data-home" => {
                cfg.data_home = Some(PathBuf::from(next_value(&mut iter, "--data-home")?));
            }
            "--state-home" => {
                cfg.state_home = Some(PathBuf::from(next_value(&mut iter, "--state-home")?));
            }
            "--runtime" => {
                cfg.runtime = Some(PathBuf::from(next_value(&mut iter, "--runtime")?));
            }
            "--user-dir" => {
                cfg.user_dir = Some(PathBuf::from(next_value(&mut iter, "--user-dir")?));
            }
            "--nav" => {
                let raw = next_value(&mut iter, "--nav")?;
                cfg.cli_navs.push(parse_nav_command(&raw)?);
            }
            "--help" | "-h" => {
                return Err(HeadlessError::Usage(usage_text().to_owned()));
            }
            other => {
                return Err(HeadlessError::Usage(format!(
                    "unknown argument: {other}\n{}",
                    usage_text()
                )));
            }
        }
    }
    Ok(cfg)
}

/// Consumes the next non-flag CLI argument for `flag`, returning a usage error if absent.
fn next_value(
    iter: &mut impl Iterator<Item = String>,
    flag: &str,
) -> Result<String, HeadlessError> {
    let val = iter
        .next()
        .ok_or_else(|| HeadlessError::Usage(format!("missing value for {flag}")))?;
    if val.starts_with('-') {
        return Err(HeadlessError::Usage(format!(
            "missing value for {flag} (got flag {val})"
        )));
    }
    Ok(val)
}

/// Consumes and validates the next CLI path argument for `flag`.
fn next_path_value(
    iter: &mut impl Iterator<Item = String>,
    flag: &str,
    reject_quotes: bool,
) -> Result<PathBuf, HeadlessError> {
    let raw = next_value(iter, flag)?;
    validate_cli_path(&raw, flag, reject_quotes)
}

/// Validates that a CLI path argument is non-empty, absolute, free of `..` traversal, and free of NUL/CR/LF bytes (and quotes when `reject_quotes` is true).
fn validate_cli_path(raw: &str, flag: &str, reject_quotes: bool) -> Result<PathBuf, HeadlessError> {
    if raw.is_empty() {
        return Err(HeadlessError::Usage(format!("{flag} must not be empty")));
    }
    let has_forbidden = if reject_quotes {
        raw.bytes()
            .any(|b| b == 0 || b.is_ascii_control() || matches!(b, b'"' | b'\''))
    } else {
        raw.bytes().any(|b| matches!(b, 0 | b'\n' | b'\r'))
    };
    if has_forbidden {
        return Err(HeadlessError::Usage(format!(
            "{flag} contains forbidden control or quote characters"
        )));
    }
    let path = PathBuf::from(raw);
    if !path.is_absolute() {
        return Err(HeadlessError::Usage(format!(
            "{flag} must be an absolute path"
        )));
    }
    if path.components().any(|c| {
        matches!(c, Component::ParentDir) || matches!(c, Component::Normal(s) if s == "..")
    }) {
        return Err(HeadlessError::Usage(format!(
            "{flag} must not contain `..` traversal"
        )));
    }
    Ok(path)
}

/// Records `action` into `slot`, rejecting conflicting Steam flags on the same invocation.
fn set_steam_action(
    slot: &mut Option<SteamAction>,
    action: SteamAction,
) -> Result<(), HeadlessError> {
    if slot.is_some() {
        return Err(HeadlessError::Usage(
            "only one of --add-to-steam, --remove-from-steam, or --steam-status may be specified"
                .to_owned(),
        ));
    }
    *slot = Some(action);
    Ok(())
}

/// Returns true when the `SteamDeck` environment variable indicates Steam Game Mode (`"1"`).
pub fn is_steam_deck_env(value: Option<&OsStr>) -> bool {
    value == Some(OsStr::new("1"))
}

/// Resolves Game Mode (`SteamDeck=1`) and CLI Steam-home defaults from the host environment.
pub fn resolve_env_defaults(config: &mut HeadlessConfig) {
    if is_steam_deck_env(std::env::var_os("SteamDeck").as_deref()) {
        config.game_mode = true;
    }
    if config.steam_action.is_some() && config.steam_home.is_none() {
        config.steam_home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
    }
}

/// Help text for `oot-launcher`.
pub const fn usage_text() -> &'static str {
    "Usage: oot-launcher [--continue] [--print-state] [--stdin] [--nav <CMD>] [--verified] [--auto-setup] [--game-mode] [--add-to-steam | --remove-from-steam | --steam-status] [--steam-root <PATH>] [--steam-home <PATH>] [--steam-user <ID>] [--steam-exe <PATH>] [--allow-running-steam] [--settings-path <PATH>] [--config-home <PATH>] [--data-home <PATH>] [--state-home <PATH>] [--runtime <PATH>] [--user-dir <PATH>]"
}

/// Runs the headless launcher with `config` and pre-parsed `script_navs`.
pub fn run_headless(
    config: &HeadlessConfig,
    script_navs: &[Nav],
) -> Result<HeadlessOutcome, HeadlessError> {
    #[cfg(target_os = "linux")]
    let linux_layout = resolve_linux_layout(config)?;

    let effective_user_dir = resolve_user_dir(
        config,
        #[cfg(target_os = "linux")]
        linux_layout.as_ref(),
    );

    let mut settings_service = init_settings_service(config, effective_user_dir.as_deref())?;
    let initial_settings = settings_service
        .as_ref()
        .map_or_else(Settings::default, SettingsService::current);

    let launch_mode = if config.game_mode {
        LaunchMode::GameMode
    } else {
        LaunchMode::Standard
    };

    let mut app = App::with_launch_mode(
        initial_settings,
        SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::Synced),
        default_about_summary(),
        config.verified,
        launch_mode,
    );

    let mut steam_summary = None;
    if let Some(action) = config.steam_action {
        let svc = build_steam_service(config)?;
        let outcome = svc.execute(action)?;
        let summary = summarize_steam_outcome(action, &outcome);
        app.apply(AppEvent::Steam(outcome.to_snapshot()));
        steam_summary = Some(summary);
    }

    if let Some(saves_dir) = effective_user_dir.as_deref() {
        let mtime = read_latest_save_mtime_unix_secs(saves_dir)?;
        app.set_save_mtime(mtime);
    }

    let mut setup_service = SyntheticSetupService::new();
    let mut session_summary = None;

    if config.auto_setup {
        if let Some(effect) = app.start() {
            dispatch_effect(
                &mut app,
                effect,
                config,
                &mut settings_service,
                &mut setup_service,
                &mut session_summary,
                #[cfg(target_os = "linux")]
                linux_layout.as_ref(),
            )?;
        }
    }

    for &nav in config.cli_navs.iter().chain(script_navs.iter()) {
        if let Some(effect) = app.press(nav) {
            dispatch_effect(
                &mut app,
                effect,
                config,
                &mut settings_service,
                &mut setup_service,
                &mut session_summary,
                #[cfg(target_os = "linux")]
                linux_layout.as_ref(),
            )?;
        }
    }

    if config.trigger_continue {
        app.select_page(LauncherPage::Continue);
        if app.snapshot().continue_focus != Focus::Continue {
            app.press(Nav::Left);
        }
        let effect = app.press(Nav::Confirm);
        let Some(effect @ AppEffect::Session(SessionEffect::Pull { .. })) = effect else {
            return Err(HeadlessError::ContinueNotLaunched);
        };
        dispatch_effect(
            &mut app,
            effect,
            config,
            &mut settings_service,
            &mut setup_service,
            &mut session_summary,
            #[cfg(target_os = "linux")]
            linux_layout.as_ref(),
        )?;
    }

    Ok(HeadlessOutcome {
        snapshot: app.snapshot(),
        session_summary,
        steam_summary,
    })
}

/// Formats a [`SteamSummary`] deterministically without exposing host paths.
pub fn render_steam_summary(summary: &SteamSummary) -> String {
    let mut out = String::new();
    out.push_str(&format!("steam.action={}\n", summary.action));
    out.push_str(&format!("steam.app_name={}\n", summary.app_name));
    out.push_str(&format!("steam.app_id={}\n", summary.app_id));
    out.push_str(&format!("steam.game_id={}\n", summary.game_id));
    out.push_str(&format!("steam.state={:?}\n", summary.state));
    out.push_str(&format!(
        "steam.artwork_complete={}\n",
        summary.artwork_complete
    ));
    out.push_str(&format!("steam.user_count={}\n", summary.user_count));
    if let Some(running) = summary.steam_running {
        out.push_str(&format!("steam.steam_running={running}\n"));
    }
    if let Some(restart) = summary.restart_required {
        out.push_str(&format!("steam.restart_required={restart}\n"));
    }
    out
}

/// Formats a [`HeadlessOutcome`] deterministically without exposing host paths.
pub fn render_state(outcome: &HeadlessOutcome) -> String {
    let snap = &outcome.snapshot;
    let mut out = String::new();
    out.push_str(&format!("page={:?}\n", snap.page));
    out.push_str(&format!("launch_mode={:?}\n", snap.launch_mode));
    out.push_str(&format!(
        "generation_verified={}\n",
        snap.generation_verified
    ));
    out.push_str(&format!("continue_focus={:?}\n", snap.continue_focus));
    out.push_str(&format!("session={:?}\n", snap.session));
    out.push_str(&format!("setup={:?}\n", snap.setup));
    out.push_str(&format!(
        "setup_view.progress_per_mille={}\n",
        snap.setup_view.progress_per_mille
    ));
    out.push_str(&format!(
        "setup_view.toolchain_consent={:?}\n",
        snap.setup_view.toolchain_consent
    ));
    out.push_str(&format!(
        "settings.resolution_scale={}\n",
        snap.settings_view.resolution_scale
    ));
    out.push_str(&format!(
        "settings.upscaling_filter={}\n",
        snap.settings_view.upscaling_filter
    ));
    out.push_str(&format!(
        "settings.hos_fps_cap={}\n",
        snap.settings_view.hos_fps_cap
    ));
    out.push_str(&format!(
        "settings.extras_enabled={}\n",
        snap.settings_view.extras_enabled
    ));
    out.push_str(&format!(
        "continue_card.can_continue={}\n",
        snap.continue_card.can_continue
    ));
    out.push_str(&format!(
        "continue_card.sync_status={:?}\n",
        snap.continue_card.sync_status
    ));
    if let Some(summary) = &outcome.session_summary {
        out.push_str(&format!("session_report.exit={}\n", summary.exit));
        out.push_str(&format!(
            "session_report.sync_status={:?}\n",
            summary.sync_status
        ));
        if let Some(err) = &summary.error {
            out.push_str(&format!("session_report.error={err}\n"));
        }
    }
    if let Some(steam) = &outcome.steam_summary {
        out.push_str(&render_steam_summary(steam));
    }
    out
}

/// Dispatches one [`AppEffect`] emitted by [`App`] during headless execution.
fn dispatch_effect(
    app: &mut App,
    effect: AppEffect,
    config: &HeadlessConfig,
    settings_service: &mut Option<SettingsService>,
    setup_service: &mut SyntheticSetupService,
    session_summary: &mut Option<SessionSummary>,
    #[cfg(target_os = "linux")] linux_layout: Option<
        &oot_platform_support::linux_paths::LinuxSaveLayout,
    >,
) -> Result<(), HeadlessError> {
    match effect {
        AppEffect::ApplySettings(settings) => {
            if let Some(svc) = settings_service.as_mut() {
                svc.apply(settings)?;
            }
            Ok(())
        }
        AppEffect::StartSetup { attempt } => {
            if !config.auto_setup {
                return Ok(());
            }
            let outcome = setup_service.run_setup(
                &SetupRequest::synthetic(attempt, ToolchainConsent::NotRequired),
                &mut |update| {
                    if let Some(SetupEvent::StageCompleted { .. }) = update.event {
                        app.apply(AppEvent::SetupProgress {
                            attempt,
                            progress_per_mille: update.progress_per_mille,
                        });
                    }
                },
            )?;
            for ev in outcome.events {
                app.apply(AppEvent::Setup(ev));
            }
            Ok(())
        }
        AppEffect::Session(SessionEffect::Pull { operation }) => run_session_effect(
            app,
            operation,
            config,
            settings_service.as_ref(),
            session_summary,
            #[cfg(target_os = "linux")]
            linux_layout,
        ),
        AppEffect::Steam(action) => {
            let svc = build_steam_service(config)?;
            if let Some(event) = svc.handle_effect(AppEffect::Steam(action))? {
                app.apply(event);
            }
            Ok(())
        }
        AppEffect::Session(_) | AppEffect::Saves(_) => Ok(()),
    }
}

/// Resolves the launcher executable path for Steam shortcuts from `--steam-exe`, the Linux install layout, or `current_exe`.
fn resolve_steam_launcher_exe(config: &HeadlessConfig) -> Result<PathBuf, HeadlessError> {
    if let Some(exe) = &config.steam_exe {
        return Ok(exe.clone());
    }
    #[cfg(target_os = "linux")]
    {
        let layout = if let Some(data_home) = config.data_home.as_deref() {
            Some(
                oot_platform_support::linux_install::LinuxInstallLayout::resolve(
                    Some(data_home.as_os_str()),
                    None,
                )
                .map_err(|e| HeadlessError::Layout(e.to_string()))?,
            )
        } else {
            let env_xdg = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty());
            let env_home = std::env::var_os("HOME").filter(|v| !v.is_empty());
            if env_xdg.is_some() || env_home.is_some() {
                oot_platform_support::linux_install::LinuxInstallLayout::resolve(
                    env_xdg.as_deref(),
                    env_home.as_deref(),
                )
                .ok()
            } else {
                None
            }
        };
        if let Some(layout) = layout {
            if let Some(exe) = resolve_installed_launcher_exe(&layout)? {
                return Ok(exe);
            }
        }
    }
    Ok(std::env::current_exe()?)
}

/// Validates the installed `current` symlink against `app_root`/`versions` and returns its exec path if present.
#[cfg(target_os = "linux")]
fn resolve_installed_launcher_exe(
    layout: &oot_platform_support::linux_install::LinuxInstallLayout,
) -> Result<Option<PathBuf>, HeadlessError> {
    let current = layout.current_link();
    let meta = match std::fs::symlink_metadata(current) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(HeadlessError::Io(err)),
    };
    if !meta.file_type().is_symlink() {
        return Err(HeadlessError::Layout(
            "installed current entry must be a symlink".to_owned(),
        ));
    }
    let link_target = std::fs::read_link(current)?;
    if link_target.as_os_str().is_empty()
        || link_target
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(HeadlessError::Layout(
            "installed current symlink must not be empty or contain `..`".to_owned(),
        ));
    }

    let app_meta = std::fs::symlink_metadata(layout.app_root())
        .map_err(|e| HeadlessError::Layout(format!("invalid installed app root: {e}")))?;
    if app_meta.file_type().is_symlink() || !app_meta.is_dir() {
        return Err(HeadlessError::Layout(
            "installed app root must be a real directory".to_owned(),
        ));
    }
    let versions_meta = std::fs::symlink_metadata(layout.versions_dir())
        .map_err(|e| HeadlessError::Layout(format!("invalid installed versions dir: {e}")))?;
    if versions_meta.file_type().is_symlink() || !versions_meta.is_dir() {
        return Err(HeadlessError::Layout(
            "installed versions dir must be a real directory".to_owned(),
        ));
    }

    let canon_app_root = std::fs::canonicalize(layout.app_root())
        .map_err(|e| HeadlessError::Layout(format!("cannot canonicalize app root: {e}")))?;
    let canon_versions = std::fs::canonicalize(layout.versions_dir())
        .map_err(|e| HeadlessError::Layout(format!("cannot canonicalize versions dir: {e}")))?;
    let canon_target = std::fs::canonicalize(current).map_err(|e| {
        HeadlessError::Layout(format!("installed current symlink target is invalid: {e}"))
    })?;

    if !canon_target.starts_with(&canon_app_root)
        || !canon_target.starts_with(&canon_versions)
        || canon_target == canon_versions
    {
        return Err(HeadlessError::Layout(
            "installed current symlink escapes app versions directory".to_owned(),
        ));
    }

    Ok(Some(PathBuf::from(layout.exec_path())))
}

/// Constructs a [`SteamService`] from the resolved launcher executable and CLI Steam overrides.
fn build_steam_service(config: &HeadlessConfig) -> Result<SteamService, HeadlessError> {
    let launcher_exe = resolve_steam_launcher_exe(config)?;
    let mut steam_cfg = SteamConfig::new(launcher_exe);
    steam_cfg.steam_root = config.steam_root.clone();
    steam_cfg.steam_home = config.steam_home.clone();
    steam_cfg.proc_root = config.steam_proc_root.clone();
    steam_cfg.steam_user = config.steam_user;
    steam_cfg.allow_running_steam = config.allow_running_steam;
    Ok(SteamService::new(steam_cfg))
}

/// Redacts a [`SteamActionOutcome`] into a path-free [`SteamSummary`] for headless output.
fn summarize_steam_outcome(action: SteamAction, outcome: &SteamActionOutcome) -> SteamSummary {
    let snap = outcome.to_snapshot();
    let action_name = match action {
        SteamAction::AddToSteam => "add",
        SteamAction::RemoveFromSteam => "remove",
        SteamAction::RefreshStatus => "status",
    };
    match outcome {
        SteamActionOutcome::Added(report) => SteamSummary {
            action: action_name,
            app_name: report.app_name,
            app_id: report.app_id,
            game_id: report.game_id,
            steam_running: None,
            restart_required: Some(report.restart_required),
            state: snap.state,
            artwork_complete: snap.artwork_complete,
            user_count: report.users.len(),
        },
        SteamActionOutcome::Removed(report) => SteamSummary {
            action: action_name,
            app_name: report.app_name,
            app_id: report.app_id,
            game_id: report.game_id,
            steam_running: None,
            restart_required: Some(report.restart_required),
            state: snap.state,
            artwork_complete: snap.artwork_complete,
            user_count: report.users.len(),
        },
        SteamActionOutcome::Status(report) => SteamSummary {
            action: action_name,
            app_name: report.app_name,
            app_id: report.app_id,
            game_id: report.game_id,
            steam_running: Some(report.steam_running),
            restart_required: None,
            state: snap.state,
            artwork_complete: snap.artwork_complete,
            user_count: report.users.len(),
        },
    }
}

/// Validates XDG data/state/user overrides and resolves the Linux save layout when configured.
#[cfg(target_os = "linux")]
fn resolve_linux_layout(
    config: &HeadlessConfig,
) -> Result<Option<oot_platform_support::linux_paths::LinuxSaveLayout>, HeadlessError> {
    use oot_platform_support::linux_paths::{
        resolve_linux_save_layout, resolve_linux_save_layout_from_env, resolve_linux_save_root,
    };

    if let Some(data_home) = config.data_home.as_deref() {
        resolve_linux_save_root(Some(data_home.as_os_str()), None)
            .map_err(|e| HeadlessError::Layout(e.to_string()))?;
    }
    if let Some(state_home) = config.state_home.as_deref() {
        resolve_linux_save_layout(
            Some(OsStr::new("/oot-validate")),
            Some(state_home.as_os_str()),
            None,
        )
        .map_err(|e| HeadlessError::Layout(e.to_string()))?;
    }

    let mut layout = if config.data_home.is_some() && config.state_home.is_some() {
        Some(
            resolve_linux_save_layout(
                config.data_home.as_deref().map(Path::as_os_str),
                config.state_home.as_deref().map(Path::as_os_str),
                None,
            )
            .map_err(|e| HeadlessError::Layout(e.to_string()))?,
        )
    } else if config.data_home.is_some() || config.state_home.is_some() {
        if config.steam_action.is_some() && !config.trigger_continue {
            None
        } else {
            Some(
                resolve_linux_save_layout(
                    config.data_home.as_deref().map(Path::as_os_str),
                    config.state_home.as_deref().map(Path::as_os_str),
                    None,
                )
                .map_err(|e| HeadlessError::Layout(e.to_string()))?,
            )
        }
    } else {
        resolve_linux_save_layout_from_env().ok()
    };

    if let Some(user_dir) = &config.user_dir {
        if !user_dir.is_absolute() {
            return Err(HeadlessError::Layout(
                "--user-dir must be an absolute path".to_owned(),
            ));
        }
        if let Some(layout) = layout.as_mut() {
            layout.saves = user_dir.clone();
        }
    }

    Ok(layout)
}

/// Resolves the effective saves directory from `--user-dir` or the Linux XDG save layout.
fn resolve_user_dir(
    config: &HeadlessConfig,
    #[cfg(target_os = "linux")] linux_layout: Option<
        &oot_platform_support::linux_paths::LinuxSaveLayout,
    >,
) -> Option<PathBuf> {
    if let Some(dir) = &config.user_dir {
        return Some(dir.clone());
    }
    #[cfg(target_os = "linux")]
    if let Some(layout) = linux_layout {
        return Some(layout.saves.clone());
    }
    None
}

/// Starts a [`SettingsService`] backed by `--settings-path` or `--config-home`, if provided.
fn init_settings_service(
    config: &HeadlessConfig,
    user_dir: Option<&Path>,
) -> Result<Option<SettingsService>, HeadlessError> {
    let store = if let Some(path) = &config.settings_path {
        SettingsStore::File(path.clone())
    } else if let Some(cfg_home) = &config.config_home {
        #[cfg(target_os = "linux")]
        {
            SettingsStore::XdgConfig {
                xdg_config_home: Some(cfg_home.as_os_str().to_owned()),
                home: None,
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            SettingsStore::File(cfg_home.join("oot-universal/settings.json"))
        }
    } else {
        return Ok(None);
    };

    let placeholder_exe = fallback_abs_path("relink");
    let placeholder_user = fallback_abs_path("saves");
    let exe = config.runtime.clone().unwrap_or(placeholder_exe);
    let saves = user_dir.map(Path::to_path_buf).unwrap_or(placeholder_user);

    Ok(Some(SettingsService::start(store, exe, saves)?))
}

/// Builds a deterministic synthetic absolute path under the platform root for placeholder service args.
fn fallback_abs_path(leaf: &str) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(format!(r"C:\oot-universal\{leaf}"))
    }
    #[cfg(not(windows))]
    {
        PathBuf::from(format!("/oot-universal/{leaf}"))
    }
}

/// Executes a Linux Continue session via `oot_session::run_continue` and feeds events back into `app`.
#[cfg(target_os = "linux")]
fn run_session_effect(
    app: &mut App,
    pull_operation: OperationId,
    config: &HeadlessConfig,
    settings_service: Option<&SettingsService>,
    session_summary: &mut Option<SessionSummary>,
    linux_layout: Option<&oot_platform_support::linux_paths::LinuxSaveLayout>,
) -> Result<(), HeadlessError> {
    use oot_contracts::continue_session::ContinueSession;
    use oot_contracts::relink_invocation::RuntimeInvocation;
    use oot_contracts::RuntimeLaunchConfig;
    use oot_platform_support::linux_launch::ScopeOptions;
    use oot_saves::{BackupLimits, LocalOnlyBackend};
    use oot_session::{run_continue, SessionRequest};
    use std::sync::atomic::AtomicBool;

    let Some(runtime) = config.runtime.as_deref() else {
        return Err(HeadlessError::MissingRuntimePath);
    };
    let Some(layout) = linux_layout else {
        return Err(HeadlessError::Layout(
            "missing XDG data/state layout for Linux session".to_owned(),
        ));
    };
    layout
        .ensure_layout()
        .map_err(|e| HeadlessError::Layout(e.to_string()))?;

    // Reuse the settings service invocation only when it already targets `runtime` and `layout.saves`.
    let invocation = match settings_service {
        Some(svc)
            if svc.invocation().executable == runtime
                && svc
                    .invocation()
                    .args
                    .windows(2)
                    .any(|pair| pair[0] == "--user" && pair[1] == layout.saves.as_os_str()) =>
        {
            svc.invocation().clone()
        }
        _ => {
            let launch_cfg = RuntimeLaunchConfig::from_settings(&app.snapshot().settings)
                .map_err(SettingsServiceError::from)?;
            RuntimeInvocation::new(&launch_cfg, runtime, &layout.saves)
                .map_err(SettingsServiceError::from)?
        }
    };

    // Run the full pull -> launch -> push session pipeline and record the redacted summary.
    let cancel = AtomicBool::new(false);
    let mut backend = LocalOnlyBackend::new(BackupLimits::default());
    let mut flow = ContinueSession::idle_starting_at(pull_operation);
    let report = run_continue(
        &SessionRequest {
            layout,
            invocation: &invocation,
            scope: &ScopeOptions::default(),
            limits: BackupLimits::default(),
            cancel: &cancel,
        },
        &mut backend,
        &mut flow,
    );

    for ev in report.events {
        app.apply(AppEvent::Session(ev));
    }
    app.apply(AppEvent::SyncStatus(report.sync_status));

    *session_summary = Some(SessionSummary {
        exit: report
            .exit
            .map_or_else(|| "None".to_owned(), |e| format!("{e:?}")),
        sync_status: report.sync_status,
        error: report.error.as_ref().map(ToString::to_string),
    });
    Ok(())
}

/// Rejects live Continue session execution on non-Linux hosts with [`HeadlessError::SessionUnsupportedOnHost`].
#[cfg(not(target_os = "linux"))]
fn run_session_effect(
    _app: &mut App,
    _pull_operation: OperationId,
    config: &HeadlessConfig,
    _settings_service: Option<&SettingsService>,
    _session_summary: &mut Option<SessionSummary>,
) -> Result<(), HeadlessError> {
    let _ = &config.runtime;
    Err(HeadlessError::SessionUnsupportedOnHost)
}

/// Builds static About-page metadata describing the current binary target and supported copy tuple.
fn default_about_summary() -> AboutSummary {
    let copy = CopyIdentity::new("0400486024DEC000", "v131072", "E0F3CCFA")
        .expect("static supported copy tuple is valid");
    let platform = if cfg!(target_os = "windows") {
        TargetPlatform::Windows
    } else if cfg!(target_os = "macos") {
        TargetPlatform::MacOS
    } else if cfg!(target_os = "android") {
        TargetPlatform::Android
    } else {
        TargetPlatform::Linux
    };
    let arch = if cfg!(target_arch = "aarch64") {
        Architecture::Aarch64
    } else {
        Architecture::X86_64
    };
    let target = TargetProfile::new(arch, platform).expect("static host target profile is valid");
    AboutSummary::new(
        env!("CARGO_PKG_VERSION"),
        copy,
        target,
        LicenseInfo::gpl_v3_default(),
    )
    .expect("static about metadata is valid")
}
