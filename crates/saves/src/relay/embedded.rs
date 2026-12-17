//! In-process [`RelayBackend`] adapter directly bridging the pinned upstream `save-relay` crate.
//!
//! Uses `save_relay::sync::{status, pull, push}` over any [`save_relay::remote::Remote`]
//! (pure Rust, no subprocesses), enabling desktop and mobile targets (`M2`, `M17`, `M18`)
//! to share one upstream implementation. See `docs/code-map.md` and `ROADMAP.md` for
//! architecture and update cadence.

use super::manifest::Manifest as LauncherManifest;
use super::provision::validate_absolute_no_traversal;
use crate::session::{HeldBy, RelayBackend, RemoteState, TransferMode, TransferResult};
use save_relay::api::{Action, StatusData, SyncReport};
use save_relay::layout::Layout;
use save_relay::local::LocalStore;
use save_relay::manifest::Manifest as UpstreamManifest;
use save_relay::plan::Decision;
use save_relay::platform::AppDirs;
use save_relay::remote::Remote;
use save_relay::sync::{pull, push, status, Game, Resolve, Session};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Default TTL for sharing one in-process `status` call across `observe_local` and `observe_remote`.
pub const DEFAULT_EMBEDDED_CACHE_TTL: Duration = Duration::from_secs(2);

/// Configuration for [`EmbeddedSaveRelayBackend`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmbeddedRelayConfig {
    /// Remote root folder name on the relay service (validated by `save_relay::layout::Layout`).
    pub remote_root: String,
    /// Stable device slug recorded on pushed revisions and open-elsewhere marks.
    pub device: String,
    /// Local `save-relay` state directories (`config` and `data`).
    pub app_dirs: AppDirs,
    /// Authored format-2 launcher manifest enforcing `strict_scope`.
    pub manifest: LauncherManifest,
    /// Absolute path to the single launcher-owned save folder.
    pub saves_dir: PathBuf,
}

/// Path-free errors returned by [`EmbeddedSaveRelayBackend`] (`M10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbeddedRelayError {
    /// Save directory path is not absolute or contains `..` traversal.
    InvalidPath,
    /// Session requested a save folder other than the one this adapter serves.
    WrongSaveDir,
    /// Manifest conversion or validation failed.
    InvalidManifest(String),
    /// Remote root layout path is invalid.
    InvalidLayout,
    /// Device slug is empty.
    InvalidDevice,
    /// Relay is unreachable; nothing was transferred.
    Offline,
    /// Push was deferred while offline; nothing was transferred.
    Deferred,
    /// Both sides changed; explicit resolution is required.
    Conflict,
    /// Another device holds the open-elsewhere mark.
    Held { device: String, since: String },
    /// Relay requires sign-in or re-authentication.
    NotSetUp,
    /// Completed sync did not report a revision.
    MissingRevision,
    /// Upstream `save-relay` error (redacted of raw host paths).
    Upstream(&'static str),
}

impl fmt::Display for EmbeddedRelayError {
    /// Formats a path-free diagnostic message (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath => f.write_str("embedded save-relay save path must be absolute"),
            Self::WrongSaveDir => {
                f.write_str("save folder does not match embedded save-relay adapter")
            }
            Self::InvalidManifest(why) => write!(f, "invalid save-relay manifest: {why}"),
            Self::InvalidLayout => f.write_str("invalid save-relay remote layout root"),
            Self::InvalidDevice => f.write_str("save-relay device slug must not be empty"),
            Self::Offline => f.write_str("save-relay is offline"),
            Self::Deferred => f.write_str("save-relay deferred the transfer"),
            Self::Conflict => f.write_str("save-relay reports a conflict"),
            Self::Held { device, since } => write!(f, "save is held by {device} since {since}"),
            Self::NotSetUp => f.write_str("save-relay requires sign-in"),
            Self::MissingRevision => f.write_str("save-relay reported no revision"),
            Self::Upstream(kind) => write!(f, "save-relay error: {kind}"),
        }
    }
}

impl std::error::Error for EmbeddedRelayError {}

struct CachedEmbeddedStatus {
    report: StatusData,
    local_used: bool,
    remote_used: bool,
    taken: Instant,
}

/// In-process [`RelayBackend`] backed directly by the pinned `save-relay` crate.
pub struct EmbeddedSaveRelayBackend {
    remote: Box<dyn Remote>,
    layout: Layout,
    device: String,
    store: LocalStore,
    game: Game,
    cache_ttl: Duration,
    cache: Option<CachedEmbeddedStatus>,
    clock_override: Option<u64>,
}

