//! Launcher Steam integration service (F12, provisional R18, SPEC M14).
//!
//! Wires "Add to Steam" / "Remove from Steam" / status checks to `oot-steam`
//! on Linux (`#[cfg(target_os = "linux")]`) with explicit/injectable
//! `--steam-root`, `--steam-home`, `--steam-user`, and `--allow-running-steam`
//! (refusing running Steam unless overridden).

use std::fmt;
#[cfg(target_os = "linux")]
use std::fs;
#[cfg(target_os = "linux")]
use std::io;
use std::path::PathBuf;
#[cfg(target_os = "linux")]
use std::path::{Component, Path};

use oot_contracts::{SteamAction, SteamShortcutState};

use crate::{AppEffect, AppEvent, SteamSnapshot};

/// Provisional shortcut name (ruling R19); matches `oot_steam::APP_NAME` on Linux.
pub const DEFAULT_STEAM_APP_NAME: &str = "OOT Universal";
/// CLI flag added to Steam `LaunchOptions` so Game Mode opens on Continue (SPEC M14).
pub const GAME_MODE_ARG: &str = "--game-mode";

/// Explicit configuration for [`SteamService`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteamConfig {
    pub steam_root: Option<PathBuf>,
    pub steam_home: Option<PathBuf>,
    pub proc_root: Option<PathBuf>,
    pub steam_user: Option<u32>,
    pub launcher_exe: PathBuf,
    pub allow_running_steam: bool,
    pub game_mode_arg: bool,
    pub extra_launch_args: Vec<String>,
}

impl SteamConfig {
    /// Builds a configuration targeting `launcher_exe` with Game Mode launch
    /// options enabled (`--game-mode`) and running-Steam refusal active.
    pub fn new(launcher_exe: impl Into<PathBuf>) -> Self {
        Self {
            steam_root: None,
            steam_home: None,
            proc_root: None,
            steam_user: None,
            launcher_exe: launcher_exe.into(),
            allow_running_steam: false,
            game_mode_arg: true,
            extra_launch_args: Vec::new(),
        }
    }
}

/// Outcome of an idempotent shortcut upsert per user.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SteamUpsertAction {
    Inserted,
    Updated,
    Unchanged,
}

/// Per-user result of [`SteamService::add_to_steam`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteamUserAddOutcome {
    pub user_id: u32,
    pub action: SteamUpsertAction,
    pub artwork_count: usize,
    pub had_backup: bool,
    pub sync_failed: bool,
}

/// Result of [`SteamService::add_to_steam`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteamAddOutcome {
    pub app_name: &'static str,
    pub app_id: u32,
    pub game_id: u64,
    pub restart_required: bool,
    pub users: Vec<SteamUserAddOutcome>,
}

impl SteamAddOutcome {
    /// Returns the `steam://rungameid/<game_id>` launch URI for this shortcut.
    pub fn launch_uri(&self) -> String {
        SteamService::launch_uri_for_game_id(self.game_id)
    }

    /// Summarizes this registration into a plain-data [`SteamSnapshot`].
    pub fn to_snapshot(&self) -> SteamSnapshot {
        let state = if self.restart_required {
            SteamShortcutState::RestartRequired
        } else {
            SteamShortcutState::Registered
        };
        let artwork_complete =
            !self.users.is_empty() && self.users.iter().all(|u| u.artwork_count >= 5);
        SteamSnapshot {
            state,
            artwork_complete,
            restart_required: self.restart_required,
        }
    }
}

/// Per-user result of [`SteamService::remove_from_steam`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteamUserRemoveOutcome {
    pub user_id: u32,
    pub removed: usize,
    pub artwork_removed_count: usize,
    pub had_backup: bool,
    pub sync_failed: bool,
}

/// Result of [`SteamService::remove_from_steam`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteamRemoveOutcome {
    pub app_name: &'static str,
    pub app_id: u32,
    pub game_id: u64,
    pub restart_required: bool,
    pub users: Vec<SteamUserRemoveOutcome>,
}

