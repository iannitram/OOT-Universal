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
use super::*;

/// Prepares the [`oot_contracts::relink_invocation::RuntimeInvocation`] for a Linux session.
#[cfg(target_os = "linux")]
pub fn prepare_linux_session_invocation(
    runtime: &Path,
    layout: &oot_platform_support::linux_paths::LinuxSaveLayout,
    settings_service: Option<&SettingsService>,
    settings: &Settings,
) -> Result<oot_contracts::relink_invocation::RuntimeInvocation, HeadlessError> {
    use oot_contracts::relink_invocation::RuntimeInvocation;
    use oot_contracts::RuntimeLaunchConfig;

    layout
        .ensure_layout()
        .map_err(|e| HeadlessError::Layout(describe_linux_layout_error(&e)))?;

    // Reuse the settings service invocation only when it already targets `runtime` and `layout.saves`.
    let invocation = match settings_service {
        Some(svc)
            if svc.invocation().executable == runtime
                && svc
                    .invocation()
                    .args
                    .windows(2)
                    .any(|pair| pair[0] == "--user" && pair[1] == layout.saves.as_os_str()) =>
        {
            svc.invocation().clone()
        }
        _ => {
            let launch_cfg =
                RuntimeLaunchConfig::from_settings(settings).map_err(SettingsServiceError::from)?;
            RuntimeInvocation::new(&launch_cfg, runtime, &layout.saves)
                .map_err(SettingsServiceError::from)?
        }
    };
    Ok(invocation)
}

/// Executes one blocking Linux Continue session via [`oot_session::run_continue`]
/// using the default offline [`oot_saves::LocalOnlyBackend`] selection.
#[cfg(target_os = "linux")]
pub fn run_linux_session_blocking(
    layout: &oot_platform_support::linux_paths::LinuxSaveLayout,
    invocation: &oot_contracts::relink_invocation::RuntimeInvocation,
    pull_operation: OperationId,
) -> oot_session::SessionReport {
    run_linux_session_blocking_with_relay(layout, invocation, pull_operation, None)
        .expect("unconfigured save relay always selects LocalOnlyBackend")
}

/// Executes one blocking Linux Continue session via [`oot_session::run_continue`]
/// with [`oot_saves::SelectedRelayBackend`] built from optional `save_relay` configuration.
#[cfg(target_os = "linux")]
pub fn run_linux_session_blocking_with_relay(
    layout: &oot_platform_support::linux_paths::LinuxSaveLayout,
    invocation: &oot_contracts::relink_invocation::RuntimeInvocation,
    pull_operation: OperationId,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
) -> Result<oot_session::SessionReport, HeadlessError> {
    use oot_contracts::continue_session::ContinueSession;
    use oot_platform_support::linux_launch::ScopeOptions;
    use oot_saves::{BackupLimits, SelectedRelayBackend};
    use oot_session::{run_continue, SessionRequest};
    use std::sync::atomic::AtomicBool;

    let limits = BackupLimits::default();
    let mut backend = SelectedRelayBackend::from_config(save_relay, &layout.saves, limits)
        .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
    // Run the full pull -> launch -> push session pipeline and record the redacted summary.
    let cancel = AtomicBool::new(false);
    let mut flow = ContinueSession::idle_starting_at(pull_operation);
    Ok(run_continue(
        &SessionRequest {
            layout,
            invocation,
            scope: &ScopeOptions::default(),
            limits,
            cancel: &cancel,
        },
        &mut backend,
        &mut flow,
    ))
}

/// Executes a pending post-exit push retry (`SessionEffect::Push`) under [`oot_saves::SaveRootLock`]
/// using the default offline [`oot_saves::LocalOnlyBackend`] selection.
#[cfg(target_os = "linux")]
pub fn run_linux_session_push_blocking(
    layout: &oot_platform_support::linux_paths::LinuxSaveLayout,
    push_operation: OperationId,
) -> SessionPushOutcome {
    run_linux_session_push_blocking_with_relay(layout, push_operation, None)
}

/// Executes a pending post-exit push retry (`SessionEffect::Push`) under [`oot_saves::SaveRootLock`]
/// using [`oot_saves::SelectedRelayBackend`] built from optional `save_relay` configuration.
#[cfg(target_os = "linux")]
pub fn run_linux_session_push_blocking_with_relay(
    layout: &oot_platform_support::linux_paths::LinuxSaveLayout,
    push_operation: OperationId,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
) -> SessionPushOutcome {
    use oot_contracts::SaveSyncFailure;
    use oot_saves::{
        BackupLimits, LockError, PersistedSaveRelaySession, RetryOutcome, SaveRootLock,
        SelectedRelayBackend,
    };

    if let Err(err) = layout.ensure_layout() {
        return SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            mtime: None,
            error: Some(describe_linux_layout_error(&err)),
        };
    }

    let limits = BackupLimits::default();
    let lock = match SaveRootLock::acquire(&layout.lock, &layout.saves) {
        Ok(lock) => lock,
        Err(err) => {
            let sync_status = match err {
                LockError::Busy => SaveSyncStatus::HeldElsewhere,
                _ => SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            };
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status,
                mtime: read_latest_save_mtime_unix_secs(&layout.saves)
                    .ok()
                    .flatten(),
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };

    let mut sess = match PersistedSaveRelaySession::open_locked(
        lock,
        layout.saves.clone(),
        layout.backups.clone(),
        layout.session_state.clone(),
        limits,
    ) {
        Ok(sess) => sess,
        Err(err) => {
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
                mtime: read_latest_save_mtime_unix_secs(&layout.saves)
                    .ok()
                    .flatten(),
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };

    let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
        .ok()
        .flatten();
    let mut backend = match SelectedRelayBackend::from_config(save_relay, &layout.saves, limits) {
        Ok(backend) => backend,
        Err(err) => {
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status: SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable),
                mtime,
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };
    match sess.retry_pending_push(&mut backend) {
        Ok(
            RetryOutcome::NothingPending
            | RetryOutcome::AlreadySynced { .. }
            | RetryOutcome::Pushed { .. },
        ) => SessionPushOutcome {
            event: SessionEvent::PushCompleted {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Synced,
            mtime,
            error: None,
        },
        Ok(RetryOutcome::StillOffline) => SessionPushOutcome {
            event: SessionEvent::PushCompleted {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::OfflineDeferred,
            mtime,
            error: None,
        },
        Ok(RetryOutcome::DeferredDirtySession) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::PendingPush,
            mtime,
            error: Some("save session remained dirty during push retry".to_owned()),
        },
        Ok(RetryOutcome::PushFailedDeferred) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable),
            mtime,
            error: Some("relay push failed during retry".to_owned()),
        },
        Ok(RetryOutcome::Conflict { .. }) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Conflict,
            mtime,
            error: Some("relay conflict detected during push retry".to_owned()),
        },
        Err(err) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            mtime,
            error: Some(redact_host_paths(&err.to_string())),
        },
    }
}

