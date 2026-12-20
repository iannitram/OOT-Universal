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