impl SteamRemoveOutcome {
    /// Returns the `steam://rungameid/<game_id>` launch URI for this shortcut.
    pub fn launch_uri(&self) -> String {
        SteamService::launch_uri_for_game_id(self.game_id)
    }

    /// Summarizes this removal into a plain-data [`SteamSnapshot`].
    pub fn to_snapshot(&self) -> SteamSnapshot {
        let state = if self.restart_required {
            SteamShortcutState::RestartRequired
        } else {
            SteamShortcutState::Absent
        };
        SteamSnapshot {
            state,
            artwork_complete: false,
            restart_required: self.restart_required,
        }
    }
}

/// Per-user status entry from [`SteamService::status`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteamUserStatus {
    pub user_id: u32,
    pub state: SteamShortcutState,
    pub artwork_complete: bool,
}

/// Result of [`SteamService::status`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteamStatusOutcome {
    pub app_name: &'static str,
    pub app_id: u32,
    pub game_id: u64,
    pub steam_running: bool,
    pub users: Vec<SteamUserStatus>,
}

impl SteamStatusOutcome {
    /// Returns the `steam://rungameid/<game_id>` launch URI for this shortcut.
    pub fn launch_uri(&self) -> String {
        SteamService::launch_uri_for_game_id(self.game_id)
    }

    /// Aggregates per-user states into a single launcher shortcut state.
    pub fn aggregate_state(&self) -> SteamShortcutState {
        if self.users.is_empty() {
            return SteamShortcutState::Absent;
        }
        if self
            .users
            .iter()
            .any(|u| u.state == SteamShortcutState::Outdated)
        {
            return SteamShortcutState::Outdated;
        }
        if self
            .users
            .iter()
            .all(|u| u.state == SteamShortcutState::Registered)
        {
            return SteamShortcutState::Registered;
        }
        if self
            .users
            .iter()
            .all(|u| u.state == SteamShortcutState::Absent)
        {
            return SteamShortcutState::Absent;
        }
        SteamShortcutState::Outdated
    }

    /// True when at least one selected user exists and every selected user has
    /// all five authored artwork slots installed.
    pub fn artwork_complete(&self) -> bool {
        !self.users.is_empty() && self.users.iter().all(|u| u.artwork_complete)
    }

    /// Summarizes this status report into a plain-data [`SteamSnapshot`].
    pub fn to_snapshot(&self) -> SteamSnapshot {
        SteamSnapshot {
            state: self.aggregate_state(),
            artwork_complete: self.artwork_complete(),
            restart_required: false,
        }
    }
}

/// Unified outcome of executing one [`SteamAction`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SteamActionOutcome {
    Added(SteamAddOutcome),
    Removed(SteamRemoveOutcome),
    Status(SteamStatusOutcome),
}

impl SteamActionOutcome {
    /// Summarizes the action outcome into a plain-data [`SteamSnapshot`].
    pub fn to_snapshot(&self) -> SteamSnapshot {
        match self {
            Self::Added(report) => report.to_snapshot(),
            Self::Removed(report) => report.to_snapshot(),
            Self::Status(report) => report.to_snapshot(),
        }
    }
}

/// Errors returned by [`SteamService`].
#[derive(Debug)]
pub enum SteamServiceError {
    /// Explicit `--steam-home` (or `HOME` in CLI) is required to probe Steam's pid file.
    MissingSteamHome,
    /// An explicit Steam path is empty, relative, contains `..`/forbidden chars, or is a symlink.
    InvalidPath(String),
    /// Steam shortcut management is only wired on Linux hosts.
    UnsupportedOnHost,
    #[cfg(target_os = "linux")]
    Locate(oot_steam::LocateError),
    #[cfg(target_os = "linux")]
    Register(oot_steam::RegisterError),
}

impl SteamServiceError {
    /// Returns true when the error is a refusal because Steam is currently running.
    pub fn is_steam_running(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            matches!(
                self,
                Self::Register(oot_steam::RegisterError::Running(
                    oot_steam::RunningError::SteamRunning
                ))
            )
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }
}