/// Runs the non-blocking Linux `/dev/udmabuf` preflight probe via [`oot_platform_support::linux_udmabuf::probe_udmabuf`].
#[cfg(target_os = "linux")]
pub fn probe_linux_udmabuf() -> oot_platform_support::linux_udmabuf::UdmabufStatus {
    oot_platform_support::linux_udmabuf::probe_udmabuf()
}

/// Returns a path-free `/dev/udmabuf` remediation hint when a Linux runtime launch fails or crashes
/// on a host whose preflight [`oot_platform_support::linux_udmabuf::UdmabufStatus`] is not `Ready`.
#[cfg(target_os = "linux")]
pub fn udmabuf_remediation_for_session_failure(
    has_launch_error: bool,
    exit: Option<oot_session::ExitClass>,
    udmabuf_status: oot_platform_support::linux_udmabuf::UdmabufStatus,
) -> Option<&'static str> {
    let failed_or_crashed =
        has_launch_error || matches!(exit, Some(e) if !matches!(e, oot_session::ExitClass::Clean));
    if failed_or_crashed {
        udmabuf_status.remediation_hint()
    } else {
        None
    }
}

/// Appends the non-ready `/dev/udmabuf` remediation hint to an existing redacted session error string.
#[cfg(target_os = "linux")]
pub fn enrich_session_error_with_udmabuf(
    base_error: Option<String>,
    udmabuf_status: oot_platform_support::linux_udmabuf::UdmabufStatus,
) -> Option<String> {
    match (base_error, udmabuf_status.remediation_hint()) {
        (Some(err), Some(hint)) => Some(format!("{err} ({hint})")),
        (Some(err), None) => Some(err),
        (None, Some(hint)) => Some(hint.to_owned()),
        (None, None) => None,
    }
}

/// Executes a Linux Continue session via `oot_session::run_continue` and feeds events back into `app`.
#[cfg(target_os = "linux")]
pub(super) fn run_session_effect(
    app: &mut App,
    pull_operation: OperationId,
    runtime_override: Option<&Path>,
    settings_service: Option<&SettingsService>,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
    session_summary: &mut Option<SessionSummary>,
    linux_layout: Option<&oot_platform_support::linux_paths::LinuxSaveLayout>,
) -> Result<(), HeadlessError> {
    let Some(runtime) = runtime_override else {
        return Err(HeadlessError::MissingRuntimePath);
    };
    let Some(layout) = linux_layout else {
        return Err(HeadlessError::Layout(
            "missing XDG data/state layout for Linux session".to_owned(),
        ));
    };

    let udmabuf_status = oot_platform_support::linux_udmabuf::probe_udmabuf();

    let invocation = prepare_linux_session_invocation(
        runtime,
        layout,
        settings_service,
        &app.snapshot().settings,
    )?;
    let report =
        run_linux_session_blocking_with_relay(layout, &invocation, pull_operation, save_relay)?;

    for ev in report.events {
        app.apply(AppEvent::Session(ev));
    }
    app.apply(AppEvent::SyncStatus(report.sync_status));
    let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
        .ok()
        .flatten();
    app.apply(AppEvent::SaveMtime(mtime));
    let (slots, backups) = read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
    app.set_saves_slots_and_backups(slots, backups);

    let base_error = report
        .error
        .as_ref()
        .map(|e| redact_host_paths(&e.to_string()));
    let error = if udmabuf_remediation_for_session_failure(
        report.error.is_some(),
        report.exit,
        udmabuf_status,
    )
    .is_some()
    {
        if let Some(hint) = udmabuf_status.remediation_hint() {
            eprintln!("oot-launcher udmabuf hint: {hint}");
        }
        base_error.map(|err| {
            enrich_session_error_with_udmabuf(Some(err), udmabuf_status).unwrap_or_default()
        })
    } else {
        base_error
    };

    *session_summary = Some(SessionSummary {
        exit: report
            .exit
            .map_or_else(|| "None".to_owned(), |e| format!("{e:?}")),
        sync_status: report.sync_status,
        error,
    });
    Ok(())
}

/// Prepares the [`oot_contracts::relink_invocation::RuntimeInvocation`] for a Windows session.
#[cfg(windows)]
pub fn prepare_windows_session_invocation(
    runtime: &Path,
    layout: &oot_session::windows_lifecycle::WindowsSessionLayout,
    settings_service: Option<&SettingsService>,
    settings: &Settings,
) -> Result<oot_contracts::relink_invocation::RuntimeInvocation, HeadlessError> {
    use oot_contracts::relink_invocation::RuntimeInvocation;
    use oot_contracts::RuntimeLaunchConfig;

    layout
        .ensure_layout()
        .map_err(|e| HeadlessError::Layout(describe_windows_layout_error(&e)))?;

    let invocation = match settings_service {
        Some(svc)
            if svc.invocation().executable == runtime
                && svc.invocation().args.windows(2).any(|pair| {
                    pair[0] == "--user" && Path::new(&pair[1]) == layout.saves.as_path()
                }) =>
        {
            svc.invocation().clone()
        }
        _ => {
            let launch_cfg =
                RuntimeLaunchConfig::from_settings(settings).map_err(SettingsServiceError::from)?;
            RuntimeInvocation::new(&launch_cfg, runtime, &layout.saves)
                .map_err(SettingsServiceError::from)?
        }
    };
    Ok(invocation)
}

/// Executes one blocking Windows Continue session via [`oot_session::windows_lifecycle::run_windows_continue`]
/// using the default offline [`oot_saves::LocalOnlyBackend`] selection.
#[cfg(windows)]
pub fn run_windows_session_blocking(
    layout: &oot_session::windows_lifecycle::WindowsSessionLayout,
    invocation: &oot_contracts::relink_invocation::RuntimeInvocation,
    pull_operation: OperationId,
) -> oot_session::windows_lifecycle::WindowsSessionReport {
    run_windows_session_blocking_with_relay(layout, invocation, pull_operation, None)
        .expect("unconfigured save relay always selects LocalOnlyBackend")
}

