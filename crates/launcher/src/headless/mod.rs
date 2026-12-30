//! Headless driver for `oot-launcher` (E5, F12).
//!
//! Supports `--continue`, `--print-state`, `--game-mode`, Steam shortcut
//! management (`--add-to-steam`, `--remove-from-steam`, `--steam-status`), and
//! scripted [`Nav`] commands on stdin. On Linux (`#[cfg(target_os = "linux")]`),
//! macOS (`#[cfg(target_os = "macos")]`), Android (`#[cfg(target_os = "android")]`), and Windows (`#[cfg(windows)]`), wires Continue execution to `oot-session`
//! and [`oot_saves::SelectedRelayBackend`] (falling back to [`oot_saves::LocalOnlyBackend`] when unconfigured); on Linux, also wires Steam integration
//! to [`crate::services::SteamService`].

use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::{Component, Path, PathBuf};

use oot_contracts::continue_session::{
    Effect as SessionEffect, Event as SessionEvent, OperationId,
};
use oot_contracts::launcher_focus::Focus;
use oot_contracts::setup_progress::SetupEvent;
use oot_contracts::{
    AboutSummary, Architecture, ButtonPromptsMode, CopyIdentity, FramePacingMode, LaunchMode,
    LauncherPage, LicenseInfo, SaveBackupSummary, SaveSlotSummary, SaveSyncStatus, SavesEffect,
    SavesViewModel, Settings, SteamAction, SteamShortcutState, StereoMode, TargetPlatform,
    TargetProfile, ToolchainConsent, UpscalerMode, UpscalerQuality, UpscalingConfig,
    MAX_UPSCALER_SHARPNESS,
};

use crate::file_picker::{FilePicker, FilePickerEffect, FilePickerError, PickerLimits};
#[cfg(any(target_os = "linux", windows))]
use crate::services::RuntimeShaderPrepHook;
use crate::services::{
    ProductionSetupConfig, ProductionSetupService, SettingsService, SettingsServiceError,
    SettingsStore, SetupRequest, SetupService, SetupServiceError, SteamActionOutcome, SteamConfig,
    SteamService, SteamServiceError, SyntheticSetupService,
};
use crate::{
    read_latest_save_mtime_unix_secs, App, AppEffect, AppEvent, Nav, Snapshot, SteamSnapshot,
};

mod diagnostics;
mod layout;
mod runtime;
mod saves;
mod session;
mod setup;

pub use diagnostics::*;
pub use layout::*;
pub use runtime::*;
pub use saves::*;
pub use session::*;
use session::{run_session_effect, run_session_push_effect};
pub use setup::*;
/// Built-in `save-relay` CLI management command (`--relay-status`, `--relay-setup-nextcloud`,
/// `--relay-signin`, `--relay-signout`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RelayCliAction {
    /// Prints the configured cloud save provider (`Off`, `Google Drive`, `Nextcloud`, `Dropbox`)
    /// and redacted device summary.
    Status,
    /// Configures Nextcloud WebDAV using an `https://` server URL and username (app password read
    /// from `OOT_RELAY_PASSWORD` or stdin, never CLI argv).
    SetupNextcloud { server_url: String, user: String },
    /// Runs loopback OAuth sign-in for Google Drive or Dropbox.
    SignIn {
        provider: oot_saves::CloudRelayProvider,
    },
    /// Signs out of the configured built-in `save-relay` account and clears local config/keyring.
    SignOut,
}

/// Configuration for one headless run.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HeadlessConfig {
    /// Forces in-process headless execution without delegating to sibling `oot-launcher-ui`.
    pub headless: bool,
    /// Enables on-device toolchain and `RX_CPM` header provisioning during `--production-setup`.
    pub provision_toolchains: bool,
    /// Provisions the 5 SHA-256-pinned Windows `x86_64` ProjectReLink builder-part archives.
    pub provision_windows_toolchain: bool,
    /// Optional Git host base URL override for `PrepareCpmHeaders` (for example, `file:///...`).
    pub cpm_base_url: Option<String>,
    pub trigger_continue: bool,
    pub print_state: bool,
    pub read_stdin: bool,
    pub verified: bool,
    pub auto_setup: bool,
    pub game_mode: bool,
    pub import_legacy_saves: bool,
    pub production_setup: bool,
    pub synthetic_setup: bool,
    pub setup_nup: Option<PathBuf>,
    pub grant_toolchain_consent: bool,
    pub prepare_shaders: bool,
    pub browse_root: Option<PathBuf>,
    pub extracted_dir: Option<PathBuf>,
    pub git_dir: Option<PathBuf>,
    pub patch_dir: Option<PathBuf>,
    pub patch_manifest: Option<PathBuf>,
    pub source_staging_root: Option<PathBuf>,
    pub output_root: Option<PathBuf>,
    pub rx_cpm: Option<PathBuf>,
    pub toolchain_work_dir: Option<PathBuf>,
    pub tool_search_dirs: Vec<PathBuf>,
    pub cpuinfo_path: Option<PathBuf>,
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
    /// Optional verified `save-relay` CLI configuration (`D12`/`D13`); falls back to built-in or `LocalOnlyBackend` when `None`.
    pub save_relay: Option<oot_saves::RelayBackendConfig>,
    /// Optional built-in `save-relay` management action (`--relay-*`).
    pub relay_action: Option<RelayCliAction>,
    /// Optional `U13` platform-native upscaler mode override (`--upscaler-mode`).
    pub upscaler_mode: Option<UpscalerMode>,
    /// Optional `U13` upscaler quality preset override (`--upscaler-quality`).
    pub upscaler_quality: Option<UpscalerQuality>,
    /// Optional `U13` upscaler sharpening strength override (`0..=100`, `--upscaler-sharpness`).
    pub upscaler_sharpness: Option<u8>,
    /// Optional `U13` presentation frame-pacing override (`--frame-pacing`).
    pub frame_pacing: Option<FramePacingMode>,
    /// Optional controller button-prompt override (`--button-prompts`).
    pub button_prompts: Option<ButtonPromptsMode>,
    /// Optional stereoscopic 3D SBS presentation mode override (`--stereo-mode`).
    pub stereo_mode: Option<StereoMode>,
    /// Optional automatic 2D/3D SBS video asset swap override (`--sbs-video-swap`).
    pub sbs_video_swap: Option<bool>,
    pub cli_navs: Vec<Nav>,
}

impl HeadlessConfig {
    /// Returns the [`LaunchMode`] implied by `game_mode`.
    pub const fn launch_mode(&self) -> LaunchMode {
        if self.game_mode {
            LaunchMode::GameMode
        } else {
            LaunchMode::Standard
        }
    }

    /// Returns `true` when any isolated test/session directory override flag was explicitly supplied.
    pub fn has_isolated_root_override(&self) -> bool {
        self.settings_path.is_some()
            || self.config_home.is_some()
            || self.data_home.is_some()
            || self.state_home.is_some()
            || self.user_dir.is_some()
    }

