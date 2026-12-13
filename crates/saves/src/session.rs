//! Trait-backed save-relay session lifecycle orchestrator.
//!
//! Connects [`crate::relay_decision`] with [`crate::snapshot`] verified
//! backups/restores and [`crate::update::run_after_verified_backup`] to drive:
//! - Pre-launch pull (with verified pre-overwrite backup)
//! - Clean-exit push (gated on clean process exit)
//! - Crash / dirty-state preservation (verified local backup, no remote push)
//! - Offline defer & retry (retaining baseline until both sides agree)
//! - Conflict safety (never silently overwriting either side; preserving local
//!   backups before any `KeepRemote` resolution)
//! - Strict save-scope enforcement (never syncing caches, keys, game
//!   libraries, or reserved `.save-relay-*` entries)

use crate::relay_decision::{decide, RelayAction, Side};
use crate::snapshot::{restore, BackupError, BackupLimits, Receipt};
use crate::update::{run_after_verified_backup, UpdateError};
use std::convert::Infallible;
use std::fmt;
use std::fs;
use std::path::{Component, Path, PathBuf};

/// Remote relay observation returned by [`RelayBackend::observe_remote`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteState {
    pub online: bool,
    pub revision: Option<String>,
    /// Another device's open-elsewhere mark, when the relay reports one.
    pub held: Option<HeldBy>,
}

/// Another device's open-elsewhere mark on the remote save.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldBy {
    pub device: String,
    /// Timestamp text exactly as the relay reported it.
    pub since: String,
}

/// How a transfer must treat a conflict or an open-elsewhere mark.
///
/// The relay CLI answers a conflict (exit 3) or a held save (exit 6) again on
/// every plain call, so a caller that has the user's decision must pass it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferMode {
    /// No decision: the relay may report a conflict or a held save.
    Auto,
    /// Explicit conflict resolution: upload the local save (`--resolve keep-local`).
    KeepLocal,
    /// Explicit conflict resolution: take the server save (`--resolve keep-server`).
    KeepServer,
    /// Pull or push although another device holds the save (`--anyway`).
    Anyway,
    /// Explicit conflict resolution while another device holds the save
    /// (`--resolve keep-server --anyway`). The relay decides Held before it
    /// looks at a conflict, so `KeepServer` alone would be refused again.
    KeepServerAnyway,
    /// Explicit conflict resolution while another device holds the save
    /// (`--resolve keep-local --anyway`), for the same reason as
    /// `KeepServerAnyway`.
    KeepLocalAnyway,
}

/// Result of a completed pull or push transfer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TransferResult {
    pub revision: String,
    /// Relay-side history entry that preserves the losing side of a resolved
    /// conflict, when the relay made one.
    pub backup: Option<String>,
}

/// Trait abstracting save-relay operations for a launcher-owned save directory.
pub trait RelayBackend {
    type Error: fmt::Debug;

    /// Observe the current local revision for `save_dir`, if any save exists.
    fn observe_local(&mut self, save_dir: &Path) -> Result<Option<String>, Self::Error>;

    /// Observe whether the remote relay is reachable and its current revision.
    fn observe_remote(&mut self) -> Result<RemoteState, Self::Error>;

    /// Pull the remote save into `save_dir`, returning the resulting revision.
    fn pull(&mut self, save_dir: &Path, mode: TransferMode) -> Result<TransferResult, Self::Error>;

    /// Push the local save from `save_dir` to the remote relay, returning the
    /// resulting agreed revision.
    fn push(&mut self, save_dir: &Path, mode: TransferMode) -> Result<TransferResult, Self::Error>;
}

/// Durable session state tracked across launches. `session_store::PersistedSaveRelaySession`
/// owns this value across restarts and persists pre-launch dirty state before
/// exposing a launch outcome.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RelaySessionState {
    /// Last agreed revision observed on both sides.
    pub baseline: Option<String>,
    /// True when a local change or clean-exit push was deferred and awaits retry.
    pub pending_push: bool,
    /// True while a game session is active or if the previous session crashed.
    pub dirty_session: bool,
}

