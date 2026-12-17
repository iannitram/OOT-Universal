//! Headless driver for `oot-launcher` (E5, F12).
//!
//! Supports `--continue`, `--print-state`, `--game-mode`, Steam shortcut
//! management (`--add-to-steam`, `--remove-from-steam`, `--steam-status`), and
//! scripted [`Nav`] commands on stdin. On Linux (`#[cfg(target_os = "linux")]`)
//! and Windows (`#[cfg(windows)]`), wires Continue execution to `oot-session`
//! and [`oot_saves::LocalOnlyBackend`]; on Linux, also wires Steam integration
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
    AboutSummary, Architecture, CopyIdentity, LaunchMode, LauncherPage, LicenseInfo,
    SaveBackupSummary, SaveSlotSummary, SaveSyncStatus, SavesEffect, SavesViewModel, Settings,
    SteamAction, SteamShortcutState, TargetPlatform, TargetProfile, ToolchainConsent,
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

#[cfg(any(target_os = "linux", windows))]
pub use oot_platform_support::windows_paths::resolve_windows_game_executable;

/// Resolves the on-device compiled Windows ProjectReLink game executable inside `generation_dir`
/// in pinned ProjectReLink priority order (`relink-game.exe`, `bin/relink-game.exe`, `relink.exe`),
/// rejecting empty, NUL, `..`, symlink, or non-regular candidates with [`io::ErrorKind::InvalidInput`].
#[cfg(not(any(target_os = "linux", windows)))]
pub fn resolve_windows_game_executable(generation_dir: &Path) -> Result<PathBuf, io::Error> {
    let raw = generation_dir.as_os_str().as_encoded_bytes();
    if raw.is_empty() || raw.contains(&0) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "generation directory path must not be empty or contain NUL bytes",
        ));
    }
    if raw
        .split(|&b| b == b'/' || b == b'\\')
        .any(|seg| seg == b"..")
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "generation directory path must not contain `..` traversal",
        ));
    }

    let mut cursor = PathBuf::new();
    for component in generation_dir.components() {
        match component {
            Component::Prefix(prefix) => {
                cursor.push(prefix.as_os_str());
                continue;
            }
            Component::RootDir | Component::CurDir => {
                cursor.push(component.as_os_str());
                continue;
            }
            Component::ParentDir => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "generation directory path must not contain `..` traversal",
                ));
            }
            Component::Normal(seg) => {
                if seg == ".." {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "generation directory path must not contain `..` traversal",
                    ));
                }
                cursor.push(seg);
            }
        }
        let meta = std::fs::symlink_metadata(&cursor)?;
        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "generation directory and its ancestors must be real non-symlink directories",
            ));
        }
    }

    let root_meta = std::fs::symlink_metadata(generation_dir)?;
    if root_meta.file_type().is_symlink() || !root_meta.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "generation directory must be a real non-symlink directory",
        ));
    }

    let probe = |candidate: &Path| -> Result<bool, io::Error> {
        match std::fs::symlink_metadata(candidate) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                    Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Windows game executable candidate must be a real non-symlink regular file",
                    ))
                } else {
                    Ok(true)
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(err) => Err(err),
        }
    };

    let direct = generation_dir.join("relink-game.exe");
    if probe(&direct)? {
        return Ok(direct);
    }

    let bin_dir = generation_dir.join("bin");
    match std::fs::symlink_metadata(&bin_dir) {
        Ok(bin_meta) => {
            if bin_meta.file_type().is_symlink() || !bin_meta.file_type().is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "generation `bin` entry must be a real non-symlink directory",
                ));
            }
            let in_bin = bin_dir.join("relink-game.exe");
            if probe(&in_bin)? {
                return Ok(in_bin);
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    let legacy = generation_dir.join("relink.exe");
    if probe(&legacy)? {
        return Ok(legacy);
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "no Windows game executable (relink-game.exe, bin/relink-game.exe, or relink.exe) found in generation directory",
    ))
}

/// Resolves the Windows runtime executable path inside a verified generation directory `gen_dir`.
///
/// Probes [`resolve_windows_game_executable`] (`relink-game.exe`, `bin/relink-game.exe`,
/// `relink.exe`) and defaults back to `gen_dir.join("relink-game.exe")` when missing or rejected
/// (for example, on a poisoned symlink or Win32 reparse point) so downstream launch validation
/// fails closed rather than silently falling back to an unverified binary.
pub fn resolve_windows_generation_runtime_executable(gen_dir: &Path) -> PathBuf {
    resolve_windows_game_executable(gen_dir).unwrap_or_else(|_| gen_dir.join("relink-game.exe"))
}

/// Resolves the platform runtime executable path inside a verified generation directory `gen_dir`.
///
/// Delegates to [`resolve_windows_generation_runtime_executable`] on Windows targets and returns
/// `gen_dir.join("relink")` on non-Windows targets.
pub fn resolve_generation_runtime_executable(gen_dir: &Path) -> PathBuf {
    #[cfg(windows)]
    {
        resolve_windows_generation_runtime_executable(gen_dir)
    }
    #[cfg(not(windows))]
    {
        gen_dir.join("relink")
    }
}