/// Executes one blocking Windows Continue session via [`oot_session::windows_lifecycle::run_windows_continue`]
/// with [`oot_saves::SelectedRelayBackend`] built from optional `save_relay` configuration.
#[cfg(windows)]
pub fn run_windows_session_blocking_with_relay(
    layout: &oot_session::windows_lifecycle::WindowsSessionLayout,
    invocation: &oot_contracts::relink_invocation::RuntimeInvocation,
    pull_operation: OperationId,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
) -> Result<oot_session::windows_lifecycle::WindowsSessionReport, HeadlessError> {
    use oot_contracts::continue_session::ContinueSession;
    use oot_platform_support::windows_fossilize::{FossilizeCallerPolicy, NvidiaCacheObservation};
    use oot_saves::{BackupLimits, SelectedRelayBackend};
    use oot_session::windows_lifecycle::{run_windows_continue, WindowsSessionRequest};
    use std::sync::atomic::AtomicBool;

    let limits = BackupLimits::default();
    let mut backend = SelectedRelayBackend::from_config(save_relay, &layout.saves, limits)
        .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
    let cancel = AtomicBool::new(false);
    let mut flow = ContinueSession::idle_starting_at(pull_operation);
    Ok(run_windows_continue(
        &WindowsSessionRequest {
            layout,
            invocation,
            limits,
            fossilize_policy: FossilizeCallerPolicy::default(),
            nvidia_cache: NvidiaCacheObservation::default(),
            cancel: &cancel,
        },
        &mut backend,
        &mut flow,
    ))
}

/// Executes a pending post-exit push retry (`SessionEffect::Push`) on Windows under [`oot_saves::SaveRootLock`]
/// using the default offline [`oot_saves::LocalOnlyBackend`] selection.
#[cfg(windows)]
pub fn run_windows_session_push_blocking(
    layout: &oot_session::windows_lifecycle::WindowsSessionLayout,
    push_operation: OperationId,
) -> SessionPushOutcome {
    run_windows_session_push_blocking_with_relay(layout, push_operation, None)
}

/// Executes a pending post-exit push retry (`SessionEffect::Push`) on Windows under [`oot_saves::SaveRootLock`]
/// using [`oot_saves::SelectedRelayBackend`] built from optional `save_relay` configuration.
#[cfg(windows)]
pub fn run_windows_session_push_blocking_with_relay(
    layout: &oot_session::windows_lifecycle::WindowsSessionLayout,
    push_operation: OperationId,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
) -> SessionPushOutcome {
    use oot_contracts::SaveSyncFailure;
    use oot_saves::{
        BackupLimits, LockError, PersistedSaveRelaySession, RetryOutcome, SaveRootLock,
        SelectedRelayBackend,
    };

    if let Err(err) = layout.ensure_layout() {
        return SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            mtime: None,
            error: Some(describe_windows_layout_error(&err)),
        };
    }

    let limits = BackupLimits::default();
    let lock = match SaveRootLock::acquire(&layout.lock, &layout.saves) {
        Ok(lock) => lock,
        Err(err) => {
            let sync_status = match err {
                LockError::Busy => SaveSyncStatus::HeldElsewhere,
                _ => SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            };
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status,
                mtime: read_latest_save_mtime_unix_secs(&layout.saves)
                    .ok()
                    .flatten(),
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };

    let mut sess = match PersistedSaveRelaySession::open_locked(
        lock,
        layout.saves.clone(),
        layout.backups.clone(),
        layout.session_state.clone(),
        limits,
    ) {
        Ok(sess) => sess,
        Err(err) => {
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
                mtime: read_latest_save_mtime_unix_secs(&layout.saves)
                    .ok()
                    .flatten(),
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };

    let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
        .ok()
        .flatten();
    let mut backend = match SelectedRelayBackend::from_config(save_relay, &layout.saves, limits) {
        Ok(backend) => backend,
        Err(err) => {
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status: SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable),
                mtime,
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };
    match sess.retry_pending_push(&mut backend) {
        Ok(
            RetryOutcome::NothingPending
            | RetryOutcome::AlreadySynced { .. }
            | RetryOutcome::Pushed { .. },
        ) => SessionPushOutcome {
            event: SessionEvent::PushCompleted {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Synced,
            mtime,
            error: None,
        },
        Ok(RetryOutcome::StillOffline) => SessionPushOutcome {
            event: SessionEvent::PushCompleted {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::OfflineDeferred,
            mtime,
            error: None,
        },
        Ok(RetryOutcome::DeferredDirtySession) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::PendingPush,
            mtime,
            error: Some("save session remained dirty during push retry".to_owned()),
        },
        Ok(RetryOutcome::PushFailedDeferred) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable),
            mtime,
            error: Some("relay push failed during retry".to_owned()),
        },
        Ok(RetryOutcome::Conflict { .. }) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Conflict,
            mtime,
            error: Some("relay conflict detected during push retry".to_owned()),
        },
        Err(err) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            mtime,
            error: Some(redact_host_paths(&err.to_string())),
        },
    }
}

/// Executes a Windows Continue session via [`oot_session::windows_lifecycle::run_windows_continue`]
/// and feeds completion events and save status back into `app`.
#[cfg(windows)]
pub(super) fn run_session_effect(
    app: &mut App,
    pull_operation: OperationId,
    runtime_override: Option<&Path>,
    settings_service: Option<&SettingsService>,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
    session_summary: &mut Option<SessionSummary>,
    windows_layout: Option<&oot_session::windows_lifecycle::WindowsSessionLayout>,
) -> Result<(), HeadlessError> {
    let Some(runtime) = runtime_override else {
        return Err(HeadlessError::MissingRuntimePath);
    };
    let Some(layout) = windows_layout else {
        return Err(HeadlessError::Layout(
            "missing Windows AppData layout for session".to_owned(),
        ));
    };

    let invocation = prepare_windows_session_invocation(
        runtime,
        layout,
        settings_service,
        &app.snapshot().settings,
    )?;
    let report =
        run_windows_session_blocking_with_relay(layout, &invocation, pull_operation, save_relay)?;

    for ev in report.events {
        app.apply(AppEvent::Session(ev));
    }
    app.apply(AppEvent::SyncStatus(report.sync_status));
    let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
        .ok()
        .flatten();
    app.apply(AppEvent::SaveMtime(mtime));
    let (slots, backups) = read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
    app.set_saves_slots_and_backups(slots, backups);

    let error = report
        .error
        .as_ref()
        .map(|e| redact_host_paths(&e.to_string()));

    *session_summary = Some(SessionSummary {
        exit: report
            .exit
            .map_or_else(|| "None".to_owned(), |e| format!("{e:?}")),
        sync_status: report.sync_status,
        error,
    });
    Ok(())
}