/// A verified local backup created to protect save data before a destructive
/// or recovery-sensitive step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SnapshotRecovery {
    pub backup_root: PathBuf,
    pub receipt: Receipt,
}

/// Non-save categories that must never be synced by the save-relay lifecycle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForbiddenCategory {
    Cache,
    Keys,
    GameLibrary,
    ReservedRelayMetadata,
}

/// Explicit user choice when a relay conflict or missing-side state occurs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictResolution {
    KeepLocal,
    KeepRemote,
}

/// Outcome of [`SaveRelaySession::pre_launch`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreLaunchOutcome {
    LaunchClean {
        synced_revision: Option<String>,
        crash_backup: Option<SnapshotRecovery>,
    },
    LaunchOffline {
        local_present: bool,
        crash_backup: Option<SnapshotRecovery>,
    },
    PulledAndLaunch {
        revision: String,
        pre_pull_backup: Option<SnapshotRecovery>,
        crash_backup: Option<SnapshotRecovery>,
    },
    PushedLocalAndLaunch {
        revision: String,
        crash_backup: Option<SnapshotRecovery>,
    },
    LaunchWithPendingPush {
        crash_backup: Option<SnapshotRecovery>,
    },
    Conflict {
        action: RelayAction,
        local: Option<String>,
        remote: Option<String>,
        baseline: Option<String>,
        local_backup: Option<SnapshotRecovery>,
        crash_backup: Option<SnapshotRecovery>,
    },
    /// Another device holds the remote save. Nothing was pulled and no launch
    /// happened: the user can wait, or call
    /// [`SaveRelaySession::pre_launch_anyway`] to pull regardless.
    HeldElsewhere {
        device: String,
        since: String,
        crash_backup: Option<SnapshotRecovery>,
    },
}

/// Outcome of [`SaveRelaySession::finish_session`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PostExitOutcome {
    Pushed {
        revision: String,
    },
    NoChanges {
        baseline: Option<String>,
    },
    DeferredOffline,
    PushFailedDeferred,
    /// Another device holds the remote save, so the push was not attempted and
    /// stays pending. The user can wait, or call
    /// [`SaveRelaySession::finish_session_anyway`] to push regardless.
    HeldElsewhere {
        device: String,
        since: String,
    },
    CrashPreserved {
        backup: Option<SnapshotRecovery>,
    },
    Conflict {
        action: RelayAction,
        local: Option<String>,
        remote: Option<String>,
        baseline: Option<String>,
        local_backup: Option<SnapshotRecovery>,
    },
}

/// Outcome of [`SaveRelaySession::retry_pending_push`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RetryOutcome {
    NothingPending,
    DeferredDirtySession,
    StillOffline,
    AlreadySynced {
        baseline: Option<String>,
    },
    Pushed {
        revision: String,
    },
    PushFailedDeferred,
    /// Another device holds the remote save, so the push was not attempted and
    /// stays pending. The user can wait, or call
    /// [`SaveRelaySession::retry_pending_push_anyway`] to push regardless.
    HeldElsewhere {
        device: String,
        since: String,
    },
    Conflict {
        action: RelayAction,
        local: Option<String>,
        remote: Option<String>,
        baseline: Option<String>,
        local_backup: Option<SnapshotRecovery>,
    },
}

/// Outcome of [`SaveRelaySession::resolve_conflict`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolutionOutcome {
    KeptLocal {
        revision: String,
        /// Relay history entry that preserves the replaced server save.
        relay_backup: Option<String>,
    },
    KeptRemote {
        revision: String,
        local_backup: Option<SnapshotRecovery>,
        /// Relay history entry that preserves the replaced local save.
        relay_backup: Option<String>,
    },
    /// Keeping the server save was refused because another device now holds
    /// it. Nothing was pulled. The user can wait, or call
    /// [`SaveRelaySession::resolve_conflict_anyway`] to go on regardless.
    HeldElsewhere { device: String, since: String },
}

