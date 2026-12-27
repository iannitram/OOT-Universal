// SPDX-License-Identifier: GPL-3.0-only
//! Pure-Rust integration tests for the mobile UI shell entrypoint layer (`mobile.rs`).
//!
//! Runs cleanly on Linux, Windows, macOS, and Android with zero Slint or
//! hardware dependencies; physical Android (`M18`) device shells remain a
//! separate hardware gate.

use oot_launcher_ui::{
    MobileGamepadButton, MobilePlatform, MobileScreen, MobileShellAction, MobileShellConfig,
    MobileShellController, MobileShellEvent,
};

#[test]
fn mobile_shell_configs_cover_android_defaults() {
    let android = MobileShellConfig::default_for(MobilePlatform::AndroidNativeActivity);
    assert_eq!(android.platform, MobilePlatform::AndroidNativeActivity);
    assert_eq!(android.platform.display_name(), "Android NativeActivity");
    assert!(android.safe_area_top > 0);
    assert!(android.safe_area_bottom > 0);
    assert!(android.auto_sync_on_resume);
    assert!(android.pause_session_on_background);
}

#[test]
fn touch_taps_respect_safe_areas_and_dispatch_primary_actions() {
    let cfg = MobileShellConfig::default_for(MobilePlatform::AndroidNativeActivity);
    let mut ctrl = MobileShellController::new(cfg.clone());

    // Taps inside top/bottom cutouts or with NaN/out-of-bounds coordinates are ignored.
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::TouchTap { x: 200.0, y: 10.0 }),
        MobileShellAction::None
    );
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::TouchTap {
            x: 200.0,
            y: (cfg.viewport_height - 5) as f32,
        }),
        MobileShellAction::None
    );
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::TouchTap {
            x: f32::NAN,
            y: 500.0,
        }),
        MobileShellAction::None
    );

    // Upper usable band launches the game.
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::TouchTap { x: 400.0, y: 300.0 }),
        MobileShellAction::LaunchGame
    );
    assert!(ctrl.is_session_active());
    assert_eq!(ctrl.active_screen(), MobileScreen::Continue);

    // Middle usable band triggers save sync.
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::TouchTap {
            x: 400.0,
            y: 1400.0,
        }),
        MobileShellAction::TriggerSaveSync
    );
    assert_eq!(ctrl.active_screen(), MobileScreen::Saves);

    // Lower usable band opens settings.
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::TouchTap {
            x: 400.0,
            y: 2200.0,
        }),
        MobileShellAction::OpenSettings
    );
    assert_eq!(ctrl.active_screen(), MobileScreen::Settings);
}

#[test]
fn gamepad_navigation_and_back_button_flow() {
    let cfg = MobileShellConfig::default_for(MobilePlatform::AndroidNativeActivity);
    let mut ctrl = MobileShellController::new(cfg);

    // Move focus down to Settings slot (index 1) and confirm.
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(
            MobileGamepadButton::DpadDown
        )),
        MobileShellAction::None
    );
    assert_eq!(ctrl.focused_index(), 1);
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(MobileGamepadButton::South)),
        MobileShellAction::OpenSettings
    );
    assert_eq!(ctrl.active_screen(), MobileScreen::Settings);

    // System Back returns to Continue screen.
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::BackPressed),
        MobileShellAction::None
    );
    assert_eq!(ctrl.active_screen(), MobileScreen::Continue);
    assert_eq!(ctrl.focused_index(), 0);

    // Shoulder buttons cycle pages cleanly.
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(
            MobileGamepadButton::RightShoulder
        )),
        MobileShellAction::None
    );
    assert_eq!(ctrl.active_screen(), MobileScreen::Settings);
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(
            MobileGamepadButton::LeftShoulder
        )),
        MobileShellAction::None
    );
    assert_eq!(ctrl.active_screen(), MobileScreen::Continue);

    // Confirm on slot 0 launches game; Back pauses the active session.
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(MobileGamepadButton::South)),
        MobileShellAction::LaunchGame
    );
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::BackPressed),
        MobileShellAction::PauseSession
    );
    assert!(ctrl.is_session_paused());
}

