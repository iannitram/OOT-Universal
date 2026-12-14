//! Bounded durable storage for the relay lifecycle state.
//!
//! The caller supplies a trusted state file outside the actual save directory.
//! Atomic replacement syncs the file before rename. On Unix it also syncs the
//! parent directory; failure at that final step reports that publication already
//! happened but its directory entry durability could not be confirmed.

use crate::{
    lock::SaveRootLock, BackupLimits, PostExitOutcome, PreLaunchOutcome, RelayBackend,
    RelaySessionState, ResolutionOutcome, RetryOutcome, SaveRelaySession, SessionError,
};
use serde::{Deserialize, Serialize};
use std::{
    fmt, fs,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

pub const SESSION_SCHEMA_VERSION: u32 = 1;
pub const MAX_SESSION_STORE_BYTES: usize = 4096;
pub const MAX_REVISION_BYTES: usize = 256;
const CREATE_ATTEMPTS: usize = 128;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const STORED_FIELDS: &[&str] = &[
    "schema_version",
    "baseline",
    "pending_push",
    "dirty_session",
];

#[derive(Debug)]
pub enum StoreError {
    Io(io::Error),
    Codec(CodecError),
    InvalidPath(&'static str),
    PublishedButDirectorySyncFailed(io::Error),
}

impl fmt::Display for StoreError {
    /// Formats a human-readable session store I/O, codec, path, or durability error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "session store I/O error: {error}"),
            Self::Codec(error) => error.fmt(f),
            Self::InvalidPath(reason) => write!(f, "invalid session store path: {reason}"),
            Self::PublishedButDirectorySyncFailed(error) => write!(
                f,
                "session state was published but parent directory sync failed: {error}"
            ),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<io::Error> for StoreError {
    /// Wraps an OS I/O error in `StoreError::Io`.
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<CodecError> for StoreError {
    /// Wraps a `CodecError` in `StoreError::Codec`.
    fn from(error: CodecError) -> Self {
        Self::Codec(error)
    }
}

#[derive(Debug)]
pub enum CodecError {
    TooLarge { limit: usize },
    Json(serde_json::Error),
    UnsupportedVersion(u32),
    RevisionTooLong,
    InvalidRecord,
}

impl fmt::Display for CodecError {
    /// Formats a human-readable session-state JSON encoding/decoding error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { limit } => write!(f, "session state exceeds {limit} bytes"),
            Self::Json(error) => write!(f, "invalid session state JSON: {error}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported session state schema version {version}")
            }
            Self::RevisionTooLong => {
                write!(f, "session revision exceeds {MAX_REVISION_BYTES} bytes")
            }
            Self::InvalidRecord => write!(f, "session state must be a JSON object"),
        }
    }
}

impl std::error::Error for CodecError {}

#[derive(Serialize)]
struct StoredState {
    schema_version: u32,
    baseline: Option<String>,
    pending_push: bool,
    dirty_session: bool,
}

struct StoredStateInput {
    schema_version: u32,
    baseline: Option<String>,
    pending_push: bool,
    dirty_session: bool,
}

impl<'de> Deserialize<'de> for StoredStateInput {
    /// Strictly deserializes a session-state JSON object, rejecting missing, unknown, or
    /// duplicate keys.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StateVisitor;

        impl<'de> serde::de::Visitor<'de> for StateVisitor {
            type Value = StoredStateInput;

            /// Describes the expected JSON object shape for serde error messages.
            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a session state JSON object")
            }

            /// Parses map entries while forbidding duplicate or unknown fields.
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Self::Value, A::Error> {
                let mut schema_version = None;
                let mut baseline = None;
                let mut saw_baseline = false;
                let mut pending_push = None;
                let mut dirty_session = None;
                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "schema_version" => {
                            if schema_version.is_some() {
                                return Err(serde::de::Error::duplicate_field("schema_version"));
                            }
                            schema_version = Some(map.next_value()?);
                        }
                        "baseline" => {
                            if saw_baseline {
                                return Err(serde::de::Error::duplicate_field("baseline"));
                            }
                            saw_baseline = true;
                            baseline = Some(map.next_value::<Option<String>>()?);
                        }
                        "pending_push" => {
                            if pending_push.is_some() {
                                return Err(serde::de::Error::duplicate_field("pending_push"));
                            }
                            pending_push = Some(map.next_value()?);
                        }
                        "dirty_session" => {
                            if dirty_session.is_some() {
                                return Err(serde::de::Error::duplicate_field("dirty_session"));
                            }
                            dirty_session = Some(map.next_value()?);
                        }
                        _ => return Err(serde::de::Error::unknown_field(&key, STORED_FIELDS)),
                    }
                }
                Ok(StoredStateInput {
                    schema_version: schema_version
                        .ok_or_else(|| serde::de::Error::missing_field("schema_version"))?,
                    baseline: if saw_baseline {
                        baseline.ok_or_else(|| serde::de::Error::missing_field("baseline"))?
                    } else {
                        return Err(serde::de::Error::missing_field("baseline"));
                    },
                    pending_push: pending_push
                        .ok_or_else(|| serde::de::Error::missing_field("pending_push"))?,
                    dirty_session: dirty_session
                        .ok_or_else(|| serde::de::Error::missing_field("dirty_session"))?,
                })
            }

            /// Rejects JSON arrays with a type mismatch against the expected object.
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                _sequence: A,
            ) -> Result<Self::Value, A::Error> {
                Err(serde::de::Error::invalid_type(
                    serde::de::Unexpected::Seq,
                    &"a session state JSON object",
                ))
            }
        }

        deserializer.deserialize_map(StateVisitor)
    }
}