/// Errors returned by [`SaveRelaySession`].
#[derive(Debug)]
pub enum SessionError<E = Infallible> {
    InvalidPath {
        path: PathBuf,
        reason: &'static str,
    },
    ForbiddenScopeEntry {
        path: String,
        category: ForbiddenCategory,
    },
    Backup(BackupError),
    Backend(E),
    PullFailed {
        error: E,
        recovery: Option<SnapshotRecovery>,
    },
}

impl<E: fmt::Debug> fmt::Display for SessionError<E> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath { path, reason } => {
                write!(f, "invalid session path {}: {reason}", path.display())
            }
            Self::ForbiddenScopeEntry { path, category } => {
                write!(f, "forbidden {category:?} entry in save scope: {path}")
            }
            Self::Backup(err) => write!(f, "snapshot backup/restore error: {err}"),
            Self::Backend(err) => write!(f, "relay backend error: {err:?}"),
            Self::PullFailed { error, .. } => {
                write!(f, "relay pull failed (local backup retained): {error:?}")
            }
        }
    }
}

impl<E: fmt::Debug> std::error::Error for SessionError<E> {}

impl<E> From<BackupError> for SessionError<E> {
    fn from(err: BackupError) -> Self {
        Self::Backup(err)
    }
}

/// Orchestrates save-relay lifecycle steps for one launcher-owned save root.
#[derive(Clone, Debug)]
pub struct SaveRelaySession {
    save_dir: PathBuf,
    backup_root: PathBuf,
    limits: BackupLimits,
    state: RelaySessionState,
}

impl SaveRelaySession {
    /// Create a new session orchestrator with default (fresh) state.
    pub fn new(
        save_dir: PathBuf,
        backup_root: PathBuf,
        limits: BackupLimits,
    ) -> Result<Self, SessionError> {
        Self::with_state(save_dir, backup_root, limits, RelaySessionState::default())
    }

    /// Create a session orchestrator resuming previously persisted state.
    pub fn with_state(
        save_dir: PathBuf,
        backup_root: PathBuf,
        limits: BackupLimits,
        state: RelaySessionState,
    ) -> Result<Self, SessionError> {
        validate_dir_path(&save_dir)?;
        validate_dir_path(&backup_root)?;
        if save_dir.starts_with(&backup_root) || backup_root.starts_with(&save_dir) {
            return Err(SessionError::InvalidPath {
                path: save_dir,
                reason: "save_dir and backup_root must not overlap",
            });
        }
        Ok(Self {
            save_dir,
            backup_root,
            limits,
            state,
        })
    }

    /// Current durable session state.
    pub fn state(&self) -> &RelaySessionState {
        &self.state
    }

    /// Restore a previously captured [`SnapshotRecovery`] into an empty directory.
    pub fn restore_recovery(
        &self,
        recovery: &SnapshotRecovery,
        dest_empty_dir: &Path,
    ) -> Result<Receipt, BackupError> {
        restore(&recovery.backup_root, dest_empty_dir, &self.limits)
    }

    /// Pre-launch lifecycle step: validates save scope, preserves any dirty
    /// state from a prior crash, observes local/remote revisions, and either
    /// pulls remote updates (after verified local backup), pushes pending local
    /// saves, defers offline, or surfaces a conflict without overwriting.
    pub fn pre_launch<B: RelayBackend>(
        &mut self,
        backend: &mut B,
    ) -> Result<PreLaunchOutcome, SessionError<B::Error>> {
        self.pre_launch_with(backend, false)
    }

    /// Like [`pre_launch`](Self::pre_launch), but the user chose not to wait:
    /// a pull that would be refused because another device holds the save is
    /// made anyway, after the usual verified local backup.
    pub fn pre_launch_anyway<B: RelayBackend>(
        &mut self,
        backend: &mut B,
    ) -> Result<PreLaunchOutcome, SessionError<B::Error>> {
        self.pre_launch_with(backend, true)
    }