/// Configuration for one headless run.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HeadlessConfig {
    /// Forces in-process headless execution without delegating to sibling `oot-launcher-ui`.
    pub headless: bool,
    /// Enables on-device toolchain and `RX_CPM` header provisioning during `--production-setup`.
    pub provision_toolchains: bool,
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

    /// Returns `true` when `oot-launcher` was invoked interactively without `--headless` or batch CLI flags
    /// and may delegate to a sibling `oot-launcher-ui` binary on graphical sessions.
    pub fn should_delegate_to_gui(&self) -> bool {
        !self.headless
            && !self.print_state
            && !self.read_stdin
            && self.cli_navs.is_empty()
            && !self.trigger_continue
            && self.steam_action.is_none()
            && !self.import_legacy_saves
            && !self.production_setup
            && self.setup_nup.is_none()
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

/// Redacts any filesystem paths (including space- or colon-containing paths) from `raw`
/// while preserving path-free diagnostic prefixes.
pub fn redact_host_paths(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if !contains_host_path_syntax(trimmed) {
        return trimmed.to_owned();
    }
    let mut safe_prefixes = Vec::new();
    for segment in trimmed.split(": ") {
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
            Self::SessionUnsupportedOnHost => {
                f.write_str("live session execution is only wired on Linux and Windows")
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
    let mut iter = args.into_iter();
    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--headless" => cfg.headless = true,
            "--provision-toolchains" => cfg.provision_toolchains = true,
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
    if cfg.synthetic_setup && cfg.production_setup {
        return Err(HeadlessError::Usage(
            "only one of --production-setup or --synthetic-setup may be specified".to_owned(),
        ));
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

/// Resolves Game Mode (`SteamDeck=1`) and CLI Steam-home defaults from the host environment.
pub fn resolve_env_defaults(config: &mut HeadlessConfig) {
    let steam_deck = std::env::var_os("SteamDeck");
    let home = std::env::var_os("HOME");
    resolve_env_defaults_from(config, steam_deck.as_deref(), home.as_deref());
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
    "Usage: oot-launcher [--headless] [--continue] [--print-state] [--stdin] [--nav <CMD>] [--verified] [--auto-setup] [--production-setup | --synthetic-setup] [--provision-toolchains] [--cpm-base-url <URL>] [--nup <PATH>] [--setup-nup <PATH>] [--source <PATH>] [--build-root <PATH>] [--grant-toolchain-consent] [--prepare-shaders] [--browse-root <PATH>] [--import-legacy-saves] [--game-mode] [--add-to-steam | --remove-from-steam | --steam-status] [--steam-root <PATH>] [--steam-home <PATH>] [--steam-user <ID>] [--steam-exe <PATH>] [--allow-running-steam] [--settings-path <PATH>] [--config-home <PATH>] [--data-home <PATH>] [--state-home <PATH>] [--runtime <PATH>] [--user-dir <PATH>]"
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
    settings_service: Option<SettingsService>,
    setup_runner: SetupRunner,
    active_picker: Option<FilePicker>,
    selected_nup: Option<PathBuf>,
    selected_copy_file: Option<String>,
    session_summary: Option<SessionSummary>,
    saves_action_summary: Option<String>,
    #[cfg(target_os = "linux")]
    linux_layout: Option<oot_platform_support::linux_paths::LinuxSaveLayout>,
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
    #[cfg(windows)]
    let windows_layout = resolve_windows_layout_for_config(config)?;

    let effective_user_dir = resolve_user_dir_for_config(
        config,
        #[cfg(target_os = "linux")]
        linux_layout.as_ref(),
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

    let settings_service = init_settings_service(config, effective_user_dir.as_deref())?;
    let initial_settings = settings_service
        .as_ref()
        .map_or_else(Settings::default, SettingsService::current);

    let saves_vm = build_saves_view_model(
        effective_user_dir.as_deref(),
        #[cfg(target_os = "linux")]
        linux_layout.as_ref(),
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
        SetupRunner::Production(Box::new(build_production_setup_service(
            config,
            explicit_prod_config,
        )?))
    } else {
        SetupRunner::Synthetic(SyntheticSetupService::new())
    };

    let mut state = DriverState {
        config,
        active_runtime: config.runtime.clone(),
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
            &mut state.session_summary,
            #[cfg(target_os = "linux")]
            state.linux_layout.as_ref(),
            #[cfg(windows)]
            state.windows_layout.as_ref(),
        ),
        AppEffect::Session(SessionEffect::Push { operation }) => run_session_push_effect(
            app,
            operation,
            &mut state.session_summary,
            #[cfg(target_os = "linux")]
            state.linux_layout.as_ref(),
            #[cfg(windows)]
            state.windows_layout.as_ref(),
        ),
        AppEffect::Steam(action) => {
            let (snap, _) = execute_steam_effect(state.config, action)?;
            app.apply(AppEvent::Steam(snap));
            Ok(())
        }
        AppEffect::Saves(saves_effect) => {
            let result = execute_saves_effect(
                saves_effect,
                app.snapshot().saves.sync_status,
                #[cfg(target_os = "linux")]
                state.linux_layout.as_ref(),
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

/// Formats a [`LinuxLayoutError`](oot_platform_support::linux_paths::LinuxLayoutError) without host paths.
#[cfg(target_os = "linux")]
fn describe_linux_layout_error(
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
#[cfg(any(target_os = "linux", windows))]
fn is_symlink_or_reparse_meta(meta: &std::fs::Metadata) -> bool {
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
fn describe_windows_layout_error(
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
#[cfg(any(target_os = "linux", windows))]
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
#[cfg(any(target_os = "linux", windows))]
fn validate_user_dir_override(user_dir: &Path) -> Result<(), HeadlessError> {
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

/// Resolves the effective saves directory from `--user-dir` or the active platform save layout.
pub fn resolve_user_dir_for_config(
    config: &HeadlessConfig,
    #[cfg(target_os = "linux")] linux_layout: Option<
        &oot_platform_support::linux_paths::LinuxSaveLayout,
    >,
    #[cfg(windows)] windows_layout: Option<&oot_session::windows_lifecycle::WindowsSessionLayout>,
) -> Option<PathBuf> {
    if let Some(dir) = &config.user_dir {
        return Some(dir.clone());
    }
    #[cfg(target_os = "linux")]
    if let Some(layout) = linux_layout {
        return Some(layout.saves.clone());
    }
    #[cfg(windows)]
    if let Some(layout) = windows_layout {
        return Some(layout.saves.clone());
    }
    None
}

/// Redacted result of executing a [`SavesEffect`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SavesActionResult {
    pub sync_status: SaveSyncStatus,
    pub latest_mtime: Option<u64>,
    pub slots: Vec<SaveSlotSummary>,
    pub backups: Vec<SaveBackupSummary>,
    pub summary: String,
}

/// Computes current [`SaveSlotSummary`] and [`SaveBackupSummary`] lists from local save files and backup receipts.
pub fn read_saves_slots_and_backups(
    user_dir: Option<&Path>,
    #[cfg(target_os = "linux")] linux_layout: Option<
        &oot_platform_support::linux_paths::LinuxSaveLayout,
    >,
    #[cfg(windows)] windows_layout: Option<&oot_session::windows_lifecycle::WindowsSessionLayout>,
) -> (Vec<SaveSlotSummary>, Vec<SaveBackupSummary>) {
    #[cfg(target_os = "linux")]
    {
        let backups = linux_layout.map_or_else(Vec::new, |l| read_backup_summaries_at(&l.backups));
        let has_backup = !backups.is_empty();
        let mut slots = Vec::new();
        let saves_dir = user_dir.or_else(|| linux_layout.map(|l| l.saves.as_path()));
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
    #[cfg(windows)]
    {
        let backups =
            windows_layout.map_or_else(Vec::new, |l| read_backup_summaries_at(&l.backups));
        let has_backup = !backups.is_empty();
        let mut slots = Vec::new();
        let saves_dir = user_dir.or_else(|| windows_layout.map(|l| l.saves.as_path()));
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
    #[cfg(not(any(target_os = "linux", windows)))]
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
    #[cfg(windows)] windows_layout: Option<&oot_session::windows_lifecycle::WindowsSessionLayout>,
) -> SavesViewModel {
    #[cfg(target_os = "linux")]
    {
        let (slots, backups) = read_saves_slots_and_backups(user_dir, linux_layout);
        let sync_status = linux_layout
            .and_then(|l| oot_saves::read_session_state(&l.session_state).ok())
            .filter(|s| s.pending_push)
            .map_or(SaveSyncStatus::Synced, |_| SaveSyncStatus::OfflineDeferred);
        SavesViewModel::new(slots, backups, sync_status)
    }
    #[cfg(windows)]
    {
        let (slots, backups) = read_saves_slots_and_backups(user_dir, windows_layout);
        let sync_status = windows_layout
            .and_then(|l| oot_saves::read_session_state(&l.session_state).ok())
            .filter(|s| s.pending_push)
            .map_or(SaveSyncStatus::Synced, |_| SaveSyncStatus::OfflineDeferred);
        SavesViewModel::new(slots, backups, sync_status)
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = user_dir;
        SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::Synced)
    }
}

/// Traverses up to 16 directory levels and 1,024 entries in `dir` without following symlinks
/// or Win32 reparse points and returns `true` if any regular file exists.
#[cfg(any(target_os = "linux", windows))]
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
#[cfg(any(target_os = "linux", windows))]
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

/// Executes a [`SavesEffect`] (`BackupSlot`, `RestoreBackup`, `RetrySync`, or `ExitToContinue`) cleanly.
pub fn execute_saves_effect(
    effect: SavesEffect,
    current_status: SaveSyncStatus,
    #[cfg(target_os = "linux")] linux_layout: Option<
        &oot_platform_support::linux_paths::LinuxSaveLayout,
    >,
    #[cfg(windows)] windows_layout: Option<&oot_session::windows_lifecycle::WindowsSessionLayout>,
) -> Result<SavesActionResult, HeadlessError> {
    #[cfg(target_os = "linux")]
    {
        use oot_saves::{
            back_up, restore, BackupLimits, EntryKind, LocalOnlyBackend, PersistedSaveRelaySession,
            RetryOutcome, SaveRootLock,
        };
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        use std::os::unix::io::AsRawFd;
        use std::sync::atomic::{AtomicU64, Ordering};

        extern "C" {
            /// POSIX `geteuid(2)` returning the effective user ID of the calling process.
            fn geteuid() -> u32;
            /// POSIX `fchmod(2)` setting mode bits on an open file descriptor without following symlinks.
            fn fchmod(fd: i32, mode: u32) -> i32;
        }

        /// Removes a stale staging or rollback entry without following symlinks, propagating non-`NotFound` errors.
        fn remove_stale_restore_entry(path: &Path) -> Result<(), HeadlessError> {
            match std::fs::symlink_metadata(path) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(HeadlessError::Io(err)),
                Ok(meta) if meta.file_type().is_dir() => {
                    std::fs::remove_dir_all(path).map_err(HeadlessError::Io)
                }
                Ok(_) => std::fs::remove_file(path).map_err(HeadlessError::Io),
            }
        }

        /// Verifies `path` is a real non-symlink directory owned by the current effective UID,
        /// matches `expected_id` when provided, and enforces mode `0700` via `fchmod(2)`.
        fn verify_and_chmod_owned_staging_dir(
            path: &Path,
            expected_id: Option<(u64, u64)>,
        ) -> Result<(u64, u64), HeadlessError> {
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
            if !open_meta.is_dir()
                || (open_meta.dev(), open_meta.ino()) != id
                || open_meta.uid() != euid
            {
                return Err(HeadlessError::Layout(
                    "restore staging descriptor did not match verified directory".to_owned(),
                ));
            }
            if open_meta.mode() & 0o777 != 0o700
                && unsafe { fchmod(dir_file.as_raw_fd(), 0o700) } != 0
            {
                return Err(HeadlessError::Io(io::Error::last_os_error()));
            }
            Ok(id)
        }

        static RESTORE_SEQ: AtomicU64 = AtomicU64::new(0);

        let Some(layout) = linux_layout else {
            return Err(HeadlessError::Layout(
                "missing XDG data/state layout for save action".to_owned(),
            ));
        };
        validate_user_dir_override(&layout.saves)?;
        layout
            .ensure_layout()
            .map_err(|e| HeadlessError::Layout(describe_linux_layout_error(&e)))?;
        let limits = BackupLimits::default();

        match effect {
            SavesEffect::BackupSlot { .. } => {
                let _lock = SaveRootLock::acquire(&layout.lock, &layout.saves)
                    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
                let receipt = back_up(&layout.saves, &layout.backups, &limits)
                    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
                let files = receipt
                    .entries
                    .iter()
                    .filter(|e| matches!(e.kind, EntryKind::File { .. }))
                    .count();
                let mtime = read_latest_save_mtime_unix_secs(&layout.saves)?;
                let (slots, backups) =
                    read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
                Ok(SavesActionResult {
                    sync_status: current_status,
                    latest_mtime: mtime,
                    slots,
                    backups,
                    summary: format!("backup:{files}"),
                })
            }
            SavesEffect::RestoreBackup { .. } => {
                let _lock = SaveRootLock::acquire(&layout.lock, &layout.saves)
                    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
                let saves_parent = layout
                    .saves
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .ok_or_else(|| {
                        HeadlessError::Layout(
                            "saves directory must have a non-empty parent directory".to_owned(),
                        )
                    })?;
                let parent_meta = std::fs::symlink_metadata(saves_parent).map_err(|e| {
                    HeadlessError::Layout(format!(
                        "cannot inspect saves parent directory ({})",
                        e.kind()
                    ))
                })?;
                if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
                    return Err(HeadlessError::Layout(
                        "saves parent must be a real non-symlink directory".to_owned(),
                    ));
                }

                let seq = RESTORE_SEQ.fetch_add(1, Ordering::Relaxed);
                let pid = std::process::id();
                // Stage directly beside `layout.saves` so `rename` never crosses filesystems (`EXDEV`).
                let staging = saves_parent.join(format!(".restore-staging-{pid}-{seq}"));
                let prev = saves_parent.join(format!(".restore-prev-{pid}-{seq}"));
                remove_stale_restore_entry(&staging)?;
                remove_stale_restore_entry(&prev)?;

                // Non-recursive `mkdir(2)` fails atomically with `AlreadyExists` if any entry or symlink exists.
                let mut builder = std::fs::DirBuilder::new();
                builder.recursive(false).mode(0o700);
                builder.create(&staging)?;
                let staging_id = match verify_and_chmod_owned_staging_dir(&staging, None) {
                    Ok(id) => id,
                    Err(err) => {
                        let _ = remove_stale_restore_entry(&staging);
                        return Err(err);
                    }
                };

                let receipt = match restore(&layout.backups, &staging, &limits) {
                    Ok(r) => r,
                    Err(err) => {
                        let _ = remove_stale_restore_entry(&staging);
                        return Err(HeadlessError::Saves(redact_host_paths(&err.to_string())));
                    }
                };
                if let Err(err) = verify_and_chmod_owned_staging_dir(&staging, Some(staging_id)) {
                    let _ = remove_stale_restore_entry(&staging);
                    return Err(err);
                }

                let had_saves = match std::fs::symlink_metadata(&layout.saves) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() || !meta.is_dir() {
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
                    if let Err(err) = std::fs::rename(&layout.saves, &prev) {
                        let _ = remove_stale_restore_entry(&staging);
                        return Err(HeadlessError::Io(err));
                    }
                }
                if let Err(err) = verify_and_chmod_owned_staging_dir(&staging, Some(staging_id)) {
                    if had_saves {
                        let _ = std::fs::rename(&prev, &layout.saves);
                    }
                    let _ = remove_stale_restore_entry(&staging);
                    return Err(err);
                }
                if let Err(err) = std::fs::rename(&staging, &layout.saves) {
                    if had_saves {
                        let _ = std::fs::rename(&prev, &layout.saves);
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
                let mtime = read_latest_save_mtime_unix_secs(&layout.saves)?;
                let (slots, backups) =
                    read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
                Ok(SavesActionResult {
                    sync_status: current_status,
                    latest_mtime: mtime,
                    slots,
                    backups,
                    summary: format!("restore:{files}"),
                })
            }
            SavesEffect::RetrySync => {
                let lock = SaveRootLock::acquire(&layout.lock, &layout.saves)
                    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
                let mut sess = PersistedSaveRelaySession::open_locked(
                    lock,
                    layout.saves.clone(),
                    layout.backups.clone(),
                    layout.session_state.clone(),
                    limits,
                )
                .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
                let mut backend = LocalOnlyBackend::new(limits);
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
                let mtime = read_latest_save_mtime_unix_secs(&layout.saves)?;
                let (slots, backups) =
                    read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
                Ok(SavesActionResult {
                    sync_status: next_status,
                    latest_mtime: mtime,
                    slots,
                    backups,
                    summary: format!("retry:{next_status:?}"),
                })
            }
            SavesEffect::ExitToContinue => {
                let (slots, backups) =
                    read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
                Ok(SavesActionResult {
                    sync_status: current_status,
                    latest_mtime: read_latest_save_mtime_unix_secs(&layout.saves)?,
                    slots,
                    backups,
                    summary: "exit".to_owned(),
                })
            }
        }
    }
    #[cfg(windows)]
    {
        use oot_saves::{
            back_up, restore, BackupLimits, EntryKind, LocalOnlyBackend, PersistedSaveRelaySession,
            RetryOutcome, SaveRootLock,
        };
        use std::sync::atomic::{AtomicU64, Ordering};

        /// Removes a stale staging or rollback entry without entering symlinks or Win32 reparse points.
        fn remove_stale_windows_restore_entry(path: &Path) -> Result<(), HeadlessError> {
            match std::fs::symlink_metadata(path) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(HeadlessError::Io(err)),
                Ok(meta) if is_symlink_or_reparse_meta(&meta) => std::fs::remove_dir(path)
                    .or_else(|_| std::fs::remove_file(path))
                    .map_err(HeadlessError::Io),
                Ok(meta) if meta.is_dir() => {
                    std::fs::remove_dir_all(path).map_err(HeadlessError::Io)
                }
                Ok(_) => std::fs::remove_file(path).map_err(HeadlessError::Io),
            }
        }

        /// Verifies `path` is a real non-symlink, non-reparse directory on Windows.
        fn verify_windows_real_dir(
            path: &Path,
            err_msg: &'static str,
        ) -> Result<(), HeadlessError> {
            let meta = std::fs::symlink_metadata(path).map_err(HeadlessError::Io)?;
            if is_symlink_or_reparse_meta(&meta) || !meta.is_dir() {
                return Err(HeadlessError::Layout(err_msg.to_owned()));
            }
            Ok(())
        }

        static WIN_RESTORE_SEQ: AtomicU64 = AtomicU64::new(0);

        let Some(layout) = windows_layout else {
            return Err(HeadlessError::Layout(
                "missing Windows AppData layout for save action".to_owned(),
            ));
        };
        validate_user_dir_override(&layout.saves)?;
        layout
            .ensure_layout()
            .map_err(|e| HeadlessError::Layout(describe_windows_layout_error(&e)))?;
        let limits = BackupLimits::default();

        match effect {
            SavesEffect::BackupSlot { .. } => {
                let _lock = SaveRootLock::acquire(&layout.lock, &layout.saves)
                    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
                let receipt = back_up(&layout.saves, &layout.backups, &limits)
                    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
                let files = receipt
                    .entries
                    .iter()
                    .filter(|e| matches!(e.kind, EntryKind::File { .. }))
                    .count();
                let mtime = read_latest_save_mtime_unix_secs(&layout.saves)?;
                let (slots, backups) =
                    read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
                Ok(SavesActionResult {
                    sync_status: current_status,
                    latest_mtime: mtime,
                    slots,
                    backups,
                    summary: format!("backup:{files}"),
                })
            }
            SavesEffect::RestoreBackup { .. } => {
                let _lock = SaveRootLock::acquire(&layout.lock, &layout.saves)
                    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
                let saves_parent = layout
                    .saves
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .ok_or_else(|| {
                        HeadlessError::Layout(
                            "saves directory must have a non-empty parent directory".to_owned(),
                        )
                    })?;
                verify_windows_real_dir(
                    saves_parent,
                    "saves parent must be a real non-symlink directory",
                )?;

                let seq = WIN_RESTORE_SEQ.fetch_add(1, Ordering::Relaxed);
                let pid = std::process::id();
                let staging = saves_parent.join(format!(".restore-staging-{pid}-{seq}"));
                let prev = saves_parent.join(format!(".restore-prev-{pid}-{seq}"));
                remove_stale_windows_restore_entry(&staging)?;
                remove_stale_windows_restore_entry(&prev)?;

                let mut builder = std::fs::DirBuilder::new();
                builder.recursive(false);
                builder.create(&staging)?;
                if let Err(err) = verify_windows_real_dir(
                    &staging,
                    "restore staging path must be a real non-symlink directory",
                ) {
                    let _ = remove_stale_windows_restore_entry(&staging);
                    return Err(err);
                }

                let receipt = match restore(&layout.backups, &staging, &limits) {
                    Ok(r) => r,
                    Err(err) => {
                        let _ = remove_stale_windows_restore_entry(&staging);
                        return Err(HeadlessError::Saves(redact_host_paths(&err.to_string())));
                    }
                };
                if let Err(err) = verify_windows_real_dir(
                    &staging,
                    "restore staging path must be a real non-symlink directory",
                ) {
                    let _ = remove_stale_windows_restore_entry(&staging);
                    return Err(err);
                }

                let had_saves = match std::fs::symlink_metadata(&layout.saves) {
                    Ok(meta) => {
                        if is_symlink_or_reparse_meta(&meta) || !meta.is_dir() {
                            let _ = remove_stale_windows_restore_entry(&staging);
                            return Err(HeadlessError::Layout(
                                "saves target must be a real non-symlink directory".to_owned(),
                            ));
                        }
                        true
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => false,
                    Err(err) => {
                        let _ = remove_stale_windows_restore_entry(&staging);
                        return Err(HeadlessError::Io(err));
                    }
                };
                if had_saves {
                    match std::fs::symlink_metadata(&prev) {
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                        Ok(_) => {
                            let _ = remove_stale_windows_restore_entry(&staging);
                            return Err(HeadlessError::Layout(
                                "restore backup staging target already exists".to_owned(),
                            ));
                        }
                        Err(err) => {
                            let _ = remove_stale_windows_restore_entry(&staging);
                            return Err(HeadlessError::Io(err));
                        }
                    }
                    if let Err(err) = std::fs::rename(&layout.saves, &prev) {
                        let _ = remove_stale_windows_restore_entry(&staging);
                        return Err(HeadlessError::Io(err));
                    }
                }
                if let Err(err) = verify_windows_real_dir(
                    &staging,
                    "restore staging path must be a real non-symlink directory",
                ) {
                    if had_saves {
                        let _ = std::fs::rename(&prev, &layout.saves);
                    }
                    let _ = remove_stale_windows_restore_entry(&staging);
                    return Err(err);
                }
                if let Err(err) = std::fs::rename(&staging, &layout.saves) {
                    if had_saves {
                        let _ = std::fs::rename(&prev, &layout.saves);
                    }
                    let _ = remove_stale_windows_restore_entry(&staging);
                    return Err(HeadlessError::Io(err));
                }
                if had_saves {
                    let _ = remove_stale_windows_restore_entry(&prev);
                }

                let files = receipt
                    .entries
                    .iter()
                    .filter(|e| matches!(e.kind, EntryKind::File { .. }))
                    .count();
                let mtime = read_latest_save_mtime_unix_secs(&layout.saves)?;
                let (slots, backups) =
                    read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
                Ok(SavesActionResult {
                    sync_status: current_status,
                    latest_mtime: mtime,
                    slots,
                    backups,
                    summary: format!("restore:{files}"),
                })
            }
            SavesEffect::RetrySync => {
                let lock = SaveRootLock::acquire(&layout.lock, &layout.saves)
                    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
                let mut sess = PersistedSaveRelaySession::open_locked(
                    lock,
                    layout.saves.clone(),
                    layout.backups.clone(),
                    layout.session_state.clone(),
                    limits,
                )
                .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
                let mut backend = LocalOnlyBackend::new(limits);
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
                let mtime = read_latest_save_mtime_unix_secs(&layout.saves)?;
                let (slots, backups) =
                    read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
                Ok(SavesActionResult {
                    sync_status: next_status,
                    latest_mtime: mtime,
                    slots,
                    backups,
                    summary: format!("retry:{next_status:?}"),
                })
            }
            SavesEffect::ExitToContinue => {
                let (slots, backups) =
                    read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
                Ok(SavesActionResult {
                    sync_status: current_status,
                    latest_mtime: read_latest_save_mtime_unix_secs(&layout.saves)?,
                    slots,
                    backups,
                    summary: "exit".to_owned(),
                })
            }
        }
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        let _ = (effect, current_status);
        Err(HeadlessError::Saves(
            "save actions are only wired on Linux and Windows".to_owned(),
        ))
    }
}

/// Builds a [`ProductionSetupService`] on Linux and Windows, attaching [`RuntimeShaderPrepHook`] when `--prepare-shaders` is set.
#[cfg(any(target_os = "linux", windows))]
pub fn build_production_setup_service(
    config: &HeadlessConfig,
    explicit: Option<ProductionSetupConfig>,
) -> Result<ProductionSetupService, HeadlessError> {
    let prod_cfg = match explicit {
        Some(cfg) => cfg,
        None => build_cli_production_setup_config(config)?,
    };
    if config.prepare_shaders {
        Ok(ProductionSetupService::with_shader_prep_hook(
            prod_cfg,
            Box::new(RuntimeShaderPrepHook::new()),
        ))
    } else {
        Ok(ProductionSetupService::new(prod_cfg))
    }
}

/// Returns [`SetupServiceError::UnsupportedOnHost`] on targets other than Linux and Windows.
#[cfg(not(any(target_os = "linux", windows)))]
pub fn build_production_setup_service(
    _config: &HeadlessConfig,
    explicit: Option<ProductionSetupConfig>,
) -> Result<ProductionSetupService, HeadlessError> {
    let _ = explicit;
    Err(HeadlessError::Setup(SetupServiceError::UnsupportedOnHost))
}

/// Opens and reads `--patch-manifest` up to 1 MiB on Windows after verifying non-symlink/non-reparse metadata.
#[cfg(windows)]
fn read_verified_patch_manifest_text_windows(
    manifest_path: &Path,
) -> Result<String, HeadlessError> {
    use std::io::Read;
    use std::os::windows::fs::MetadataExt;

    const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

    let mut cursor = PathBuf::new();
    if let Some(parent) = manifest_path.parent() {
        for component in parent.components() {
            cursor.push(component.as_os_str());
            if matches!(component, Component::Prefix(_)) {
                continue;
            }
            match std::fs::symlink_metadata(&cursor) {
                Ok(meta) => {
                    if meta.file_type().is_symlink()
                        || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
                        || !meta.is_dir()
                    {
                        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                            "patch manifest parent directories must not be symlinks or reparse points",
                        )));
                    }
                }
                Err(_) => {
                    return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                        "patch manifest parent directory does not exist",
                    )));
                }
            }
        }
    }

    let sym_meta = std::fs::symlink_metadata(manifest_path).map_err(|_| {
        HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "patch manifest must be an existing regular non-symlink file",
        ))
    })?;
    if sym_meta.file_type().is_symlink()
        || (sym_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || !sym_meta.file_type().is_file()
    {
        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "patch manifest must be an existing regular non-symlink file",
        )));
    }

    let file = std::fs::File::open(manifest_path)?;
    let open_meta = file.metadata()?;
    if !open_meta.file_type().is_file()
        || (open_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0
    {
        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "patch manifest changed or resolved through a reparse point during open",
        )));
    }

    let mut bytes = Vec::new();
    file.take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "patch manifest exceeds 1 MiB limit",
        )));
    }
    String::from_utf8(bytes).map_err(|_| {
        HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "patch manifest must be UTF-8",
        ))
    })
}

