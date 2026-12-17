#[cfg(target_os = "android")]
use super::layout::describe_android_layout_error;
#[cfg(target_os = "ios")]
use super::layout::describe_ios_layout_error;
#[cfg(target_os = "linux")]
use super::layout::describe_linux_layout_error;
#[cfg(target_os = "macos")]
use super::layout::describe_macos_layout_error;
#[cfg(windows)]
use super::layout::describe_windows_layout_error;
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    target_os = "ios",
    windows
))]
use super::layout::is_symlink_or_reparse_meta;
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    target_os = "ios",
    windows
))]
use super::layout::validate_user_dir_override;
use super::*;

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
    #[cfg(target_os = "macos")] macos_layout: Option<
        &oot_session::macos_lifecycle::MacosSessionLayout,
    >,
    #[cfg(target_os = "android")] android_layout: Option<
        &oot_session::android_lifecycle::AndroidSessionLayout,
    >,
    #[cfg(target_os = "ios")] ios_layout: Option<&oot_session::ios_lifecycle::IosSessionLayout>,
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
    #[cfg(target_os = "macos")]
    {
        let backups = macos_layout.map_or_else(Vec::new, |l| read_backup_summaries_at(&l.backups));
        let has_backup = !backups.is_empty();
        let mut slots = Vec::new();
        let saves_dir = user_dir.or_else(|| macos_layout.map(|l| l.saves.as_path()));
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
    #[cfg(target_os = "android")]
    {
        let backups =
            android_layout.map_or_else(Vec::new, |l| read_backup_summaries_at(&l.backups));
        let has_backup = !backups.is_empty();
        let mut slots = Vec::new();
        let saves_dir = user_dir.or_else(|| android_layout.map(|l| l.saves.as_path()));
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
    #[cfg(target_os = "ios")]
    {
        let backups = ios_layout.map_or_else(Vec::new, |l| read_backup_summaries_at(&l.backups));
        let has_backup = !backups.is_empty();
        let mut slots = Vec::new();
        let saves_dir = user_dir.or_else(|| ios_layout.map(|l| l.saves.as_path()));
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
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        target_os = "ios",
        windows
    )))]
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
    #[cfg(target_os = "macos")] macos_layout: Option<
        &oot_session::macos_lifecycle::MacosSessionLayout,
    >,
    #[cfg(target_os = "android")] android_layout: Option<
        &oot_session::android_lifecycle::AndroidSessionLayout,
    >,
    #[cfg(target_os = "ios")] ios_layout: Option<&oot_session::ios_lifecycle::IosSessionLayout>,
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
    #[cfg(target_os = "macos")]
    {
        let (slots, backups) = read_saves_slots_and_backups(user_dir, macos_layout);
        let sync_status = macos_layout
            .and_then(|l| oot_saves::read_session_state(&l.session_state).ok())
            .filter(|s| s.pending_push)
            .map_or(SaveSyncStatus::Synced, |_| SaveSyncStatus::OfflineDeferred);
        SavesViewModel::new(slots, backups, sync_status)
    }
    #[cfg(target_os = "android")]
    {
        let (slots, backups) = read_saves_slots_and_backups(user_dir, android_layout);
        let sync_status = android_layout
            .and_then(|l| oot_saves::read_session_state(&l.session_state).ok())
            .filter(|s| s.pending_push)
            .map_or(SaveSyncStatus::Synced, |_| SaveSyncStatus::OfflineDeferred);
        SavesViewModel::new(slots, backups, sync_status)
    }
    #[cfg(target_os = "ios")]
    {
        let (slots, backups) = read_saves_slots_and_backups(user_dir, ios_layout);
        let sync_status = ios_layout
            .and_then(|l| oot_saves::read_session_state(&l.session_state).ok())
            .filter(|s| s.pending_push)
            .map_or(SaveSyncStatus::Synced, |_| SaveSyncStatus::OfflineDeferred);
        SavesViewModel::new(slots, backups, sync_status)
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        target_os = "ios",
        windows
    )))]
    {
        let _ = user_dir;
        SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::Synced)
    }
}