    fn pre_launch_with<B: RelayBackend>(
        &mut self,
        backend: &mut B,
        anyway: bool,
    ) -> Result<PreLaunchOutcome, SessionError<B::Error>> {
        self.validate_scope()?;

        let local = backend
            .observe_local(&self.save_dir)
            .map_err(SessionError::Backend)?;
        let remote = backend.observe_remote().map_err(SessionError::Backend)?;
        let decision = decide(
            local.as_deref(),
            remote.revision.as_deref(),
            self.state.baseline.as_deref(),
            remote.online,
        );

        // The relay decides Held before any sync decision for a launch, so
        // another device's mark blocks every online launch (clean, push, pull
        // or conflict) until the user waits or chooses to go on anyway.
        // Nothing is transferred here and the session stays dirty, so no crash
        // backup is taken: a retry loop must not write one snapshot per try.
        if remote.online && !anyway {
            if let Some(held) = remote.held.clone() {
                return Ok(PreLaunchOutcome::HeldElsewhere {
                    device: held.device,
                    since: held.since,
                    crash_backup: None,
                });
            }
        }

        let crash_backup = if self.state.dirty_session {
            self.backup_if_present()?
        } else {
            None
        };

        match decision.action {
            RelayAction::DeferOffline => {
                self.state.dirty_session = true;
                Ok(PreLaunchOutcome::LaunchOffline {
                    local_present: local.is_some(),
                    crash_backup,
                })
            }
            RelayAction::NothingToSync => {
                self.state.dirty_session = true;
                Ok(PreLaunchOutcome::LaunchClean {
                    synced_revision: None,
                    crash_backup,
                })
            }
            RelayAction::AlreadyAgreed => {
                self.state.baseline = decision.baseline.map(str::to_owned);
                self.state.pending_push = false;
                self.state.dirty_session = true;
                Ok(PreLaunchOutcome::LaunchClean {
                    synced_revision: self.state.baseline.clone(),
                    crash_backup,
                })
            }
            RelayAction::SuggestTransfer { from: Side::Remote } => {
                let mode = if remote.held.is_some() {
                    TransferMode::Anyway
                } else {
                    TransferMode::Auto
                };
                let (transfer, pre_pull_backup) = self.pull_with_backup(backend, mode)?;
                self.validate_scope()?;
                self.state.baseline = Some(transfer.revision.clone());
                self.state.pending_push = false;
                self.state.dirty_session = true;
                Ok(PreLaunchOutcome::PulledAndLaunch {
                    revision: transfer.revision,
                    pre_pull_backup,
                    crash_backup,
                })
            }
            RelayAction::SuggestTransfer { from: Side::Local } => {
                // The go-anyway choice must reach the relay on a push too, or
                // a held save refuses it (exit 6).
                let mode = if remote.held.is_some() {
                    TransferMode::Anyway
                } else {
                    TransferMode::Auto
                };
                match backend.push(&self.save_dir, mode) {
                    Ok(transfer) => {
                        self.state.baseline = Some(transfer.revision.clone());
                        self.state.pending_push = false;
                        self.state.dirty_session = true;
                        Ok(PreLaunchOutcome::PushedLocalAndLaunch {
                            revision: transfer.revision,
                            crash_backup,
                        })
                    }
                    Err(_) => {
                        self.state.pending_push = true;
                        self.state.dirty_session = true;
                        Ok(PreLaunchOutcome::LaunchWithPendingPush { crash_backup })
                    }
                }
            }
            action @ (RelayAction::ResolveConflict
            | RelayAction::ResolveMissingSide { .. }
            | RelayAction::ResolveBothMissing) => {
                let local_backup = if crash_backup.is_some() {
                    crash_backup.clone()
                } else {
                    self.backup_if_present()?
                };
                Ok(PreLaunchOutcome::Conflict {
                    action,
                    local,
                    remote: remote.revision,
                    baseline: self.state.baseline.clone(),
                    local_backup,
                    crash_backup,
                })
            }
        }
    }