impl EmbeddedSaveRelayBackend {
    /// Builds an in-process adapter around any concrete [`Remote`] implementation.
    pub fn new<R: Remote + 'static>(
        config: EmbeddedRelayConfig,
        remote: R,
    ) -> Result<Self, EmbeddedRelayError> {
        Self::from_boxed(config, Box::new(remote))
    }

    /// Builds an in-process adapter around a boxed [`Remote`] trait object.
    pub fn from_boxed(
        config: EmbeddedRelayConfig,
        remote: Box<dyn Remote>,
    ) -> Result<Self, EmbeddedRelayError> {
        validate_absolute_no_traversal(&config.saves_dir)
            .map_err(|_| EmbeddedRelayError::InvalidPath)?;
        if config.device.trim().is_empty() {
            return Err(EmbeddedRelayError::InvalidDevice);
        }
        let layout =
            Layout::new(&config.remote_root).map_err(|_| EmbeddedRelayError::InvalidLayout)?;
        let json_bytes = config
            .manifest
            .to_json()
            .map_err(|e| EmbeddedRelayError::InvalidManifest(e.to_string()))?;
        let json_str = std::str::from_utf8(&json_bytes)
            .map_err(|_| EmbeddedRelayError::InvalidManifest("non-utf8 manifest".to_owned()))?;
        let upstream_manifest = UpstreamManifest::from_json(json_str)
            .map_err(|_| EmbeddedRelayError::InvalidManifest("schema rejected".to_owned()))?;
        Ok(Self {
            remote,
            layout,
            device: config.device,
            store: LocalStore::new(config.app_dirs),
            game: Game {
                manifest: upstream_manifest,
                saves_dir: config.saves_dir,
            },
            cache_ttl: DEFAULT_EMBEDDED_CACHE_TTL,
            cache: None,
            clock_override: None,
        })
    }

    /// Pins the Unix epoch clock used for timestamps (intended for deterministic tests).
    pub fn with_clock(mut self, now_unix_secs: u64) -> Self {
        self.clock_override = Some(now_unix_secs);
        self
    }

    /// Overrides the shared status-cache TTL.
    pub fn with_cache_ttl(mut self, ttl: Duration) -> Self {
        self.cache_ttl = ttl;
        self
    }

    fn now_secs(&self) -> u64 {
        self.clock_override.unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs())
        })
    }

    fn session(&self) -> Session<'_> {
        Session {
            remote: &*self.remote,
            layout: self.layout.clone(),
            device: self.device.clone(),
            now: self.now_secs(),
        }
    }

    fn check_dir(&self, save_dir: &Path) -> Result<(), EmbeddedRelayError> {
        if save_dir == self.game.saves_dir {
            Ok(())
        } else {
            Err(EmbeddedRelayError::WrongSaveDir)
        }
    }

    fn status_for(&mut self, local_side: bool) -> Result<StatusData, EmbeddedRelayError> {
        if let Some(cached) = &self.cache {
            if cached.taken.elapsed() > self.cache_ttl {
                self.cache = None;
            }
        }
        if let Some(cached) = &mut self.cache {
            let used = if local_side {
                &mut cached.local_used
            } else {
                &mut cached.remote_used
            };
            if !*used {
                *used = true;
                let report = cached.report.clone();
                if cached.local_used && cached.remote_used {
                    self.cache = None;
                }
                return Ok(report);
            }
        }
        self.cache = None;
        let sess = self.session();
        let report = status(&sess, &self.game, &self.store).map_err(map_upstream_error)?;
        self.cache = Some(CachedEmbeddedStatus {
            report: report.clone(),
            local_used: local_side,
            remote_used: !local_side,
            taken: Instant::now(),
        });
        Ok(report)
    }
}

impl RelayBackend for EmbeddedSaveRelayBackend {
    type Error = EmbeddedRelayError;

    fn observe_local(&mut self, save_dir: &Path) -> Result<Option<String>, Self::Error> {
        self.check_dir(save_dir)?;
        Ok(local_token(&self.status_for(true)?))
    }

    fn observe_remote(&mut self) -> Result<RemoteState, Self::Error> {
        Ok(remote_state(&self.status_for(false)?))
    }

