//! Register, unregister and report the launcher's non-Steam shortcut.
//!
//! This is the single home for registration. It runs the running-Steam guard
//! first, then checks every selected user's `shortcuts.vdf` in memory so one
//! corrupt file or unusable artwork directory (a symlinked `grid`, or a link or
//! non-file at an artwork slot) refuses the whole run before anything is written, then writes
//! each user's shortcut (with the numbered pre-write backup) and the authored
//! artwork set under the shortcut's AppID.
//!
//! The Steam root is always an explicit argument; nothing here discovers or
//! defaults to a real Steam install.

use std::{
    fmt,
    path::{Path, PathBuf},
};

use crate::{
    artwork::{
        artwork_filename, check_artwork_slots, install_authored_artwork_set, remove_artwork,
        ArtworkError, ArtworkExtension, ArtworkKind,
    },
    locate::{enumerate_userdata, LocateError, SteamInstall, SteamUserdata},
    running::{guard_vdf_write, steam_running, RunningError, RunningPolicy, SteamProbe},
    shortcut::{
        compute_shortcut_game_id, remove_shortcut, upsert_shortcut, ShortcutError, ShortcutSpec,
        ShortcutsVdf, UpsertAction,
    },
};

/// Shortcut name shown in Steam. Provisional (ruling R19): the owner freezes it
/// later. Changing it changes the AppID, so a registered shortcut is then
/// reported as absent.
pub const APP_NAME: &str = "OOT Universal";

const ARTWORK_SLOTS: [ArtworkKind; 5] = [
    ArtworkKind::Grid,
    ArtworkKind::Portrait,
    ArtworkKind::Hero,
    ArtworkKind::Logo,
    ArtworkKind::Icon,
];

/// What to register and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    /// Steam installation root (the directory holding `userdata`).
    pub steam_root: PathBuf,
    /// Shortcut to write; `icon` is replaced per user with that user's grid icon.
    pub spec: ShortcutSpec,
    /// Restrict to one Steam account id; `None` means every account found.
    pub user: Option<u32>,
}

impl Registration {
    /// Registers `exe` (a stable path, such as the `current` link's launcher)
    /// as [`APP_NAME`] for every account under `steam_root`.
    pub fn new(steam_root: impl Into<PathBuf>, exe: impl Into<PathBuf>) -> Self {
        Self {
            steam_root: steam_root.into(),
            spec: ShortcutSpec::for_executable(APP_NAME, exe),
            user: None,
        }
    }

    /// Creates a registration targeting a discovered [`SteamInstall`] root on any platform
    /// (Linux, Windows, or macOS).
    pub fn from_install(install: &SteamInstall, exe: impl Into<PathBuf>) -> Self {
        Self::new(install.root.clone(), exe)
    }
}

/// Failure of a register, unregister or status run.
#[derive(Debug)]
pub enum RegisterError {
    /// Steam runs and the guard was not overridden, or the probe failed.
    Running(RunningError),
    Locate(LocateError),
    /// No account directory under `userdata`.
    NoUsers,
    /// The requested account has no directory under `userdata`.
    UserNotFound(u32),
    Shortcut {
        user_id: u32,
        source: ShortcutError,
    },
    Artwork {
        user_id: u32,
        source: ArtworkError,
    },
}

impl fmt::Display for RegisterError {
    /// Formats a human-readable Steam shortcut registration, removal, or status error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Running(error) => write!(f, "{error}"),
            Self::Locate(error) => write!(f, "{error}"),
            Self::NoUsers => write!(f, "no Steam account directories found under userdata"),
            Self::UserNotFound(id) => write!(f, "Steam account {id} not found under userdata"),
            Self::Shortcut { user_id, source } => write!(f, "account {user_id}: {source}"),
            Self::Artwork { user_id, source } => write!(f, "account {user_id}: {source}"),
        }
    }
}

impl std::error::Error for RegisterError {
    /// Returns the underlying running-guard, locate, shortcut, or artwork error when present.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Running(error) => Some(error),
            Self::Locate(error) => Some(error),
            Self::Shortcut { source, .. } => Some(source),
            Self::Artwork { source, .. } => Some(source),
            Self::NoUsers | Self::UserNotFound(_) => None,
        }
    }
}