    /// Post-exit lifecycle step: gates remote push on `exit_clean`.
    ///
    /// On unclean exit (`!exit_clean`), preserves a verified local backup, keeps
    /// `dirty_session = true`, and never pushes to the remote relay.
    pub fn finish_session<B: RelayBackend>(
        &mut self,
        backend: &mut B,
        exit_clean: bool,
    ) -> Result<PostExitOutcome, SessionError<B::Error>> {
        self.finish_session_with(backend, exit_clean, false)
    }

    /// Like [`finish_session`](Self::finish_session), but the user chose to go
    /// on although another device holds the save: the push carries `--anyway`.
    pub fn finish_session_anyway<B: RelayBackend>(
        &mut self,
        backend: &mut B,
        exit_clean: bool,
    ) -> Result<PostExitOutcome, SessionError<B::Error>> {
        self.finish_session_with(backend, exit_clean, true)
    }

    fn finish_session_with<B: RelayBackend>(
        &mut self,
        backend: &mut B,
        exit_clean: bool,
        anyway: bool,
    ) -> Result<PostExitOutcome, SessionError<B::Error>> {
        self.validate_scope()?;

        if !exit_clean {
            let backup = self.backup_if_present()?;
            self.state.dirty_session = true;
            if self.save_dir.exists() {
                self.state.pending_push = true;
            }
            return Ok(PostExitOutcome::CrashPreserved { backup });
        }

        self.state.dirty_session = false;
        let local = backend
            .observe_local(&self.save_dir)
            .map_err(SessionError::Backend)?;
        let remote = backend.observe_remote().map_err(SessionError::Backend)?;
        let decision = decide(
            local.as_deref(),
            remote.revision.as_deref(),
            self.state.baseline.as_deref(),
            remote.online,
        );

        match decision.action {
            RelayAction::DeferOffline => {
                self.state.pending_push = true;
                Ok(PostExitOutcome::DeferredOffline)
            }
            RelayAction::NothingToSync | RelayAction::AlreadyAgreed => {
                self.state.baseline = decision.baseline.map(str::to_owned);
                self.state.pending_push = false;
                Ok(PostExitOutcome::NoChanges {
                    baseline: self.state.baseline.clone(),
                })
            }
            RelayAction::SuggestTransfer { from: Side::Local } => {
                let mode = match (remote.held, anyway) {
                    (Some(held), false) => {
                        // The relay would refuse this push (exit 6): say why
                        // instead of reporting a generic network failure.
                        self.state.pending_push = true;
                        return Ok(PostExitOutcome::HeldElsewhere {
                            device: held.device,
                            since: held.since,
                        });
                    }
                    (Some(_), true) => TransferMode::Anyway,
                    (None, _) => TransferMode::Auto,
                };
                match backend.push(&self.save_dir, mode) {
                    Ok(transfer) => {
                        self.state.baseline = Some(transfer.revision.clone());
                        self.state.pending_push = false;
                        Ok(PostExitOutcome::Pushed {
                            revision: transfer.revision,
                        })
                    }
                    Err(_) => {
                        self.state.pending_push = true;
                        Ok(PostExitOutcome::PushFailedDeferred)
                    }
                }
            }
            action @ (RelayAction::SuggestTransfer { from: Side::Remote }
            | RelayAction::ResolveConflict
            | RelayAction::ResolveMissingSide { .. }
            | RelayAction::ResolveBothMissing) => {
                let local_backup = self.backup_if_present()?;
                self.state.pending_push = true;
                Ok(PostExitOutcome::Conflict {
                    action,
                    local,
                    remote: remote.revision,
                    baseline: self.state.baseline.clone(),
                    local_backup,
                })
            }
        }
    }

    /// Retry a previously deferred push when connectivity may have returned.
    pub fn retry_pending_push<B: RelayBackend>(
        &mut self,
        backend: &mut B,
    ) -> Result<RetryOutcome, SessionError<B::Error>> {
        self.retry_pending_push_with(backend, false)
    }