/// Traverses up to 16 directory levels and 1,024 entries in `dir` without following symlinks
/// or Win32 reparse points and returns `true` if any regular file exists.
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    target_os = "ios",
    windows
))]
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
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    target_os = "ios",
    windows
))]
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

/// Executes a [`SavesEffect`] (`BackupSlot`, `RestoreBackup`, `RetrySync`, or `ExitToContinue`) cleanly
/// using the default offline [`oot_saves::LocalOnlyBackend`] selection.
pub fn execute_saves_effect(
    effect: SavesEffect,
    current_status: SaveSyncStatus,
    #[cfg(target_os = "linux")] linux_layout: Option<
        &oot_platform_support::linux_paths::LinuxSaveLayout,
    >,
    #[cfg(target_os = "macos")] macos_layout: Option<
        &oot_session::macos_lifecycle::MacosSessionLayout,
    >,
    #[cfg(target_os = "android")] android_layout: Option<
        &oot_session::android_lifecycle::AndroidSessionLayout,
    >,
    #[cfg(target_os = "ios")] ios_layout: Option<&oot_session::ios_lifecycle::IosSessionLayout>,
    #[cfg(windows)] windows_layout: Option<&oot_session::windows_lifecycle::WindowsSessionLayout>,
) -> Result<SavesActionResult, HeadlessError> {
    execute_saves_effect_with_relay(
        effect,
        current_status,
        None,
        #[cfg(target_os = "linux")]
        linux_layout,
        #[cfg(target_os = "macos")]
        macos_layout,
        #[cfg(target_os = "android")]
        android_layout,
        #[cfg(target_os = "ios")]
        ios_layout,
        #[cfg(windows)]
        windows_layout,
    )
}