#[test]
fn lifecycle_pause_resume_and_low_memory_handling() {
    let cfg = MobileShellConfig::default_for(MobilePlatform::AndroidNativeActivity);
    let mut ctrl = MobileShellController::new(cfg);

    // Backgrounding without an active session emits None; resuming triggers save sync.
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::LifecyclePause),
        MobileShellAction::None
    );
    assert!(!ctrl.is_foreground());
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::LifecycleResume),
        MobileShellAction::TriggerSaveSync
    );
    assert!(ctrl.is_foreground());

    // Launch session, then pause on background and resume on foreground.
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(MobileGamepadButton::South)),
        MobileShellAction::LaunchGame
    );
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::LifecyclePause),
        MobileShellAction::PauseSession
    );
    assert!(ctrl.is_session_paused());
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::LifecycleResume),
        MobileShellAction::ResumeSession
    );
    assert!(!ctrl.is_session_paused());

    // LowMemory pauses an active session and increments counter.
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::LowMemory),
        MobileShellAction::PauseSession
    );
    assert_eq!(ctrl.low_memory_warnings(), 1);
    assert!(ctrl.is_session_paused());

    // Ending the session clears active/paused flags.
    ctrl.set_session_active(false);
    assert!(!ctrl.is_session_active());
    assert!(!ctrl.is_session_paused());
}

#[test]
fn relay_sync_status_and_lifecycle_transitions() {
    use oot_launcher_ui::MobileRelaySyncStatus;

    let cfg = MobileShellConfig::default_for(MobilePlatform::AndroidNativeActivity);
    let mut ctrl = MobileShellController::new(cfg);
    assert_eq!(ctrl.relay_sync_status(), MobileRelaySyncStatus::Disabled);
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::LifecycleDestroy),
        MobileShellAction::None
    );

    // Enable relay sync and verify pause -> CheckpointPending, resume -> Syncing, destroy -> BoundedFinalPush.
    ctrl.set_relay_sync_status(MobileRelaySyncStatus::Ready);
    ctrl.set_session_active(true);
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::LifecyclePause),
        MobileShellAction::PauseSession
    );
    assert_eq!(
        ctrl.relay_sync_status(),
        MobileRelaySyncStatus::CheckpointPending
    );
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::LifecycleResume),
        MobileShellAction::ResumeSession
    );
    assert_eq!(ctrl.relay_sync_status(), MobileRelaySyncStatus::Syncing);

    // Offline fallback notice redacts host paths (M10).
    ctrl.set_relay_sync_status(MobileRelaySyncStatus::OfflineFallback);
    ctrl.set_relay_notice(Some("sync failed: /data/user/0/app/saves/relay.json"));
    assert_eq!(
        ctrl.relay_last_notice(),
        Some("sync failed: <redacted path>")
    );

    assert_eq!(
        ctrl.handle_event(MobileShellEvent::LifecycleDestroy),
        MobileShellAction::BoundedFinalPush
    );
    assert_eq!(
        ctrl.relay_sync_status(),
        MobileRelaySyncStatus::FinalPushPending
    );
}