    /// Like [`retry_pending_push`](Self::retry_pending_push), but the user
    /// chose to go on although another device holds the save.
    pub fn retry_pending_push_anyway<B: RelayBackend>(
        &mut self,
        backend: &mut B,
    ) -> Result<RetryOutcome, SessionError<B::Error>> {
        self.retry_pending_push_with(backend, true)
    }

    fn retry_pending_push_with<B: RelayBackend>(
        &mut self,
        backend: &mut B,
        anyway: bool,
    ) -> Result<RetryOutcome, SessionError<B::Error>> {
        if !self.state.pending_push {
            return Ok(RetryOutcome::NothingPending);
        }
        if self.state.dirty_session {
            return Ok(RetryOutcome::DeferredDirtySession);
        }
        self.validate_scope()?;

        let local = backend
            .observe_local(&self.save_dir)
            .map_err(SessionError::Backend)?;
        let remote = backend.observe_remote().map_err(SessionError::Backend)?;
        let decision = decide(
            local.as_deref(),
            remote.revision.as_deref(),
            self.state.baseline.as_deref(),
            remote.online,
        );

        match decision.action {
            RelayAction::DeferOffline => Ok(RetryOutcome::StillOffline),
            RelayAction::NothingToSync | RelayAction::AlreadyAgreed => {
                self.state.baseline = decision.baseline.map(str::to_owned);
                self.state.pending_push = false;
                self.state.dirty_session = false;
                Ok(RetryOutcome::AlreadySynced {
                    baseline: self.state.baseline.clone(),
                })
            }
            RelayAction::SuggestTransfer { from: Side::Local } => {
                let mode = match (remote.held, anyway) {
                    (Some(held), false) => {
                        return Ok(RetryOutcome::HeldElsewhere {
                            device: held.device,
                            since: held.since,
                        });
                    }
                    (Some(_), true) => TransferMode::Anyway,
                    (None, _) => TransferMode::Auto,
                };
                match backend.push(&self.save_dir, mode) {
                    Ok(transfer) => {
                        self.state.baseline = Some(transfer.revision.clone());
                        self.state.pending_push = false;
                        self.state.dirty_session = false;
                        Ok(RetryOutcome::Pushed {
                            revision: transfer.revision,
                        })
                    }
                    Err(_) => Ok(RetryOutcome::PushFailedDeferred),
                }
            }
            action @ (RelayAction::SuggestTransfer { from: Side::Remote }
            | RelayAction::ResolveConflict
            | RelayAction::ResolveMissingSide { .. }
            | RelayAction::ResolveBothMissing) => {
                let local_backup = self.backup_if_present()?;
                Ok(RetryOutcome::Conflict {
                    action,
                    local,
                    remote: remote.revision,
                    baseline: self.state.baseline.clone(),
                    local_backup,
                })
            }
        }
    }

    /// Explicitly resolve a conflict by keeping either local or remote saves.
    ///
    /// `KeepRemote` always takes a verified local backup first so the losing
    /// local save is preserved in `backup_root`.
    ///
    /// If another device holds the save, either choice transfers nothing and
    /// returns [`ResolutionOutcome::HeldElsewhere`]: choosing which side wins
    /// is not consent to override a hold. Use
    /// [`SaveRelaySession::resolve_conflict_anyway`] after the user opts in.
    pub fn resolve_conflict<B: RelayBackend>(
        &mut self,
        backend: &mut B,
        resolution: ConflictResolution,
    ) -> Result<ResolutionOutcome, SessionError<B::Error>> {
        self.resolve_conflict_with(backend, resolution, false)
    }

    /// Like [`SaveRelaySession::resolve_conflict`], but the user has chosen to
    /// go on even if another device holds the save (`--anyway`).
    pub fn resolve_conflict_anyway<B: RelayBackend>(
        &mut self,
        backend: &mut B,
        resolution: ConflictResolution,
    ) -> Result<ResolutionOutcome, SessionError<B::Error>> {
        self.resolve_conflict_with(backend, resolution, true)
    }