/// Prepares the [`oot_contracts::relink_invocation::RuntimeInvocation`] for a macOS session.
#[cfg(target_os = "macos")]
pub fn prepare_macos_session_invocation(
    runtime: &Path,
    layout: &oot_session::macos_lifecycle::MacosSessionLayout,
    settings_service: Option<&SettingsService>,
    settings: &Settings,
) -> Result<oot_contracts::relink_invocation::RuntimeInvocation, HeadlessError> {
    use oot_contracts::relink_invocation::RuntimeInvocation;
    use oot_contracts::RuntimeLaunchConfig;

    layout
        .ensure_layout()
        .map_err(|e| HeadlessError::Layout(describe_macos_layout_error(&e)))?;

    let invocation = match settings_service {
        Some(svc)
            if svc.invocation().executable == runtime
                && svc.invocation().args.windows(2).any(|pair| {
                    pair[0] == "--user" && Path::new(&pair[1]) == layout.saves.as_path()
                }) =>
        {
            svc.invocation().clone()
        }
        _ => {
            let launch_cfg =
                RuntimeLaunchConfig::from_settings(settings).map_err(SettingsServiceError::from)?;
            RuntimeInvocation::new(&launch_cfg, runtime, &layout.saves)
                .map_err(SettingsServiceError::from)?
        }
    };
    Ok(invocation)
}

/// Executes one blocking macOS Continue session via [`oot_session::macos_lifecycle::run_macos_continue`]
/// using the default offline [`oot_saves::LocalOnlyBackend`] selection.
#[cfg(target_os = "macos")]
pub fn run_macos_session_blocking(
    layout: &oot_session::macos_lifecycle::MacosSessionLayout,
    invocation: &oot_contracts::relink_invocation::RuntimeInvocation,
    pull_operation: OperationId,
) -> oot_session::macos_lifecycle::MacosContinueOutcome {
    run_macos_session_blocking_with_relay(layout, invocation, pull_operation, None)
        .expect("unconfigured save relay always selects LocalOnlyBackend")
}

/// Executes one blocking macOS Continue session via [`oot_session::macos_lifecycle::run_macos_continue`]
/// with [`oot_saves::SelectedRelayBackend`] built from optional `save_relay` configuration.
#[cfg(target_os = "macos")]
pub fn run_macos_session_blocking_with_relay(
    layout: &oot_session::macos_lifecycle::MacosSessionLayout,
    invocation: &oot_contracts::relink_invocation::RuntimeInvocation,
    pull_operation: OperationId,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
) -> Result<oot_session::macos_lifecycle::MacosContinueOutcome, HeadlessError> {
    use oot_contracts::continue_session::ContinueSession;
    use oot_saves::{BackupLimits, SelectedRelayBackend};
    use oot_session::macos_lifecycle::{run_macos_continue, MacosContinueConfig};
    use std::sync::atomic::AtomicBool;

    let limits = BackupLimits::default();
    let mut backend = SelectedRelayBackend::from_config(save_relay, &layout.saves, limits)
        .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
    let cancel = AtomicBool::new(false);
    let mut flow = ContinueSession::idle_starting_at(pull_operation);
    Ok(run_macos_continue(
        &MacosContinueConfig {
            layout,
            invocation,
            limits,
            // TODO(remaining: U07 / U13 / M16): Wire `metal_cache_dir` from the macOS
            // Caches layout (`~/Library/Caches/OOT-Universal/metal-shader-cache`) and
            // pass validated Metal backend (`U07`) / MetalFX (`U13`) config here.
            metal_cache_dir: None,
            cancel: &cancel,
        },
        &mut backend,
        &mut flow,
    ))
}

/// Executes a pending post-exit push retry (`SessionEffect::Push`) on macOS under [`oot_saves::SaveRootLock`]
/// using the default offline [`oot_saves::LocalOnlyBackend`] selection.
#[cfg(target_os = "macos")]
pub fn run_macos_session_push_blocking(
    layout: &oot_session::macos_lifecycle::MacosSessionLayout,
    push_operation: OperationId,
) -> SessionPushOutcome {
    run_macos_session_push_blocking_with_relay(layout, push_operation, None)
}

/// Executes a pending post-exit push retry (`SessionEffect::Push`) on macOS under [`oot_saves::SaveRootLock`]
/// using [`oot_saves::SelectedRelayBackend`] built from optional `save_relay` configuration.
#[cfg(target_os = "macos")]
pub fn run_macos_session_push_blocking_with_relay(
    layout: &oot_session::macos_lifecycle::MacosSessionLayout,
    push_operation: OperationId,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
) -> SessionPushOutcome {
    use oot_contracts::SaveSyncFailure;
    use oot_saves::{
        BackupLimits, LockError, PersistedSaveRelaySession, RetryOutcome, SaveRootLock,
        SelectedRelayBackend,
    };

    if let Err(err) = layout.ensure_layout() {
        return SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            mtime: None,
            error: Some(describe_macos_layout_error(&err)),
        };
    }

    let limits = BackupLimits::default();
    let lock = match SaveRootLock::acquire(&layout.lock, &layout.saves) {
        Ok(lock) => lock,
        Err(err) => {
            let sync_status = match err {
                LockError::Busy => SaveSyncStatus::HeldElsewhere,
                _ => SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            };
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status,
                mtime: read_latest_save_mtime_unix_secs(&layout.saves)
                    .ok()
                    .flatten(),
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };

    let mut sess = match PersistedSaveRelaySession::open_locked(
        lock,
        layout.saves.clone(),
        layout.backups.clone(),
        layout.session_state.clone(),
        limits,
    ) {
        Ok(sess) => sess,
        Err(err) => {
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
                mtime: read_latest_save_mtime_unix_secs(&layout.saves)
                    .ok()
                    .flatten(),
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };

    let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
        .ok()
        .flatten();
    let mut backend = match SelectedRelayBackend::from_config(save_relay, &layout.saves, limits) {
        Ok(backend) => backend,
        Err(err) => {
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status: SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable),
                mtime,
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };
    match sess.retry_pending_push(&mut backend) {
        Ok(
            RetryOutcome::NothingPending
            | RetryOutcome::AlreadySynced { .. }
            | RetryOutcome::Pushed { .. },
        ) => SessionPushOutcome {
            event: SessionEvent::PushCompleted {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Synced,
            mtime,
            error: None,
        },
        Ok(RetryOutcome::StillOffline) => SessionPushOutcome {
            event: SessionEvent::PushCompleted {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::OfflineDeferred,
            mtime,
            error: None,
        },
        Ok(RetryOutcome::DeferredDirtySession) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::PendingPush,
            mtime,
            error: Some("save session remained dirty during push retry".to_owned()),
        },
        Ok(RetryOutcome::PushFailedDeferred) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable),
            mtime,
            error: Some("relay push failed during retry".to_owned()),
        },
        Ok(RetryOutcome::Conflict { .. }) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Conflict,
            mtime,
            error: Some("relay conflict detected during push retry".to_owned()),
        },
        Err(err) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            mtime,
            error: Some(redact_host_paths(&err.to_string())),
        },
    }
}