#[test]
fn thin_installer_supports_all_three_cloud_providers_resume_and_save_sync() {
    use oot_launcher_ui::{
        MobileCloudProvider, MobileInstallSource, MobileRelaySyncStatus, ThinInstallerState,
    };

    // Provider metadata and deterministic cycle order.
    assert_eq!(MobileCloudProvider::GoogleDrive.label(), "Google Drive");
    assert_eq!(MobileCloudProvider::GoogleDrive.slug(), "gdrive");
    assert_eq!(
        MobileCloudProvider::GoogleDrive.next(),
        MobileCloudProvider::Nextcloud
    );
    assert_eq!(MobileCloudProvider::Nextcloud.label(), "Nextcloud");
    assert_eq!(MobileCloudProvider::Nextcloud.slug(), "nextcloud");
    assert_eq!(
        MobileCloudProvider::Nextcloud.next(),
        MobileCloudProvider::Dropbox
    );
    assert_eq!(MobileCloudProvider::Dropbox.label(), "Dropbox");
    assert_eq!(MobileCloudProvider::Dropbox.slug(), "dropbox");
    assert_eq!(
        MobileCloudProvider::Dropbox.next(),
        MobileCloudProvider::GoogleDrive
    );

    // Verify all 3 cloud providers end-to-end (Galaxy Tab S12 & Pixel Fold touch/controller flow).
    for provider in MobileCloudProvider::ALL {
        let cfg = MobileShellConfig {
            viewport_width: 2560,
            viewport_height: 1600,
            ..MobileShellConfig::default_for(MobilePlatform::AndroidNativeActivity)
        };
        let mut ctrl = MobileShellController::new_thin_installer(cfg);
        assert_eq!(ctrl.active_screen(), MobileScreen::ThinInstall);
        assert_eq!(ctrl.thin_installer_state(), ThinInstallerState::Uninstalled);

        let source = MobileInstallSource::CloudRelay(provider);
        assert_eq!(
            ctrl.select_install_source(source),
            MobileShellAction::StartCloudAuth(provider)
        );
        assert_eq!(
            ctrl.thin_installer_state(),
            ThinInstallerState::Authenticating(provider)
        );

        // Auth succeeds -> starts fresh download.
        assert_eq!(
            ctrl.complete_cloud_auth(provider),
            MobileShellAction::PullGamePayload {
                source,
                resume: false,
            }
        );
        assert_eq!(
            ctrl.thin_installer_state(),
            ThinInstallerState::DownloadingGame {
                provider: Some(provider),
                progress_per_mille: 0,
                resumed: false,
            }
        );

        // Progress to 62.5%, then interrupt with a raw path notice (redacted per M10).
        ctrl.report_download_progress(625);
        assert_eq!(ctrl.thin_installer_state().progress_per_mille(), 625);
        ctrl.interrupt_download(Some("download dropped: /data/user/0/app/files/part.bin"));
        assert_eq!(
            ctrl.thin_installer_state(),
            ThinInstallerState::SelectingSource
        );
        assert_eq!(
            ctrl.relay_last_notice(),
            Some("download dropped: <redacted path>")
        );
        assert_eq!(
            ctrl.relay_sync_status(),
            MobileRelaySyncStatus::OfflineFallback
        );

        // Resuming restores progress with `resumed: true`.
        assert_eq!(
            ctrl.resume_download(),
            MobileShellAction::PullGamePayload {
                source,
                resume: true,
            }
        );
        assert_eq!(
            ctrl.thin_installer_state(),
            ThinInstallerState::DownloadingGame {
                provider: Some(provider),
                progress_per_mille: 625,
                resumed: true,
            }
        );

        // Complete game download -> enters SyncingSaves(provider).
        assert_eq!(
            ctrl.complete_game_download(),
            MobileShellAction::SyncCloudSaves(provider)
        );
        assert_eq!(
            ctrl.thin_installer_state(),
            ThinInstallerState::SyncingSaves(provider)
        );
        assert_eq!(ctrl.relay_sync_status(), MobileRelaySyncStatus::Syncing);

        // Complete initial save sync -> ReadyToPlay & enters Continue screen.
        assert_eq!(
            ctrl.complete_initial_save_sync(),
            MobileShellAction::EnterContinueScreen
        );
        assert!(ctrl.thin_installer_state().is_ready());
        assert_eq!(ctrl.active_screen(), MobileScreen::Continue);
        assert_eq!(ctrl.relay_sync_status(), MobileRelaySyncStatus::Ready);

        // Confirm on Continue launches game cleanly.
        assert_eq!(
            ctrl.handle_event(MobileShellEvent::GamepadInput(MobileGamepadButton::South)),
            MobileShellAction::LaunchGame
        );
        assert!(ctrl.is_session_active());
    }
}