    fn pull(&mut self, save_dir: &Path, mode: TransferMode) -> Result<TransferResult, Self::Error> {
        self.check_dir(save_dir)?;
        self.cache = None;
        let (resolve, anyway) = match mode {
            TransferMode::Auto => (None, false),
            TransferMode::KeepLocal => (Some(Resolve::KeepLocal), false),
            TransferMode::KeepServer => (Some(Resolve::KeepServer), false),
            TransferMode::Anyway => (None, true),
            TransferMode::KeepServerAnyway => (Some(Resolve::KeepServer), true),
        };
        let sess = self.session();
        let report =
            pull(&sess, &self.game, &self.store, resolve, anyway).map_err(map_upstream_error)?;
        sync_report_to_result(report)
    }

    fn push(&mut self, save_dir: &Path, mode: TransferMode) -> Result<TransferResult, Self::Error> {
        self.check_dir(save_dir)?;
        self.cache = None;
        let resolve = match mode {
            TransferMode::KeepLocal => Some(Resolve::KeepLocal),
            TransferMode::KeepServer | TransferMode::KeepServerAnyway => Some(Resolve::KeepServer),
            TransferMode::Auto | TransferMode::Anyway => None,
        };
        let sess = self.session();
        let report = push(&sess, &self.game, &self.store, resolve).map_err(map_upstream_error)?;
        sync_report_to_result(report)
    }
}

fn map_upstream_error(err: save_relay::Error) -> EmbeddedRelayError {
    match err {
        save_relay::Error::NotSetUp
        | save_relay::Error::AuthFailed
        | save_relay::Error::ReauthNeeded(_) => EmbeddedRelayError::NotSetUp,
        save_relay::Error::Unreachable(_) => EmbeddedRelayError::Offline,
        save_relay::Error::Changed
        | save_relay::Error::ChangedRepair(_)
        | save_relay::Error::MissingDriveClaim { .. } => EmbeddedRelayError::Conflict,
        save_relay::Error::ManifestInvalid(_) => {
            EmbeddedRelayError::InvalidManifest("upstream validation failed".to_owned())
        }
        other => EmbeddedRelayError::Upstream(other.code()),
    }
}

fn server_token(report: &StatusData) -> Option<String> {
    report
        .server
        .as_ref()
        .and_then(|side| side.revision)
        .map(|r| r.to_string())
}

fn local_token(report: &StatusData) -> Option<String> {
    let local = report.local.as_ref()?;
    if matches!(report.would, Decision::Noop | Decision::Adopt) {
        if let Some(token) = server_token(report) {
            return Some(token);
        }
    }
    if report.local_changed || report.would == Decision::Push {
        return Some(match report.last_synced_revision {
            Some(last) => format!("local-changed-{last}"),
            None => "local-changed".to_owned(),
        });
    }
    report
        .last_synced_revision
        .or(local.revision)
        .map(|r| r.to_string())
}

fn remote_token(report: &StatusData) -> Option<String> {
    let token = server_token(report)?;
    let hidden_conflict = report.would == Decision::Held
        && report.local_changed
        && report.server.as_ref().and_then(|side| side.revision) != report.last_synced_revision;
    Some(if report.would == Decision::Conflict || hidden_conflict {
        format!("conflict-{token}")
    } else {
        token
    })
}

fn remote_state(report: &StatusData) -> RemoteState {
    let online = report.reachable && report.would != Decision::Offline;
    RemoteState {
        online,
        revision: remote_token(report),
        held: report.held.as_ref().filter(|_| online).map(|held| HeldBy {
            device: held.device.clone(),
            since: held.since.clone(),
        }),
    }
}

fn sync_report_to_result(report: SyncReport) -> Result<TransferResult, EmbeddedRelayError> {
    match report.sync.action {
        Action::Noop | Action::Adopted | Action::Pulled | Action::Pushed => {
            let revision = report
                .sync
                .revision
                .or_else(|| report.sync.server.as_ref().and_then(|side| side.revision))
                .ok_or(EmbeddedRelayError::MissingRevision)?;
            Ok(TransferResult {
                revision: revision.to_string(),
                backup: report.sync.backup,
            })
        }
        Action::Offline => Err(EmbeddedRelayError::Offline),
        Action::Deferred => Err(EmbeddedRelayError::Deferred),
        Action::Conflict => Err(EmbeddedRelayError::Conflict),
        Action::Held => {
            let held = report.held.ok_or(EmbeddedRelayError::MissingRevision)?;
            Err(EmbeddedRelayError::Held {
                device: held.device,
                since: held.since,
            })
        }
    }
}