/// Executes a macOS Continue session via [`oot_session::macos_lifecycle::run_macos_continue`]
/// and feeds completion events and save status back into `app`.
#[cfg(target_os = "macos")]
pub(super) fn run_session_effect(
    app: &mut App,
    pull_operation: OperationId,
    runtime_override: Option<&Path>,
    settings_service: Option<&SettingsService>,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
    session_summary: &mut Option<SessionSummary>,
    macos_layout: Option<&oot_session::macos_lifecycle::MacosSessionLayout>,
) -> Result<(), HeadlessError> {
    let Some(runtime) = runtime_override else {
        return Err(HeadlessError::MissingRuntimePath);
    };
    let Some(layout) = macos_layout else {
        return Err(HeadlessError::Layout(
            "missing macOS Application Support layout for session".to_owned(),
        ));
    };

    let invocation = prepare_macos_session_invocation(
        runtime,
        layout,
        settings_service,
        &app.snapshot().settings,
    )?;
    let outcome =
        run_macos_session_blocking_with_relay(layout, &invocation, pull_operation, save_relay)?;

    for ev in outcome.events {
        app.apply(AppEvent::Session(ev));
    }
    app.apply(AppEvent::SyncStatus(outcome.sync_status));
    let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
        .ok()
        .flatten();
    app.apply(AppEvent::SaveMtime(mtime));
    let (slots, backups) = read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
    app.set_saves_slots_and_backups(slots, backups);

    let error = outcome
        .error
        .as_ref()
        .map(|e| redact_host_paths(&e.to_string()));

    *session_summary = Some(SessionSummary {
        exit: outcome
            .exit
            .map_or_else(|| "None".to_owned(), |e| format!("{e:?}")),
        sync_status: outcome.sync_status,
        error,
    });
    Ok(())
}

/// Prepares the [`oot_contracts::relink_invocation::RuntimeInvocation`] for an Android session.
#[cfg(target_os = "android")]
pub fn prepare_android_session_invocation(
    runtime: &Path,
    layout: &oot_session::android_lifecycle::AndroidSessionLayout,
    settings_service: Option<&SettingsService>,
    settings: &Settings,
) -> Result<oot_contracts::relink_invocation::RuntimeInvocation, HeadlessError> {
    use oot_contracts::relink_invocation::RuntimeInvocation;
    use oot_contracts::RuntimeLaunchConfig;

    layout
        .ensure_layout()
        .map_err(|e| HeadlessError::Layout(describe_android_layout_error(&e)))?;

    let invocation = match settings_service {
        Some(svc)
            if svc.invocation().executable == runtime
                && svc.invocation().args.windows(2).any(|pair| {
                    pair[0] == "--user" && Path::new(&pair[1]) == layout.saves.as_path()
                }) =>
        {
            svc.invocation().clone()
        }
        _ => {
            let launch_cfg =
                RuntimeLaunchConfig::from_settings(settings).map_err(SettingsServiceError::from)?;
            RuntimeInvocation::new(&launch_cfg, runtime, &layout.saves)
                .map_err(SettingsServiceError::from)?
        }
    };
    Ok(invocation)
}

/// Executes one blocking Android Continue session via [`oot_session::android_lifecycle::run_android_continue`]
/// using the default offline [`oot_saves::LocalOnlyBackend`] selection.
#[cfg(target_os = "android")]
pub fn run_android_session_blocking(
    layout: &oot_session::android_lifecycle::AndroidSessionLayout,
    invocation: &oot_contracts::relink_invocation::RuntimeInvocation,
    pull_operation: OperationId,
) -> oot_session::android_lifecycle::AndroidContinueOutcome {
    run_android_session_blocking_with_relay(layout, invocation, pull_operation, None)
        .expect("unconfigured save relay always selects LocalOnlyBackend")
}

/// Executes one blocking Android Continue session via [`oot_session::android_lifecycle::run_android_continue`]
/// with [`oot_saves::SelectedRelayBackend`] built from optional `save_relay` configuration.
#[cfg(target_os = "android")]
pub fn run_android_session_blocking_with_relay(
    layout: &oot_session::android_lifecycle::AndroidSessionLayout,
    invocation: &oot_contracts::relink_invocation::RuntimeInvocation,
    pull_operation: OperationId,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
) -> Result<oot_session::android_lifecycle::AndroidContinueOutcome, HeadlessError> {
    use oot_contracts::continue_session::ContinueSession;
    use oot_saves::{BackupLimits, SelectedRelayBackend};
    use oot_session::android_lifecycle::{run_android_continue, AndroidContinueConfig};
    use std::sync::atomic::AtomicBool;

    let limits = BackupLimits::default();
    let mut backend = SelectedRelayBackend::from_config(save_relay, &layout.saves, limits)
        .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
    let cancel = AtomicBool::new(false);
    let mut flow = ContinueSession::idle_starting_at(pull_operation);
    Ok(run_android_continue(
        &AndroidContinueConfig {
            layout,
            invocation,
            limits,
            shader_cache_dir: None,
            cancel: &cancel,
        },
        &mut backend,
        &mut flow,
    ))
}

/// Executes a pending post-exit push retry (`SessionEffect::Push`) on Android under [`oot_saves::SaveRootLock`]
/// using the default offline [`oot_saves::LocalOnlyBackend`] selection.
#[cfg(target_os = "android")]
pub fn run_android_session_push_blocking(
    layout: &oot_session::android_lifecycle::AndroidSessionLayout,
    push_operation: OperationId,
) -> SessionPushOutcome {
    run_android_session_push_blocking_with_relay(layout, push_operation, None)
}