impl From<RunningError> for RegisterError {
    /// Wraps a `RunningError` in `RegisterError::Running`.
    fn from(error: RunningError) -> Self {
        Self::Running(error)
    }
}

impl From<LocateError> for RegisterError {
    /// Wraps a `LocateError` in `RegisterError::Locate`.
    fn from(error: LocateError) -> Self {
        Self::Locate(error)
    }
}

/// One account's outcome of [`register`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRegistration {
    pub user_id: u32,
    pub action: UpsertAction,
    /// Pre-write backup of the account's `shortcuts.vdf`, when one was replaced.
    pub backup: Option<PathBuf>,
    /// Artwork files installed, in slot order.
    pub artwork: Vec<PathBuf>,
    /// The file was replaced but the directory sync afterwards failed.
    pub sync_failed: bool,
}

/// Result of [`register`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisterReport {
    pub app_id: u32,
    pub game_id: u64,
    /// Steam ran and the guard was overridden: Steam must restart to see it.
    pub restart_required: bool,
    pub users: Vec<UserRegistration>,
}

impl RegisterReport {
    /// Returns the `steam://rungameid/<id>` launch URI derived via [`crate::vdf_compat::rungameid`].
    pub fn launch_uri(&self) -> String {
        format!(
            "steam://rungameid/{}",
            crate::vdf_compat::rungameid(self.app_id)
        )
    }
}

/// One account's outcome of [`unregister`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRemoval {
    pub user_id: u32,
    /// Shortcut entries removed; zero means none matched.
    pub removed: usize,
    pub backup: Option<PathBuf>,
    pub artwork_removed: Vec<PathBuf>,
    pub sync_failed: bool,
}

/// Result of [`unregister`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnregisterReport {
    pub app_id: u32,
    pub game_id: u64,
    pub restart_required: bool,
    pub users: Vec<UserRemoval>,
}

impl UnregisterReport {
    /// Returns the `steam://rungameid/<id>` launch URI derived via [`crate::vdf_compat::rungameid`].
    pub fn launch_uri(&self) -> String {
        format!(
            "steam://rungameid/{}",
            crate::vdf_compat::rungameid(self.app_id)
        )
    }
}

/// Whether an account's `shortcuts.vdf` holds the shortcut as specified.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutState {
    Absent,
    /// Present and equal to what [`register`] would write.
    Registered,
    /// Present but [`register`] would change it.
    Outdated,
}

/// One account's line of a [`StatusReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserStatus {
    pub user_id: u32,
    pub state: ShortcutState,
    /// All five artwork slots exist as `.png` under the account's `grid`.
    pub artwork_complete: bool,
}

/// Result of [`status`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusReport {
    pub app_id: u32,
    pub game_id: u64,
    pub steam_running: bool,
    pub users: Vec<UserStatus>,
}

impl StatusReport {
    /// Returns the `steam://rungameid/<id>` launch URI derived via [`crate::vdf_compat::rungameid`].
    pub fn launch_uri(&self) -> String {
        format!(
            "steam://rungameid/{}",
            crate::vdf_compat::rungameid(self.app_id)
        )
    }
}

/// Verifies that raw `shortcuts.vdf` bytes parse and round-trip cleanly via `vdf_compat`.
pub fn verify_user_shortcuts_vdf_compat(
    bytes: &[u8],
) -> Result<bool, crate::vdf_compat::VdfCompatError> {
    if bytes.is_empty() {
        return Ok(true);
    }
    let parsed = crate::vdf_compat::vdf_read(bytes)?;
    let rewritten = crate::vdf_compat::vdf_write(&parsed)?;
    let reparsed = crate::vdf_compat::vdf_read(&rewritten)?;
    Ok(parsed == reparsed)
}

/// Builds a [`crate::vdf_compat::CompatShortcut`] matching `exe` and `APP_NAME` for `os`.
pub fn compat_shortcut_for(
    os: crate::vdf_compat::CompatOs,
    exe: &Path,
    icon_path: Option<&Path>,
) -> crate::vdf_compat::CompatShortcut {
    crate::vdf_compat::launcher_shortcut_for(os, APP_NAME, exe, icon_path)
}