    /// Returns `true` when ambient host auto-discovery (installed Windows runtime and ambient
    /// built-in `save-relay` account directories) is allowed.
    pub fn allow_host_autodiscover(&self) -> bool {
        !self.has_isolated_root_override()
            && std::env::var_os("OOT_NO_HOST_AUTODISCOVER").as_deref() != Some(OsStr::new("1"))
    }

    /// Returns `true` when `oot-launcher` was invoked interactively without `--headless` or batch CLI flags
    /// and may delegate to a sibling `oot-launcher-ui` binary on graphical sessions.
    pub fn should_delegate_to_gui(&self) -> bool {
        !self.headless
            && !self.print_state
            && !self.read_stdin
            && self.cli_navs.is_empty()
            && !self.trigger_continue
            && self.steam_action.is_none()
            && self.relay_action.is_none()
            && !self.import_legacy_saves
            && !self.production_setup
            && !self.provision_windows_toolchain
            && self.setup_nup.is_none()
            && self.upscaler_mode.is_none()
            && self.upscaler_quality.is_none()
            && self.upscaler_sharpness.is_none()
            && self.frame_pacing.is_none()
            && self.button_prompts.is_none()
            && self.stereo_mode.is_none()
            && self.sbs_video_swap.is_none()
    }
}

/// Redacted summary of a one-time legacy save import (`R6`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LegacyImportSummary {
    pub files: usize,
    pub bytes: u64,
    pub skipped: usize,
}

/// Summary of a Linux session run, redacted of host paths.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionSummary {
    pub exit: String,
    pub sync_status: SaveSyncStatus,
    pub error: Option<String>,
}

/// Redacted outcome of retrying a pending post-exit session push (`SessionEffect::Push`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionPushOutcome {
    pub event: SessionEvent,
    pub sync_status: SaveSyncStatus,
    pub mtime: Option<u64>,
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
    pub legacy_import_summary: Option<LegacyImportSummary>,
    pub selected_copy_file: Option<String>,
    pub saves_action_summary: Option<String>,
}

/// Returns `true` when `text` contains path separators, `~`, control bytes, or drive prefixes.
fn contains_host_path_syntax(text: &str) -> bool {
    if text
        .chars()
        .any(|c| matches!(c, '/' | '\\' | '~' | '\0' | '\r' | '\n'))
    {
        return true;
    }
    text.split_whitespace().any(|word| {
        let trimmed = word.trim_matches(|c: char| matches!(c, '\'' | '"' | '`' | '(' | ')'));
        let b = trimmed.as_bytes();
        b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
    })
}

/// Redacts host home-directory prefixes (`HOME`, `USERPROFILE`, `/home/<user>`, `/Users/<user>`,
/// `<Drive>:\Users\<user>`) using `~`, delegating to `oot_platform_support::redact_host_paths`.
pub fn redact_host_home_paths(raw: &str) -> String {
    #[cfg(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    ))]
    {
        oot_platform_support::redact_host_paths(raw)
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        windows
    )))]
    {
        raw.to_owned()
    }
}

/// Redacts any filesystem paths (including space- or colon-containing paths) from `raw`
/// while preserving path-free diagnostic prefixes.
pub fn redact_host_paths(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let home_redacted = redact_host_home_paths(trimmed);
    let candidate = home_redacted.as_str();
    if !contains_host_path_syntax(candidate) {
        return candidate.to_owned();
    }
    let mut safe_prefixes = Vec::new();
    for segment in candidate.split(": ") {
        if contains_host_path_syntax(segment) || segment.len() > 96 {
            break;
        }
        safe_prefixes.push(segment);
    }
    if safe_prefixes.is_empty() {
        "<redacted path>".to_owned()
    } else {
        format!("{}: <redacted path>", safe_prefixes.join(": "))
    }
}

/// Errors returned by CLI parsing or headless execution.
#[derive(Debug)]
pub enum HeadlessError {
    Usage(String),
    UnknownNavCommand(String),
    Settings(SettingsServiceError),
    Setup(SetupServiceError),
    ToolchainProvision(String),
    Steam(SteamServiceError),
    FilePicker(FilePickerError),
    Saves(String),
    MissingRuntimePath,
    ContinueNotLaunched,
    Io(io::Error),
    Layout(String),
    SessionUnsupportedOnHost,
}