/// Encode the versioned JSON representation, with all bounds checked first.
pub fn encode(state: &RelaySessionState) -> Result<Vec<u8>, CodecError> {
    validate_state(state)?;
    let bytes = serde_json::to_vec(&StoredState {
        schema_version: SESSION_SCHEMA_VERSION,
        baseline: state.baseline.clone(),
        pending_push: state.pending_push,
        dirty_session: state.dirty_session,
    })
    .map_err(CodecError::Json)?;
    if bytes.len() > MAX_SESSION_STORE_BYTES {
        return Err(CodecError::TooLarge {
            limit: MAX_SESSION_STORE_BYTES,
        });
    }
    Ok(bytes)
}

/// Decode strictly. Duplicate, missing, unknown, malformed, oversized and
/// unsupported-version records are errors and never imply a reset to defaults.
pub fn decode(bytes: &[u8]) -> Result<RelaySessionState, CodecError> {
    if bytes.len() > MAX_SESSION_STORE_BYTES {
        return Err(CodecError::TooLarge {
            limit: MAX_SESSION_STORE_BYTES,
        });
    }
    let shape: serde_json::Value = serde_json::from_slice(bytes).map_err(CodecError::Json)?;
    if !shape.is_object() {
        return Err(CodecError::InvalidRecord);
    }
    let stored: StoredStateInput = serde_json::from_slice(bytes).map_err(CodecError::Json)?;
    if stored.schema_version != SESSION_SCHEMA_VERSION {
        return Err(CodecError::UnsupportedVersion(stored.schema_version));
    }
    let state = RelaySessionState {
        baseline: stored.baseline,
        pending_push: stored.pending_push,
        dirty_session: stored.dirty_session,
    };
    validate_state(&state)?;
    Ok(state)
}

/// Validates session state field bounds (revision length <= `MAX_REVISION_BYTES`).
fn validate_state(state: &RelaySessionState) -> Result<(), CodecError> {
    if state
        .baseline
        .as_ref()
        .is_some_and(|revision| revision.len() > MAX_REVISION_BYTES)
    {
        return Err(CodecError::RevisionTooLong);
    }
    Ok(())
}