impl fmt::Display for SteamServiceError {
    /// Formats a user-facing description of the Steam service failure.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingSteamHome => {
                f.write_str("--steam-home is required when no home directory is configured")
            }
            Self::InvalidPath(msg) => f.write_str(msg),
            Self::UnsupportedOnHost => {
                f.write_str("Steam shortcut integration is only supported on Linux")
            }
            #[cfg(target_os = "linux")]
            Self::Locate(err) => err.fmt(f),
            #[cfg(target_os = "linux")]
            Self::Register(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for SteamServiceError {
    /// Returns the underlying `oot-steam` locate or register error when present.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::MissingSteamHome | Self::InvalidPath(_) | Self::UnsupportedOnHost => None,
            #[cfg(target_os = "linux")]
            Self::Locate(err) => Some(err),
            #[cfg(target_os = "linux")]
            Self::Register(err) => Some(err),
        }
    }
}

#[cfg(target_os = "linux")]
impl From<oot_steam::LocateError> for SteamServiceError {
    /// Wraps an `oot_steam::LocateError` into [`SteamServiceError::Locate`].
    fn from(err: oot_steam::LocateError) -> Self {
        Self::Locate(err)
    }
}

#[cfg(target_os = "linux")]
impl From<oot_steam::RegisterError> for SteamServiceError {
    /// Wraps an `oot_steam::RegisterError` into [`SteamServiceError::Register`].
    fn from(err: oot_steam::RegisterError) -> Self {
        Self::Register(err)
    }
}

/// Launcher service managing Steam non-Steam shortcut registration and status.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SteamService {
    config: SteamConfig,
}

impl SteamService {
    /// Creates a [`SteamService`] from an explicit [`SteamConfig`].
    pub const fn new(config: SteamConfig) -> Self {
        Self { config }
    }

    /// Formats a `steam://rungameid/<game_id>` URI for a precomputed 64-bit shortcut game ID.
    pub fn launch_uri_for_game_id(game_id: u64) -> String {
        format!("steam://rungameid/{game_id}")
    }

    /// Computes the `steam://rungameid/<id>` URI from a 32-bit non-Steam shortcut AppID.
    pub fn launch_uri_for_app_id(app_id: u32) -> String {
        #[cfg(target_os = "linux")]
        {
            Self::launch_uri_for_game_id(oot_steam::vdf_compat::rungameid(app_id))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let game_id = (u64::from(app_id) << 32) | 0x0200_0000;
            Self::launch_uri_for_game_id(game_id)
        }
    }

    /// Returns `true` when `lookup` indicates Linux SteamOS / Gamescope Gaming Mode.
    pub fn is_linux_game_mode_env<F: Fn(&str) -> Option<String>>(lookup: F) -> bool {
        #[cfg(target_os = "linux")]
        {
            oot_steam::vdf_compat::game_mode_for(oot_steam::vdf_compat::CompatOs::Linux, lookup)
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = lookup;
            false
        }
    }