/// Returns `true` when the current host process is running inside Linux SteamOS / Gamescope Game Mode.
pub fn in_linux_game_mode() -> bool {
    crate::vdf_compat::in_game_mode()
}

struct UserPlan {
    user_id: u32,
    vdf_path: PathBuf,
    grid_dir: PathBuf,
    spec: ShortcutSpec,
    vdf: ShortcutsVdf,
}

/// Enumerates Steam `userdata` accounts under `registration.steam_root` and applies the
/// optional `--user` filter.
fn select_users(registration: &Registration) -> Result<Vec<SteamUserdata>, RegisterError> {
    let mut users = enumerate_userdata(&registration.steam_root)?;
    if let Some(wanted) = registration.user {
        users.retain(|user| user.id == wanted);
        if users.is_empty() {
            return Err(RegisterError::UserNotFound(wanted));
        }
    }
    if users.is_empty() {
        return Err(RegisterError::NoUsers);
    }
    Ok(users)
}

/// Computes the per-user `grid/<appid>_icon.png` path referenced by the shortcut's `icon` field.
fn icon_path(grid_dir: &Path, app_id: u32) -> Result<PathBuf, ArtworkError> {
    Ok(grid_dir.join(artwork_filename(
        app_id,
        ArtworkKind::Icon,
        ArtworkExtension::Png,
    )?))
}