/// Discovers a non-Linux Windows FFmpeg prefix under `<rx_cpm>/ffmpeg/<entry>` matching `nx2/build.py`.
#[cfg(windows)]
fn discover_windows_ffmpeg_prefix(rx_cpm: &Path) -> PathBuf {
    let ffmpeg_root = rx_cpm.join("ffmpeg");
    if let Ok(entries) = std::fs::read_dir(&ffmpeg_root) {
        let mut candidates: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(|s| !s.to_ascii_lowercase().contains("linux"))
                    .unwrap_or(false)
                    && p.join("lib").is_dir()
            })
            .collect();
        candidates.sort();
        if let Some(first) = candidates.into_iter().next() {
            return first;
        }
    }
    ffmpeg_root.join("win64")
}

/// Constructs [`ProductionSetupConfig`] from validated CLI arguments on Windows.
#[cfg(windows)]
fn build_cli_production_setup_config(
    config: &HeadlessConfig,
) -> Result<ProductionSetupConfig, HeadlessError> {
    use crate::services::WindowsCpmProvisionConfig;
    use oot_build_probe::prepare_cpm::PREPARE_CPM_HEADERS_LOG_NAME;
    use oot_build_probe::relink_source::PatchManifest;
    use oot_build_probe::windows_toolchain::WindowsToolchainSpec;

    let extracted_dir = config.extracted_dir.clone().ok_or(HeadlessError::Setup(
        SetupServiceError::InvalidConfig("missing --extracted-dir for production setup"),
    ))?;
    let git_dir =
        config
            .git_dir
            .clone()
            .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                "missing --git-dir for production setup",
            )))?;
    let patch_dir =
        config
            .patch_dir
            .clone()
            .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                "missing --patch-dir for production setup",
            )))?;
    let manifest_path = config.patch_manifest.clone().ok_or(HeadlessError::Setup(
        SetupServiceError::InvalidConfig("missing --patch-manifest for production setup"),
    ))?;
    let source_staging_root = config
        .source_staging_root
        .clone()
        .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --source-staging-root for production setup",
        )))?;
    let output_root = config.output_root.clone().ok_or(HeadlessError::Setup(
        SetupServiceError::InvalidConfig("missing --output-root for production setup"),
    ))?;
    let rx_cpm =
        config
            .rx_cpm
            .clone()
            .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                "missing --rx-cpm for production setup",
            )))?;
    let work_dir = config
        .toolchain_work_dir
        .clone()
        .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --toolchain-work-dir for production setup",
        )))?;
    if config.tool_search_dirs.is_empty() {
        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --tool-search-dir for production setup",
        )));
    }

    let text = read_verified_patch_manifest_text_windows(&manifest_path)?;
    let patch_manifest = PatchManifest::parse(&text).map_err(|_| {
        HeadlessError::Setup(SetupServiceError::InvalidConfig("invalid patch manifest"))
    })?;

    let ffmpeg_prefix = discover_windows_ffmpeg_prefix(&rx_cpm);
    let mut toolchain = WindowsToolchainSpec::new(
        config.tool_search_dirs.clone(),
        rx_cpm.clone(),
        ffmpeg_prefix,
        work_dir.clone(),
    );
    if let Some(cpuinfo) = &config.cpuinfo_path {
        toolchain.cpuinfo_path = Some(cpuinfo.clone());
    }

    let mut prod_cfg = ProductionSetupConfig::new(
        extracted_dir,
        toolchain,
        git_dir,
        patch_manifest,
        patch_dir,
        source_staging_root,
        output_root,
    );
    prod_cfg.nup_path = config.setup_nup.clone();

    if config.provision_toolchains || config.cpm_base_url.is_some() {
        let log_path = work_dir
            .join("provision-logs")
            .join(PREPARE_CPM_HEADERS_LOG_NAME);
        let mut cpm_cfg = WindowsCpmProvisionConfig::new(rx_cpm, config.tool_search_dirs.clone())
            .with_log_path(log_path);
        if let Some(base_url) = &config.cpm_base_url {
            cpm_cfg = cpm_cfg.with_base_url(base_url.clone());
        }
        prod_cfg.cpm_provision = Some(cpm_cfg);
    }

    Ok(prod_cfg)
}

