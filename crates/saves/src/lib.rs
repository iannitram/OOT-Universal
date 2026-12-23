//! Save handling for OOT Universal. Local backup and save-relay adapters.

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
#[cfg(not(any(target_os = "android", target_os = "ios")))]
pub use relay::builtin::{
    finish_builtin_oauth_signin, open_builtin_relay_backend, open_builtin_relay_backend_at,
    setup_builtin_nextcloud, setup_builtin_nextcloud_at, sign_out_builtin_relay,
    sign_out_builtin_relay_at, start_builtin_oauth_signin, PendingBuiltinOauth,
};
pub use relay::builtin::{
    inspect_builtin_relay_account, resolve_builtin_app_dirs, BuiltinRelayAccountSummary,
    BuiltinRelayError, CloudRelayProvider,
};
pub use relay::embedded::{
    EmbeddedRelayConfig, EmbeddedRelayError, EmbeddedSaveRelayBackend, DEFAULT_EMBEDDED_CACHE_TTL,
};
pub use relay::mobile::{
    MobileHttpResponse, MobileHttpsRelayTransport, MobileRelayBackend, MobileRelayConfig,
    MobileRelayError, DEFAULT_MOBILE_CACHE_TTL, DEFAULT_MOBILE_TIMEOUT, MAX_MOBILE_RESPONSE_BYTES,
};
pub use relay::provision::{
    normalize_sha256_hex, sha256_hex_bytes, sha256_hex_file, verify_save_relay_binary,
    ProvisionError, SaveRelayBinarySpec, VerifiedSaveRelayBinary, DEFAULT_MAX_BINARY_BYTES,
};
pub use relay::retry::{
    is_retryable_mobile_error, is_retryable_relay_error, RetryBackoffPolicy, RetryDecision,
};
pub use relay::{
    discover_bundled_save_relay, RelayBackendConfig, RelayBackendSelection, SelectedRelayBackend,
    SelectedRelayError,
};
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

/// Encodes a 32-byte digest as 64 lowercase hexadecimal characters.
pub(crate) fn encode_hex(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for &byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}