    /// Returns the user-facing instruction string to close Steam before editing shortcuts.
    pub fn close_steam_remediation() -> &'static str {
        #[cfg(target_os = "linux")]
        {
            oot_steam::running::close_steam_remediation()
        }
        #[cfg(not(target_os = "linux"))]
        {
            "Close Steam before adding or updating shortcuts."
        }
    }

    /// Returns the [`SteamConfig`] used by this service.
    pub const fn config(&self) -> &SteamConfig {
        &self.config
    }

    /// Registers the launcher shortcut and authored artwork in Steam.
    pub fn add_to_steam(&self) -> Result<SteamAddOutcome, SteamServiceError> {
        #[cfg(target_os = "linux")]
        {
            let probe = self.build_probe()?;
            self.add_to_steam_with_probe(&probe)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err(SteamServiceError::UnsupportedOnHost)
        }
    }

    /// Removes the launcher shortcut and authored artwork from Steam.
    pub fn remove_from_steam(&self) -> Result<SteamRemoveOutcome, SteamServiceError> {
        #[cfg(target_os = "linux")]
        {
            let probe = self.build_probe()?;
            self.remove_from_steam_with_probe(&probe)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err(SteamServiceError::UnsupportedOnHost)
        }
    }

    /// Reports shortcut and artwork status without writing.
    pub fn status(&self) -> Result<SteamStatusOutcome, SteamServiceError> {
        #[cfg(target_os = "linux")]
        {
            let probe = self.build_probe()?;
            self.status_with_probe(&probe)
        }
        #[cfg(not(target_os = "linux"))]
        {
            Err(SteamServiceError::UnsupportedOnHost)
        }
    }

    /// Executes one [`SteamAction`] and returns its typed outcome.
    pub fn execute(&self, action: SteamAction) -> Result<SteamActionOutcome, SteamServiceError> {
        match action {
            SteamAction::AddToSteam => self.add_to_steam().map(SteamActionOutcome::Added),
            SteamAction::RemoveFromSteam => {
                self.remove_from_steam().map(SteamActionOutcome::Removed)
            }
            SteamAction::RefreshStatus => self.status().map(SteamActionOutcome::Status),
        }
    }

    /// Executes [`AppEffect::Steam`] when emitted by [`crate::App`].
    pub fn handle_effect(&self, effect: AppEffect) -> Result<Option<AppEvent>, SteamServiceError> {
        match effect {
            AppEffect::Steam(action) => {
                let outcome = self.execute(action)?;
                Ok(Some(AppEvent::Steam(outcome.to_snapshot())))
            }
            _ => Ok(None),
        }
    }
}