/// Opens and reads `--patch-manifest` up to 1 MiB after verifying regular non-symlink file metadata and `(dev, ino)` identity.
#[cfg(target_os = "linux")]
fn read_verified_patch_manifest_text(manifest_path: &Path) -> Result<String, HeadlessError> {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;

    const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

    let mut cursor = PathBuf::new();
    if let Some(parent) = manifest_path.parent() {
        for component in parent.components() {
            cursor.push(component.as_os_str());
            match std::fs::symlink_metadata(&cursor) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || !meta.is_dir() {
                        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                            "patch manifest parent directories must not be symlinks",
                        )));
                    }
                }
                Err(_) => {
                    return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                        "patch manifest parent directory does not exist",
                    )));
                }
            }
        }
    }

    let sym_meta = std::fs::symlink_metadata(manifest_path).map_err(|_| {
        HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "patch manifest must be an existing regular non-symlink file",
        ))
    })?;
    if sym_meta.file_type().is_symlink() || !sym_meta.file_type().is_file() {
        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "patch manifest must be an existing regular non-symlink file",
        )));
    }

    let file = std::fs::File::open(manifest_path)?;
    let open_meta = file.metadata()?;
    if !open_meta.file_type().is_file()
        || open_meta.dev() != sym_meta.dev()
        || open_meta.ino() != sym_meta.ino()
    {
        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "patch manifest changed or resolved through a symlink during open",
        )));
    }

    let mut bytes = Vec::new();
    file.take(MAX_MANIFEST_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_MANIFEST_BYTES {
        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "patch manifest exceeds 1 MiB limit",
        )));
    }
    String::from_utf8(bytes).map_err(|_| {
        HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "patch manifest must be UTF-8",
        ))
    })
}