/// Read a state file, treating only a genuinely missing leaf as fresh state.
/// No directory or file is created by this operation.
pub fn read(path: impl AsRef<Path>) -> Result<RelaySessionState, StoreError> {
    let path = path.as_ref();
    match fs::symlink_metadata(path) {
        Ok(metadata) => require_regular(&metadata)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            ensure_missing_leaf(path)?;
            return Ok(RelaySessionState::default());
        }
        Err(error) => return Err(StoreError::Io(error)),
    }
    let file = File::open(path)?;
    require_regular(&file.metadata()?)?;
    let mut bytes = Vec::with_capacity(MAX_SESSION_STORE_BYTES + 1);
    file.take((MAX_SESSION_STORE_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    Ok(decode(&bytes)?)
}

/// Atomically publish state through a fresh exclusive sibling temporary.
/// Parent directories are deliberately not created: the configured location
/// must already be trusted and available.
pub fn write_atomic(path: impl AsRef<Path>, state: &RelaySessionState) -> Result<(), StoreError> {
    let path = path.as_ref();
    let bytes = encode(state)?;
    write_encoded_atomic(path, &bytes, |temporary, target| {
        fs::rename(temporary, target)
    })
}

/// Writes `bytes` to an exclusive sibling temp file, fsyncs it, runs `publish` (rename), and
/// fsyncs the parent directory on Unix.
fn write_encoded_atomic(
    path: &Path,
    bytes: &[u8],
    publish: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> Result<(), StoreError> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let name = path
        .file_name()
        .ok_or(StoreError::InvalidPath("state path has no file name"))?;
    let parent_metadata = fs::symlink_metadata(parent)?;
    if !parent_metadata.is_dir() {
        return Err(StoreError::InvalidPath("state parent is not a directory"));
    }
    reject_nonregular_existing(path)?;

    let (temporary_path, mut temporary) = create_temporary(parent, name)?;
    let result = temporary
        .write_all(bytes)
        .and_then(|()| temporary.sync_all());
    drop(temporary);
    if let Err(error) = result {
        let _ = fs::remove_file(&temporary_path);
        return Err(StoreError::Io(error));
    }
    if let Err(error) = publish(&temporary_path, path) {
        let _ = fs::remove_file(&temporary_path);
        return Err(StoreError::Io(error));
    }

    #[cfg(unix)]
    if let Err(error) = File::open(parent).and_then(|directory| directory.sync_all()) {
        return Err(StoreError::PublishedButDirectorySyncFailed(error));
    }
    Ok(())
}

/// Ensures an existing state file metadata entry refers to a regular file (not a symlink/dir).
fn require_regular(metadata: &fs::Metadata) -> Result<(), StoreError> {
    if metadata.is_file() {
        Ok(())
    } else {
        Err(StoreError::InvalidPath(
            "state target is not a regular file",
        ))
    }
}

/// Checks that `path` is either a regular file or a missing leaf under a directory ancestor.
fn reject_nonregular_existing(path: &Path) -> Result<(), StoreError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => require_regular(&metadata),
        Err(error) if error.kind() == io::ErrorKind::NotFound => ensure_missing_leaf(path),
        Err(error) => Err(StoreError::Io(error)),
    }
}

/// Walks ancestors upward to confirm a missing state path sits beneath an existing directory.
fn ensure_missing_leaf(path: &Path) -> Result<(), StoreError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        for ancestor in parent.ancestors() {
            match fs::symlink_metadata(ancestor) {
                Ok(metadata) if metadata.is_dir() => return Ok(()),
                Ok(_) => return Err(StoreError::InvalidPath("state parent is not a directory")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(StoreError::Io(error)),
            }
        }
    }
    Ok(())
}

