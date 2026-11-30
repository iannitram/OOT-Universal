//! Save handling for OOT Universal. Only the local backup probe exists so far.

pub mod snapshot;

pub use snapshot::{
    back_up, read_receipt, restore, BackupError, BackupLimits, EntryKind, Receipt, ReceiptEntry,
    DEFAULT_MAX_DEPTH, DEFAULT_MAX_ENTRIES, DEFAULT_MAX_FILE_BYTES, DEFAULT_MAX_NAME_BYTES,
    DEFAULT_MAX_TOTAL_BYTES,
};