/// Reads every selected account's `shortcuts.vdf` (missing means empty), so a
/// corrupt file surfaces before anything is written.
fn plan_users(registration: &Registration) -> Result<(u32, Vec<UserPlan>), RegisterError> {
    let users = select_users(registration)?;
    let app_id = registration
        .spec
        .app_id()
        .map_err(|source| RegisterError::Shortcut { user_id: 0, source })?;
    let mut plans = Vec::with_capacity(users.len());
    for user in users {
        let user_id = user.id;
        let vdf_path = user.config_dir.join("shortcuts.vdf");
        let grid_dir = user.config_dir.join("grid");
        let mut spec = registration.spec.clone();
        spec.icon = Some(
            icon_path(&grid_dir, app_id)
                .map_err(|source| RegisterError::Artwork { user_id, source })?,
        );
        let vdf = match ShortcutsVdf::read_file(&vdf_path) {
            Ok(vdf) => vdf,
            Err(ShortcutError::Io(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                ShortcutsVdf::empty()
            }
            Err(source) => return Err(RegisterError::Shortcut { user_id, source }),
        };
        plans.push(UserPlan {
            user_id,
            vdf_path,
            grid_dir,
            spec,
            vdf,
        });
    }
    Ok((app_id, plans))
}

/// Registers the shortcut and its artwork for every selected account.
///
/// Order: running guard, then an in-memory check of every account, then per
/// account the backed-up VDF write and the artwork set. `allow_running`
/// overrides the guard and sets [`RegisterReport::restart_required`].
pub fn register(
    registration: &Registration,
    probe: &dyn SteamProbe,
    allow_running: bool,
) -> Result<RegisterReport, RegisterError> {
    // Pre-validate every account's `shortcuts.vdf` upsert and `grid/` PNG slots in memory before
    // writing any file on disk.
    let clearance = guard_vdf_write(probe, policy(allow_running))?;
    let (app_id, plans) = plan_users(registration)?;
    for plan in &plans {
        let mut check = plan.vdf.clone();
        check
            .upsert(&plan.spec)
            .map_err(|source| RegisterError::Shortcut {
                user_id: plan.user_id,
                source,
            })?;
        check_artwork_slots(&plan.grid_dir, app_id, &[ArtworkExtension::Png]).map_err(
            |source| RegisterError::Artwork {
                user_id: plan.user_id,
                source,
            },
        )?;
    }

    let mut users = Vec::with_capacity(plans.len());
    for plan in plans {
        let outcome = upsert_shortcut(&plan.vdf_path, &plan.spec).map_err(|source| {
            RegisterError::Shortcut {
                user_id: plan.user_id,
                source,
            }
        })?;
        let artwork = install_authored_artwork_set(&plan.grid_dir, app_id).map_err(|source| {
            RegisterError::Artwork {
                user_id: plan.user_id,
                source,
            }
        })?;
        users.push(UserRegistration {
            user_id: plan.user_id,
            action: outcome.action,
            backup: outcome.backup,
            artwork,
            sync_failed: outcome.sync_failed,
        });
    }
    Ok(RegisterReport {
        app_id,
        game_id: compute_shortcut_game_id(app_id),
        restart_required: clearance.restart_required,
        users,
    })
}

/// Removes the shortcut and its artwork for every selected account, leaving
/// all other entries alone. Same guard and pre-check as [`register`].
pub fn unregister(
    registration: &Registration,
    probe: &dyn SteamProbe,
    allow_running: bool,
) -> Result<UnregisterReport, RegisterError> {
    // Check running guard, parse every account's VDF, and verify `grid/` PNG/JPG slots before
    // removing shortcuts or artwork from disk.
    let clearance = guard_vdf_write(probe, policy(allow_running))?;
    let (app_id, plans) = plan_users(registration)?;
    for plan in &plans {
        check_artwork_slots(
            &plan.grid_dir,
            app_id,
            &[ArtworkExtension::Png, ArtworkExtension::Jpg],
        )
        .map_err(|source| RegisterError::Artwork {
            user_id: plan.user_id,
            source,
        })?;
    }

    let mut users = Vec::with_capacity(plans.len());
    for plan in plans {
        let outcome = remove_shortcut(&plan.vdf_path, &plan.spec).map_err(|source| {
            RegisterError::Shortcut {
                user_id: plan.user_id,
                source,
            }
        })?;
        let artwork_removed =
            remove_artwork(&plan.grid_dir, app_id).map_err(|source| RegisterError::Artwork {
                user_id: plan.user_id,
                source,
            })?;
        users.push(UserRemoval {
            user_id: plan.user_id,
            removed: outcome.removed,
            backup: outcome.backup,
            artwork_removed,
            sync_failed: outcome.sync_failed,
        });
    }
    Ok(UnregisterReport {
        app_id,
        game_id: compute_shortcut_game_id(app_id),
        restart_required: clearance.restart_required,
        users,
    })
}

/// Reports, without writing, whether each selected account has the shortcut
/// and its artwork, and whether Steam is running.
pub fn status(
    registration: &Registration,
    probe: &dyn SteamProbe,
) -> Result<StatusReport, RegisterError> {
    let running = steam_running(probe).map_err(RunningError::from)?;
    let (app_id, plans) = plan_users(registration)?;
    let mut users = Vec::with_capacity(plans.len());
    for plan in plans {
        let state = state_of(&plan).map_err(|source| RegisterError::Shortcut {
            user_id: plan.user_id,
            source,
        })?;
        let artwork_complete = ARTWORK_SLOTS.iter().all(|kind| {
            artwork_filename(app_id, *kind, ArtworkExtension::Png)
                .is_ok_and(|name| plan.grid_dir.join(name).is_file())
        });
        users.push(UserStatus {
            user_id: plan.user_id,
            state,
            artwork_complete,
        });
    }
    Ok(StatusReport {
        app_id,
        game_id: compute_shortcut_game_id(app_id),
        steam_running: running,
        users,
    })
}

/// Computes whether a user's `shortcuts.vdf` is absent, up to date, or outdated relative to
/// `plan.spec` without mutating disk.
fn state_of(plan: &UserPlan) -> Result<ShortcutState, ShortcutError> {
    if plan.vdf.clone().remove(&plan.spec)?.removed == 0 {
        return Ok(ShortcutState::Absent);
    }
    Ok(match plan.vdf.clone().upsert(&plan.spec)?.action {
        UpsertAction::Unchanged => ShortcutState::Registered,
        UpsertAction::Inserted | UpsertAction::Updated => ShortcutState::Outdated,
    })
}

/// Maps `--allow-running` to the Steam running-client guard policy.
fn policy(allow_running: bool) -> RunningPolicy {
    if allow_running {
        RunningPolicy::Override
    } else {
        RunningPolicy::Refuse
    }
}