/// Exclusively creates (`create_new`, `0o600` on Unix) a temporary session staging file in
/// `parent`.
fn create_temporary(parent: &Path, name: &std::ffi::OsStr) -> io::Result<(PathBuf, File)> {
    for _ in 0..CREATE_ATTEMPTS {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temporary_name = format!(".oot-session.{}.{}.tmp", std::process::id(), sequence);
        if name.to_string_lossy().eq_ignore_ascii_case(&temporary_name) {
            continue;
        }
        let path = parent.join(temporary_name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique session staging file",
    ))
}

/// Owns the existing lifecycle and persists each successful state transition.
/// Any backend or persistence error poisons this instance: its in-memory state
/// may differ from durable state, and no later lifecycle operation may run.
/// Drop it and reopen from disk to resume conservative recovery.
pub struct PersistedSaveRelaySession {
    inner: SaveRelaySession,
    state_path: PathBuf,
    recovery_required: bool,
    // Held for the wrapper's whole life: released on drop, after the last write.
    _lock: Option<SaveRootLock>,
}

#[derive(Debug)]
pub enum PersistedSessionError<E = std::convert::Infallible> {
    Session(SessionError<E>),
    Store(StoreError),
    RecoveryRequired,
}

impl<E: fmt::Debug> fmt::Display for PersistedSessionError<E> {
    /// Formats a human-readable persisted session, store, or poisoned-recovery error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Session(error) => error.fmt(f),
            Self::Store(error) => error.fmt(f),
            Self::RecoveryRequired => write!(
                f,
                "session state is uncertain; discard this instance and reopen from durable state"
            ),
        }
    }
}

impl<E: fmt::Debug> std::error::Error for PersistedSessionError<E> {}

impl PersistedSaveRelaySession {
    /// Load a strict persisted state (or fresh defaults if only the leaf is
    /// missing), then create the existing `with_state` lifecycle.
    pub fn open(
        save_dir: PathBuf,
        backup_root: PathBuf,
        state_path: PathBuf,
        limits: BackupLimits,
    ) -> Result<Self, StoreError> {
        validate_separate_path(&save_dir, &state_path)?;
        let existing_record = match fs::symlink_metadata(&state_path) {
            Ok(metadata) => {
                require_regular(&metadata)?;
                true
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                ensure_missing_leaf(&state_path)?;
                false
            }
            Err(error) => return Err(StoreError::Io(error)),
        };
        let state = read(&state_path)?;
        let inner = SaveRelaySession::with_state(save_dir, backup_root, limits, state)
            .map_err(|error| StoreError::Io(io::Error::new(io::ErrorKind::InvalidInput, error)))?;
        // Reopening a poisoned instance is the explicit recovery barrier. If a
        // previous rename was visible but its directory sync failed, publish
        // the record observed now and require a successful sync before the new
        // wrapper can run. A genuinely missing record stays write-free.
        if existing_record {
            write_atomic(&state_path, inner.state())?;
        }
        Ok(Self {
            inner,
            state_path,
            recovery_required: false,
            _lock: None,
        })
    }

    /// Like [`open`](Self::open), but takes ownership of the save-root lock so
    /// it is held from before the state is read until the wrapper is dropped.
    /// The lock must be for the same save directory. On any error it is
    /// released with the failed open.
    pub fn open_locked(
        lock: SaveRootLock,
        save_dir: PathBuf,
        backup_root: PathBuf,
        state_path: PathBuf,
        limits: BackupLimits,
    ) -> Result<Self, StoreError> {
        if normalize_for_compare(&save_dir)? != lock.save_dir() {
            return Err(StoreError::InvalidPath(
                "lock was taken for a different save directory",
            ));
        }
        // The state file must sit beside the lock file and be a different
        // file: the atomic rename that publishes state would otherwise swap
        // the locked inode for an unlocked one.
        let state_parent = state_path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let state_leaf = state_path
            .file_name()
            .ok_or(StoreError::InvalidPath("state path has no file name"))?;
        let state_resolved = fs::canonicalize(state_parent)?.join(state_leaf);
        if state_resolved == lock.lock_path()
            || state_resolved.parent() != lock.lock_path().parent()
        {
            return Err(StoreError::InvalidPath(
                "state file must be a different file in the lock file's directory",
            ));
        }
        let mut session = Self::open(save_dir, backup_root, state_path, limits)?;
        session._lock = Some(lock);
        Ok(session)
    }