    fn resolve_conflict_with<B: RelayBackend>(
        &mut self,
        backend: &mut B,
        resolution: ConflictResolution,
        anyway: bool,
    ) -> Result<ResolutionOutcome, SessionError<B::Error>> {
        self.validate_scope()?;
        match resolution {
            ConflictResolution::KeepLocal => {
                // Same rule as KeepRemote: a held save refuses a bare
                // `--resolve`, and picking a side is not consent to override
                // the hold.
                let held = backend
                    .observe_remote()
                    .map_err(SessionError::Backend)?
                    .held;
                let mode = match held {
                    Some(held) if !anyway => {
                        return Ok(ResolutionOutcome::HeldElsewhere {
                            device: held.device,
                            since: held.since,
                        });
                    }
                    Some(_) => TransferMode::KeepLocalAnyway,
                    None => TransferMode::KeepLocal,
                };
                let transfer = backend
                    .push(&self.save_dir, mode)
                    .map_err(SessionError::Backend)?;
                self.state.baseline = Some(transfer.revision.clone());
                self.state.pending_push = false;
                self.state.dirty_session = false;
                Ok(ResolutionOutcome::KeptLocal {
                    revision: transfer.revision,
                    relay_backup: transfer.backup,
                })
            }
            ConflictResolution::KeepRemote => {
                // A held save refuses a bare `--resolve`; only pass
                // `--anyway` when the user explicitly opted in.
                let held = backend
                    .observe_remote()
                    .map_err(SessionError::Backend)?
                    .held;
                let mode = match held {
                    Some(held) if !anyway => {
                        return Ok(ResolutionOutcome::HeldElsewhere {
                            device: held.device,
                            since: held.since,
                        });
                    }
                    Some(_) => TransferMode::KeepServerAnyway,
                    None => TransferMode::KeepServer,
                };
                let (transfer, local_backup) = self.pull_with_backup(backend, mode)?;
                self.validate_scope()?;
                self.state.baseline = Some(transfer.revision.clone());
                self.state.pending_push = false;
                self.state.dirty_session = false;
                Ok(ResolutionOutcome::KeptRemote {
                    revision: transfer.revision,
                    local_backup,
                    relay_backup: transfer.backup,
                })
            }
        }
    }

    fn pull_with_backup<B: RelayBackend>(
        &self,
        backend: &mut B,
        mode: TransferMode,
    ) -> Result<(TransferResult, Option<SnapshotRecovery>), SessionError<B::Error>> {
        if self.save_dir.exists() {
            fs::create_dir_all(&self.backup_root).map_err(BackupError::Io)?;
            match run_after_verified_backup(&self.save_dir, &self.backup_root, &self.limits, || {
                backend.pull(&self.save_dir, mode)
            }) {
                Ok(success) => Ok((
                    success.value,
                    Some(SnapshotRecovery {
                        backup_root: success.backup_root,
                        receipt: success.receipt,
                    }),
                )),
                Err(UpdateError::Backup(err)) => Err(SessionError::Backup(err)),
                Err(UpdateError::Update {
                    backup_root,
                    receipt,
                    error,
                }) => Err(SessionError::PullFailed {
                    error,
                    recovery: Some(SnapshotRecovery {
                        backup_root,
                        receipt,
                    }),
                }),
            }
        } else {
            fs::create_dir_all(&self.save_dir).map_err(BackupError::Io)?;
            let transfer =
                backend
                    .pull(&self.save_dir, mode)
                    .map_err(|error| SessionError::PullFailed {
                        error,
                        recovery: None,
                    })?;
            Ok((transfer, None))
        }
    }

    fn backup_if_present<E>(&self) -> Result<Option<SnapshotRecovery>, SessionError<E>> {
        if !self.save_dir.exists() {
            return Ok(None);
        }
        fs::create_dir_all(&self.backup_root).map_err(BackupError::Io)?;
        match run_after_verified_backup(&self.save_dir, &self.backup_root, &self.limits, || {
            Ok::<(), Infallible>(())
        }) {
            Ok(success) => Ok(Some(SnapshotRecovery {
                backup_root: success.backup_root,
                receipt: success.receipt,
            })),
            Err(UpdateError::Backup(err)) => Err(SessionError::Backup(err)),
            Err(UpdateError::Update { .. }) => unreachable!("infallible closure"),
        }
    }