impl fmt::Display for HeadlessError {
    /// Formats a user-facing description of the headless CLI or execution failure,
    /// redacting any host paths from layout and save diagnostics.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage(msg) => f.write_str(msg),
            Self::UnknownNavCommand(cmd) => write!(f, "unknown Nav command: {cmd}"),
            Self::Settings(err) => write!(f, "settings service error: {err}"),
            Self::Setup(err) => write!(f, "setup service error: {err}"),
            Self::ToolchainProvision(msg) => {
                write!(
                    f,
                    "toolchain provisioning error: {}",
                    redact_host_paths(msg)
                )
            }
            Self::Steam(err) => write!(f, "Steam service error: {err}"),
            Self::FilePicker(err) => write!(f, "file picker error: {err}"),
            Self::Saves(msg) => write!(f, "save action error: {}", redact_host_paths(msg)),
            Self::MissingRuntimePath => {
                f.write_str("--runtime <path> is required to launch a Continue session")
            }
            Self::ContinueNotLaunched => {
                f.write_str("--continue requested but Continue did not start a session")
            }
            Self::Io(err) => write!(f, "I/O error: {}", err.kind()),
            Self::Layout(msg) => write!(f, "save layout error: {}", redact_host_paths(msg)),
            Self::SessionUnsupportedOnHost => f.write_str(
                "live session execution is only wired on Linux, macOS, Android, and Windows",
            ),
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

impl From<FilePickerError> for HeadlessError {
    /// Wraps a file picker error into [`HeadlessError::FilePicker`].
    fn from(err: FilePickerError) -> Self {
        Self::FilePicker(err)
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
    let mut save_relay_bin: Option<PathBuf> = None;
    let mut save_relay_sha256: Option<String> = None;
    let mut save_relay_manifest: Option<PathBuf> = None;
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--headless" => cfg.headless = true,
            "--provision-toolchains" => cfg.provision_toolchains = true,
            "--provision-windows-toolchain" => cfg.provision_windows_toolchain = true,
            "--cpm-base-url" => {
                let raw = next_value(&mut iter, "--cpm-base-url")?;
                validate_cpm_base_url_cli(&raw)?;
                cfg.cpm_base_url = Some(raw);
            }
            "--continue" => cfg.trigger_continue = true,
            "--print-state" => cfg.print_state = true,
            "--stdin" => cfg.read_stdin = true,
            "--verified" => cfg.verified = true,
            "--auto-setup" => cfg.auto_setup = true,
            "--game-mode" => cfg.game_mode = true,
            "--import-legacy-saves" => cfg.import_legacy_saves = true,
            "--production-setup" => cfg.production_setup = true,
            "--synthetic-setup" => cfg.synthetic_setup = true,
            "--grant-toolchain-consent" => cfg.grant_toolchain_consent = true,
            "--prepare-shaders" => cfg.prepare_shaders = true,
            "--setup-nup" => {
                cfg.setup_nup = Some(next_path_value(&mut iter, "--setup-nup", false)?);
            }
            "--nup" => {
                cfg.setup_nup = Some(next_path_value(&mut iter, "--nup", false)?);
            }
            "--browse-root" => {
                cfg.browse_root = Some(next_path_value(&mut iter, "--browse-root", false)?);
            }
            "--extracted-dir" => {
                cfg.extracted_dir = Some(next_path_value(&mut iter, "--extracted-dir", false)?);
            }
            "--git-dir" => {
                cfg.git_dir = Some(next_path_value(&mut iter, "--git-dir", false)?);
            }
            "--patch-dir" => {
                cfg.patch_dir = Some(next_path_value(&mut iter, "--patch-dir", false)?);
            }
            "--patch-manifest" => {
                cfg.patch_manifest = Some(next_path_value(&mut iter, "--patch-manifest", false)?);
            }
            "--source-staging-root" => {
                cfg.source_staging_root =
                    Some(next_path_value(&mut iter, "--source-staging-root", false)?);
            }
            "--source" => {
                cfg.source_staging_root = Some(next_path_value(&mut iter, "--source", false)?);
            }
            "--output-root" => {
                cfg.output_root = Some(next_path_value(&mut iter, "--output-root", false)?);
            }
            "--build-root" => {
                cfg.output_root = Some(next_path_value(&mut iter, "--build-root", false)?);
            }
            "--rx-cpm" => {
                cfg.rx_cpm = Some(next_path_value(&mut iter, "--rx-cpm", false)?);
            }
            "--toolchain-work-dir" => {
                cfg.toolchain_work_dir =
                    Some(next_path_value(&mut iter, "--toolchain-work-dir", false)?);
            }
            "--tool-search-dir" => {
                cfg.tool_search_dirs
                    .push(next_path_value(&mut iter, "--tool-search-dir", false)?);
            }
            "--cpuinfo-path" => {
                cfg.cpuinfo_path = Some(next_path_value(&mut iter, "--cpuinfo-path", false)?);
            }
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
                cfg.user_dir = Some(next_path_value(&mut iter, "--user-dir", false)?);
            }
            "--save-relay-bin" => {
                save_relay_bin = Some(next_path_value(&mut iter, "--save-relay-bin", false)?);
            }
            "--save-relay-sha256" => {
                let raw = next_value(&mut iter, "--save-relay-sha256")?;
                let normalized = oot_saves::normalize_sha256_hex(&raw).map_err(|_| {
                    HeadlessError::Usage(
                        "--save-relay-sha256 must be a 64-character hexadecimal SHA-256 digest"
                            .to_owned(),
                    )
                })?;
                save_relay_sha256 = Some(normalized);
            }
            "--save-relay-manifest" => {
                save_relay_manifest =
                    Some(next_path_value(&mut iter, "--save-relay-manifest", false)?);
            }
            "--relay-status" => set_relay_action(&mut cfg.relay_action, RelayCliAction::Status)?,
            "--relay-setup-nextcloud" => {
                let server_url = next_value(&mut iter, "--relay-setup-nextcloud <HTTPS_URL>")?;
                let user = next_value(&mut iter, "--relay-setup-nextcloud <USER>")?;
                if !server_url
                    .get(..8)
                    .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
                    || server_url.len() <= 8
                    || server_url.chars().any(char::is_whitespace)
                {
                    return Err(HeadlessError::Usage(
                        "--relay-setup-nextcloud requires a valid https:// server URL".to_owned(),
                    ));
                }
                if user.trim().is_empty() || user.bytes().any(|b| b == 0 || b.is_ascii_control()) {
                    return Err(HeadlessError::Usage(
                        "--relay-setup-nextcloud requires a non-empty username".to_owned(),
                    ));
                }
                set_relay_action(
                    &mut cfg.relay_action,
                    RelayCliAction::SetupNextcloud { server_url, user },
                )?;
            }
            "--relay-signin" => {
                let raw = next_value(&mut iter, "--relay-signin")?;
                let provider = match raw.trim().to_ascii_lowercase().as_str() {
                    "gdrive" | "google-drive" | "google_drive" => {
                        oot_saves::CloudRelayProvider::GoogleDrive
                    }
                    "dropbox" => oot_saves::CloudRelayProvider::Dropbox,
                    _ => {
                        return Err(HeadlessError::Usage(format!(
                            "invalid --relay-signin provider (expected gdrive or dropbox): {raw}"
                        )));
                    }
                };
                set_relay_action(&mut cfg.relay_action, RelayCliAction::SignIn { provider })?;
            }
            "--relay-signout" => set_relay_action(&mut cfg.relay_action, RelayCliAction::SignOut)?,
            "--upscaler-mode" => {
                let raw = next_value(&mut iter, "--upscaler-mode")?;
                cfg.upscaler_mode = Some(parse_upscaler_mode(&raw)?);
            }
            "--upscaler-quality" => {
                let raw = next_value(&mut iter, "--upscaler-quality")?;
                cfg.upscaler_quality = Some(parse_upscaler_quality(&raw)?);
            }
            "--upscaler-sharpness" => {
                let raw = next_value(&mut iter, "--upscaler-sharpness")?;
                let val = raw.parse::<u8>().map_err(|_| {
                    HeadlessError::Usage(format!(
                        "invalid --upscaler-sharpness value (expected 0..={MAX_UPSCALER_SHARPNESS}): {raw}"
                    ))
                })?;
                if val > MAX_UPSCALER_SHARPNESS {
                    return Err(HeadlessError::Usage(format!(
                        "--upscaler-sharpness must be in 0..={MAX_UPSCALER_SHARPNESS} (got {val})"
                    )));
                }
                cfg.upscaler_sharpness = Some(val);
            }
            "--frame-pacing" => {
                let raw = next_value(&mut iter, "--frame-pacing")?;
                cfg.frame_pacing = Some(parse_frame_pacing(&raw)?);
            }
            "--button-prompts" => {
                let raw = next_value(&mut iter, "--button-prompts")?;
                cfg.button_prompts = Some(parse_button_prompts_flag(&raw)?);
            }
            "--stereo-mode" => {
                let raw = next_value(&mut iter, "--stereo-mode")?;
                cfg.stereo_mode = Some(parse_stereo_mode_flag(&raw)?);
            }
            "--sbs-video-swap" => {
                let raw = next_value(&mut iter, "--sbs-video-swap")?;
                cfg.sbs_video_swap = Some(parse_on_off_flag(&raw, "--sbs-video-swap")?);
            }
            "--nav" => {
                let raw = next_value(&mut iter, "--nav")?;
                cfg.cli_navs.push(parse_nav_command(&raw)?);
            }
            "--help" | "-h" => {
                return Err(HeadlessError::Usage(usage_text().to_owned()));
            }
            other => {
                if let Some(raw) = other.strip_prefix("--button-prompts=") {
                    if raw.is_empty() {
                        return Err(HeadlessError::Usage(
                            "missing value for --button-prompts".to_owned(),
                        ));
                    }
                    cfg.button_prompts = Some(parse_button_prompts_flag(raw)?);
                } else if let Some(raw) = other.strip_prefix("--stereo-mode=") {
                    if raw.is_empty() {
                        return Err(HeadlessError::Usage(
                            "missing value for --stereo-mode".to_owned(),
                        ));
                    }
                    cfg.stereo_mode = Some(parse_stereo_mode_flag(raw)?);
                } else if let Some(raw) = other.strip_prefix("--sbs-video-swap=") {
                    if raw.is_empty() {
                        return Err(HeadlessError::Usage(
                            "missing value for --sbs-video-swap".to_owned(),
                        ));
                    }
                    cfg.sbs_video_swap = Some(parse_on_off_flag(raw, "--sbs-video-swap")?);
                } else {
                    return Err(HeadlessError::Usage(format!(
                        "unknown argument: {}\n{}",
                        redact_host_paths(other),
                        usage_text()
                    )));
                }
            }
        }
    }
    if cfg.synthetic_setup && cfg.production_setup {
        return Err(HeadlessError::Usage(
            "only one of --production-setup or --synthetic-setup may be specified".to_owned(),
        ));
    }
    match (save_relay_bin, save_relay_sha256, save_relay_manifest) {
        (None, None, None) => {}
        (Some(bin), Some(sha256), manifest) => {
            let mut relay_cfg = oot_saves::RelayBackendConfig::new(bin, sha256);
            if let Some(manifest_path) = manifest {
                relay_cfg = relay_cfg.with_manifest_path(manifest_path);
            }
            cfg.save_relay = Some(relay_cfg);
        }
        (Some(_), None, _) => {
            return Err(HeadlessError::Usage(
                "--save-relay-bin requires --save-relay-sha256".to_owned(),
            ));
        }
        (None, Some(_), _) => {
            return Err(HeadlessError::Usage(
                "--save-relay-sha256 requires --save-relay-bin".to_owned(),
            ));
        }
        (None, None, Some(_)) => {
            return Err(HeadlessError::Usage(
                "--save-relay-manifest requires --save-relay-bin and --save-relay-sha256"
                    .to_owned(),
            ));
        }
    }
    Ok(cfg)
}