    /// Current in-memory lifecycle state. If [`recovery_required`](Self::recovery_required)
    /// is true, the state may differ from the durable record and must not be used
    /// to authorize further lifecycle work.
    pub fn state(&self) -> &RelaySessionState {
        self.inner.state()
    }

    /// Returns `true` if a prior lifecycle or persistence failure poisoned this instance.
    pub fn recovery_required(&self) -> bool {
        self.recovery_required
    }

    /// Returns the held save-root lock when opened via [`Self::open_locked`].
    pub fn lock(&self) -> Option<&SaveRootLock> {
        self._lock.as_ref()
    }

    /// Runs [`SaveRelaySession::pre_launch`] and atomically persists the resulting state.
    pub fn pre_launch<B: RelayBackend>(
        &mut self,
        backend: &mut B,
    ) -> Result<PreLaunchOutcome, PersistedSessionError<B::Error>> {
        self.ensure_healthy()?;
        let outcome = self.inner.pre_launch(backend);
        self.finish_transition(outcome)
    }

    /// Pre-launch after the user chose to pull although another device holds the save.
    pub fn pre_launch_anyway<B: RelayBackend>(
        &mut self,
        backend: &mut B,
    ) -> Result<PreLaunchOutcome, PersistedSessionError<B::Error>> {
        self.ensure_healthy()?;
        let outcome = self.inner.pre_launch_anyway(backend);
        self.finish_transition(outcome)
    }

    /// Runs [`SaveRelaySession::finish_session`] and atomically persists the resulting state.
    pub fn finish_session<B: RelayBackend>(
        &mut self,
        backend: &mut B,
        exit_clean: bool,
    ) -> Result<PostExitOutcome, PersistedSessionError<B::Error>> {
        self.ensure_healthy()?;
        let outcome = self.inner.finish_session(backend, exit_clean);
        self.finish_transition(outcome)
    }

    /// Ends a session whose game never started: clears the dirty flag without
    /// observing or pushing anything.
    pub fn abandon_launch<E>(&mut self) -> Result<(), PersistedSessionError<E>> {
        self.ensure_healthy()?;
        let outcome = self.inner.abandon_launch();
        self.finish_transition(outcome)
    }

    /// Runs [`SaveRelaySession::retry_pending_push`] and atomically persists the resulting state.
    pub fn retry_pending_push<B: RelayBackend>(
        &mut self,
        backend: &mut B,
    ) -> Result<RetryOutcome, PersistedSessionError<B::Error>> {
        self.ensure_healthy()?;
        let outcome = self.inner.retry_pending_push(backend);
        self.finish_transition(outcome)
    }

    /// Runs [`SaveRelaySession::resolve_conflict`] and atomically persists the resulting state.
    pub fn resolve_conflict<B: RelayBackend>(
        &mut self,
        backend: &mut B,
        resolution: crate::ConflictResolution,
    ) -> Result<ResolutionOutcome, PersistedSessionError<B::Error>> {
        self.ensure_healthy()?;
        let outcome = self.inner.resolve_conflict(backend, resolution);
        self.finish_transition(outcome)
    }

    /// Runs [`SaveRelaySession::resolve_conflict_anyway`] and atomically persists the resulting
    /// state.
    pub fn resolve_conflict_anyway<B: RelayBackend>(
        &mut self,
        backend: &mut B,
        resolution: crate::ConflictResolution,
    ) -> Result<ResolutionOutcome, PersistedSessionError<B::Error>> {
        self.ensure_healthy()?;
        let outcome = self.inner.resolve_conflict_anyway(backend, resolution);
        self.finish_transition(outcome)
    }