#[test]
fn thin_installer_controller_and_touch_navigation_reaches_continue() {
    use oot_launcher_ui::{MobileCloudProvider, MobileInstallSource, ThinInstallerState};

    // Pixel Fold unfolded geometry: controller navigation across providers & local/SAF sources.
    let fold_cfg = MobileShellConfig {
        viewport_width: 2208,
        viewport_height: 1840,
        ..MobileShellConfig::default_for(MobilePlatform::AndroidNativeActivity)
    };
    let mut ctrl = MobileShellController::new_thin_installer(fold_cfg);
    assert_eq!(ctrl.active_screen(), MobileScreen::ThinInstall);

    // DpadDown selects Nextcloud (index 1), then Dropbox (index 2).
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(
            MobileGamepadButton::DpadDown
        )),
        MobileShellAction::None
    );
    assert_eq!(
        ctrl.selected_install_source(),
        Some(MobileInstallSource::CloudRelay(
            MobileCloudProvider::Nextcloud
        ))
    );
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(
            MobileGamepadButton::DpadDown
        )),
        MobileShellAction::None
    );
    assert_eq!(
        ctrl.selected_install_source(),
        Some(MobileInstallSource::CloudRelay(
            MobileCloudProvider::Dropbox
        ))
    );

    // South confirms Dropbox -> StartCloudAuth(Dropbox).
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(MobileGamepadButton::South)),
        MobileShellAction::StartCloudAuth(MobileCloudProvider::Dropbox)
    );
    // East cancels back to SelectingSource.
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(MobileGamepadButton::East)),
        MobileShellAction::None
    );
    assert_eq!(
        ctrl.thin_installer_state(),
        ThinInstallerState::SelectingSource
    );

    // Move to LocalPreparedFolder (index 3) and confirm -> pulls locally and transitions directly to Continue.
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(
            MobileGamepadButton::DpadDown
        )),
        MobileShellAction::None
    );
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(MobileGamepadButton::South)),
        MobileShellAction::PullGamePayload {
            source: MobileInstallSource::LocalPreparedFolder,
            resume: false,
        }
    );
    assert_eq!(
        ctrl.complete_game_download(),
        MobileShellAction::EnterContinueScreen
    );
    assert_eq!(ctrl.active_screen(), MobileScreen::Continue);
    assert_eq!(ctrl.focused_index(), 0);

    // Touch tap in band 1 (Nextcloud) on a fresh thin-installer shell triggers Nextcloud auth.
    let tab_cfg = MobileShellConfig {
        viewport_width: 2560,
        viewport_height: 1600,
        safe_area_top: 48,
        safe_area_bottom: 48,
        ..MobileShellConfig::default_for(MobilePlatform::AndroidNativeActivity)
    };
    let mut touch_ctrl = MobileShellController::new_thin_installer(tab_cfg);
    // Usable height = 1504; band 1 (Nextcloud) is 0.2..0.4 -> y = 48 + 0.3 * 1504 ≈ 499.
    assert_eq!(
        touch_ctrl.handle_event(MobileShellEvent::TouchTap {
            x: 1200.0,
            y: 500.0
        }),
        MobileShellAction::StartCloudAuth(MobileCloudProvider::Nextcloud)
    );
}