/// Parses a `--upscaler-mode` CLI token (`auto`, `fsr-vulkan`/`fsr1`, `metalfx-spatial`, `metalfx-temporal`).
fn parse_upscaler_mode(raw: &str) -> Result<UpscalerMode, HeadlessError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" => Ok(UpscalerMode::Auto),
        "fsr-vulkan" | "fsr_vulkan" | "fsr1" | "fsr" => Ok(UpscalerMode::FsrVulkan),
        "metalfx-spatial" | "metalfx_spatial" => Ok(UpscalerMode::MetalFxSpatial),
        "metalfx-temporal" | "metalfx_temporal" => Ok(UpscalerMode::MetalFxTemporal),
        _ => Err(HeadlessError::Usage(format!(
            "invalid --upscaler-mode value (expected auto, fsr-vulkan, metalfx-spatial, or metalfx-temporal): {raw}"
        ))),
    }
}

/// Parses a `--upscaler-quality` CLI token (`ultra-quality`, `quality`, `balanced`, `performance`).
fn parse_upscaler_quality(raw: &str) -> Result<UpscalerQuality, HeadlessError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ultra-quality" | "ultra_quality" => Ok(UpscalerQuality::UltraQuality),
        "quality" => Ok(UpscalerQuality::Quality),
        "balanced" => Ok(UpscalerQuality::Balanced),
        "performance" => Ok(UpscalerQuality::Performance),
        _ => Err(HeadlessError::Usage(format!(
            "invalid --upscaler-quality value (expected ultra-quality, quality, balanced, or performance): {raw}"
        ))),
    }
}

/// Parses a `--frame-pacing` CLI token (`auto`, `low-latency`, `smooth`).
fn parse_frame_pacing(raw: &str) -> Result<FramePacingMode, HeadlessError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" => Ok(FramePacingMode::Auto),
        "low-latency" | "low_latency" => Ok(FramePacingMode::LowLatency),
        "smooth" => Ok(FramePacingMode::Smooth),
        _ => Err(HeadlessError::Usage(format!(
            "invalid --frame-pacing value (expected auto, low-latency, or smooth): {raw}"
        ))),
    }
}

/// Parses a `--button-prompts` CLI token (`auto`, `nintendo`, `xbox`, `playstation`).
fn parse_button_prompts_flag(raw: &str) -> Result<ButtonPromptsMode, HeadlessError> {
    ButtonPromptsMode::parse_token(raw).ok_or_else(|| {
        HeadlessError::Usage(format!(
            "invalid --button-prompts value (expected auto, nintendo, xbox, or playstation): {}",
            redact_host_paths(raw)
        ))
    })
}

/// Parses a `--stereo-mode` CLI token (`off`, `auto`, `full-sbs`, `half-sbs`).
fn parse_stereo_mode_flag(raw: &str) -> Result<StereoMode, HeadlessError> {
    StereoMode::parse_token(raw).ok_or_else(|| {
        HeadlessError::Usage(format!(
            "invalid --stereo-mode value (expected off, auto, full-sbs, or half-sbs): {}",
            redact_host_paths(raw)
        ))
    })
}

/// Parses an `on`/`off` boolean CLI token (`on|true|1`, `off|false|0`).
fn parse_on_off_flag(raw: &str, flag: &str) -> Result<bool, HeadlessError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "1" => Ok(true),
        "off" | "false" | "0" => Ok(false),
        _ => Err(HeadlessError::Usage(format!(
            "invalid {flag} value (expected on or off): {}",
            redact_host_paths(raw)
        ))),
    }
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