/// Validates that a Steam path is non-empty, absolute, UTF-8, free of `..`/forbidden bytes, and not a symlink.
#[cfg(target_os = "linux")]
fn validate_steam_path(
    path: &Path,
    label: &str,
    reject_quotes_and_controls: bool,
    expect_dir: Option<bool>,
) -> Result<(), SteamServiceError> {
    if path.as_os_str().is_empty() {
        return Err(SteamServiceError::InvalidPath(format!(
            "{label} must not be empty"
        )));
    }
    if !path.is_absolute() {
        return Err(SteamServiceError::InvalidPath(format!(
            "{label} must be an absolute path"
        )));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(SteamServiceError::InvalidPath(format!(
            "{label} must not contain `..` traversal"
        )));
    }
    let text = path
        .to_str()
        .ok_or_else(|| SteamServiceError::InvalidPath(format!("{label} must be valid UTF-8")))?;
    let has_forbidden = if reject_quotes_and_controls {
        text.bytes()
            .any(|b| b == 0 || b.is_ascii_control() || matches!(b, b'"' | b'\''))
    } else {
        text.bytes().any(|b| matches!(b, 0 | b'\n' | b'\r'))
    };
    if has_forbidden {
        return Err(SteamServiceError::InvalidPath(format!(
            "{label} contains forbidden control or quote characters"
        )));
    }
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(SteamServiceError::InvalidPath(format!(
                    "{label} must not be a symlink"
                )));
            }
            if let Some(must_be_dir) = expect_dir {
                if must_be_dir && !meta.is_dir() {
                    return Err(SteamServiceError::InvalidPath(format!(
                        "{label} must be a directory"
                    )));
                }
                if !must_be_dir && meta.is_dir() {
                    return Err(SteamServiceError::InvalidPath(format!(
                        "{label} must not be a directory"
                    )));
                }
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(SteamServiceError::InvalidPath(format!(
                "{label} metadata check failed: {err}"
            )));
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
impl SteamService {
    /// Builds an [`oot_steam::FsSteamProbe`] after validating `steam_home`, `.steam`, and `proc_root`.
    fn build_probe(&self) -> Result<oot_steam::FsSteamProbe, SteamServiceError> {
        let Some(home) = self.config.steam_home.as_deref() else {
            return Err(SteamServiceError::MissingSteamHome);
        };
        validate_steam_path(home, "steam_home", false, Some(true))?;
        let dot_steam = home.join(".steam");
        validate_steam_path(&dot_steam, "steam_home/.steam", false, Some(true))?;
        let proc_root = self
            .config
            .proc_root
            .as_deref()
            .unwrap_or_else(|| Path::new("/proc"));
        validate_steam_path(proc_root, "proc_root", false, Some(true))?;
        let pid_file = dot_steam.join("steam.pid");
        Ok(oot_steam::FsSteamProbe::new(pid_file, proc_root))
    }

    /// Validates Steam paths, locates the Steam installation, and constructs an [`oot_steam::Registration`].
    fn build_registration(&self) -> Result<oot_steam::Registration, SteamServiceError> {
        if let Some(root) = self.config.steam_root.as_deref() {
            validate_steam_path(root, "steam_root", false, Some(true))?;
        }
        if let Some(home) = self.config.steam_home.as_deref() {
            validate_steam_path(home, "steam_home", false, Some(true))?;
        }
        validate_steam_path(&self.config.launcher_exe, "launcher_exe", true, Some(false))?;
        let locate_input = oot_steam::SteamLocateInput::new(
            self.config.steam_home.clone(),
            self.config.steam_root.clone(),
        );
        let install = oot_steam::locate_steam_root(&locate_input)?;
        let mut reg = oot_steam::Registration::new(install.root, &self.config.launcher_exe);
        reg.user = self.config.steam_user;
        let mut launch_options = oot_steam::GameModeLaunchOptions::new();
        if self.config.game_mode_arg {
            launch_options = launch_options.with_arg(GAME_MODE_ARG);
        }
        for arg in &self.config.extra_launch_args {
            launch_options = launch_options.with_arg(arg);
        }
        reg.spec.launch_options = launch_options;
        Ok(reg)
    }

    /// Registers the launcher shortcut using an explicit [`oot_steam::SteamProbe`].
    pub fn add_to_steam_with_probe(
        &self,
        probe: &dyn oot_steam::SteamProbe,
    ) -> Result<SteamAddOutcome, SteamServiceError> {
        let registration = self.build_registration()?;
        let report = oot_steam::register(&registration, probe, self.config.allow_running_steam)?;
        Ok(map_register_report(report))
    }

    /// Removes the launcher shortcut using an explicit [`oot_steam::SteamProbe`].
    pub fn remove_from_steam_with_probe(
        &self,
        probe: &dyn oot_steam::SteamProbe,
    ) -> Result<SteamRemoveOutcome, SteamServiceError> {
        let registration = self.build_registration()?;
        let report = oot_steam::unregister(&registration, probe, self.config.allow_running_steam)?;
        Ok(map_unregister_report(report))
    }

    /// Reports shortcut and artwork status using an explicit [`oot_steam::SteamProbe`].
    pub fn status_with_probe(
        &self,
        probe: &dyn oot_steam::SteamProbe,
    ) -> Result<SteamStatusOutcome, SteamServiceError> {
        let registration = self.build_registration()?;
        let report = oot_steam::status(&registration, probe)?;
        Ok(map_status_report(report))
    }
}

/// Converts an `oot_steam::RegisterReport` into a launcher [`SteamAddOutcome`].
#[cfg(target_os = "linux")]
fn map_register_report(report: oot_steam::RegisterReport) -> SteamAddOutcome {
    SteamAddOutcome {
        app_name: oot_steam::APP_NAME,
        app_id: report.app_id,
        game_id: report.game_id,
        restart_required: report.restart_required,
        users: report
            .users
            .into_iter()
            .map(|u| SteamUserAddOutcome {
                user_id: u.user_id,
                action: match u.action {
                    oot_steam::UpsertAction::Inserted => SteamUpsertAction::Inserted,
                    oot_steam::UpsertAction::Updated => SteamUpsertAction::Updated,
                    oot_steam::UpsertAction::Unchanged => SteamUpsertAction::Unchanged,
                },
                artwork_count: u.artwork.len(),
                had_backup: u.backup.is_some(),
                sync_failed: u.sync_failed,
            })
            .collect(),
    }
}

/// Converts an `oot_steam::UnregisterReport` into a launcher [`SteamRemoveOutcome`].
#[cfg(target_os = "linux")]
fn map_unregister_report(report: oot_steam::UnregisterReport) -> SteamRemoveOutcome {
    SteamRemoveOutcome {
        app_name: oot_steam::APP_NAME,
        app_id: report.app_id,
        game_id: report.game_id,
        restart_required: report.restart_required,
        users: report
            .users
            .into_iter()
            .map(|u| SteamUserRemoveOutcome {
                user_id: u.user_id,
                removed: u.removed,
                artwork_removed_count: u.artwork_removed.len(),
                had_backup: u.backup.is_some(),
                sync_failed: u.sync_failed,
            })
            .collect(),
    }
}

/// Converts an `oot_steam::StatusReport` into a launcher [`SteamStatusOutcome`].
#[cfg(target_os = "linux")]
fn map_status_report(report: oot_steam::StatusReport) -> SteamStatusOutcome {
    SteamStatusOutcome {
        app_name: oot_steam::APP_NAME,
        app_id: report.app_id,
        game_id: report.game_id,
        steam_running: report.steam_running,
        users: report
            .users
            .into_iter()
            .map(|u| SteamUserStatus {
                user_id: u.user_id,
                state: match u.state {
                    oot_steam::ShortcutState::Absent => SteamShortcutState::Absent,
                    oot_steam::ShortcutState::Registered => SteamShortcutState::Registered,
                    oot_steam::ShortcutState::Outdated => SteamShortcutState::Outdated,
                },
                artwork_complete: u.artwork_complete,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steam_config_defaults_to_game_mode_and_refuses_running_steam() {
        let cfg = SteamConfig::new("/opt/oot-universal/current/bin/oot-universal");
        assert!(cfg.game_mode_arg);
        assert!(!cfg.allow_running_steam);
        assert!(cfg.steam_root.is_none());
        assert!(cfg.steam_home.is_none());
        assert!(cfg.steam_user.is_none());
        assert_eq!(DEFAULT_STEAM_APP_NAME, "OOT Universal");
    }

    #[test]
    fn status_outcome_aggregates_multi_user_states() {
        let registered = SteamStatusOutcome {
            app_name: DEFAULT_STEAM_APP_NAME,
            app_id: 1,
            game_id: 2,
            steam_running: false,
            users: vec![
                SteamUserStatus {
                    user_id: 1001,
                    state: SteamShortcutState::Registered,
                    artwork_complete: true,
                },
                SteamUserStatus {
                    user_id: 1002,
                    state: SteamShortcutState::Registered,
                    artwork_complete: true,
                },
            ],
        };
        assert_eq!(registered.aggregate_state(), SteamShortcutState::Registered);
        assert!(registered.artwork_complete());

        let partial = SteamStatusOutcome {
            users: vec![
                SteamUserStatus {
                    user_id: 1001,
                    state: SteamShortcutState::Registered,
                    artwork_complete: true,
                },
                SteamUserStatus {
                    user_id: 1002,
                    state: SteamShortcutState::Absent,
                    artwork_complete: false,
                },
            ],
            ..registered.clone()
        };
        assert_eq!(partial.aggregate_state(), SteamShortcutState::Outdated);
        assert!(!partial.artwork_complete());

        let empty = SteamStatusOutcome {
            users: Vec::new(),
            ..registered
        };
        assert_eq!(empty.aggregate_state(), SteamShortcutState::Absent);
        assert!(!empty.artwork_complete());
    }

    #[cfg(not(target_os = "linux"))]
    #[test]
    fn non_linux_hosts_report_unsupported_without_touching_filesystem() {
        let svc = SteamService::new(SteamConfig::new("/opt/oot-universal/oot-launcher"));
        assert!(matches!(
            svc.add_to_steam(),
            Err(SteamServiceError::UnsupportedOnHost)
        ));
        assert!(matches!(
            svc.remove_from_steam(),
            Err(SteamServiceError::UnsupportedOnHost)
        ));
        assert!(matches!(
            svc.status(),
            Err(SteamServiceError::UnsupportedOnHost)
        ));
    }
}