    /// Rejects operations once this instance has been poisoned by an earlier error.
    fn ensure_healthy<E>(&self) -> Result<(), PersistedSessionError<E>> {
        if self.recovery_required {
            Err(PersistedSessionError::RecoveryRequired)
        } else {
            Ok(())
        }
    }

    /// Persists the updated state after a transition, poisoning this instance on any failure.
    fn finish_transition<T, E>(
        &mut self,
        outcome: Result<T, SessionError<E>>,
    ) -> Result<T, PersistedSessionError<E>> {
        let value = match outcome {
            Ok(value) => value,
            Err(error) => {
                self.recovery_required = true;
                return Err(PersistedSessionError::Session(error));
            }
        };
        if let Err(error) = self.persist() {
            self.recovery_required = true;
            return Err(PersistedSessionError::Store(error));
        }
        Ok(value)
    }

    /// Writes the inner session state atomically to `self.state_path`.
    fn persist(&self) -> Result<(), StoreError> {
        write_atomic(&self.state_path, self.inner.state())
    }
}

/// Ensures `state_path` resolves outside and non-overlapping with `save_dir` and is not a
/// symlink or directory.
fn validate_separate_path(save_dir: &Path, state_path: &Path) -> Result<(), StoreError> {
    let save = normalize_for_compare(save_dir)?;
    let state_parent = state_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = fs::canonicalize(state_parent)?;
    let leaf = state_path
        .file_name()
        .ok_or(StoreError::InvalidPath("state path has no file name"))?;
    let state = parent.join(leaf);
    if state.starts_with(&save) || save.starts_with(&state) {
        return Err(StoreError::InvalidPath(
            "state file must be outside and non-overlapping with the save directory",
        ));
    }
    reject_nonregular_existing(state_path)?;
    Ok(())
}

/// Canonicalizes the longest existing prefix of `path` and reattaches missing trailing
/// components so non-existent paths can still be compared accurately across symlinks.
pub(crate) fn normalize_for_compare(path: &Path) -> Result<PathBuf, StoreError> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut normalized = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    let mut probe = normalized.clone();
    let mut missing_suffix = Vec::new();
    loop {
        match fs::symlink_metadata(&probe) {
            Ok(_) => {
                let mut resolved = fs::canonicalize(&probe)?;
                for component in missing_suffix.iter().rev() {
                    resolved.push(component);
                }
                return Ok(resolved);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let name = probe
                    .file_name()
                    .ok_or(StoreError::InvalidPath("path has no existing ancestor"))?
                    .to_os_string();
                missing_suffix.push(name);
                if !probe.pop() {
                    return Err(StoreError::InvalidPath("path has no existing ancestor"));
                }
            }
            Err(error) => return Err(StoreError::Io(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn failed_atomic_publication_preserves_old_state_and_cleans_temporary() {
        let directory = std::env::temp_dir().join(format!(
            "oot-session-publish-failure-{}-{}",
            std::process::id(),
            NEXT_TEST.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&directory).unwrap();
        let destination = directory.join("state.json");
        let previous = RelaySessionState {
            baseline: Some("old-receipt".into()),
            ..RelaySessionState::default()
        };
        let original = encode(&previous).unwrap();
        fs::write(&destination, &original).unwrap();
        let replacement = encode(&RelaySessionState {
            baseline: Some("new-receipt".into()),
            ..RelaySessionState::default()
        })
        .unwrap();

        let result = write_encoded_atomic(&destination, &replacement, |_temporary, _target| {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "injected publish failure",
            ))
        });
        assert!(result.is_err());
        assert_eq!(fs::read(&destination).unwrap(), original);
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        fs::remove_dir_all(directory).unwrap();
    }
}