/// Constructs [`ProductionSetupConfig`] from validated CLI arguments on Linux.
#[cfg(target_os = "linux")]
fn build_cli_production_setup_config(
    config: &HeadlessConfig,
) -> Result<ProductionSetupConfig, HeadlessError> {
    use oot_build_probe::relink_source::PatchManifest;
    use oot_build_probe::toolchain::ToolchainSpec;

    let extracted_dir = config.extracted_dir.clone().ok_or(HeadlessError::Setup(
        SetupServiceError::InvalidConfig("missing --extracted-dir for production setup"),
    ))?;
    let git_dir =
        config
            .git_dir
            .clone()
            .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                "missing --git-dir for production setup",
            )))?;
    let patch_dir =
        config
            .patch_dir
            .clone()
            .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                "missing --patch-dir for production setup",
            )))?;
    let manifest_path = config.patch_manifest.clone().ok_or(HeadlessError::Setup(
        SetupServiceError::InvalidConfig("missing --patch-manifest for production setup"),
    ))?;
    let source_staging_root = config
        .source_staging_root
        .clone()
        .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --source-staging-root for production setup",
        )))?;
    let output_root = config.output_root.clone().ok_or(HeadlessError::Setup(
        SetupServiceError::InvalidConfig("missing --output-root for production setup"),
    ))?;
    let rx_cpm =
        config
            .rx_cpm
            .clone()
            .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
                "missing --rx-cpm for production setup",
            )))?;
    let work_dir = config
        .toolchain_work_dir
        .clone()
        .ok_or(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --toolchain-work-dir for production setup",
        )))?;
    if config.tool_search_dirs.is_empty() {
        return Err(HeadlessError::Setup(SetupServiceError::InvalidConfig(
            "missing --tool-search-dir for production setup",
        )));
    }

    let text = read_verified_patch_manifest_text(&manifest_path)?;
    let patch_manifest = PatchManifest::parse(&text).map_err(|_| {
        HeadlessError::Setup(SetupServiceError::InvalidConfig("invalid patch manifest"))
    })?;

    let mut toolchain = ToolchainSpec::new(
        config.tool_search_dirs.clone(),
        rx_cpm.clone(),
        work_dir.clone(),
    );
    if let Some(cpuinfo) = &config.cpuinfo_path {
        toolchain.cpuinfo_path = cpuinfo.clone();
    }

    let mut prod_cfg = ProductionSetupConfig::new(
        extracted_dir,
        toolchain,
        git_dir,
        patch_manifest,
        patch_dir,
        source_staging_root,
        output_root,
    );
    prod_cfg.nup_path = config.setup_nup.clone();

    if config.provision_toolchains || config.cpm_base_url.is_some() {
        use oot_build_probe::prepare_cpm::CpmProvisionSpec;
        use oot_build_probe::provision::ProvisionSpec;

        let mut tool_path = config.tool_search_dirs.clone();
        for sys_dir in [PathBuf::from("/usr/bin"), PathBuf::from("/bin")] {
            if !tool_path.contains(&sys_dir) && tool_path.len() < 32 {
                tool_path.push(sys_dir);
            }
        }
        let flatpak_path = tool_path
            .iter()
            .map(|d| d.join("flatpak"))
            .find(|p| p.is_file())
            .unwrap_or_else(|| PathBuf::from("/usr/bin/flatpak"));
        let home_dir = config
            .steam_home
            .clone()
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| work_dir.join("home"));
        let data_home = config
            .data_home
            .clone()
            .or_else(|| {
                std::env::var_os("XDG_DATA_HOME")
                    .filter(|v| !v.is_empty())
                    .map(PathBuf::from)
            })
            .unwrap_or_else(|| home_dir.join(".local/share"));
        let venv_dir = work_dir.join("python-venv");
        let log_dir = work_dir.join("provision-logs");

        let mut cpm_spec = CpmProvisionSpec::new(rx_cpm);
        if let Some(base_url) = &config.cpm_base_url {
            cpm_spec = cpm_spec.with_base_url(base_url.clone());
        }
        let mut prov_spec =
            ProvisionSpec::new(flatpak_path, home_dir, data_home, venv_dir, log_dir)
                .with_cpm(cpm_spec);
        prov_spec.tool_path = tool_path;
        prod_cfg.provision = Some(prov_spec);
    }

    Ok(prod_cfg)
}