/// Records `action` into `slot`, rejecting conflicting `--relay-*` flags on the same invocation.
fn set_relay_action(
    slot: &mut Option<RelayCliAction>,
    action: RelayCliAction,
) -> Result<(), HeadlessError> {
    if slot.is_some() {
        return Err(HeadlessError::Usage(
            "only one of --relay-status, --relay-setup-nextcloud, --relay-signin, or --relay-signout may be specified"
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

/// Resolves Game Mode (`SteamDeck=1`) and CLI Steam-home defaults from explicit environment values.
pub fn resolve_env_defaults_from(
    config: &mut HeadlessConfig,
    steam_deck: Option<&OsStr>,
    home: Option<&OsStr>,
) {
    if is_steam_deck_env(steam_deck) {
        config.game_mode = true;
    }
    if config.steam_action.is_some() && config.steam_home.is_none() {
        config.steam_home = home.filter(|v| !v.is_empty()).map(PathBuf::from);
    }
}

/// Resolves optional `save-relay` binary configuration from explicit environment values
/// (`OOT_SAVE_RELAY_BIN`, `OOT_SAVE_RELAY_SHA256`, and optional `OOT_SAVE_RELAY_MANIFEST`)
/// when CLI flags did not already populate `config.save_relay`.
pub fn resolve_save_relay_env_from(
    config: &mut HeadlessConfig,
    bin: Option<&OsStr>,
    sha256: Option<&OsStr>,
    manifest: Option<&OsStr>,
) -> Result<(), HeadlessError> {
    if config.save_relay.is_some() {
        return Ok(());
    }
    let bin = bin.filter(|v| !v.is_empty());
    let sha256 = sha256.filter(|v| !v.is_empty());
    let manifest = manifest.filter(|v| !v.is_empty());
    match (bin, sha256) {
        (None, None) => Ok(()),
        (Some(bin_os), Some(sha_os)) => {
            let bin_str = bin_os.to_str().ok_or_else(|| {
                HeadlessError::Usage("OOT_SAVE_RELAY_BIN must be valid UTF-8".to_owned())
            })?;
            let sha_str = sha_os.to_str().ok_or_else(|| {
                HeadlessError::Usage("OOT_SAVE_RELAY_SHA256 must be valid UTF-8".to_owned())
            })?;
            let bin_path = validate_cli_path(bin_str, "OOT_SAVE_RELAY_BIN", false)?;
            let normalized_sha = oot_saves::normalize_sha256_hex(sha_str).map_err(|_| {
                HeadlessError::Usage(
                    "OOT_SAVE_RELAY_SHA256 must be a 64-character hexadecimal SHA-256 digest"
                        .to_owned(),
                )
            })?;
            let mut relay_cfg = oot_saves::RelayBackendConfig::new(bin_path, normalized_sha);
            if let Some(manifest_os) = manifest {
                let manifest_str = manifest_os.to_str().ok_or_else(|| {
                    HeadlessError::Usage("OOT_SAVE_RELAY_MANIFEST must be valid UTF-8".to_owned())
                })?;
                let manifest_path =
                    validate_cli_path(manifest_str, "OOT_SAVE_RELAY_MANIFEST", false)?;
                relay_cfg = relay_cfg.with_manifest_path(manifest_path);
            }
            config.save_relay = Some(relay_cfg);
            Ok(())
        }
        (Some(_), None) => Err(HeadlessError::Usage(
            "OOT_SAVE_RELAY_BIN requires OOT_SAVE_RELAY_SHA256".to_owned(),
        )),
        (None, Some(_)) => Err(HeadlessError::Usage(
            "OOT_SAVE_RELAY_SHA256 requires OOT_SAVE_RELAY_BIN".to_owned(),
        )),
    }
}

/// Automatically discovers and verifies a bundled sibling `save-relay` binary beside
/// `launcher_exe` when neither CLI flags nor `OOT_SAVE_RELAY_*` environment variables
/// configured `config.save_relay`.
///
/// Fails closed with [`HeadlessError::Saves`] (path-free per `M10`) if a bundled binary
/// is present but missing its `.sha256` sidecar, tampered with, or symlinked.
pub fn try_resolve_bundled_save_relay(
    config: &mut HeadlessConfig,
    launcher_exe: Option<&Path>,
) -> Result<(), HeadlessError> {
    if config.save_relay.is_some() {
        return Ok(());
    }
    let Some(exe) = launcher_exe else {
        return Ok(());
    };
    if let Some(relay_cfg) = oot_saves::discover_bundled_save_relay(exe).map_err(|err| {
        HeadlessError::Saves(redact_host_paths(&format!(
            "bundled save-relay verification failed: {err}"
        )))
    })? {
        config.save_relay = Some(relay_cfg);
    }
    Ok(())
}

/// Resolves Game Mode (`SteamDeck=1`), CLI Steam-home, `OOT_SAVE_RELAY_*` environment overrides,
/// and bundled sibling `save-relay` auto-discovery from the host environment.
///
/// Fails closed on malformed/partial `OOT_SAVE_RELAY_*` variables or tampered bundled binaries.
pub fn try_resolve_env_defaults(config: &mut HeadlessConfig) -> Result<(), HeadlessError> {
    let steam_deck = std::env::var_os("SteamDeck");
    let home = std::env::var_os("HOME");
    resolve_env_defaults_from(config, steam_deck.as_deref(), home.as_deref());
    let relay_bin = std::env::var_os("OOT_SAVE_RELAY_BIN");
    let relay_sha = std::env::var_os("OOT_SAVE_RELAY_SHA256");
    let relay_manifest = std::env::var_os("OOT_SAVE_RELAY_MANIFEST");
    resolve_save_relay_env_from(
        config,
        relay_bin.as_deref(),
        relay_sha.as_deref(),
        relay_manifest.as_deref(),
    )?;
    let current_exe = std::env::current_exe().ok();
    try_resolve_bundled_save_relay(config, current_exe.as_deref())?;
    #[cfg(windows)]
    if !config.synthetic_setup
        && !config.production_setup
        && config.setup_nup.is_none()
        && !config.verified
        && config.runtime.is_none()
        && config.allow_host_autodiscover()
    {
        if let Some(exe) = discover_installed_windows_runtime(current_exe.as_deref()) {
            config.runtime = Some(exe);
            config.verified = true;
        }
    }
    Ok(())
}

/// Resolves Game Mode (`SteamDeck=1`), CLI Steam-home, and `OOT_SAVE_RELAY_*` defaults from the host environment.
///
/// Prefer [`try_resolve_env_defaults`] so malformed `OOT_SAVE_RELAY_*` variables or tampered
/// bundled `save-relay` binaries fail closed instead of being ignored.
pub fn resolve_env_defaults(config: &mut HeadlessConfig) {
    let _ = try_resolve_env_defaults(config);
}

/// Validates `--cpm-base-url` on the CLI (`https://`, `http://`, or `file:///`, without traversal or control bytes).
fn validate_cpm_base_url_cli(raw: &str) -> Result<(), HeadlessError> {
    if raw.is_empty()
        || raw.starts_with('-')
        || raw
            .bytes()
            .any(|b| b == 0 || b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(HeadlessError::Usage(
            "--cpm-base-url must be a non-empty URL without whitespace or control characters"
                .to_owned(),
        ));
    }
    if !(raw.starts_with("https://") || raw.starts_with("http://") || raw.starts_with("file:///")) {
        return Err(HeadlessError::Usage(
            "--cpm-base-url must start with https://, http://, or file:///".to_owned(),
        ));
    }
    if raw.split('/').any(|seg| seg == "..") {
        return Err(HeadlessError::Usage(
            "--cpm-base-url must not contain `..` segments".to_owned(),
        ));
    }
    Ok(())
}

/// Help text for `oot-launcher`.
pub const fn usage_text() -> &'static str {
    "Usage: oot-launcher [--headless] [--continue] [--print-state] [--stdin] [--nav <CMD>] [--verified] [--auto-setup] [--production-setup | --synthetic-setup] [--provision-toolchains] [--provision-windows-toolchain] [--cpm-base-url <URL>] [--nup <PATH>] [--setup-nup <PATH>] [--source <PATH>] [--build-root <PATH>] [--grant-toolchain-consent] [--prepare-shaders] [--browse-root <PATH>] [--import-legacy-saves] [--game-mode] [--add-to-steam | --remove-from-steam | --steam-status] [--steam-root <PATH>] [--steam-home <PATH>] [--steam-user <ID>] [--steam-exe <PATH>] [--allow-running-steam] [--settings-path <PATH>] [--config-home <PATH>] [--data-home <PATH>] [--state-home <PATH>] [--runtime <PATH>] [--user-dir <PATH>] [--save-relay-bin <PATH>] [--save-relay-sha256 <HEX>] [--save-relay-manifest <PATH>] [--relay-status | --relay-setup-nextcloud <HTTPS_URL> <USER> | --relay-signin <gdrive|dropbox> | --relay-signout] [--upscaler-mode <MODE>] [--upscaler-quality <QUALITY>] [--upscaler-sharpness <0..100>] [--frame-pacing <MODE>] [--button-prompts <auto|nintendo|xbox|playstation>] [--stereo-mode <off|auto|full-sbs|half-sbs>] [--sbs-video-swap <on|off>]"
}

/// Runs the headless launcher with `config` and pre-parsed `script_navs`.
pub fn run_headless(
    config: &HeadlessConfig,
    script_navs: &[Nav],
) -> Result<HeadlessOutcome, HeadlessError> {
    run_headless_inner(config, script_navs, None)
}

/// Runs the headless launcher using an explicit [`ProductionSetupConfig`].
pub fn run_headless_with_production_setup(
    config: &HeadlessConfig,
    script_navs: &[Nav],
    prod_config: ProductionSetupConfig,
) -> Result<HeadlessOutcome, HeadlessError> {
    run_headless_inner(config, script_navs, Some(prod_config))
}

enum SetupRunner {
    Synthetic(SyntheticSetupService),
    Production(Box<ProductionSetupService>),
}

struct DriverState<'a> {
    config: &'a HeadlessConfig,
    active_runtime: Option<PathBuf>,
    builtin_relay_roots: Option<BuiltinRelayRoots>,
    settings_service: Option<SettingsService>,
    setup_runner: SetupRunner,
    active_picker: Option<FilePicker>,
    selected_nup: Option<PathBuf>,
    selected_copy_file: Option<String>,
    session_summary: Option<SessionSummary>,
    saves_action_summary: Option<String>,
    #[cfg(target_os = "linux")]
    linux_layout: Option<oot_platform_support::linux_paths::LinuxSaveLayout>,
    #[cfg(target_os = "macos")]
    macos_layout: Option<oot_session::macos_lifecycle::MacosSessionLayout>,
    #[cfg(target_os = "android")]
    android_layout: Option<oot_session::android_lifecycle::AndroidSessionLayout>,
    #[cfg(windows)]
    windows_layout: Option<oot_session::windows_lifecycle::WindowsSessionLayout>,
}

/// Executes the core headless launcher workflow against an optional explicit [`ProductionSetupConfig`].
fn run_headless_inner(
    config: &HeadlessConfig,
    script_navs: &[Nav],
    explicit_prod_config: Option<ProductionSetupConfig>,
) -> Result<HeadlessOutcome, HeadlessError> {
    #[cfg(target_os = "linux")]
    let linux_layout = resolve_linux_layout_for_config(config)?;
    #[cfg(target_os = "macos")]
    let macos_layout = resolve_macos_layout_for_config(config)?;
    #[cfg(target_os = "android")]
    let android_layout = resolve_android_layout_for_config(config)?;
    #[cfg(windows)]
    let windows_layout = resolve_windows_layout_for_config(config)?;

    let effective_user_dir = resolve_user_dir_for_config(
        config,
        #[cfg(target_os = "linux")]
        linux_layout.as_ref(),
        #[cfg(target_os = "macos")]
        macos_layout.as_ref(),
        #[cfg(target_os = "android")]
        android_layout.as_ref(),
        #[cfg(windows)]
        windows_layout.as_ref(),
    );

    let legacy_import_summary = if config.import_legacy_saves {
        Some(run_legacy_save_import(
            #[cfg(target_os = "linux")]
            linux_layout.as_ref(),
        )?)
    } else {
        None
    };

    let mut settings_service = init_settings_service(config, effective_user_dir.as_deref())?;
    let loaded_settings = settings_service
        .as_ref()
        .map_or_else(Settings::default, SettingsService::current);
    let initial_settings = apply_cli_upscaling_overrides(
        config,
        loaded_settings,
        settings_service.as_mut(),
        host_target_profile(),
    )?;

    let saves_vm = build_saves_view_model(
        effective_user_dir.as_deref(),
        #[cfg(target_os = "linux")]
        linux_layout.as_ref(),
        #[cfg(target_os = "macos")]
        macos_layout.as_ref(),
        #[cfg(target_os = "android")]
        android_layout.as_ref(),
        #[cfg(windows)]
        windows_layout.as_ref(),
    );

    let mut app = App::with_launch_mode(
        initial_settings,
        saves_vm,
        default_about_summary(),
        config.verified,
        config.launch_mode(),
    );

    if config.synthetic_setup && (config.production_setup || explicit_prod_config.is_some()) {
        return Err(HeadlessError::Usage(
            "only one of --production-setup or --synthetic-setup may be specified".to_owned(),
        ));
    }
    let use_production = !config.synthetic_setup
        && (explicit_prod_config.is_some()
            || config.production_setup
            || config.setup_nup.is_some());
    if use_production && config.grant_toolchain_consent {
        app.set_toolchain_consent(ToolchainConsent::Granted);
    }

    let mut steam_summary = None;
    if let Some(action) = config.steam_action {
        let (snap, summary) = execute_steam_effect(config, action)?;
        app.apply(AppEvent::Steam(snap));
        steam_summary = Some(summary);
    }

    if let Some(saves_dir) = effective_user_dir.as_deref() {
        let mtime = read_latest_save_mtime_unix_secs(saves_dir)?;
        app.set_save_mtime(mtime);
    }

    let setup_runner = if use_production {
        #[cfg(windows)]
        if explicit_prod_config.is_none()
            && config.grant_toolchain_consent
            && should_auto_provision_windows_toolchain(config)
        {
            let _ = ensure_windows_toolchain_provisioned(config)?;
        }
        SetupRunner::Production(Box::new(build_production_setup_service(
            config,
            explicit_prod_config,
        )?))
    } else {
        SetupRunner::Synthetic(SyntheticSetupService::new())
    };

    let builtin_relay_roots = resolve_relay_app_dirs_for_config(
        config.config_home.as_deref(),
        config.data_home.as_deref(),
        config.allow_host_autodiscover(),
    );

    let mut state = DriverState {
        config,
        active_runtime: config.runtime.clone(),
        builtin_relay_roots,
        settings_service,
        setup_runner,
        active_picker: None,
        selected_nup: config.setup_nup.clone(),
        selected_copy_file: config
            .setup_nup
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned()),
        session_summary: None,
        saves_action_summary: None,
        #[cfg(target_os = "linux")]
        linux_layout,
        #[cfg(target_os = "macos")]
        macos_layout,
        #[cfg(target_os = "android")]
        android_layout,
        #[cfg(windows)]
        windows_layout,
    };

    if config.auto_setup {
        if let Some(effect) = app.start() {
            dispatch_effect(&mut app, effect, &mut state)?;
        }
    }

    for &nav in config.cli_navs.iter().chain(script_navs.iter()) {
        if let Some(picker) = state.active_picker.as_mut() {
            match picker.press(nav)? {
                Some(FilePickerEffect::SelectedFile(path)) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
                    state.selected_nup = Some(path);
                    state.selected_copy_file = name;
                    state.active_picker = None;
                    app.mark_setup_unstarted();
                    app.set_setup_progress(0, "Selected game copy ready for verification.");
                }
                Some(FilePickerEffect::Cancelled) => {
                    state.active_picker = None;
                }
                Some(FilePickerEffect::EnteredDirectory) | None => {}
            }
            continue;
        }
        if let Some(effect) = app.press(nav) {
            dispatch_effect(&mut app, effect, &mut state)?;
        }
    }

    if config.trigger_continue {
        app.select_page(LauncherPage::Continue);
        if app.snapshot().continue_focus != Focus::Continue {
            app.press(Nav::Left);
        }
        let effect = app.press(Nav::Confirm);
        let Some(
            effect @ AppEffect::Session(SessionEffect::Pull { .. } | SessionEffect::Push { .. }),
        ) = effect
        else {
            return Err(HeadlessError::ContinueNotLaunched);
        };
        dispatch_effect(&mut app, effect, &mut state)?;
    }

    Ok(HeadlessOutcome {
        snapshot: app.snapshot(),
        session_summary: state.session_summary,
        steam_summary,
        legacy_import_summary,
        selected_copy_file: state.selected_copy_file,
        saves_action_summary: state.saves_action_summary,
    })
}

