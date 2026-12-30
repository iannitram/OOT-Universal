//! Desktop GUI binary entrypoint for `oot-launcher-ui` (E8 + E9 + F12).

use std::process::ExitCode;

/// Runs the desktop Slint launcher UI and maps any startup or runtime error to exit code `1`.
#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn main() -> ExitCode {
    match desktop::run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("oot-launcher-ui error: {err}");
            ExitCode::from(1)
        }
    }
}

/// Exits cleanly with an error code on mobile targets where the desktop UI is unsupported.
// TODO(remaining: M18 / G6): Replace this mobile stub with a `#[cfg(target_os = "android")]`
// `android_main(AndroidApp)` entrypoint using Slint's `android-activity` backend +
// `android_pad` controller bridge (`M18` / `#198`).
// Preserve `M10` host-path redaction and `SaveRootLock` handoff on app pause/background.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn main() -> ExitCode {
    eprintln!("oot-launcher-ui desktop UI is not supported on this target");
    ExitCode::from(1)
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod desktop {
    use std::cell::RefCell;
    use std::path::PathBuf;
    use std::rc::{Rc, Weak};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};
    use std::time::{Duration, Instant};

    use oot_contracts::continue_session::{Effect as SessionEffect, Event as SessionEvent};
    use oot_contracts::setup_progress::{AttemptId, SetupEvent};
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    use oot_contracts::SaveSyncFailure;
    use oot_contracts::{
        AboutSummary, Architecture, CopyIdentity, LaunchMode, LicenseInfo, SaveBackupSummary,
        SaveSlotSummary, SaveSyncStatus, Settings, TargetPlatform, TargetProfile, ToolchainConsent,
    };
    use oot_launcher::file_picker::{FilePicker, FilePickerEffect, PickerEntryKind, PickerLimits};
    use oot_launcher::headless::{
        apply_cli_upscaling_overrides, build_production_setup_service, build_saves_view_model,
        execute_saves_effect_with_relay_and_builtin, execute_steam_effect, host_target_profile,
        init_settings_service, inspect_builtin_relay_for_config, parse_args, redact_host_paths,
        resolve_generation_runtime_executable, resolve_relay_app_dirs_for_config,
        resolve_user_dir_for_config, run_builtin_oauth_signin_for_slug, run_legacy_save_import,
        sign_out_builtin_relay_for_config, try_resolve_env_defaults, HeadlessConfig, HeadlessError,
    };
    #[cfg(windows)]
    use oot_launcher::headless::{
        ensure_windows_toolchain_provisioned, prepare_windows_session_invocation,
        read_saves_slots_and_backups, resolve_windows_layout_for_config,
        run_windows_session_blocking_with_relay_and_builtin,
        run_windows_session_push_blocking_with_relay_and_builtin,
        should_auto_provision_windows_toolchain,
    };
    #[cfg(target_os = "linux")]
    use oot_launcher::headless::{
        prepare_linux_session_invocation, probe_linux_udmabuf, read_saves_slots_and_backups,
        resolve_linux_layout_for_config, run_linux_session_blocking_with_relay_and_builtin,
        run_linux_session_push_blocking_with_relay_and_builtin,
        udmabuf_remediation_for_session_failure,
    };
    #[cfg(target_os = "macos")]
    use oot_launcher::headless::{
        prepare_macos_session_invocation, read_saves_slots_and_backups,
        resolve_macos_layout_for_config, run_macos_session_blocking_with_relay_and_builtin,
        run_macos_session_push_blocking_with_relay_and_builtin,
    };
    use oot_launcher::services::{
        SettingsService, SetupRequest, SetupService, SyntheticSetupService,
    };
    use oot_launcher::{read_latest_save_mtime_unix_secs, AppEffect, AppEvent};
    use oot_launcher_ui::input::{GamepadConfig, GamepadPoller};
    use oot_launcher_ui::{
        apply_completed_session_batch, apply_production_setup_error, build_app_from_config,
        sync_picker_to_window, LauncherUiController, MainWindow, UiIntent, UiRelayProvider,
    };
    use slint::{ComponentHandle, Timer, TimerMode};

    /// Batch of session events and refreshed save state delivered from the background runner thread.
    struct SessionCompletion {
        events: Vec<SessionEvent>,
        sync_status: SaveSyncStatus,
        mtime: Option<u64>,
        slots: Vec<SaveSlotSummary>,
        backups: Vec<SaveBackupSummary>,
        resume_gamepad: bool,
    }

    /// Background built-in OAuth sign-in completion delivered to the Slint UI thread.
    struct RelayAuthCompletion {
        provider: UiRelayProvider,
        connected: bool,
        status: String,
    }

    /// Best-effort open of an HTTPS OAuth authorization URL in the system default browser.
    fn open_browser_url(url: &str) {
        if !url.starts_with("https://") || url.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return;
        }
        #[cfg(windows)]
        {
            // Use `rundll32 url.dll,FileProtocolHandler` rather than `cmd /C start` so `&`
            // query-parameter separators in OAuth URLs are never interpreted by `cmd.exe`.
            let _ = std::process::Command::new("rundll32")
                .args(["url.dll,FileProtocolHandler", url])
                .spawn();
        }
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open").arg(url).spawn();
        }
        #[cfg(target_os = "linux")]
        {
            let _ = std::process::Command::new("xdg-open").arg(url).spawn();
        }
    }

    /// Runs production setup for `nup_path`, projects progress/completion onto `controller`,
    /// and returns the resolved generation runtime executable path when setup verifies.
    fn execute_production_setup(
        config: &HeadlessConfig,
        attempt: AttemptId,
        nup_path: PathBuf,
        controller: &LauncherUiController,
    ) -> Option<PathBuf> {
        let consent = if config.grant_toolchain_consent {
            ToolchainConsent::Granted
        } else {
            controller.snapshot().setup_view.toolchain_consent
        };
        #[cfg(windows)]
        if consent == ToolchainConsent::Granted && should_auto_provision_windows_toolchain(config) {
            controller.with_app(|app| {
                app.set_setup_progress(50, "Provisioning verified Windows build toolchain...");
            });
            if let Err(err) = ensure_windows_toolchain_provisioned(config) {
                eprintln!(
                    "oot-launcher-ui Windows toolchain provisioning error: {}",
                    redact_host_paths(&err.to_string())
                );
                apply_production_setup_error(controller, attempt, &err);
                return None;
            }
        }
        let mut prod_svc = match build_production_setup_service(config, None) {
            Ok(svc) => svc,
            Err(err) => {
                eprintln!(
                    "oot-launcher-ui production setup error: {}",
                    redact_host_paths(&err.to_string())
                );
                apply_production_setup_error(controller, attempt, &err);
                return None;
            }
        };
        let outcome = match prod_svc.run_setup(
            &SetupRequest::for_nup(attempt, nup_path, consent),
            &mut |u| {
                controller.with_app(|app| {
                    app.set_setup_progress(u.progress_per_mille, u.status_message);
                });
                controller.apply_event(AppEvent::SetupProgress {
                    attempt,
                    progress_per_mille: u.progress_per_mille,
                });
            },
        ) {
            Ok(outcome) => outcome,
            Err(err) => {
                let wrapped = HeadlessError::Setup(err);
                eprintln!(
                    "oot-launcher-ui production setup error: {}",
                    redact_host_paths(&wrapped.to_string())
                );
                apply_production_setup_error(controller, attempt, &wrapped);
                return None;
            }
        };
        let verified_relink = if outcome.generation_verified {
            prod_svc
                .last_generation()
                .map(|gen_dir| resolve_generation_runtime_executable(&gen_dir))
        } else {
            None
        };
        for ev in outcome.events {
            controller.apply_event(AppEvent::Setup(ev));
        }
        verified_relink
    }

    /// Runs the synthetic setup service synchronously and feeds stage progress and completion into `controller`.
    fn execute_synthetic_setup(
        setup_service: &mut SyntheticSetupService,
        attempt: AttemptId,
        controller: &LauncherUiController,
    ) {
        // Drive the synthetic setup pipeline in-process and forward each event to the UI controller.
        let Ok(outcome) = setup_service.run_setup(
            &SetupRequest::synthetic(attempt, ToolchainConsent::NotRequired),
            &mut |update| {
                if let Some(SetupEvent::StageCompleted { .. }) = update.event {
                    controller.apply_event(AppEvent::SetupProgress {
                        attempt,
                        progress_per_mille: update.progress_per_mille,
                    });
                }
            },
        ) else {
            return;
        };
        for ev in outcome.events {
            controller.apply_event(AppEvent::Setup(ev));
        }
    }

    /// Resolves the initial directory opened by `FilePicker` from `--browse-root`, `HOME`, or `USERPROFILE`.
    fn default_browse_root(config: &HeadlessConfig) -> Option<PathBuf> {
        let root = config.browse_root.clone().or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        });
        #[cfg(windows)]
        let root = root.or_else(|| {
            std::env::var_os("USERPROFILE")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        });
        root
    }

    /// Updates `picker_slot`, `selected_nup`, and Slint modal state after a [`FilePickerEffect`].
    fn handle_picker_effect(
        effect: Option<FilePickerEffect>,
        picker_slot: &RefCell<Option<FilePicker>>,
        selected_nup: &RefCell<Option<PathBuf>>,
        controller: &LauncherUiController,
    ) {
        match effect {
            Some(FilePickerEffect::SelectedFile(path)) => {
                *selected_nup.borrow_mut() = Some(path);
                *picker_slot.borrow_mut() = None;
                sync_picker_to_window(controller.window(), None);
                controller.with_app(|app| {
                    app.mark_setup_unstarted();
                    app.set_setup_progress(0, "Selected game copy ready for verification.");
                });
            }
            Some(FilePickerEffect::Cancelled) => {
                *picker_slot.borrow_mut() = None;
                sync_picker_to_window(controller.window(), None);
            }
            Some(FilePickerEffect::EnteredDirectory) | None => {
                sync_picker_to_window(controller.window(), picker_slot.borrow().as_ref());
            }
        }
    }

    /// Parses CLI arguments, initializes services and the Slint window, polls gamepads, and runs the UI loop.
    pub fn run() -> Result<(), String> {
        let mut config =
            parse_args(std::env::args().skip(1)).map_err(|e| redact_host_paths(&e.to_string()))?;
        try_resolve_env_defaults(&mut config).map_err(|e| redact_host_paths(&e.to_string()))?;

        #[cfg(target_os = "linux")]
        let linux_layout = resolve_linux_layout_for_config(&config)
            .map_err(|e| redact_host_paths(&e.to_string()))?;
        #[cfg(target_os = "macos")]
        let macos_layout = resolve_macos_layout_for_config(&config)
            .map_err(|e| redact_host_paths(&e.to_string()))?;
        #[cfg(windows)]
        let windows_layout = resolve_windows_layout_for_config(&config)
            .map_err(|e| redact_host_paths(&e.to_string()))?;

        let effective_user_dir = resolve_user_dir_for_config(
            &config,
            #[cfg(target_os = "linux")]
            linux_layout.as_ref(),
            #[cfg(target_os = "macos")]
            macos_layout.as_ref(),
            #[cfg(windows)]
            windows_layout.as_ref(),
        );

        if config.import_legacy_saves {
            run_legacy_save_import(
                #[cfg(target_os = "linux")]
                linux_layout.as_ref(),
            )
            .map_err(|e| redact_host_paths(&e.to_string()))?;
        }

        let mut settings_service = init_settings_service(&config, effective_user_dir.as_deref())
            .map_err(|e| redact_host_paths(&e.to_string()))?;

        let loaded_settings = settings_service
            .as_ref()
            .map_or_else(Settings::default, SettingsService::current);
        let initial_settings = apply_cli_upscaling_overrides(
            &config,
            loaded_settings,
            settings_service.as_mut(),
            host_target_profile(),
        )
        .map_err(|e| redact_host_paths(&e.to_string()))?;

        let saves_vm = build_saves_view_model(
            effective_user_dir.as_deref(),
            #[cfg(target_os = "linux")]
            linux_layout.as_ref(),
            #[cfg(target_os = "macos")]
            macos_layout.as_ref(),
            #[cfg(windows)]
            windows_layout.as_ref(),
        );

        let mut app =
            build_app_from_config(&config, initial_settings, saves_vm, default_about_summary());
        if (config.production_setup || config.setup_nup.is_some()) && config.grant_toolchain_consent
        {
            app.set_toolchain_consent(ToolchainConsent::Granted);
        }
        if let Some(saves_dir) = effective_user_dir.as_deref() {
            if let Ok(mtime) = read_latest_save_mtime_unix_secs(saves_dir) {
                app.set_save_mtime(mtime);
            }
        }

        let window = MainWindow::new().map_err(|e| redact_host_paths(&e.to_string()))?;
        let _ = slint::set_xdg_app_id("oot-universal");
        if config.launch_mode() == LaunchMode::GameMode {
            window.window().set_fullscreen(true);
        }

        let settings_cell = Rc::new(RefCell::new(settings_service));
        let setup_cell = Rc::new(RefCell::new(SyntheticSetupService::new()));
        let picker_cell: Rc<RefCell<Option<FilePicker>>> = Rc::new(RefCell::new(None));
        let selected_nup_cell: Rc<RefCell<Option<PathBuf>>> =
            Rc::new(RefCell::new(config.setup_nup.clone()));
        let active_runtime_cell: Rc<RefCell<Option<PathBuf>>> =
            Rc::new(RefCell::new(config.runtime.clone()));
        let controller_slot: Rc<RefCell<Weak<LauncherUiController>>> =
            Rc::new(RefCell::new(Weak::new()));
        let gamepad_paused = Arc::new(AtomicBool::new(false));
        let (session_tx, session_rx) = mpsc::channel::<SessionCompletion>();
        let (relay_tx, relay_rx) = mpsc::channel::<RelayAuthCompletion>();
        let builtin_relay_roots = resolve_relay_app_dirs_for_config(
            config.config_home.as_deref(),
            config.data_home.as_deref(),
            config.allow_host_autodiscover(),
        );
        let config_rc = Rc::new(config);
        let builtin_roots_rc = Rc::new(builtin_relay_roots);

        #[cfg(target_os = "linux")]
        let layout_rc = Rc::new(linux_layout);
        #[cfg(target_os = "macos")]
        let layout_rc = Rc::new(macos_layout);
        #[cfg(windows)]
        let layout_rc = Rc::new(windows_layout);

        let settings_for_fx = Rc::clone(&settings_cell);
        let setup_for_fx = Rc::clone(&setup_cell);
        let picker_for_fx = Rc::clone(&picker_cell);
        let selected_nup_for_fx = Rc::clone(&selected_nup_cell);
        let active_runtime_for_fx = Rc::clone(&active_runtime_cell);
        let controller_for_fx = Rc::clone(&controller_slot);
        let config_for_fx = Rc::clone(&config_rc);
        let builtin_roots_for_fx = Rc::clone(&builtin_roots_rc);
        let paused_for_fx = Arc::clone(&gamepad_paused);
        let session_tx_for_fx = session_tx.clone();
        #[cfg(any(target_os = "linux", target_os = "macos", windows))]
        let layout_for_fx = Rc::clone(&layout_rc);

        let controller = Rc::new(LauncherUiController::bind(window, app, move |effect| {
            let Some(ctrl) = controller_for_fx.borrow().upgrade() else {
                return;
            };
            match effect {
                AppEffect::ApplySettings(settings) => {
                    if let Some(svc) = settings_for_fx.borrow_mut().as_mut() {
                        if let Err(err) = svc.apply(settings) {
                            eprintln!(
                                "oot-launcher-ui settings error: {}",
                                redact_host_paths(&err.to_string())
                            );
                        }
                    }
                }
                AppEffect::BrowseCopy => {
                    let Some(root) = default_browse_root(&config_for_fx) else {
                        ctrl.with_app(|a| {
                            a.set_setup_progress(
                                0,
                                "Pass --browse-root or set HOME to browse for a game copy.",
                            );
                        });
                        return;
                    };
                    match FilePicker::open(&root, PickerLimits::default()) {
                        Ok(picker) => {
                            sync_picker_to_window(ctrl.window(), Some(&picker));
                            *picker_for_fx.borrow_mut() = Some(picker);
                        }
                        Err(err) => {
                            let redacted = redact_host_paths(&err.to_string());
                            eprintln!("oot-launcher-ui file picker error: {redacted}");
                            ctrl.with_app(|a| {
                                a.set_setup_progress(
                                    0,
                                    format!("Cannot browse directory: {redacted}"),
                                );
                            });
                        }
                    }
                }
                AppEffect::StartSetup { attempt } => {
                    let nup_opt = selected_nup_for_fx.borrow().clone();
                    if config_for_fx.synthetic_setup && !config_for_fx.production_setup {
                        execute_synthetic_setup(&mut setup_for_fx.borrow_mut(), attempt, &ctrl);
                    } else if config_for_fx.production_setup || nup_opt.is_some() {
                        let Some(nup_path) = nup_opt else {
                            ctrl.with_app(|a| {
                                a.mark_setup_unstarted();
                                a.set_setup_progress(
                                    0,
                                    "Select a verified game copy before starting setup.",
                                );
                            });
                            return;
                        };
                        // TODO(remaining: U04 / M16 / M18 / #198): `execute_production_setup`
                        // currently delegates to `build_production_setup_service(config, None)`
                        // synchronously on the Slint UI thread, which (a) returns
                        // `UnsupportedOnHost` on macOS (`M16`) and Android (`M18`/`#198`),
                        // (b) relies on CLI build-path flags rather than GUI-discovered default
                        // layout roots when launched from a desktop icon, and (c) blocks the
                        // UI event loop during long builds. Move setup execution onto a worker
                        // thread streaming `SetupUpdate` over `mpsc` and wire macOS/Android
                        // production setup services once implemented, preserving `M10` redaction
                        // and `R11` (`RELINK_NO_UPDATE_CHECK=1`).
                        if let Some(built_relink) =
                            execute_production_setup(&config_for_fx, attempt, nup_path, &ctrl)
                        {
                            if config_for_fx.runtime.is_none() {
                                *active_runtime_for_fx.borrow_mut() = Some(built_relink);
                            }
                        }
                    } else if config_for_fx.auto_setup {
                        execute_synthetic_setup(&mut setup_for_fx.borrow_mut(), attempt, &ctrl);
                    } else {
                        ctrl.with_app(|a| {
                            a.mark_setup_unstarted();
                            a.set_setup_progress(
                                0,
                                "Select a game copy or run with --auto-setup / --synthetic-setup.",
                            );
                        });
                    }
                }
                AppEffect::Session(SessionEffect::Pull { operation }) => {
                    #[cfg(target_os = "linux")]
                    {
                        let Some(runtime) = active_runtime_for_fx.borrow().clone() else {
                            ctrl.apply_event(AppEvent::Session(SessionEvent::PullFailed {
                                operation,
                            }));
                            return;
                        };
                        let Some(layout) = layout_for_fx.as_ref().clone() else {
                            ctrl.apply_event(AppEvent::Session(SessionEvent::PullFailed {
                                operation,
                            }));
                            return;
                        };
                        let invocation = {
                            let settings_ref = settings_for_fx.borrow();
                            let snap = ctrl.snapshot();
                            match prepare_linux_session_invocation(
                                &runtime,
                                &layout,
                                settings_ref.as_ref(),
                                &snap.settings,
                            ) {
                                Ok(inv) => inv,
                                Err(err) => {
                                    eprintln!(
                                        "oot-launcher-ui session invocation error: {}",
                                        redact_host_paths(&err.to_string())
                                    );
                                    ctrl.apply_event(AppEvent::Session(SessionEvent::PullFailed {
                                        operation,
                                    }));
                                    return;
                                }
                            }
                        };
                        paused_for_fx.store(true, Ordering::Release);
                        let tx = session_tx_for_fx.clone();
                        let save_relay = config_for_fx.save_relay.clone();
                        let builtin_roots = (*builtin_roots_for_fx).clone();
                        let udmabuf_status = probe_linux_udmabuf();
                        if std::thread::Builder::new()
                            .name("oot-session".to_owned())
                            .spawn(move || {
                                let (events, sync_status) =
                                    match run_linux_session_blocking_with_relay_and_builtin(
                                        &layout,
                                        &invocation,
                                        operation,
                                        save_relay.as_ref(),
                                        builtin_roots.as_ref(),
                                    ) {
                                        Ok(report) => {
                                            if let Some(hint) =
                                                udmabuf_remediation_for_session_failure(
                                                    report.error.is_some(),
                                                    report.exit,
                                                    udmabuf_status,
                                                )
                                            {
                                                eprintln!("oot-launcher-ui udmabuf hint: {hint}");
                                            }
                                            (report.events, report.sync_status)
                                        }
                                        Err(err) => {
                                            eprintln!(
                                                "oot-launcher-ui save-relay error: {}",
                                                redact_host_paths(&err.to_string())
                                            );
                                            (
                                                vec![SessionEvent::PullFailed { operation }],
                                                SaveSyncStatus::Failed(
                                                    SaveSyncFailure::RelayUnavailable,
                                                ),
                                            )
                                        }
                                    };
                                let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
                                    .ok()
                                    .flatten();
                                let (slots, backups) = read_saves_slots_and_backups(
                                    Some(&layout.saves),
                                    Some(&layout),
                                );
                                let _ = tx.send(SessionCompletion {
                                    events,
                                    sync_status,
                                    mtime,
                                    slots,
                                    backups,
                                    resume_gamepad: true,
                                });
                            })
                            .is_err()
                        {
                            paused_for_fx.store(false, Ordering::Release);
                            ctrl.apply_event(AppEvent::Session(SessionEvent::PullFailed {
                                operation,
                            }));
                        }
                    }
                    #[cfg(windows)]
                    {
                        let Some(runtime) = active_runtime_for_fx.borrow().clone() else {
                            ctrl.apply_event(AppEvent::Session(SessionEvent::PullFailed {
                                operation,
                            }));
                            return;
                        };
                        let Some(layout) = layout_for_fx.as_ref().clone() else {
                            ctrl.apply_event(AppEvent::Session(SessionEvent::PullFailed {
                                operation,
                            }));
                            return;
                        };
                        let invocation = {
                            let settings_ref = settings_for_fx.borrow();
                            let snap = ctrl.snapshot();
                            match prepare_windows_session_invocation(
                                &runtime,
                                &layout,
                                settings_ref.as_ref(),
                                &snap.settings,
                            ) {
                                Ok(inv) => inv,
                                Err(err) => {
                                    eprintln!(
                                        "oot-launcher-ui session invocation error: {}",
                                        redact_host_paths(&err.to_string())
                                    );
                                    ctrl.apply_event(AppEvent::Session(SessionEvent::PullFailed {
                                        operation,
                                    }));
                                    return;
                                }
                            }
                        };
                        paused_for_fx.store(true, Ordering::Release);
                        let tx = session_tx_for_fx.clone();
                        let save_relay = config_for_fx.save_relay.clone();
                        let builtin_roots = (*builtin_roots_for_fx).clone();
                        if std::thread::Builder::new()
                            .name("oot-session".to_owned())
                            .spawn(move || {
                                let (events, sync_status) =
                                    match run_windows_session_blocking_with_relay_and_builtin(
                                        &layout,
                                        &invocation,
                                        operation,
                                        save_relay.as_ref(),
                                        builtin_roots.as_ref(),
                                    ) {
                                        Ok(report) => (report.events, report.sync_status),
                                        Err(err) => {
                                            eprintln!(
                                                "oot-launcher-ui save-relay error: {}",
                                                redact_host_paths(&err.to_string())
                                            );
                                            (
                                                vec![SessionEvent::PullFailed { operation }],
                                                SaveSyncStatus::Failed(
                                                    SaveSyncFailure::RelayUnavailable,
                                                ),
                                            )
                                        }
                                    };
                                let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
                                    .ok()
                                    .flatten();
                                let (slots, backups) = read_saves_slots_and_backups(
                                    Some(&layout.saves),
                                    Some(&layout),
                                );
                                let _ = tx.send(SessionCompletion {
                                    events,
                                    sync_status,
                                    mtime,
                                    slots,
                                    backups,
                                    resume_gamepad: true,
                                });
                            })
                            .is_err()
                        {
                            paused_for_fx.store(false, Ordering::Release);
                            ctrl.apply_event(AppEvent::Session(SessionEvent::PullFailed {
                                operation,
                            }));
                        }
                    }
                    #[cfg(target_os = "macos")]
                    {
                        let Some(runtime) = active_runtime_for_fx.borrow().clone() else {
                            ctrl.apply_event(AppEvent::Session(SessionEvent::PullFailed {
                                operation,
                            }));
                            return;
                        };
                        let Some(layout) = layout_for_fx.as_ref().clone() else {
                            ctrl.apply_event(AppEvent::Session(SessionEvent::PullFailed {
                                operation,
                            }));
                            return;
                        };
                        let invocation = {
                            let settings_ref = settings_for_fx.borrow();
                            let snap = ctrl.snapshot();
                            match prepare_macos_session_invocation(
                                &runtime,
                                &layout,
                                settings_ref.as_ref(),
                                &snap.settings,
                            ) {
                                Ok(inv) => inv,
                                Err(err) => {
                                    eprintln!(
                                        "oot-launcher-ui session invocation error: {}",
                                        redact_host_paths(&err.to_string())
                                    );
                                    ctrl.apply_event(AppEvent::Session(SessionEvent::PullFailed {
                                        operation,
                                    }));
                                    return;
                                }
                            }
                        };
                        paused_for_fx.store(true, Ordering::Release);
                        let tx = session_tx_for_fx.clone();
                        let save_relay = config_for_fx.save_relay.clone();
                        let builtin_roots = (*builtin_roots_for_fx).clone();
                        if std::thread::Builder::new()
                            .name("oot-session".to_owned())
                            .spawn(move || {
                                let (events, sync_status) =
                                    match run_macos_session_blocking_with_relay_and_builtin(
                                        &layout,
                                        &invocation,
                                        operation,
                                        save_relay.as_ref(),
                                        builtin_roots.as_ref(),
                                    ) {
                                        Ok(outcome) => (outcome.events, outcome.sync_status),
                                        Err(err) => {
                                            eprintln!(
                                                "oot-launcher-ui save-relay error: {}",
                                                redact_host_paths(&err.to_string())
                                            );
                                            (
                                                vec![SessionEvent::PullFailed { operation }],
                                                SaveSyncStatus::Failed(
                                                    SaveSyncFailure::RelayUnavailable,
                                                ),
                                            )
                                        }
                                    };
                                let mtime = read_latest_save_mtime_unix_secs(&layout.saves)
                                    .ok()
                                    .flatten();
                                let (slots, backups) = read_saves_slots_and_backups(
                                    Some(&layout.saves),
                                    Some(&layout),
                                );
                                let _ = tx.send(SessionCompletion {
                                    events,
                                    sync_status,
                                    mtime,
                                    slots,
                                    backups,
                                    resume_gamepad: true,
                                });
                            })
                            .is_err()
                        {
                            paused_for_fx.store(false, Ordering::Release);
                            ctrl.apply_event(AppEvent::Session(SessionEvent::PullFailed {
                                operation,
                            }));
                        }
                    }
                    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
                    {
                        // TODO(remaining: M18 / D12 / D13): Wire mobile session Pull runner
                        // (`android_lifecycle` on Android) and pass live `SaveRelayCli`
                        // (falling back to `LocalOnlyBackend`) across all targets while
                        // preserving `SaveRootLock`, `R11`, `R14`, and `M10`.
                        let _ = (&paused_for_fx, &session_tx_for_fx);
                        ctrl.apply_event(AppEvent::Session(SessionEvent::PullFailed { operation }));
                    }
                }
                AppEffect::Session(SessionEffect::Push { operation }) => {
                    #[cfg(target_os = "linux")]
                    {
                        let Some(layout) = layout_for_fx.as_ref().clone() else {
                            ctrl.apply_event(AppEvent::Session(SessionEvent::PushFailed {
                                operation,
                            }));
                            return;
                        };
                        let tx = session_tx_for_fx.clone();
                        let save_relay = config_for_fx.save_relay.clone();
                        let builtin_roots = (*builtin_roots_for_fx).clone();
                        if std::thread::Builder::new()
                            .name("oot-session-push".to_owned())
                            .spawn(move || {
                                let outcome =
                                    run_linux_session_push_blocking_with_relay_and_builtin(
                                        &layout,
                                        operation,
                                        save_relay.as_ref(),
                                        builtin_roots.as_ref(),
                                    );
                                let (slots, backups) = read_saves_slots_and_backups(
                                    Some(&layout.saves),
                                    Some(&layout),
                                );
                                let _ = tx.send(SessionCompletion {
                                    events: vec![outcome.event],
                                    sync_status: outcome.sync_status,
                                    mtime: outcome.mtime,
                                    slots,
                                    backups,
                                    resume_gamepad: false,
                                });
                            })
                            .is_err()
                        {
                            ctrl.apply_event(AppEvent::Session(SessionEvent::PushFailed {
                                operation,
                            }));
                        }
                    }
                    #[cfg(windows)]
                    {
                        let Some(layout) = layout_for_fx.as_ref().clone() else {
                            ctrl.apply_event(AppEvent::Session(SessionEvent::PushFailed {
                                operation,
                            }));
                            return;
                        };
                        let tx = session_tx_for_fx.clone();
                        let save_relay = config_for_fx.save_relay.clone();
                        let builtin_roots = (*builtin_roots_for_fx).clone();
                        if std::thread::Builder::new()
                            .name("oot-session-push".to_owned())
                            .spawn(move || {
                                let outcome =
                                    run_windows_session_push_blocking_with_relay_and_builtin(
                                        &layout,
                                        operation,
                                        save_relay.as_ref(),
                                        builtin_roots.as_ref(),
                                    );
                                let (slots, backups) = read_saves_slots_and_backups(
                                    Some(&layout.saves),
                                    Some(&layout),
                                );
                                let _ = tx.send(SessionCompletion {
                                    events: vec![outcome.event],
                                    sync_status: outcome.sync_status,
                                    mtime: outcome.mtime,
                                    slots,
                                    backups,
                                    resume_gamepad: false,
                                });
                            })
                            .is_err()
                        {
                            ctrl.apply_event(AppEvent::Session(SessionEvent::PushFailed {
                                operation,
                            }));
                        }
                    }
                    #[cfg(target_os = "macos")]
                    {
                        let Some(layout) = layout_for_fx.as_ref().clone() else {
                            ctrl.apply_event(AppEvent::Session(SessionEvent::PushFailed {
                                operation,
                            }));
                            return;
                        };
                        let tx = session_tx_for_fx.clone();
                        let save_relay = config_for_fx.save_relay.clone();
                        let builtin_roots = (*builtin_roots_for_fx).clone();
                        if std::thread::Builder::new()
                            .name("oot-session-push".to_owned())
                            .spawn(move || {
                                let outcome =
                                    run_macos_session_push_blocking_with_relay_and_builtin(
                                        &layout,
                                        operation,
                                        save_relay.as_ref(),
                                        builtin_roots.as_ref(),
                                    );
                                let (slots, backups) = read_saves_slots_and_backups(
                                    Some(&layout.saves),
                                    Some(&layout),
                                );
                                let _ = tx.send(SessionCompletion {
                                    events: vec![outcome.event],
                                    sync_status: outcome.sync_status,
                                    mtime: outcome.mtime,
                                    slots,
                                    backups,
                                    resume_gamepad: false,
                                });
                            })
                            .is_err()
                        {
                            ctrl.apply_event(AppEvent::Session(SessionEvent::PushFailed {
                                operation,
                            }));
                        }
                    }
                    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
                    {
                        // TODO(remaining: M18 / D12 / D13): Wire mobile pending-push
                        // retry runner (`SessionEffect::Push`) under `SaveRootLock` with
                        // `R14` backup pruning and live `SaveRelayCli` when signed in.
                        ctrl.apply_event(AppEvent::Session(SessionEvent::PushFailed { operation }));
                    }
                }
                AppEffect::Session(SessionEffect::Launch { .. }) => {}
                AppEffect::Steam(action) => {
                    let mut steam_cfg = (*config_for_fx).clone();
                    if steam_cfg.steam_home.is_none() {
                        steam_cfg.steam_home = std::env::var_os("HOME")
                            .filter(|v| !v.is_empty())
                            .map(PathBuf::from);
                    }
                    match execute_steam_effect(&steam_cfg, action) {
                        Ok((snap, _)) => {
                            ctrl.apply_event(AppEvent::Steam(snap));
                        }
                        Err(err) => {
                            eprintln!(
                                "oot-launcher-ui Steam error: {}",
                                redact_host_paths(&err.to_string())
                            );
                        }
                    }
                }
                AppEffect::Saves(saves_effect) => {
                    let current_status = ctrl.snapshot().saves.sync_status;
                    match execute_saves_effect_with_relay_and_builtin(
                        saves_effect,
                        current_status,
                        config_for_fx.save_relay.as_ref(),
                        builtin_roots_for_fx.as_ref().as_ref(),
                        #[cfg(target_os = "linux")]
                        layout_for_fx.as_ref().as_ref(),
                        #[cfg(target_os = "macos")]
                        layout_for_fx.as_ref().as_ref(),
                        #[cfg(windows)]
                        layout_for_fx.as_ref().as_ref(),
                    ) {
                        Ok(res) => {
                            ctrl.with_app(|a| {
                                a.set_saves_slots_and_backups(res.slots, res.backups)
                            });
                            ctrl.apply_event(AppEvent::SyncStatus(res.sync_status));
                            ctrl.apply_event(AppEvent::SaveMtime(res.latest_mtime));
                        }
                        Err(err) => {
                            eprintln!(
                                "oot-launcher-ui saves error: {}",
                                redact_host_paths(&err.to_string())
                            );
                        }
                    }
                }
            }
        }));
        *controller_slot.borrow_mut() = Rc::downgrade(&controller);

        // Inspect any configured built-in `save-relay` account (hermetic) and wire SavesPage controls.
        if let Ok(Some(summary)) = inspect_builtin_relay_for_config(&config_rc) {
            let provider = UiRelayProvider::from_label(summary.service_label());
            controller.set_relay_state(
                provider,
                true,
                format!(
                    "Connected ({}, device: {})",
                    summary.service_label(),
                    redact_host_paths(&summary.device)
                ),
            );
        }
        {
            let config_for_relay = Rc::clone(&config_rc);
            let relay_tx_for_cb = relay_tx.clone();
            let ctrl_for_relay = Rc::downgrade(&controller);
            let oauth_in_flight = Arc::new(AtomicBool::new(false));
            controller.set_relay_handler(move |intent, provider| match intent {
                UiIntent::ConnectRelayProvider => match provider {
                    UiRelayProvider::LocalOnly => {}
                    UiRelayProvider::Nextcloud => {
                        if let Some(ctrl) = ctrl_for_relay.upgrade() {
                            ctrl.set_relay_state(
                                provider,
                                false,
                                "Run `oot-launcher --relay-setup-nextcloud https://server user` with OOT_RELAY_PASSWORD.",
                            );
                        }
                    }
                    UiRelayProvider::GoogleDrive | UiRelayProvider::Dropbox => {
                        if oauth_in_flight
                            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                            .is_err()
                        {
                            if let Some(ctrl) = ctrl_for_relay.upgrade() {
                                ctrl.set_relay_state(
                                    provider,
                                    false,
                                    "Browser sign-in is already in progress...",
                                );
                            }
                            return;
                        }
                        if let Some(ctrl) = ctrl_for_relay.upgrade() {
                            ctrl.set_relay_state(
                                provider,
                                false,
                                format!("Opening browser for {} sign-in...", provider.label()),
                            );
                        }
                        let slug = match provider {
                            UiRelayProvider::GoogleDrive => "gdrive",
                            UiRelayProvider::Dropbox => "dropbox",
                            _ => {
                                oauth_in_flight.store(false, Ordering::Release);
                                return;
                            }
                        };
                        let cfg = (*config_for_relay).clone();
                        let tx = relay_tx_for_cb.clone();
                        let flag_for_thread = Arc::clone(&oauth_in_flight);
                        let spawn_res = std::thread::Builder::new()
                            .name("oot-relay-oauth".to_owned())
                            .spawn(move || {
                                struct ResetFlag(Arc<AtomicBool>);
                                impl Drop for ResetFlag {
                                    fn drop(&mut self) {
                                        self.0.store(false, Ordering::Release);
                                    }
                                }
                                let _reset = ResetFlag(flag_for_thread);
                                let completion = match run_builtin_oauth_signin_for_slug(
                                    &cfg,
                                    slug,
                                    Duration::from_secs(300),
                                    open_browser_url,
                                ) {
                                    Ok((label, device)) => RelayAuthCompletion {
                                        provider,
                                        connected: true,
                                        status: format!("Connected ({label}, device: {device})"),
                                    },
                                    Err(err) => RelayAuthCompletion {
                                        provider,
                                        connected: false,
                                        status: format!(
                                            "Sign-in failed: {}",
                                            redact_host_paths(&err.to_string())
                                        ),
                                    },
                                };
                                drop(_reset);
                                let _ = tx.send(completion);
                            });
                        if spawn_res.is_err() {
                            oauth_in_flight.store(false, Ordering::Release);
                        }
                    }
                },
                UiIntent::DisconnectRelay => {
                    if let Err(err) = sign_out_builtin_relay_for_config(&config_for_relay) {
                        if let Some(ctrl) = ctrl_for_relay.upgrade() {
                            ctrl.set_relay_state(
                                UiRelayProvider::LocalOnly,
                                false,
                                format!("Sign-out error: {}", redact_host_paths(&err.to_string())),
                            );
                        }
                    }
                }
                _ => {}
            });
        }

        // Wire controller/keyboard/pointer interception when FilePicker is open.
        {
            let picker_for_nav = Rc::clone(&picker_cell);
            let nup_for_nav = Rc::clone(&selected_nup_cell);
            let ctrl_for_nav = Rc::downgrade(&controller);
            controller.set_nav_interceptor(move |nav| {
                let Some(ctrl) = ctrl_for_nav.upgrade() else {
                    return false;
                };
                let effect = {
                    let mut guard = picker_for_nav.borrow_mut();
                    let Some(picker) = guard.as_mut() else {
                        return false;
                    };
                    picker.press(nav).ok().flatten()
                };
                handle_picker_effect(effect, &picker_for_nav, &nup_for_nav, &ctrl);
                true
            });

            let picker_for_click = Rc::clone(&picker_cell);
            let nup_for_click = Rc::clone(&selected_nup_cell);
            let ctrl_for_click = Rc::downgrade(&controller);
            controller.window().on_picker_select(move |idx| {
                let Some(ctrl) = ctrl_for_click.upgrade() else {
                    return;
                };
                let effect = {
                    let mut guard = picker_for_click.borrow_mut();
                    let Some(picker) = guard.as_mut() else {
                        return;
                    };
                    let Some(entry) = picker.entries().get(idx as usize).cloned() else {
                        return;
                    };
                    match entry.kind {
                        PickerEntryKind::Directory => picker.enter_child(&entry.name).ok(),
                        PickerEntryKind::File => picker
                            .select_file(&entry.name)
                            .ok()
                            .map(FilePickerEffect::SelectedFile),
                    }
                };
                handle_picker_effect(effect, &picker_for_click, &nup_for_click, &ctrl);
            });

            let picker_for_cancel = Rc::clone(&picker_cell);
            let ctrl_for_cancel = Rc::downgrade(&controller);
            controller.window().on_picker_cancel(move || {
                *picker_for_cancel.borrow_mut() = None;
                if let Some(ctrl) = ctrl_for_cancel.upgrade() {
                    sync_picker_to_window(ctrl.window(), None);
                }
            });
        }

        if config_rc.auto_setup {
            if let Some(AppEffect::StartSetup { attempt }) = controller.with_app(|a| a.start()) {
                if !config_rc.synthetic_setup
                    && (config_rc.production_setup || selected_nup_cell.borrow().is_some())
                {
                    if let Some(nup_path) = selected_nup_cell.borrow().clone() {
                        if let Some(built_relink) =
                            execute_production_setup(&config_rc, attempt, nup_path, &controller)
                        {
                            if config_rc.runtime.is_none() {
                                *active_runtime_cell.borrow_mut() = Some(built_relink);
                            }
                        }
                    } else {
                        controller.with_app(|a| {
                            a.mark_setup_unstarted();
                            a.set_setup_progress(
                                0,
                                "Select a verified game copy before starting setup.",
                            );
                        });
                    }
                } else {
                    execute_synthetic_setup(&mut setup_cell.borrow_mut(), attempt, &controller);
                }
            }
        }

        // Poll `gilrs` at ~60 Hz on the Slint UI thread to translate controller input into `Nav`.
        let start = Instant::now();
        let poller = Rc::new(RefCell::new(GamepadPoller::with_pause_flag(
            GamepadConfig::default(),
            Arc::clone(&gamepad_paused),
        )));
        let controller_for_poll = Rc::clone(&controller);
        let paused_for_poll = Arc::clone(&gamepad_paused);
        let poll_timer = Timer::default();
        poll_timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            while let Ok(done) = relay_rx.try_recv() {
                controller_for_poll.set_relay_state(done.provider, done.connected, done.status);
            }
            while let Ok(done) = session_rx.try_recv() {
                apply_completed_session_batch(
                    &controller_for_poll,
                    done.events,
                    done.sync_status,
                    done.mtime,
                    done.slots,
                    done.backups,
                );
                if done.resume_gamepad {
                    // Drain any controller events buffered during gameplay (including `< 16 ms`
                    // sessions or final-window inputs right before exit) BEFORE unpausing.
                    poller.borrow_mut().drain_pending();
                    paused_for_poll.store(false, Ordering::Release);
                }
            }
            let now = start.elapsed();
            let session_state = controller_for_poll.snapshot().session;
            let (navs, prompt_hint) = {
                let mut guard = poller.borrow_mut();
                let navs = guard.poll_for_session(session_state, now);
                (navs, guard.active_prompt_hint())
            };
            if controller_for_poll.window().get_controller_prompt_hint() != prompt_hint {
                controller_for_poll
                    .window()
                    .set_controller_prompt_hint(prompt_hint.into());
            }
            for nav in navs {
                controller_for_poll.dispatch_nav(nav);
            }
        });

        controller
            .window()
            .run()
            .map_err(|e| redact_host_paths(&e.to_string()))?;
        drop(poll_timer);
        Ok(())
    }

    /// Constructs static About-page metadata describing the current binary target and supported copy tuple.
    fn default_about_summary() -> AboutSummary {
        let copy = CopyIdentity::new("0400486024DEC000", "v131072", "E0F3CCFA")
            .expect("static supported copy tuple is valid");
        let platform = if cfg!(target_os = "windows") {
            TargetPlatform::Windows
        } else if cfg!(target_os = "macos") {
            TargetPlatform::MacOS
        } else {
            TargetPlatform::Linux
        };
        let arch = if cfg!(target_arch = "aarch64") {
            Architecture::Aarch64
        } else {
            Architecture::X86_64
        };
        let target =
            TargetProfile::new(arch, platform).expect("static host target profile is valid");
        AboutSummary::new(
            env!("CARGO_PKG_VERSION"),
            copy,
            target,
            LicenseInfo::gpl_v3_default(),
        )
        .expect("static about metadata is valid")
    }
}