/// Initializes [`SettingsService`] when `--settings-path` or `--config-home` is configured.
pub fn init_settings_service(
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
        #[cfg(windows)]
        {
            SettingsStore::WindowsLocalAppData(Some(cfg_home.as_os_str().to_owned()))
        }
        #[cfg(not(any(target_os = "linux", windows)))]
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

/// Prepares the [`oot_contracts::relink_invocation::RuntimeInvocation`] for a Linux session.
#[cfg(target_os = "linux")]
pub fn prepare_linux_session_invocation(
    runtime: &Path,
    layout: &oot_platform_support::linux_paths::LinuxSaveLayout,
    settings_service: Option<&SettingsService>,
    settings: &Settings,
) -> Result<oot_contracts::relink_invocation::RuntimeInvocation, HeadlessError> {
    use oot_contracts::relink_invocation::RuntimeInvocation;
    use oot_contracts::RuntimeLaunchConfig;

    layout
        .ensure_layout()
        .map_err(|e| HeadlessError::Layout(describe_linux_layout_error(&e)))?;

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
            let launch_cfg =
                RuntimeLaunchConfig::from_settings(settings).map_err(SettingsServiceError::from)?;
            RuntimeInvocation::new(&launch_cfg, runtime, &layout.saves)
                .map_err(SettingsServiceError::from)?
        }
    };
    Ok(invocation)
}

/// Executes one blocking Linux Continue session via [`oot_session::run_continue`].
#[cfg(target_os = "linux")]
pub fn run_linux_session_blocking(
    layout: &oot_platform_support::linux_paths::LinuxSaveLayout,
    invocation: &oot_contracts::relink_invocation::RuntimeInvocation,
    pull_operation: OperationId,
) -> oot_session::SessionReport {
    use oot_contracts::continue_session::ContinueSession;
    use oot_platform_support::linux_launch::ScopeOptions;
    use oot_saves::{BackupLimits, LocalOnlyBackend};
    use oot_session::{run_continue, SessionRequest};
    use std::sync::atomic::AtomicBool;

    // Run the full pull -> launch -> push session pipeline and record the redacted summary.
    let cancel = AtomicBool::new(false);
    let mut backend = LocalOnlyBackend::new(BackupLimits::default());
    let mut flow = ContinueSession::idle_starting_at(pull_operation);
    run_continue(
        &SessionRequest {
            layout,
            invocation,
            scope: &ScopeOptions::default(),
            limits: BackupLimits::default(),
            cancel: &cancel,
        },
        &mut backend,
        &mut flow,
    )
}

