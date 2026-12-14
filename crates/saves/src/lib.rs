//! Save handling for OOT Universal. Local backup and synthetic relay decision probes.

pub mod local_backend;
pub mod lock;
pub mod relay;
pub mod relay_decision;
pub mod retention;
pub mod session;
pub mod session_store;
pub mod snapshot;
pub mod update;

pub use local_backend::{LocalOnlyBackend, LocalOnlyError};
pub use lock::{LockError, SaveRootLock};
pub use retention::{
    prune_backups, RetentionError, RetentionPolicy, RetentionReport, DEFAULT_KEEP_NEWEST,
    DEFAULT_ORPHAN_MAX_AGE, MAX_SCAN_ENTRIES,
};
pub use session::{
    ConflictResolution, ForbiddenCategory, HeldBy, PostExitOutcome, PreLaunchOutcome, RelayBackend,
    RelaySessionState, RemoteState, ResolutionOutcome, RetryOutcome, SaveRelaySession,
    SessionError, SnapshotRecovery, TransferMode, TransferResult,
};

pub use session_store::{
    decode as decode_session_state, encode as encode_session_state, read as read_session_state,
    write_atomic as write_session_state_atomic, CodecError as SessionCodecError,
    PersistedSaveRelaySession, PersistedSessionError, StoreError as SessionStoreError,
    MAX_REVISION_BYTES, MAX_SESSION_STORE_BYTES, SESSION_SCHEMA_VERSION,
};

pub use snapshot::{
    back_up, fingerprint, read_receipt, restore, BackupError, BackupLimits, EntryKind, Receipt,
    ReceiptEntry, DEFAULT_MAX_DEPTH, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_FILE_BYTES,
    DEFAULT_MAX_NAME_BYTES, DEFAULT_MAX_TOTAL_BYTES,
};
pub use update::{run_after_verified_backup, UpdateError, UpdateSuccess};