/// Executes a [`SavesEffect`] (`BackupSlot`, `RestoreBackup`, `RetrySync`, or `ExitToContinue`) cleanly
/// using [`oot_saves::SelectedRelayBackend`] built from optional `save_relay` configuration.
pub fn execute_saves_effect_with_relay(
    effect: SavesEffect,
    current_status: SaveSyncStatus,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
    #[cfg(target_os = "linux")] linux_layout: Option<
        &oot_platform_support::linux_paths::LinuxSaveLayout,
    >,
    #[cfg(target_os = "macos")] macos_layout: Option<
        &oot_session::macos_lifecycle::MacosSessionLayout,
    >,
    #[cfg(target_os = "android")] android_layout: Option<
        &oot_session::android_lifecycle::AndroidSessionLayout,
    >,
    #[cfg(target_os = "ios")] ios_layout: Option<&oot_session::ios_lifecycle::IosSessionLayout>,
    #[cfg(windows)] windows_layout: Option<&oot_session::windows_lifecycle::WindowsSessionLayout>,
) -> Result<SavesActionResult, HeadlessError> {
    #[cfg(target_os = "linux")]
    {
        use oot_saves::{
            back_up, restore, BackupLimits, EntryKind, PersistedSaveRelaySession, RetryOutcome,
            SaveRootLock, SelectedRelayBackend,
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
                        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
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
                let mut backend =
                    SelectedRelayBackend::from_config(save_relay, &layout.saves, limits)
                        .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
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
            back_up, restore, BackupLimits, EntryKind, PersistedSaveRelaySession, RetryOutcome,
            SaveRootLock, SelectedRelayBackend,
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
                let mut backend =
                    SelectedRelayBackend::from_config(save_relay, &layout.saves, limits)
                        .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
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
    #[cfg(target_os = "macos")]
    {
        use oot_saves::{
            back_up, restore, BackupLimits, EntryKind, PersistedSaveRelaySession, RetryOutcome,
            SaveRootLock, SelectedRelayBackend,
        };
        use std::os::unix::fs::DirBuilderExt;
        use std::sync::atomic::{AtomicU64, Ordering};

        /// Removes a stale staging or rollback entry without following symlinks, propagating non-`NotFound` errors.
        fn remove_stale_macos_restore_entry(path: &Path) -> Result<(), HeadlessError> {
            match std::fs::symlink_metadata(path) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(HeadlessError::Io(err)),
                Ok(meta) if meta.file_type().is_symlink() => {
                    std::fs::remove_file(path).map_err(HeadlessError::Io)
                }
                Ok(meta) if meta.file_type().is_dir() => {
                    std::fs::remove_dir_all(path).map_err(HeadlessError::Io)
                }
                Ok(_) => std::fs::remove_file(path).map_err(HeadlessError::Io),
            }
        }

        /// Verifies `path` is a real non-symlink directory on macOS.
        fn verify_macos_real_dir(path: &Path, err_msg: &'static str) -> Result<(), HeadlessError> {
            let meta = std::fs::symlink_metadata(path).map_err(HeadlessError::Io)?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(HeadlessError::Layout(err_msg.to_owned()));
            }
            Ok(())
        }

        static MACOS_RESTORE_SEQ: AtomicU64 = AtomicU64::new(0);

        let Some(layout) = macos_layout else {
            return Err(HeadlessError::Layout(
                "missing macOS Application Support layout for save action".to_owned(),
            ));
        };
        validate_user_dir_override(&layout.saves)?;
        layout
            .ensure_layout()
            .map_err(|e| HeadlessError::Layout(describe_macos_layout_error(&e)))?;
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
                verify_macos_real_dir(
                    saves_parent,
                    "saves parent must be a real non-symlink directory",
                )?;

                let seq = MACOS_RESTORE_SEQ.fetch_add(1, Ordering::Relaxed);
                let pid = std::process::id();
                let staging = saves_parent.join(format!(".restore-staging-{pid}-{seq}"));
                let prev = saves_parent.join(format!(".restore-prev-{pid}-{seq}"));
                remove_stale_macos_restore_entry(&staging)?;
                remove_stale_macos_restore_entry(&prev)?;

                let mut builder = std::fs::DirBuilder::new();
                builder.recursive(false).mode(0o700);
                builder.create(&staging)?;
                if let Err(err) = verify_macos_real_dir(
                    &staging,
                    "restore staging path must be a real non-symlink directory",
                ) {
                    let _ = remove_stale_macos_restore_entry(&staging);
                    return Err(err);
                }

                let receipt = match restore(&layout.backups, &staging, &limits) {
                    Ok(r) => r,
                    Err(err) => {
                        let _ = remove_stale_macos_restore_entry(&staging);
                        return Err(HeadlessError::Saves(redact_host_paths(&err.to_string())));
                    }
                };
                if let Err(err) = verify_macos_real_dir(
                    &staging,
                    "restore staging path must be a real non-symlink directory",
                ) {
                    let _ = remove_stale_macos_restore_entry(&staging);
                    return Err(err);
                }

                let had_saves = match std::fs::symlink_metadata(&layout.saves) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                            let _ = remove_stale_macos_restore_entry(&staging);
                            return Err(HeadlessError::Layout(
                                "saves target must be a real non-symlink directory".to_owned(),
                            ));
                        }
                        true
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => false,
                    Err(err) => {
                        let _ = remove_stale_macos_restore_entry(&staging);
                        return Err(HeadlessError::Io(err));
                    }
                };
                if had_saves {
                    match std::fs::symlink_metadata(&prev) {
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                        Ok(_) => {
                            let _ = remove_stale_macos_restore_entry(&staging);
                            return Err(HeadlessError::Layout(
                                "restore backup staging target already exists".to_owned(),
                            ));
                        }
                        Err(err) => {
                            let _ = remove_stale_macos_restore_entry(&staging);
                            return Err(HeadlessError::Io(err));
                        }
                    }
                    if let Err(err) = std::fs::rename(&layout.saves, &prev) {
                        let _ = remove_stale_macos_restore_entry(&staging);
                        return Err(HeadlessError::Io(err));
                    }
                }
                if let Err(err) = verify_macos_real_dir(
                    &staging,
                    "restore staging path must be a real non-symlink directory",
                ) {
                    if had_saves {
                        let _ = std::fs::rename(&prev, &layout.saves);
                    }
                    let _ = remove_stale_macos_restore_entry(&staging);
                    return Err(err);
                }
                if let Err(err) = std::fs::rename(&staging, &layout.saves) {
                    if had_saves {
                        let _ = std::fs::rename(&prev, &layout.saves);
                    }
                    let _ = remove_stale_macos_restore_entry(&staging);
                    return Err(HeadlessError::Io(err));
                }
                if had_saves {
                    let _ = remove_stale_macos_restore_entry(&prev);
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
                let mut backend =
                    SelectedRelayBackend::from_config(save_relay, &layout.saves, limits)
                        .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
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
    #[cfg(target_os = "android")]
    {
        use oot_saves::{
            back_up, restore, BackupLimits, EntryKind, PersistedSaveRelaySession, RetryOutcome,
            SaveRootLock, SelectedRelayBackend,
        };
        use std::os::unix::fs::DirBuilderExt;
        use std::sync::atomic::{AtomicU64, Ordering};

        /// Removes a stale staging or rollback entry without following symlinks, propagating non-`NotFound` errors.
        fn remove_stale_android_restore_entry(path: &Path) -> Result<(), HeadlessError> {
            match std::fs::symlink_metadata(path) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(HeadlessError::Io(err)),
                Ok(meta) if meta.file_type().is_symlink() => {
                    std::fs::remove_file(path).map_err(HeadlessError::Io)
                }
                Ok(meta) if meta.file_type().is_dir() => {
                    std::fs::remove_dir_all(path).map_err(HeadlessError::Io)
                }
                Ok(_) => std::fs::remove_file(path).map_err(HeadlessError::Io),
            }
        }

        /// Verifies `path` is a real non-symlink directory on Android.
        fn verify_android_real_dir(
            path: &Path,
            err_msg: &'static str,
        ) -> Result<(), HeadlessError> {
            let meta = std::fs::symlink_metadata(path).map_err(HeadlessError::Io)?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(HeadlessError::Layout(err_msg.to_owned()));
            }
            Ok(())
        }

        static ANDROID_RESTORE_SEQ: AtomicU64 = AtomicU64::new(0);

        let Some(layout) = android_layout else {
            return Err(HeadlessError::Layout(
                "missing Android app-private layout for save action".to_owned(),
            ));
        };
        validate_user_dir_override(&layout.saves)?;
        layout
            .ensure_layout()
            .map_err(|e| HeadlessError::Layout(describe_android_layout_error(&e)))?;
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
                verify_android_real_dir(
                    saves_parent,
                    "saves parent must be a real non-symlink directory",
                )?;

                let seq = ANDROID_RESTORE_SEQ.fetch_add(1, Ordering::Relaxed);
                let pid = std::process::id();
                let staging = saves_parent.join(format!(".restore-staging-{pid}-{seq}"));
                let prev = saves_parent.join(format!(".restore-prev-{pid}-{seq}"));
                remove_stale_android_restore_entry(&staging)?;
                remove_stale_android_restore_entry(&prev)?;

                let mut builder = std::fs::DirBuilder::new();
                builder.recursive(false).mode(0o700);
                builder.create(&staging)?;
                if let Err(err) = verify_android_real_dir(
                    &staging,
                    "restore staging path must be a real non-symlink directory",
                ) {
                    let _ = remove_stale_android_restore_entry(&staging);
                    return Err(err);
                }

                let receipt = match restore(&layout.backups, &staging, &limits) {
                    Ok(r) => r,
                    Err(err) => {
                        let _ = remove_stale_android_restore_entry(&staging);
                        return Err(HeadlessError::Saves(redact_host_paths(&err.to_string())));
                    }
                };
                if let Err(err) = verify_android_real_dir(
                    &staging,
                    "restore staging path must be a real non-symlink directory",
                ) {
                    let _ = remove_stale_android_restore_entry(&staging);
                    return Err(err);
                }

                let had_saves = match std::fs::symlink_metadata(&layout.saves) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                            let _ = remove_stale_android_restore_entry(&staging);
                            return Err(HeadlessError::Layout(
                                "saves target must be a real non-symlink directory".to_owned(),
                            ));
                        }
                        true
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => false,
                    Err(err) => {
                        let _ = remove_stale_android_restore_entry(&staging);
                        return Err(HeadlessError::Io(err));
                    }
                };
                if had_saves {
                    match std::fs::symlink_metadata(&prev) {
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                        Ok(_) => {
                            let _ = remove_stale_android_restore_entry(&staging);
                            return Err(HeadlessError::Layout(
                                "restore backup staging target already exists".to_owned(),
                            ));
                        }
                        Err(err) => {
                            let _ = remove_stale_android_restore_entry(&staging);
                            return Err(HeadlessError::Io(err));
                        }
                    }
                    if let Err(err) = std::fs::rename(&layout.saves, &prev) {
                        let _ = remove_stale_android_restore_entry(&staging);
                        return Err(HeadlessError::Io(err));
                    }
                }
                if let Err(err) = verify_android_real_dir(
                    &staging,
                    "restore staging path must be a real non-symlink directory",
                ) {
                    if had_saves {
                        let _ = std::fs::rename(&prev, &layout.saves);
                    }
                    let _ = remove_stale_android_restore_entry(&staging);
                    return Err(err);
                }
                if let Err(err) = std::fs::rename(&staging, &layout.saves) {
                    if had_saves {
                        let _ = std::fs::rename(&prev, &layout.saves);
                    }
                    let _ = remove_stale_android_restore_entry(&staging);
                    return Err(HeadlessError::Io(err));
                }
                if had_saves {
                    let _ = remove_stale_android_restore_entry(&prev);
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
                let mut backend =
                    SelectedRelayBackend::from_config(save_relay, &layout.saves, limits)
                        .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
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
    #[cfg(target_os = "ios")]
    {
        use oot_saves::{
            back_up, prune_backups, restore, BackupLimits, EntryKind, PersistedSaveRelaySession,
            RetentionPolicy, RetryOutcome, SaveRootLock, SelectedRelayBackend,
        };
        use std::os::unix::fs::DirBuilderExt;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::SystemTime;

        /// Removes a stale staging or rollback entry without following symlinks, propagating non-`NotFound` errors.
        fn remove_stale_ios_restore_entry(path: &Path) -> Result<(), HeadlessError> {
            match std::fs::symlink_metadata(path) {
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(HeadlessError::Io(err)),
                Ok(meta) if meta.file_type().is_symlink() => {
                    std::fs::remove_file(path).map_err(HeadlessError::Io)
                }
                Ok(meta) if meta.file_type().is_dir() => {
                    std::fs::remove_dir_all(path).map_err(HeadlessError::Io)
                }
                Ok(_) => std::fs::remove_file(path).map_err(HeadlessError::Io),
            }
        }

        /// Verifies `path` is a real non-symlink directory on iOS.
        fn verify_ios_real_dir(path: &Path, err_msg: &'static str) -> Result<(), HeadlessError> {
            let meta = std::fs::symlink_metadata(path).map_err(HeadlessError::Io)?;
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(HeadlessError::Layout(err_msg.to_owned()));
            }
            Ok(())
        }

        static IOS_RESTORE_SEQ: AtomicU64 = AtomicU64::new(0);

        let Some(layout) = ios_layout else {
            return Err(HeadlessError::Layout(
                "missing iOS container layout for save action".to_owned(),
            ));
        };
        validate_user_dir_override(&layout.saves)?;
        layout
            .ensure_layout()
            .map_err(|e| HeadlessError::Layout(describe_ios_layout_error(&e)))?;
        let limits = BackupLimits::default();

        match effect {
            SavesEffect::BackupSlot { .. } => {
                let lock = SaveRootLock::acquire(&layout.lock, &layout.saves)
                    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
                let receipt = back_up(&layout.saves, &layout.backups, &limits)
                    .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
                // Best-effort R14 retention pruning of stale update/staging leftovers after verified backup.
                let policy = RetentionPolicy::default();
                let _ = prune_backups(
                    &lock,
                    &layout.backups,
                    None,
                    &[],
                    &policy,
                    &limits,
                    SystemTime::now(),
                );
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
                verify_ios_real_dir(
                    saves_parent,
                    "saves parent must be a real non-symlink directory",
                )?;

                let seq = IOS_RESTORE_SEQ.fetch_add(1, Ordering::Relaxed);
                let pid = std::process::id();
                let staging = saves_parent.join(format!(".restore-staging-{pid}-{seq}"));
                let prev = saves_parent.join(format!(".restore-prev-{pid}-{seq}"));
                remove_stale_ios_restore_entry(&staging)?;
                remove_stale_ios_restore_entry(&prev)?;

                let mut builder = std::fs::DirBuilder::new();
                builder.recursive(false).mode(0o700);
                builder.create(&staging)?;
                if let Err(err) = verify_ios_real_dir(
                    &staging,
                    "restore staging path must be a real non-symlink directory",
                ) {
                    let _ = remove_stale_ios_restore_entry(&staging);
                    return Err(err);
                }

                let receipt = match restore(&layout.backups, &staging, &limits) {
                    Ok(r) => r,
                    Err(err) => {
                        let _ = remove_stale_ios_restore_entry(&staging);
                        return Err(HeadlessError::Saves(redact_host_paths(&err.to_string())));
                    }
                };
                if let Err(err) = verify_ios_real_dir(
                    &staging,
                    "restore staging path must be a real non-symlink directory",
                ) {
                    let _ = remove_stale_ios_restore_entry(&staging);
                    return Err(err);
                }

                let had_saves = match std::fs::symlink_metadata(&layout.saves) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                            let _ = remove_stale_ios_restore_entry(&staging);
                            return Err(HeadlessError::Layout(
                                "saves target must be a real non-symlink directory".to_owned(),
                            ));
                        }
                        true
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => false,
                    Err(err) => {
                        let _ = remove_stale_ios_restore_entry(&staging);
                        return Err(HeadlessError::Io(err));
                    }
                };
                if had_saves {
                    match std::fs::symlink_metadata(&prev) {
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                        Ok(_) => {
                            let _ = remove_stale_ios_restore_entry(&staging);
                            return Err(HeadlessError::Layout(
                                "restore backup staging target already exists".to_owned(),
                            ));
                        }
                        Err(err) => {
                            let _ = remove_stale_ios_restore_entry(&staging);
                            return Err(HeadlessError::Io(err));
                        }
                    }
                    if let Err(err) = std::fs::rename(&layout.saves, &prev) {
                        let _ = remove_stale_ios_restore_entry(&staging);
                        return Err(HeadlessError::Io(err));
                    }
                }
                if let Err(err) = verify_ios_real_dir(
                    &staging,
                    "restore staging path must be a real non-symlink directory",
                ) {
                    if had_saves {
                        let _ = std::fs::rename(&prev, &layout.saves);
                    }
                    let _ = remove_stale_ios_restore_entry(&staging);
                    return Err(err);
                }
                if let Err(err) = std::fs::rename(&staging, &layout.saves) {
                    if had_saves {
                        let _ = std::fs::rename(&prev, &layout.saves);
                    }
                    let _ = remove_stale_ios_restore_entry(&staging);
                    return Err(HeadlessError::Io(err));
                }
                if had_saves {
                    let _ = remove_stale_ios_restore_entry(&prev);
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
                let mut backend =
                    SelectedRelayBackend::from_config(save_relay, &layout.saves, limits)
                        .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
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
    #[cfg(not(any(
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        target_os = "ios",
        windows
    )))]
    {
        let _ = (effect, current_status, save_relay);
        Err(HeadlessError::Saves(
            "save actions are only wired on Linux, macOS, Android, iOS, and Windows".to_owned(),
        ))
    }
}
