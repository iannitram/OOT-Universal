//! Headless driver for `oot-launcher` (E5).
//!
//! Supports `--continue`, `--print-state`, and scripted [`Nav`] commands on
//! stdin. On Linux (`#[cfg(target_os = "linux")]`), wires Continue execution to
//! [`oot_session::run_continue`] and [`oot_saves::LocalOnlyBackend`].

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use oot_contracts::continue_session::{Effect as SessionEffect, OperationId};
use oot_contracts::launcher_focus::Focus;
use oot_contracts::setup_progress::SetupEvent;
use oot_contracts::{
    AboutSummary, Architecture, CopyIdentity, LauncherPage, LicenseInfo, SaveSyncStatus,
    SavesViewModel, Settings, TargetPlatform, TargetProfile, ToolchainConsent,
};

use crate::services::{
    SettingsService, SettingsServiceError, SettingsStore, SetupRequest, SetupService,
    SetupServiceError, SyntheticSetupService,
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

/// Result of running the headless launcher driver.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HeadlessOutcome {
    pub snapshot: Snapshot,
    pub session_summary: Option<SessionSummary>,
}

/// Errors returned by CLI parsing or headless execution.
#[derive(Debug)]
pub enum HeadlessError {
    Usage(String),
    UnknownNavCommand(String),
    Settings(SettingsServiceError),
    Setup(SetupServiceError),
    MissingRuntimePath,
    ContinueNotLaunched,
    Io(io::Error),
    #[cfg(target_os = "linux")]
    Layout(String),
    SessionUnsupportedOnHost,
}

impl fmt::Display for HeadlessError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(msg) => f.write_str(msg),
            Self::UnknownNavCommand(cmd) => write!(f, "unknown Nav command: {cmd}"),
            Self::Settings(err) => write!(f, "settings service error: {err}"),
            Self::Setup(err) => write!(f, "setup service error: {err}"),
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
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

impl From<SettingsServiceError> for HeadlessError {
    fn from(err: SettingsServiceError) -> Self {
        Self::Settings(err)
    }
}

impl From<SetupServiceError> for HeadlessError {
    fn from(err: SetupServiceError) -> Self {
        Self::Setup(err)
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

fn next_value(
    iter: &mut impl Iterator<Item = String>,
    flag: &str,
) -> Result<String, HeadlessError> {
    iter.next()
        .ok_or_else(|| HeadlessError::Usage(format!("missing value for {flag}")))
}

/// Help text for `oot-launcher`.
pub const fn usage_text() -> &'static str {
    "Usage: oot-launcher [--continue] [--print-state] [--stdin] [--nav <CMD>] [--verified] [--auto-setup] [--settings-path <PATH>] [--config-home <PATH>] [--data-home <PATH>] [--state-home <PATH>] [--runtime <PATH>] [--user-dir <PATH>]"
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

    let mut app = App::new(
        initial_settings,
        SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::Synced),
        default_about_summary(),
        config.verified,
    );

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
    })
}

/// Formats a [`HeadlessOutcome`] deterministically without exposing host paths.
pub fn render_state(outcome: &HeadlessOutcome) -> String {
    let snap = &outcome.snapshot;
    let mut out = String::new();
    out.push_str(&format!("page={:?}\n", snap.page));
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
    out
}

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
        AppEffect::Session(_) | AppEffect::Saves(_) => Ok(()),
    }
}

#[cfg(target_os = "linux")]
fn resolve_linux_layout(
    config: &HeadlessConfig,
) -> Result<Option<oot_platform_support::linux_paths::LinuxSaveLayout>, HeadlessError> {
    use oot_platform_support::linux_paths::{
        resolve_linux_save_layout, resolve_linux_save_layout_from_env,
    };

    let mut layout = if config.data_home.is_some() || config.state_home.is_some() {
        Some(
            resolve_linux_save_layout(
                config.data_home.as_deref().map(Path::as_os_str),
                config.state_home.as_deref().map(Path::as_os_str),
                None,
            )
            .map_err(|e| HeadlessError::Layout(e.to_string()))?,
        )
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