/// Formats a [`LegacyImportSummary`] deterministically without exposing host paths.
pub fn render_legacy_import_summary(summary: &LegacyImportSummary) -> String {
    format!(
        "legacy_import.files={}\nlegacy_import.bytes={}\nlegacy_import.skipped={}\n",
        summary.files, summary.bytes, summary.skipped
    )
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
    let upscaling = snap.effective_settings().upscaling_config();
    out.push_str(&format!("settings.upscaler_mode={:?}\n", upscaling.mode()));
    out.push_str(&format!(
        "settings.upscaler_quality={}\n",
        upscaling.quality().as_env_str()
    ));
    out.push_str(&format!(
        "settings.upscaler_sharpness={}\n",
        upscaling.sharpness()
    ));
    out.push_str(&format!(
        "settings.frame_pacing={}\n",
        upscaling.frame_pacing().as_env_str()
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
        "settings.button_prompts={}\n",
        snap.settings_view.button_prompts.as_env_str()
    ));
    out.push_str(&format!(
        "settings.stereo_mode={}\n",
        snap.settings_view.stereo_mode.as_env_str()
    ));
    out.push_str(&format!(
        "settings.sbs_video_swap={}\n",
        snap.settings_view.sbs_video_swap
    ));
    out.push_str(&format!(
        "continue_card.can_continue={}\n",
        snap.continue_card.can_continue
    ));
    out.push_str(&format!(
        "continue_card.sync_status={:?}\n",
        snap.continue_card.sync_status
    ));
    out.push_str(&format!("saves.slot_count={}\n", snap.saves.slot_count));
    out.push_str(&format!("saves.backup_count={}\n", snap.saves.backup_count));
    out.push_str(&format!("saves.sync_status={:?}\n", snap.saves.sync_status));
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
    if let Some(import) = &outcome.legacy_import_summary {
        out.push_str(&render_legacy_import_summary(import));
    }
    if let Some(file) = &outcome.selected_copy_file {
        out.push_str(&format!("selected_copy_file={file}\n"));
    }
    if let Some(saves_summary) = &outcome.saves_action_summary {
        out.push_str(&format!("saves_action={saves_summary}\n"));
    }
    out
}

