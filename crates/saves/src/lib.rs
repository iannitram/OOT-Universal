//! Save handling for OOT Universal. Local backup and synthetic relay decision probes.

pub mod relay_decision;
pub mod session;
pub mod snapshot;
pub mod update;

pub use session::{
    ConflictResolution, ForbiddenCategory, PostExitOutcome, PreLaunchOutcome, RelayBackend,
    RelaySessionState, RemoteState, ResolutionOutcome, RetryOutcome, SaveRelaySession,
    SessionError, SnapshotRecovery, TransferResult,
};

pub use snapshot::{
    back_up, read_receipt, restore, BackupError, BackupLimits, EntryKind, Receipt, ReceiptEntry,
    DEFAULT_MAX_DEPTH, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_NAME_BYTES,
    DEFAULT_MAX_TOTAL_BYTES,
};
pub use update::{run_after_verified_backup, UpdateError, UpdateSuccess};