/// Executes a pending post-exit push retry (`SessionEffect::Push`) under [`oot_saves::SaveRootLock`].
#[cfg(target_os = "linux")]
pub fn run_linux_session_push_blocking(
    layout: &oot_platform_support::linux_paths::LinuxSaveLayout,
    push_operation: OperationId,
) -> SessionPushOutcome {
    use oot_contracts::SaveSyncFailure;
    use oot_saves::{
        BackupLimits, LocalOnlyBackend, LockError, PersistedSaveRelaySession, RetryOutcome,
        SaveRootLock,
    };

    if let Err(err) = layout.ensure_layout() {
        return SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            mtime: None,
            error: Some(describe_linux_layout_error(&err)),
        };
    }

    let limits = BackupLimits::default();
    let lock = match SaveRootLock::acquire(&layout.lock, &layout.saves) {
        Ok(lock) => lock,
        Err(err) => {
            let sync_status = match err {
                LockError::Busy => SaveSyncStatus::HeldElsewhere,
                _ => SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            };
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status,
                mtime: read_latest_save_mtime_unix_secs(&layout.saves)
                    .ok()
                    .flatten(),
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };

    let mut sess = match PersistedSaveRelaySession::open_locked(
        lock,
        layout.saves.clone(),
        layout.backups.clone(),
        layout.session_state.clone(),
        limits,
    ) {
        Ok(sess) => sess,
        Err(err) => {
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
                mtime: read_latest_save_mtime_unix_secs(&layout.saves)
                    .ok()
                    .flatten(),
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };

    let mut backend = LocalOnlyBackend::new(limits);
    let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
        .ok()
        .flatten();
    match sess.retry_pending_push(&mut backend) {
        Ok(
            RetryOutcome::NothingPending
            | RetryOutcome::AlreadySynced { .. }
            | RetryOutcome::Pushed { .. },
        ) => SessionPushOutcome {
            event: SessionEvent::PushCompleted {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Synced,
            mtime,
            error: None,
        },
        Ok(RetryOutcome::StillOffline) => SessionPushOutcome {
            event: SessionEvent::PushCompleted {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::OfflineDeferred,
            mtime,
            error: None,
        },
        Ok(RetryOutcome::DeferredDirtySession) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::PendingPush,
            mtime,
            error: Some("save session remained dirty during push retry".to_owned()),
        },
        Ok(RetryOutcome::PushFailedDeferred) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable),
            mtime,
            error: Some("relay push failed during retry".to_owned()),
        },
        Ok(RetryOutcome::Conflict { .. }) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Conflict,
            mtime,
            error: Some("relay conflict detected during push retry".to_owned()),
        },
        Err(err) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            mtime,
            error: Some(redact_host_paths(&err.to_string())),
        },
    }
}

/// Runs the non-blocking Linux `/dev/udmabuf` preflight probe via [`oot_platform_support::linux_udmabuf::probe_udmabuf`].
#[cfg(target_os = "linux")]
pub fn probe_linux_udmabuf() -> oot_platform_support::linux_udmabuf::UdmabufStatus {
    oot_platform_support::linux_udmabuf::probe_udmabuf()
}

/// Returns a path-free `/dev/udmabuf` remediation hint when a Linux runtime launch fails or crashes
/// on a host whose preflight [`oot_platform_support::linux_udmabuf::UdmabufStatus`] is not `Ready`.
#[cfg(target_os = "linux")]
pub fn udmabuf_remediation_for_session_failure(
    has_launch_error: bool,
    exit: Option<oot_session::ExitClass>,
    udmabuf_status: oot_platform_support::linux_udmabuf::UdmabufStatus,
) -> Option<&'static str> {
    let failed_or_crashed =
        has_launch_error || matches!(exit, Some(e) if !matches!(e, oot_session::ExitClass::Clean));
    if failed_or_crashed {
        udmabuf_status.remediation_hint()
    } else {
        None
    }
}

/// Appends the non-ready `/dev/udmabuf` remediation hint to an existing redacted session error string.
#[cfg(target_os = "linux")]
pub fn enrich_session_error_with_udmabuf(
    base_error: Option<String>,
    udmabuf_status: oot_platform_support::linux_udmabuf::UdmabufStatus,
) -> Option<String> {
    match (base_error, udmabuf_status.remediation_hint()) {
        (Some(err), Some(hint)) => Some(format!("{err} ({hint})")),
        (Some(err), None) => Some(err),
        (None, Some(hint)) => Some(hint.to_owned()),
        (None, None) => None,
    }
}

/// Executes a Linux Continue session via `oot_session::run_continue` and feeds events back into `app`.
#[cfg(target_os = "linux")]
fn run_session_effect(
    app: &mut App,
    pull_operation: OperationId,
    runtime_override: Option<&Path>,
    settings_service: Option<&SettingsService>,
    session_summary: &mut Option<SessionSummary>,
    linux_layout: Option<&oot_platform_support::linux_paths::LinuxSaveLayout>,
) -> Result<(), HeadlessError> {
    let Some(runtime) = runtime_override else {
        return Err(HeadlessError::MissingRuntimePath);
    };
    let Some(layout) = linux_layout else {
        return Err(HeadlessError::Layout(
            "missing XDG data/state layout for Linux session".to_owned(),
        ));
    };

    let udmabuf_status = oot_platform_support::linux_udmabuf::probe_udmabuf();

    let invocation = prepare_linux_session_invocation(
        runtime,
        layout,
        settings_service,
        &app.snapshot().settings,
    )?;
    let report = run_linux_session_blocking(layout, &invocation, pull_operation);

    for ev in report.events {
        app.apply(AppEvent::Session(ev));
    }
    app.apply(AppEvent::SyncStatus(report.sync_status));
    let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
        .ok()
        .flatten();
    app.apply(AppEvent::SaveMtime(mtime));
    let (slots, backups) = read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
    app.set_saves_slots_and_backups(slots, backups);

    let base_error = report
        .error
        .as_ref()
        .map(|e| redact_host_paths(&e.to_string()));
    let error = if udmabuf_remediation_for_session_failure(
        report.error.is_some(),
        report.exit,
        udmabuf_status,
    )
    .is_some()
    {
        if let Some(hint) = udmabuf_status.remediation_hint() {
            eprintln!("oot-launcher udmabuf hint: {hint}");
        }
        base_error.map(|err| {
            enrich_session_error_with_udmabuf(Some(err), udmabuf_status).unwrap_or_default()
        })
    } else {
        base_error
    };

    *session_summary = Some(SessionSummary {
        exit: report
            .exit
            .map_or_else(|| "None".to_owned(), |e| format!("{e:?}")),
        sync_status: report.sync_status,
        error,
    });
    Ok(())
}

/// Prepares the [`oot_contracts::relink_invocation::RuntimeInvocation`] for a Windows session.
#[cfg(windows)]
pub fn prepare_windows_session_invocation(
    runtime: &Path,
    layout: &oot_session::windows_lifecycle::WindowsSessionLayout,
    settings_service: Option<&SettingsService>,
    settings: &Settings,
) -> Result<oot_contracts::relink_invocation::RuntimeInvocation, HeadlessError> {
    use oot_contracts::relink_invocation::RuntimeInvocation;
    use oot_contracts::RuntimeLaunchConfig;

    layout
        .ensure_layout()
        .map_err(|e| HeadlessError::Layout(describe_windows_layout_error(&e)))?;

    let invocation = match settings_service {
        Some(svc)
            if svc.invocation().executable == runtime
                && svc.invocation().args.windows(2).any(|pair| {
                    pair[0] == "--user" && Path::new(&pair[1]) == layout.saves.as_path()
                }) =>
        {
            svc.invocation().clone()
        }
        _ => {
            let launch_cfg =
                RuntimeLaunchConfig::from_settings(settings).map_err(SettingsServiceError::from)?;
            RuntimeInvocation::new(&launch_cfg, runtime, &layout.saves)
                .map_err(SettingsServiceError::from)?
        }
    };
    Ok(invocation)
}

/// Executes one blocking Windows Continue session via [`oot_session::windows_lifecycle::run_windows_continue`].
#[cfg(windows)]
pub fn run_windows_session_blocking(
    layout: &oot_session::windows_lifecycle::WindowsSessionLayout,
    invocation: &oot_contracts::relink_invocation::RuntimeInvocation,
    pull_operation: OperationId,
) -> oot_session::windows_lifecycle::WindowsSessionReport {
    use oot_contracts::continue_session::ContinueSession;
    use oot_platform_support::windows_fossilize::{FossilizeCallerPolicy, NvidiaCacheObservation};
    use oot_saves::{BackupLimits, LocalOnlyBackend};
    use oot_session::windows_lifecycle::{run_windows_continue, WindowsSessionRequest};
    use std::sync::atomic::AtomicBool;

    let cancel = AtomicBool::new(false);
    let mut backend = LocalOnlyBackend::new(BackupLimits::default());
    let mut flow = ContinueSession::idle_starting_at(pull_operation);
    run_windows_continue(
        &WindowsSessionRequest {
            layout,
            invocation,
            limits: BackupLimits::default(),
            fossilize_policy: FossilizeCallerPolicy::default(),
            nvidia_cache: NvidiaCacheObservation::default(),
            cancel: &cancel,
        },
        &mut backend,
        &mut flow,
    )
}