/// Dispatches one [`AppEffect`] emitted by [`App`] during headless execution.
fn dispatch_effect(
    app: &mut App,
    effect: AppEffect,
    state: &mut DriverState<'_>,
) -> Result<(), HeadlessError> {
    match effect {
        AppEffect::ApplySettings(settings) => {
            if let Some(svc) = state.settings_service.as_mut() {
                svc.apply(settings)?;
            }
            Ok(())
        }
        AppEffect::BrowseCopy => {
            if let Some(root) = &state.config.browse_root {
                state.active_picker = Some(FilePicker::open(root, PickerLimits::default())?);
            }
            Ok(())
        }
        AppEffect::StartSetup { attempt } => {
            let consent = if state.config.grant_toolchain_consent {
                ToolchainConsent::Granted
            } else {
                app.snapshot().setup_view.toolchain_consent
            };
            let outcome = match &mut state.setup_runner {
                SetupRunner::Synthetic(svc) => svc.run_setup(
                    &SetupRequest::synthetic(attempt, ToolchainConsent::NotRequired),
                    &mut |update| {
                        if let Some(SetupEvent::StageCompleted { .. }) = update.event {
                            app.apply(AppEvent::SetupProgress {
                                attempt,
                                progress_per_mille: update.progress_per_mille,
                            });
                        }
                    },
                )?,
                SetupRunner::Production(svc) => {
                    let Some(nup_path) = state.selected_nup.clone() else {
                        app.mark_setup_unstarted();
                        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                            "NUP package path is required for production setup",
                        )));
                    };
                    match svc.run_setup(
                        &SetupRequest::for_nup(attempt, nup_path, consent),
                        &mut |update| {
                            app.set_setup_progress(
                                update.progress_per_mille,
                                update.status_message,
                            );
                            app.apply(AppEvent::SetupProgress {
                                attempt,
                                progress_per_mille: update.progress_per_mille,
                            });
                        },
                    ) {
                        Ok(outcome) => {
                            if outcome.generation_verified && state.active_runtime.is_none() {
                                if let Some(gen_dir) = svc.last_generation() {
                                    state.active_runtime =
                                        Some(resolve_generation_runtime_executable(&gen_dir));
                                }
                            }
                            outcome
                        }
                        Err(SetupServiceError::ToolchainConsentRequired) => {
                            app.set_toolchain_consent(ToolchainConsent::Pending);
                            app.mark_setup_unstarted();
                            return Err(HeadlessError::Setup(
                                SetupServiceError::ToolchainConsentRequired,
                            ));
                        }
                        Err(err) => return Err(HeadlessError::Setup(err)),
                    }
                }
            };
            for ev in outcome.events {
                app.apply(AppEvent::Setup(ev));
            }
            Ok(())
        }
        AppEffect::Session(SessionEffect::Pull { operation }) => run_session_effect(
            app,
            operation,
            state.active_runtime.as_deref(),
            state.settings_service.as_ref(),
            state.config.save_relay.as_ref(),
            state.builtin_relay_roots.as_ref(),
            &mut state.session_summary,
            #[cfg(target_os = "linux")]
            state.linux_layout.as_ref(),
            #[cfg(target_os = "macos")]
            state.macos_layout.as_ref(),
            #[cfg(target_os = "android")]
            state.android_layout.as_ref(),
            #[cfg(windows)]
            state.windows_layout.as_ref(),
        ),
        AppEffect::Session(SessionEffect::Push { operation }) => run_session_push_effect(
            app,
            operation,
            state.config.save_relay.as_ref(),
            state.builtin_relay_roots.as_ref(),
            &mut state.session_summary,
            #[cfg(target_os = "linux")]
            state.linux_layout.as_ref(),
            #[cfg(target_os = "macos")]
            state.macos_layout.as_ref(),
            #[cfg(target_os = "android")]
            state.android_layout.as_ref(),
            #[cfg(windows)]
            state.windows_layout.as_ref(),
        ),
        AppEffect::Steam(action) => {
            let (snap, _) = execute_steam_effect(state.config, action)?;
            app.apply(AppEvent::Steam(snap));
            Ok(())
        }
        AppEffect::Saves(saves_effect) => {
            let result = execute_saves_effect_with_relay_and_builtin(
                saves_effect,
                app.snapshot().saves.sync_status,
                state.config.save_relay.as_ref(),
                state.builtin_relay_roots.as_ref(),
                #[cfg(target_os = "linux")]
                state.linux_layout.as_ref(),
                #[cfg(target_os = "macos")]
                state.macos_layout.as_ref(),
                #[cfg(target_os = "android")]
                state.android_layout.as_ref(),
                #[cfg(windows)]
                state.windows_layout.as_ref(),
            )?;
            app.set_saves_slots_and_backups(result.slots, result.backups);
            app.apply(AppEvent::SyncStatus(result.sync_status));
            app.apply(AppEvent::SaveMtime(result.latest_mtime));
            state.saves_action_summary = Some(result.summary);
            Ok(())
        }
        AppEffect::Session(SessionEffect::Launch { .. }) => Ok(()),
    }
}