/// Executes a pending post-exit push retry (`SessionEffect::Push`) on Android under [`oot_saves::SaveRootLock`]
/// using [`oot_saves::SelectedRelayBackend`] built from optional `save_relay` configuration.
#[cfg(target_os = "android")]
pub fn run_android_session_push_blocking_with_relay(
    layout: &oot_session::android_lifecycle::AndroidSessionLayout,
    push_operation: OperationId,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
) -> SessionPushOutcome {
    use oot_contracts::SaveSyncFailure;
    use oot_saves::{
        BackupLimits, LockError, PersistedSaveRelaySession, RetryOutcome, SaveRootLock,
        SelectedRelayBackend,
    };

    if let Err(err) = layout.ensure_layout() {
        return SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            mtime: None,
            error: Some(describe_android_layout_error(&err)),
        };
    }

    let limits = BackupLimits::default();
    let lock = match SaveRootLock::acquire(&layout.lock, &layout.saves) {
        Ok(lock) => lock,
        Err(err) => {
            let sync_status = match err {
                LockError::Busy => SaveSyncStatus::HeldElsewhere,
                _ => SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            };
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status,
                mtime: read_latest_save_mtime_unix_secs(&layout.saves)
                    .ok()
                    .flatten(),
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };

    let mut sess = match PersistedSaveRelaySession::open_locked(
        lock,
        layout.saves.clone(),
        layout.backups.clone(),
        layout.session_state.clone(),
        limits,
    ) {
        Ok(sess) => sess,
        Err(err) => {
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
                mtime: read_latest_save_mtime_unix_secs(&layout.saves)
                    .ok()
                    .flatten(),
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };

    let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
        .ok()
        .flatten();
    let mut backend = match SelectedRelayBackend::from_config(save_relay, &layout.saves, limits) {
        Ok(backend) => backend,
        Err(err) => {
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status: SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable),
                mtime,
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };
    match sess.retry_pending_push(&mut backend) {
        Ok(
            RetryOutcome::NothingPending
            | RetryOutcome::AlreadySynced { .. }
            | RetryOutcome::Pushed { .. },
        ) => SessionPushOutcome {
            event: SessionEvent::PushCompleted {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Synced,
            mtime,
            error: None,
        },
        Ok(RetryOutcome::StillOffline) => SessionPushOutcome {
            event: SessionEvent::PushCompleted {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::OfflineDeferred,
            mtime,
            error: None,
        },
        Ok(RetryOutcome::DeferredDirtySession) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::PendingPush,
            mtime,
            error: Some("save session remained dirty during push retry".to_owned()),
        },
        Ok(RetryOutcome::PushFailedDeferred) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable),
            mtime,
            error: Some("relay push failed during retry".to_owned()),
        },
        Ok(RetryOutcome::Conflict { .. }) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Conflict,
            mtime,
            error: Some("relay conflict detected during push retry".to_owned()),
        },
        Err(err) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            mtime,
            error: Some(redact_host_paths(&err.to_string())),
        },
    }
}

/// Executes an Android Continue session via [`oot_session::android_lifecycle::run_android_continue`]
/// and feeds completion events and save status back into `app`.
#[cfg(target_os = "android")]
pub(super) fn run_session_effect(
    app: &mut App,
    pull_operation: OperationId,
    runtime_override: Option<&Path>,
    settings_service: Option<&SettingsService>,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
    session_summary: &mut Option<SessionSummary>,
    android_layout: Option<&oot_session::android_lifecycle::AndroidSessionLayout>,
) -> Result<(), HeadlessError> {
    let Some(runtime) = runtime_override else {
        return Err(HeadlessError::MissingRuntimePath);
    };
    let Some(layout) = android_layout else {
        return Err(HeadlessError::Layout(
            "missing Android app-private layout for session".to_owned(),
        ));
    };

    let invocation = prepare_android_session_invocation(
        runtime,
        layout,
        settings_service,
        &app.snapshot().settings,
    )?;
    let outcome =
        run_android_session_blocking_with_relay(layout, &invocation, pull_operation, save_relay)?;

    for ev in outcome.events {
        app.apply(AppEvent::Session(ev));
    }
    app.apply(AppEvent::SyncStatus(outcome.sync_status));
    let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
        .ok()
        .flatten();
    app.apply(AppEvent::SaveMtime(mtime));
    let (slots, backups) = read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
    app.set_saves_slots_and_backups(slots, backups);

    let error = outcome
        .error
        .as_ref()
        .map(|e| redact_host_paths(&e.to_string()));

    *session_summary = Some(SessionSummary {
        exit: outcome
            .exit
            .map_or_else(|| "None".to_owned(), |e| format!("{e:?}")),
        sync_status: outcome.sync_status,
        error,
    });
    Ok(())
}

/// Prepares the [`oot_contracts::relink_invocation::RuntimeInvocation`] for an iOS session.
///
/// Physical iPhone/iPad Metal/UIKit in-process runtime handoff remains gated on `M17`.
#[cfg(target_os = "ios")]
pub fn prepare_ios_session_invocation(
    runtime: &Path,
    layout: &oot_session::ios_lifecycle::IosSessionLayout,
    settings_service: Option<&SettingsService>,
    settings: &Settings,
) -> Result<oot_contracts::relink_invocation::RuntimeInvocation, HeadlessError> {
    use oot_contracts::relink_invocation::RuntimeInvocation;
    use oot_contracts::RuntimeLaunchConfig;

    layout
        .ensure_layout()
        .map_err(|e| HeadlessError::Layout(describe_ios_layout_error(&e)))?;

    let invocation = match settings_service {
        Some(svc)
            if svc.invocation().executable == runtime
                && svc.invocation().args.windows(2).any(|pair| {
                    pair[0] == "--user" && Path::new(&pair[1]) == layout.saves.as_path()
                }) =>
        {
            svc.invocation().clone()
        }
        _ => {
            let launch_cfg =
                RuntimeLaunchConfig::from_settings(settings).map_err(SettingsServiceError::from)?;
            RuntimeInvocation::new(&launch_cfg, runtime, &layout.saves)
                .map_err(SettingsServiceError::from)?
        }
    };
    Ok(invocation)
}

/// Executes one blocking iOS Continue session via [`oot_session::ios_lifecycle::run_ios_continue`]
/// using the default offline [`oot_saves::LocalOnlyBackend`] selection.
#[cfg(target_os = "ios")]
pub fn run_ios_session_blocking(
    layout: &oot_session::ios_lifecycle::IosSessionLayout,
    invocation: &oot_contracts::relink_invocation::RuntimeInvocation,
    pull_operation: OperationId,
) -> oot_session::ios_lifecycle::IosContinueOutcome {
    run_ios_session_blocking_with_relay(layout, invocation, pull_operation, None)
        .expect("unconfigured save relay always selects LocalOnlyBackend")
}

/// Executes one blocking iOS Continue session via [`oot_session::ios_lifecycle::run_ios_continue`]
/// with [`oot_saves::SelectedRelayBackend`] built from optional `save_relay` configuration.
#[cfg(target_os = "ios")]
pub fn run_ios_session_blocking_with_relay(
    layout: &oot_session::ios_lifecycle::IosSessionLayout,
    invocation: &oot_contracts::relink_invocation::RuntimeInvocation,
    pull_operation: OperationId,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
) -> Result<oot_session::ios_lifecycle::IosContinueOutcome, HeadlessError> {
    use oot_contracts::continue_session::ContinueSession;
    use oot_saves::{BackupLimits, SelectedRelayBackend};
    use oot_session::ios_lifecycle::{run_ios_continue, IosContinueConfig};
    use std::sync::atomic::AtomicBool;

    let limits = BackupLimits::default();
    let mut backend = SelectedRelayBackend::from_config(save_relay, &layout.saves, limits)
        .map_err(|e| HeadlessError::Saves(redact_host_paths(&e.to_string())))?;
    let cancel = AtomicBool::new(false);
    let mut flow = ContinueSession::idle_starting_at(pull_operation);
    Ok(run_ios_continue(
        &IosContinueConfig {
            layout,
            invocation,
            limits,
            metal_cache_dir: None,
            cancel: &cancel,
        },
        &mut backend,
        &mut flow,
    ))
}