/// Executes a pending post-exit push retry (`SessionEffect::Push`) on Windows under [`oot_saves::SaveRootLock`].
#[cfg(windows)]
pub fn run_windows_session_push_blocking(
    layout: &oot_session::windows_lifecycle::WindowsSessionLayout,
    push_operation: OperationId,
) -> SessionPushOutcome {
    use oot_contracts::SaveSyncFailure;
    use oot_saves::{
        BackupLimits, LocalOnlyBackend, LockError, PersistedSaveRelaySession, RetryOutcome,
        SaveRootLock,
    };

    if let Err(err) = layout.ensure_layout() {
        return SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            mtime: None,
            error: Some(describe_windows_layout_error(&err)),
        };
    }

    let limits = BackupLimits::default();
    let lock = match SaveRootLock::acquire(&layout.lock, &layout.saves) {
        Ok(lock) => lock,
        Err(err) => {
            let sync_status = match err {
                LockError::Busy => SaveSyncStatus::HeldElsewhere,
                _ => SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            };
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status,
                mtime: read_latest_save_mtime_unix_secs(&layout.saves)
                    .ok()
                    .flatten(),
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };

    let mut sess = match PersistedSaveRelaySession::open_locked(
        lock,
        layout.saves.clone(),
        layout.backups.clone(),
        layout.session_state.clone(),
        limits,
    ) {
        Ok(sess) => sess,
        Err(err) => {
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
                mtime: read_latest_save_mtime_unix_secs(&layout.saves)
                    .ok()
                    .flatten(),
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };

    let mut backend = LocalOnlyBackend::new(limits);
    let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
        .ok()
        .flatten();
    match sess.retry_pending_push(&mut backend) {
        Ok(
            RetryOutcome::NothingPending
            | RetryOutcome::AlreadySynced { .. }
            | RetryOutcome::Pushed { .. },
        ) => SessionPushOutcome {
            event: SessionEvent::PushCompleted {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Synced,
            mtime,
            error: None,
        },
        Ok(RetryOutcome::StillOffline) => SessionPushOutcome {
            event: SessionEvent::PushCompleted {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::OfflineDeferred,
            mtime,
            error: None,
        },
        Ok(RetryOutcome::DeferredDirtySession) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::PendingPush,
            mtime,
            error: Some("save session remained dirty during push retry".to_owned()),
        },
        Ok(RetryOutcome::PushFailedDeferred) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable),
            mtime,
            error: Some("relay push failed during retry".to_owned()),
        },
        Ok(RetryOutcome::Conflict { .. }) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Conflict,
            mtime,
            error: Some("relay conflict detected during push retry".to_owned()),
        },
        Err(err) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            mtime,
            error: Some(redact_host_paths(&err.to_string())),
        },
    }
}

/// Executes a Windows Continue session via [`oot_session::windows_lifecycle::run_windows_continue`]
/// and feeds completion events and save status back into `app`.
#[cfg(windows)]
fn run_session_effect(
    app: &mut App,
    pull_operation: OperationId,
    runtime_override: Option<&Path>,
    settings_service: Option<&SettingsService>,
    session_summary: &mut Option<SessionSummary>,
    windows_layout: Option<&oot_session::windows_lifecycle::WindowsSessionLayout>,
) -> Result<(), HeadlessError> {
    let Some(runtime) = runtime_override else {
        return Err(HeadlessError::MissingRuntimePath);
    };
    let Some(layout) = windows_layout else {
        return Err(HeadlessError::Layout(
            "missing Windows AppData layout for session".to_owned(),
        ));
    };

    let invocation = prepare_windows_session_invocation(
        runtime,
        layout,
        settings_service,
        &app.snapshot().settings,
    )?;
    let report = run_windows_session_blocking(layout, &invocation, pull_operation);

    for ev in report.events {
        app.apply(AppEvent::Session(ev));
    }
    app.apply(AppEvent::SyncStatus(report.sync_status));
    let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
        .ok()
        .flatten();
    app.apply(AppEvent::SaveMtime(mtime));
    let (slots, backups) = read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
    app.set_saves_slots_and_backups(slots, backups);

    let error = report
        .error
        .as_ref()
        .map(|e| redact_host_paths(&e.to_string()));

    *session_summary = Some(SessionSummary {
        exit: report
            .exit
            .map_or_else(|| "None".to_owned(), |e| format!("{e:?}")),
        sync_status: report.sync_status,
        error,
    });
    Ok(())
}

/// Rejects live Continue session execution on unsupported hosts with [`HeadlessError::SessionUnsupportedOnHost`].
#[cfg(not(any(target_os = "linux", windows)))]
fn run_session_effect(
    _app: &mut App,
    _pull_operation: OperationId,
    runtime_override: Option<&Path>,
    _settings_service: Option<&SettingsService>,
    _session_summary: &mut Option<SessionSummary>,
) -> Result<(), HeadlessError> {
    let _ = runtime_override;
    Err(HeadlessError::SessionUnsupportedOnHost)
}

/// Executes a Linux `SessionEffect::Push` retry and feeds the completion back into `app`.
#[cfg(target_os = "linux")]
fn run_session_push_effect(
    app: &mut App,
    push_operation: OperationId,
    session_summary: &mut Option<SessionSummary>,
    linux_layout: Option<&oot_platform_support::linux_paths::LinuxSaveLayout>,
) -> Result<(), HeadlessError> {
    let Some(layout) = linux_layout else {
        return Err(HeadlessError::Layout(
            "missing XDG data/state layout for Linux session push retry".to_owned(),
        ));
    };
    let outcome = run_linux_session_push_blocking(layout, push_operation);
    app.apply(AppEvent::Session(outcome.event));
    app.apply(AppEvent::SyncStatus(outcome.sync_status));
    app.apply(AppEvent::SaveMtime(outcome.mtime));
    let (slots, backups) = read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
    app.set_saves_slots_and_backups(slots, backups);
    *session_summary = Some(SessionSummary {
        exit: "RetryPush".to_owned(),
        sync_status: outcome.sync_status,
        error: outcome.error,
    });
    Ok(())
}

/// Executes a Windows `SessionEffect::Push` retry and feeds the completion back into `app`.
#[cfg(windows)]
fn run_session_push_effect(
    app: &mut App,
    push_operation: OperationId,
    session_summary: &mut Option<SessionSummary>,
    windows_layout: Option<&oot_session::windows_lifecycle::WindowsSessionLayout>,
) -> Result<(), HeadlessError> {
    let Some(layout) = windows_layout else {
        return Err(HeadlessError::Layout(
            "missing Windows AppData layout for session push retry".to_owned(),
        ));
    };
    let outcome = run_windows_session_push_blocking(layout, push_operation);
    app.apply(AppEvent::Session(outcome.event));
    app.apply(AppEvent::SyncStatus(outcome.sync_status));
    app.apply(AppEvent::SaveMtime(outcome.mtime));
    let (slots, backups) = read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
    app.set_saves_slots_and_backups(slots, backups);
    *session_summary = Some(SessionSummary {
        exit: "RetryPush".to_owned(),
        sync_status: outcome.sync_status,
        error: outcome.error,
    });
    Ok(())
}

/// Rejects live session push retries on unsupported hosts with [`HeadlessError::SessionUnsupportedOnHost`].
#[cfg(not(any(target_os = "linux", windows)))]
fn run_session_push_effect(
    _app: &mut App,
    _push_operation: OperationId,
    _session_summary: &mut Option<SessionSummary>,
) -> Result<(), HeadlessError> {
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