#[test]
fn thin_installer_blocks_mid_transfer_dpad_mutation_and_resumes_on_touch_tap_and_redacts_drive_paths(
) {
    use oot_launcher_ui::{MobileCloudProvider, MobileInstallSource, ThinInstallerState};

    let cfg = MobileShellConfig {
        viewport_width: 2560,
        viewport_height: 1600,
        safe_area_top: 48,
        safe_area_bottom: 48,
        ..MobileShellConfig::default_for(MobilePlatform::AndroidNativeActivity)
    };
    let mut ctrl = MobileShellController::new_thin_installer(cfg);
    let nextcloud = MobileInstallSource::CloudRelay(MobileCloudProvider::Nextcloud);

    // 1. D-pad presses during Authenticating, DownloadingGame, and SyncingSaves do not mutate
    // focused_index or selected_install_source.
    assert_eq!(
        ctrl.select_install_source(nextcloud),
        MobileShellAction::StartCloudAuth(MobileCloudProvider::Nextcloud)
    );
    assert_eq!(
        ctrl.thin_installer_state(),
        ThinInstallerState::Authenticating(MobileCloudProvider::Nextcloud)
    );
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(
            MobileGamepadButton::DpadDown
        )),
        MobileShellAction::None
    );
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(MobileGamepadButton::DpadUp)),
        MobileShellAction::None
    );
    assert_eq!(ctrl.focused_index(), nextcloud.index());
    assert_eq!(ctrl.selected_install_source(), Some(nextcloud));

    assert_eq!(
        ctrl.complete_cloud_auth(MobileCloudProvider::Nextcloud),
        MobileShellAction::PullGamePayload {
            source: nextcloud,
            resume: false,
        }
    );
    ctrl.report_download_progress(625);
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(
            MobileGamepadButton::DpadDown
        )),
        MobileShellAction::None
    );
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(
            MobileGamepadButton::DpadRight
        )),
        MobileShellAction::None
    );
    assert_eq!(ctrl.focused_index(), nextcloud.index());
    assert_eq!(ctrl.selected_install_source(), Some(nextcloud));

    // Interrupt with a Windows drive-letter path and verify M10 redaction.
    ctrl.interrupt_download(Some("io failed: C:\\Users\\player\\part.bin"));
    assert_eq!(
        ctrl.thin_installer_state(),
        ThinInstallerState::SelectingSource
    );
    assert_eq!(ctrl.relay_last_notice(), Some("io failed: <redacted path>"));
    ctrl.set_relay_notice(Some("bad drive: D:secret.bin"));
    assert_eq!(ctrl.relay_last_notice(), Some("bad drive: <redacted path>"));
    ctrl.set_relay_notice(Some("a: timeout"));
    assert_eq!(ctrl.relay_last_notice(), Some("a: timeout"));

    // 2. Touch-tapping the interrupted Nextcloud band (0.2..0.4 -> y = 500) resumes at 625‰.
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::TouchTap {
            x: 1200.0,
            y: 500.0
        }),
        MobileShellAction::PullGamePayload {
            source: nextcloud,
            resume: true,
        }
    );
    assert_eq!(
        ctrl.thin_installer_state(),
        ThinInstallerState::DownloadingGame {
            provider: Some(MobileCloudProvider::Nextcloud),
            progress_per_mille: 625,
            resumed: true,
        }
    );

    // D-pad presses during SyncingSaves also do not mutate selection.
    assert_eq!(
        ctrl.complete_game_download(),
        MobileShellAction::SyncCloudSaves(MobileCloudProvider::Nextcloud)
    );
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(
            MobileGamepadButton::DpadDown
        )),
        MobileShellAction::None
    );
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::GamepadInput(
            MobileGamepadButton::DpadLeft
        )),
        MobileShellAction::None
    );
    assert_eq!(ctrl.focused_index(), nextcloud.index());
    assert_eq!(ctrl.selected_install_source(), Some(nextcloud));

    // Tapping a different cloud source band (Dropbox, band 2: 0.4..0.6 -> y = 800) resets
    // progress to 0 and starts fresh auth for Dropbox.
    ctrl.interrupt_download(None);
    assert_eq!(
        ctrl.handle_event(MobileShellEvent::TouchTap {
            x: 1200.0,
            y: 800.0
        }),
        MobileShellAction::StartCloudAuth(MobileCloudProvider::Dropbox)
    );
    assert_eq!(ctrl.thin_installer_state().progress_per_mille(), 0);
    assert_eq!(
        ctrl.selected_install_source(),
        Some(MobileInstallSource::CloudRelay(
            MobileCloudProvider::Dropbox
        ))
    );
}