    fn validate_scope<E>(&self) -> Result<(), SessionError<E>> {
        if let Some(name) = self.save_dir.file_name().and_then(|n| n.to_str()) {
            if let Some(category) = classify_forbidden_name(name) {
                return Err(SessionError::ForbiddenScopeEntry {
                    path: self.save_dir.display().to_string(),
                    category,
                });
            }
        }
        if !self.save_dir.exists() {
            return Ok(());
        }
        let mut entries_seen = 0usize;
        scan_forbidden_entries(
            &self.save_dir,
            &self.save_dir,
            1,
            &self.limits,
            &mut entries_seen,
        )
    }
}

fn validate_dir_path<E>(path: &Path) -> Result<(), SessionError<E>> {
    if path.as_os_str().is_empty() {
        return Err(SessionError::InvalidPath {
            path: path.to_path_buf(),
            reason: "path must not be empty",
        });
    }
    if !path.is_absolute() {
        return Err(SessionError::InvalidPath {
            path: path.to_path_buf(),
            reason: "path must be absolute",
        });
    }
    if path.components().any(|c| c == Component::ParentDir) {
        return Err(SessionError::InvalidPath {
            path: path.to_path_buf(),
            reason: "path must not contain `..`",
        });
    }
    Ok(())
}

fn scan_forbidden_entries<E>(
    root: &Path,
    dir: &Path,
    depth: usize,
    limits: &BackupLimits,
    entries_seen: &mut usize,
) -> Result<(), SessionError<E>> {
    if depth > limits.max_depth {
        return Err(SessionError::Backup(BackupError::LimitExceeded {
            what: "max_depth",
            path: dir.display().to_string(),
        }));
    }
    let read_dir = fs::read_dir(dir).map_err(BackupError::Io)?;
    for entry in read_dir {
        *entries_seen = entries_seen.saturating_add(1);
        if *entries_seen > limits.max_entries {
            return Err(SessionError::Backup(BackupError::LimitExceeded {
                what: "max_entries",
                path: dir.display().to_string(),
            }));
        }
        let entry = entry.map_err(BackupError::Io)?;
        let file_name = entry.file_name();
        if let Some(name) = file_name.to_str() {
            if let Some(category) = classify_forbidden_name(name) {
                let rel = entry
                    .path()
                    .strip_prefix(root)
                    .unwrap_or(&entry.path())
                    .display()
                    .to_string();
                return Err(SessionError::ForbiddenScopeEntry {
                    path: rel,
                    category,
                });
            }
        }
        let meta = entry.metadata().map_err(BackupError::Io)?;
        if meta.is_dir() {
            scan_forbidden_entries(root, &entry.path(), depth + 1, limits, entries_seen)?;
        }
    }
    Ok(())
}

fn classify_forbidden_name(name: &str) -> Option<ForbiddenCategory> {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with(".save-relay-") {
        return Some(ForbiddenCategory::ReservedRelayMetadata);
    }
    if matches!(
        lower.as_str(),
        "cache" | "caches" | "shader_cache" | "shadercache" | "shader-cache" | "mesa_shader_cache"
    ) {
        return Some(ForbiddenCategory::Cache);
    }
    if matches!(lower.as_str(), "key" | "keys" | "prod.keys" | "title.keys")
        || lower.ends_with(".key")
        || lower.ends_with(".keys")
    {
        return Some(ForbiddenCategory::Keys);
    }
    if matches!(
        lower.as_str(),
        "game_library"
            | "game_libraries"
            | "games"
            | "library"
            | "libraries"
            | "libs"
            | "rom"
            | "roms"
    ) {
        return Some(ForbiddenCategory::GameLibrary);
    }
    None
}