/// Executes a pending post-exit push retry (`SessionEffect::Push`) on iOS under [`oot_saves::SaveRootLock`]
/// using the default offline [`oot_saves::LocalOnlyBackend`] selection.
#[cfg(target_os = "ios")]
pub fn run_ios_session_push_blocking(
    layout: &oot_session::ios_lifecycle::IosSessionLayout,
    push_operation: OperationId,
) -> SessionPushOutcome {
    run_ios_session_push_blocking_with_relay(layout, push_operation, None)
}

/// Executes a pending post-exit push retry (`SessionEffect::Push`) on iOS under [`oot_saves::SaveRootLock`]
/// using [`oot_saves::SelectedRelayBackend`] built from optional `save_relay` configuration.
#[cfg(target_os = "ios")]
pub fn run_ios_session_push_blocking_with_relay(
    layout: &oot_session::ios_lifecycle::IosSessionLayout,
    push_operation: OperationId,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
) -> SessionPushOutcome {
    use oot_contracts::SaveSyncFailure;
    use oot_saves::{
        BackupLimits, LockError, PersistedSaveRelaySession, RetryOutcome, SaveRootLock,
        SelectedRelayBackend,
    };

    if let Err(err) = layout.ensure_layout() {
        return SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            mtime: None,
            error: Some(describe_ios_layout_error(&err)),
        };
    }

    let limits = BackupLimits::default();
    let lock = match SaveRootLock::acquire(&layout.lock, &layout.saves) {
        Ok(lock) => lock,
        Err(err) => {
            let sync_status = match err {
                LockError::Busy => SaveSyncStatus::HeldElsewhere,
                _ => SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            };
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status,
                mtime: read_latest_save_mtime_unix_secs(&layout.saves)
                    .ok()
                    .flatten(),
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };

    let mut sess = match PersistedSaveRelaySession::open_locked(
        lock,
        layout.saves.clone(),
        layout.backups.clone(),
        layout.session_state.clone(),
        limits,
    ) {
        Ok(sess) => sess,
        Err(err) => {
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
                mtime: read_latest_save_mtime_unix_secs(&layout.saves)
                    .ok()
                    .flatten(),
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };

    let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
        .ok()
        .flatten();
    let mut backend = match SelectedRelayBackend::from_config(save_relay, &layout.saves, limits) {
        Ok(backend) => backend,
        Err(err) => {
            return SessionPushOutcome {
                event: SessionEvent::PushFailed {
                    operation: push_operation,
                },
                sync_status: SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable),
                mtime,
                error: Some(redact_host_paths(&err.to_string())),
            };
        }
    };
    match sess.retry_pending_push(&mut backend) {
        Ok(
            RetryOutcome::NothingPending
            | RetryOutcome::AlreadySynced { .. }
            | RetryOutcome::Pushed { .. },
        ) => SessionPushOutcome {
            event: SessionEvent::PushCompleted {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Synced,
            mtime,
            error: None,
        },
        Ok(RetryOutcome::StillOffline) => SessionPushOutcome {
            event: SessionEvent::PushCompleted {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::OfflineDeferred,
            mtime,
            error: None,
        },
        Ok(RetryOutcome::DeferredDirtySession) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::PendingPush,
            mtime,
            error: Some("save session remained dirty during push retry".to_owned()),
        },
        Ok(RetryOutcome::PushFailedDeferred) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::RelayUnavailable),
            mtime,
            error: Some("relay push failed during retry".to_owned()),
        },
        Ok(RetryOutcome::Conflict { .. }) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Conflict,
            mtime,
            error: Some("relay conflict detected during push retry".to_owned()),
        },
        Err(err) => SessionPushOutcome {
            event: SessionEvent::PushFailed {
                operation: push_operation,
            },
            sync_status: SaveSyncStatus::Failed(SaveSyncFailure::StorageError),
            mtime,
            error: Some(redact_host_paths(&err.to_string())),
        },
    }
}

/// Executes an iOS Continue session via [`oot_session::ios_lifecycle::run_ios_continue`]
/// and feeds completion events and save status back into `app`.
#[cfg(target_os = "ios")]
pub(super) fn run_session_effect(
    app: &mut App,
    pull_operation: OperationId,
    runtime_override: Option<&Path>,
    settings_service: Option<&SettingsService>,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
    session_summary: &mut Option<SessionSummary>,
    ios_layout: Option<&oot_session::ios_lifecycle::IosSessionLayout>,
) -> Result<(), HeadlessError> {
    let Some(runtime) = runtime_override else {
        return Err(HeadlessError::MissingRuntimePath);
    };
    let Some(layout) = ios_layout else {
        return Err(HeadlessError::Layout(
            "missing iOS container layout for session".to_owned(),
        ));
    };

    let invocation = prepare_ios_session_invocation(
        runtime,
        layout,
        settings_service,
        &app.snapshot().settings,
    )?;
    let outcome =
        run_ios_session_blocking_with_relay(layout, &invocation, pull_operation, save_relay)?;

    for ev in outcome.events {
        app.apply(AppEvent::Session(ev));
    }
    app.apply(AppEvent::SyncStatus(outcome.sync_status));
    let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
        .ok()
        .flatten();
    app.apply(AppEvent::SaveMtime(mtime));
    let (slots, backups) = read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
    app.set_saves_slots_and_backups(slots, backups);

    let error = outcome
        .error
        .as_ref()
        .map(|e| redact_host_paths(&e.to_string()));

    *session_summary = Some(SessionSummary {
        exit: outcome
            .exit
            .map_or_else(|| "None".to_owned(), |e| format!("{e:?}")),
        sync_status: outcome.sync_status,
        error,
    });
    Ok(())
}

/// Rejects live Continue session execution on unsupported hosts with [`HeadlessError::SessionUnsupportedOnHost`].
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    target_os = "ios",
    windows
)))]
pub(super) fn run_session_effect(
    _app: &mut App,
    _pull_operation: OperationId,
    runtime_override: Option<&Path>,
    _settings_service: Option<&SettingsService>,
    _save_relay: Option<&oot_saves::RelayBackendConfig>,
    _session_summary: &mut Option<SessionSummary>,
) -> Result<(), HeadlessError> {
    let _ = runtime_override;
    Err(HeadlessError::SessionUnsupportedOnHost)
}