/// Executes one Steam shortcut action and returns the resulting snapshot and summary.
pub fn execute_steam_effect(
    config: &HeadlessConfig,
    action: SteamAction,
) -> Result<(SteamSnapshot, SteamSummary), HeadlessError> {
    let svc = build_steam_service(config)?;
    let outcome = svc.execute(action)?;
    let summary = summarize_steam_outcome(action, &outcome);
    Ok((outcome.to_snapshot(), summary))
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
                .map_err(|e| HeadlessError::Layout(redact_host_paths(&e.to_string())))?,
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
        .map_err(|e| HeadlessError::Layout(format!("invalid installed app root ({})", e.kind())))?;
    if app_meta.file_type().is_symlink() || !app_meta.is_dir() {
        return Err(HeadlessError::Layout(
            "installed app root must be a real directory".to_owned(),
        ));
    }
    let versions_meta = std::fs::symlink_metadata(layout.versions_dir()).map_err(|e| {
        HeadlessError::Layout(format!("invalid installed versions dir ({})", e.kind()))
    })?;
    if versions_meta.file_type().is_symlink() || !versions_meta.is_dir() {
        return Err(HeadlessError::Layout(
            "installed versions dir must be a real directory".to_owned(),
        ));
    }

    let canon_app_root = std::fs::canonicalize(layout.app_root()).map_err(|e| {
        HeadlessError::Layout(format!("cannot canonicalize app root ({})", e.kind()))
    })?;
    let canon_versions = std::fs::canonicalize(layout.versions_dir()).map_err(|e| {
        HeadlessError::Layout(format!("cannot canonicalize versions dir ({})", e.kind()))
    })?;
    let canon_target = std::fs::canonicalize(current).map_err(|e| {
        HeadlessError::Layout(format!(
            "installed current symlink target is invalid ({})",
            e.kind()
        ))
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

/// Applies optional CLI `U13` upscaling, frame-pacing, button-prompts, and 3D stereo SBS overrides,
/// validating against `target` and persisting through `settings_service` when active.
pub fn apply_cli_upscaling_overrides(
    config: &HeadlessConfig,
    base: Settings,
    settings_service: Option<&mut SettingsService>,
    target: TargetProfile,
) -> Result<Settings, HeadlessError> {
    if config.upscaler_mode.is_none()
        && config.upscaler_quality.is_none()
        && config.upscaler_sharpness.is_none()
        && config.frame_pacing.is_none()
        && config.button_prompts.is_none()
        && config.stereo_mode.is_none()
        && config.sbs_video_swap.is_none()
    {
        return Ok(base);
    }
    let current = base.upscaling_config();
    let updated_cfg = UpscalingConfig::new(
        config.upscaler_mode.unwrap_or(current.mode()),
        config.upscaler_quality.unwrap_or(current.quality()),
        config.upscaler_sharpness.unwrap_or(current.sharpness()),
        config.frame_pacing.unwrap_or(current.frame_pacing()),
    )
    .map_err(SettingsServiceError::from)?;
    let updated = base
        .with_upscaling_config(updated_cfg)
        .with_button_prompts(config.button_prompts.unwrap_or(base.button_prompts()))
        .with_stereo_mode(config.stereo_mode.unwrap_or(base.stereo_mode()))
        .with_sbs_video_swap(config.sbs_video_swap.unwrap_or(base.sbs_video_swap()));
    updated
        .validate_for_target(target)
        .map_err(SettingsServiceError::from)?;
    if let Some(svc) = settings_service {
        svc.apply_for_target(updated, target)?;
    }
    Ok(updated)
}

/// Returns the static [`TargetProfile`] corresponding to the current compile-time host target.
pub fn host_target_profile() -> TargetProfile {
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
    TargetProfile::new(arch, platform).expect("static host target profile is valid")
}

/// Builds static About-page metadata describing the current binary target and supported copy tuple.
fn default_about_summary() -> AboutSummary {
    let copy = CopyIdentity::new("0400486024DEC000", "v131072", "E0F3CCFA")
        .expect("static supported copy tuple is valid");
    AboutSummary::new(
        env!("CARGO_PKG_VERSION"),
        copy,
        host_target_profile(),
        LicenseInfo::gpl_v3_default(),
    )
    .expect("static about metadata is valid")
}
