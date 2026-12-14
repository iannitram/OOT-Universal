//! Desktop GUI binary entrypoint for `oot-launcher-ui` (E8 + E9).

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
    use std::time::{Duration, Instant};

    use oot_contracts::setup_progress::{AttemptId, SetupEvent};
    use oot_contracts::{
        AboutSummary, Architecture, CopyIdentity, LicenseInfo, SaveSyncStatus, SavesViewModel,
        Settings, TargetPlatform, TargetProfile, ToolchainConsent,
    };
    use oot_launcher::headless::parse_args;
    use oot_launcher::services::{
        SettingsService, SettingsStore, SetupRequest, SetupService, SyntheticSetupService,
    };
    use oot_launcher::{App, AppEffect, AppEvent};
    use oot_launcher_ui::input::{GamepadConfig, GamepadPoller};
    use oot_launcher_ui::{LauncherUiController, MainWindow};
    use slint::{ComponentHandle, Timer, TimerMode};

    /// Builds a deterministic synthetic absolute path under the platform root for fallback defaults.
    fn fallback_abs_path(leaf: &str) -> PathBuf {
        #[cfg(windows)]
        {
            PathBuf::from(format!(r"C:\oot-universal\{leaf}"))
        }
        #[cfg(not(windows))]
        {
            PathBuf::from(format!("/oot-universal/{leaf}"))
        }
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

    /// Parses CLI arguments, initializes services and the Slint window, polls gamepads, and runs the UI loop.
    pub fn run() -> Result<(), String> {
        let config = parse_args(std::env::args().skip(1)).map_err(|e| e.to_string())?;

        // Start file-backed settings persistence only when a settings path was passed on the CLI.
        let settings_service = if let Some(path) = config.settings_path {
            let exe = config
                .runtime
                .clone()
                .unwrap_or_else(|| fallback_abs_path("relink"));
            let saves = config
                .user_dir
                .clone()
                .unwrap_or_else(|| fallback_abs_path("saves"));
            Some(
                SettingsService::start(SettingsStore::File(path), exe, saves)
                    .map_err(|e| e.to_string())?,
            )
        } else {
            None
        };

        let initial_settings = settings_service
            .as_ref()
            .map_or_else(Settings::default, SettingsService::current);

        let app = App::new(
            initial_settings,
            SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::Synced),
            default_about_summary(),
            config.verified,
        );

        let window = MainWindow::new().map_err(|e| e.to_string())?;
        let settings_cell = Rc::new(RefCell::new(settings_service));
        let setup_cell = Rc::new(RefCell::new(SyntheticSetupService::new()));
        let controller_slot: Rc<RefCell<Weak<LauncherUiController>>> =
            Rc::new(RefCell::new(Weak::new()));
        let auto_setup = config.auto_setup;

        let settings_for_fx = Rc::clone(&settings_cell);
        let setup_for_fx = Rc::clone(&setup_cell);
        let controller_for_fx = Rc::clone(&controller_slot);

        // Bind window callbacks to `App`, re-entering `setup_cell` via a weak controller handle.
        let controller = Rc::new(LauncherUiController::bind(
            window,
            app,
            move |effect| match effect {
                AppEffect::ApplySettings(settings) => {
                    if let Some(svc) = settings_for_fx.borrow_mut().as_mut() {
                        let _ = svc.apply(settings);
                    }
                }
                AppEffect::StartSetup { attempt } if auto_setup => {
                    if let Some(ctrl) = controller_for_fx.borrow().upgrade() {
                        execute_synthetic_setup(&mut setup_for_fx.borrow_mut(), attempt, &ctrl);
                    }
                }
                AppEffect::StartSetup { .. }
                | AppEffect::Session(_)
                | AppEffect::Saves(_)
                | AppEffect::Steam(_) => {}
            },
        ));
        *controller_slot.borrow_mut() = Rc::downgrade(&controller);

        if config.auto_setup {
            if let Some(AppEffect::StartSetup { attempt }) = controller.with_app(|a| a.start()) {
                execute_synthetic_setup(&mut setup_cell.borrow_mut(), attempt, &controller);
            }
        }

        // Poll `gilrs` at ~60 Hz on the Slint UI thread to translate controller input into `Nav`.
        let start = Instant::now();
        let poller = Rc::new(RefCell::new(GamepadPoller::try_new(
            GamepadConfig::default(),
        )));
        let controller_for_poll = Rc::clone(&controller);
        let poll_timer = Timer::default();
        poll_timer.start(TimerMode::Repeated, Duration::from_millis(16), move || {
            let now = start.elapsed();
            let navs = poller.borrow_mut().poll(now);
            for nav in navs {
                controller_for_poll.dispatch_nav(nav);
            }
        });

        controller.window().run().map_err(|e| e.to_string())?;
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