/// Executes a Linux `SessionEffect::Push` retry and feeds the completion back into `app`.
#[cfg(target_os = "linux")]
pub(super) fn run_session_push_effect(
    app: &mut App,
    push_operation: OperationId,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
    session_summary: &mut Option<SessionSummary>,
    linux_layout: Option<&oot_platform_support::linux_paths::LinuxSaveLayout>,
) -> Result<(), HeadlessError> {
    let Some(layout) = linux_layout else {
        return Err(HeadlessError::Layout(
            "missing XDG data/state layout for Linux session push retry".to_owned(),
        ));
    };
    let outcome = run_linux_session_push_blocking_with_relay(layout, push_operation, save_relay);
    app.apply(AppEvent::Session(outcome.event));
    app.apply(AppEvent::SyncStatus(outcome.sync_status));
    app.apply(AppEvent::SaveMtime(outcome.mtime));
    let (slots, backups) = read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
    app.set_saves_slots_and_backups(slots, backups);
    *session_summary = Some(SessionSummary {
        exit: "RetryPush".to_owned(),
        sync_status: outcome.sync_status,
        error: outcome.error,
    });
    Ok(())
}

/// Executes a Windows `SessionEffect::Push` retry and feeds the completion back into `app`.
#[cfg(windows)]
pub(super) fn run_session_push_effect(
    app: &mut App,
    push_operation: OperationId,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
    session_summary: &mut Option<SessionSummary>,
    windows_layout: Option<&oot_session::windows_lifecycle::WindowsSessionLayout>,
) -> Result<(), HeadlessError> {
    let Some(layout) = windows_layout else {
        return Err(HeadlessError::Layout(
            "missing Windows AppData layout for session push retry".to_owned(),
        ));
    };
    let outcome = run_windows_session_push_blocking_with_relay(layout, push_operation, save_relay);
    app.apply(AppEvent::Session(outcome.event));
    app.apply(AppEvent::SyncStatus(outcome.sync_status));
    app.apply(AppEvent::SaveMtime(outcome.mtime));
    let (slots, backups) = read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
    app.set_saves_slots_and_backups(slots, backups);
    *session_summary = Some(SessionSummary {
        exit: "RetryPush".to_owned(),
        sync_status: outcome.sync_status,
        error: outcome.error,
    });
    Ok(())
}

/// Executes a macOS `SessionEffect::Push` retry and feeds the completion back into `app`.
#[cfg(target_os = "macos")]
pub(super) fn run_session_push_effect(
    app: &mut App,
    push_operation: OperationId,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
    session_summary: &mut Option<SessionSummary>,
    macos_layout: Option<&oot_session::macos_lifecycle::MacosSessionLayout>,
) -> Result<(), HeadlessError> {
    let Some(layout) = macos_layout else {
        return Err(HeadlessError::Layout(
            "missing macOS Application Support layout for session push retry".to_owned(),
        ));
    };
    let outcome = run_macos_session_push_blocking_with_relay(layout, push_operation, save_relay);
    app.apply(AppEvent::Session(outcome.event));
    app.apply(AppEvent::SyncStatus(outcome.sync_status));
    app.apply(AppEvent::SaveMtime(outcome.mtime));
    let (slots, backups) = read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
    app.set_saves_slots_and_backups(slots, backups);
    *session_summary = Some(SessionSummary {
        exit: "RetryPush".to_owned(),
        sync_status: outcome.sync_status,
        error: outcome.error,
    });
    Ok(())
}

/// Executes an Android `SessionEffect::Push` retry and feeds the completion back into `app`.
#[cfg(target_os = "android")]
pub(super) fn run_session_push_effect(
    app: &mut App,
    push_operation: OperationId,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
    session_summary: &mut Option<SessionSummary>,
    android_layout: Option<&oot_session::android_lifecycle::AndroidSessionLayout>,
) -> Result<(), HeadlessError> {
    let Some(layout) = android_layout else {
        return Err(HeadlessError::Layout(
            "missing Android app-private layout for session push retry".to_owned(),
        ));
    };
    let outcome = run_android_session_push_blocking_with_relay(layout, push_operation, save_relay);
    app.apply(AppEvent::Session(outcome.event));
    app.apply(AppEvent::SyncStatus(outcome.sync_status));
    app.apply(AppEvent::SaveMtime(outcome.mtime));
    let (slots, backups) = read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
    app.set_saves_slots_and_backups(slots, backups);
    *session_summary = Some(SessionSummary {
        exit: "RetryPush".to_owned(),
        sync_status: outcome.sync_status,
        error: outcome.error,
    });
    Ok(())
}

/// Executes an iOS `SessionEffect::Push` retry and feeds the completion back into `app`.
#[cfg(target_os = "ios")]
pub(super) fn run_session_push_effect(
    app: &mut App,
    push_operation: OperationId,
    save_relay: Option<&oot_saves::RelayBackendConfig>,
    session_summary: &mut Option<SessionSummary>,
    ios_layout: Option<&oot_session::ios_lifecycle::IosSessionLayout>,
) -> Result<(), HeadlessError> {
    let Some(layout) = ios_layout else {
        return Err(HeadlessError::Layout(
            "missing iOS container layout for session push retry".to_owned(),
        ));
    };
    let outcome = run_ios_session_push_blocking_with_relay(layout, push_operation, save_relay);
    app.apply(AppEvent::Session(outcome.event));
    app.apply(AppEvent::SyncStatus(outcome.sync_status));
    app.apply(AppEvent::SaveMtime(outcome.mtime));
    let (slots, backups) = read_saves_slots_and_backups(Some(&layout.saves), Some(layout));
    app.set_saves_slots_and_backups(slots, backups);
    *session_summary = Some(SessionSummary {
        exit: "RetryPush".to_owned(),
        sync_status: outcome.sync_status,
        error: outcome.error,
    });
    Ok(())
}

/// Rejects live session push retries on unsupported hosts with [`HeadlessError::SessionUnsupportedOnHost`].
#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "android",
    target_os = "ios",
    windows
)))]
pub(super) fn run_session_push_effect(
    _app: &mut App,
    _push_operation: OperationId,
    _save_relay: Option<&oot_saves::RelayBackendConfig>,
    _session_summary: &mut Option<SessionSummary>,
) -> Result<(), HeadlessError> {
    Err(HeadlessError::SessionUnsupportedOnHost)
}
