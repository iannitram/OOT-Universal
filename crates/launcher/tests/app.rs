//! Button presses in, snapshot out.

use oot_contracts::continue_session::{
    Effect as SessionEffect, Event as SessionEvent, PullResult, SessionError, State as SessionState,
};
use oot_contracts::launcher_focus::Focus;
use oot_contracts::setup_progress::{SetupEvent, SetupFailure, SetupStage, SetupState};
use oot_contracts::{
    AboutFocus, AboutSummary, Architecture, CopyIdentity, FrameCap, LauncherPage, LicenseInfo,
    Resolution, SaveBackupSummary, SaveSlotSummary, SaveSyncStatus, SavesEffect, SavesFocus,
    SavesViewModel, Settings, TargetPlatform, TargetProfile, Upscaler,
};
use oot_launcher::{App, AppEffect, AppEvent, Nav};

fn about() -> AboutSummary {
    let copy = CopyIdentity::new("0400486024DEC000", "v131072", "E0F3CCFA").unwrap();
    let target = TargetProfile::new(Architecture::X86_64, TargetPlatform::Linux).unwrap();
    AboutSummary::new("0.1.0", copy, target, LicenseInfo::gpl_v3_default()).unwrap()
}

fn slot(id: &str) -> SaveSlotSummary {
    SaveSlotSummary {
        slot_id: id.to_owned(),
        display_name: "Slot".to_owned(),
        progress_summary: "Authored".to_owned(),
        last_device: "device-a".to_owned(),
        updated_at_utc: "2026-01-01T00:00:00Z".to_owned(),
        has_backup: true,
    }
}

fn backup(id: &str) -> SaveBackupSummary {
    SaveBackupSummary {
        backup_id: id.to_owned(),
        slot_id: "s1".to_owned(),
        created_at_utc: "2026-01-01T00:00:00Z".to_owned(),
        verified: true,
    }
}

fn settings(cap: FrameCap, upscaler: Upscaler) -> Settings {
    Settings::new(1, Resolution::Native, cap, upscaler, false).unwrap()
}

fn app(verified: bool) -> App {
    let saves = SavesViewModel::new(vec![slot("s1")], vec![backup("b1")], SaveSyncStatus::Synced);
    App::new(Settings::default(), saves, about(), verified)
}

fn press(app: &mut App, keys: &[Nav]) {
    for key in keys {
        app.press(*key);
    }
}

fn session_effect(effect: &AppEffect) -> SessionEffect {
    match effect {
        AppEffect::Session(e) => *e,
        other => panic!("expected session effect, got {other:?}"),
    }
}

#[test]
fn first_run_without_verified_generation_routes_to_setup() {
    let a = app(false);
    let snap = a.snapshot();
    assert_eq!(snap.page, LauncherPage::Setup);
    assert!(!snap.generation_verified);
    assert!(matches!(
        snap.setup,
        SetupState::InProgress {
            stage: SetupStage::CopyVerification,
            ..
        }
    ));
    assert_eq!(
        a.start(),
        Some(AppEffect::StartSetup {
            attempt: a.snapshot().setup_attempt
        })
    );
}

#[test]
fn verified_generation_starts_on_continue_and_start_is_silent() {
    let a = app(true);
    assert_eq!(a.snapshot().page, LauncherPage::Continue);
    assert!(a.snapshot().generation_verified);
    assert_eq!(a.start(), None);
}

#[test]
fn continue_is_refused_until_setup_is_ready() {
    let mut a = app(false);
    a.press(Nav::PagePrev); // Setup -> Continue
    assert_eq!(a.snapshot().page, LauncherPage::Continue);
    assert_eq!(a.press(Nav::Confirm), None);
    assert_eq!(a.snapshot().page, LauncherPage::Setup);
    assert_eq!(a.snapshot().session, SessionState::Idle);
}

#[test]
fn setup_completes_through_events_and_unlocks_continue() {
    let mut a = app(false);
    let attempt = a.snapshot().setup_attempt;
    assert_eq!(
        a.apply(AppEvent::Setup(SetupEvent::StageCompleted {
            attempt,
            stage: SetupStage::CopyVerification
        })),
        None
    );
    assert_eq!(a.snapshot().page, LauncherPage::Setup);
    a.apply(AppEvent::Setup(SetupEvent::StageCompleted {
        attempt,
        stage: SetupStage::SyntheticBuild,
    }));
    let snap = a.snapshot();
    assert!(matches!(snap.setup, SetupState::Ready { .. }));
    assert!(snap.generation_verified);
    assert_eq!(snap.page, LauncherPage::Continue);
}

#[test]
fn setup_failure_retries_on_confirm_with_new_attempt() {
    let mut a = app(false);
    let first = a.snapshot().setup_attempt;
    a.apply(AppEvent::Setup(SetupEvent::Failed {
        attempt: first,
        failure: SetupFailure::CopyRejected {
            reason: oot_contracts::setup_progress::CopyRefusalReason::Damaged,
        },
    }));
    assert!(matches!(a.snapshot().setup, SetupState::Failed { .. }));
    let effect = a.press(Nav::Confirm).expect("retry effect");
    let second = a.snapshot().setup_attempt;
    assert_ne!(first, second);
    assert_eq!(effect, AppEffect::StartSetup { attempt: second });
    // Back does not leave Setup while nothing is verified.
    a.press(Nav::Back);
    assert_eq!(a.snapshot().page, LauncherPage::Setup);
}

#[test]
fn page_shoulders_cycle_all_pages_and_wrap() {
    let mut a = app(true);
    let mut seen = vec![a.snapshot().page];
    for _ in 0..5 {
        a.press(Nav::PageNext);
        seen.push(a.snapshot().page);
    }
    assert_eq!(
        seen,
        vec![
            LauncherPage::Continue,
            LauncherPage::Setup,
            LauncherPage::Settings,
            LauncherPage::Saves,
            LauncherPage::About,
            LauncherPage::Continue
        ]
    );
    a.press(Nav::PagePrev);
    assert_eq!(a.snapshot().page, LauncherPage::About);
}

#[test]
fn continue_runs_the_session_in_order() {
    let mut a = app(true);
    let effect = a.press(Nav::Confirm).unwrap();
    let SessionEffect::Pull { operation: pull } = session_effect(&effect) else {
        panic!("pull first");
    };
    assert_eq!(
        a.snapshot().session,
        SessionState::Pulling { operation: pull }
    );
    // Busy: a second confirm does nothing.
    assert_eq!(a.press(Nav::Confirm), None);

    let launch = a
        .apply(AppEvent::Session(SessionEvent::PullCompleted {
            operation: pull,
            result: PullResult::Usable,
        }))
        .unwrap();
    let SessionEffect::Launch { operation } = session_effect(&launch) else {
        panic!("launch next");
    };
    assert_eq!(a.snapshot().session, SessionState::Launching { operation });
}

#[test]
fn failed_session_retries_with_confirm() {
    let mut a = app(true);
    let SessionEffect::Pull { operation } = session_effect(&a.press(Nav::Confirm).unwrap()) else {
        panic!()
    };
    a.apply(AppEvent::Session(SessionEvent::PullFailed { operation }));
    assert_eq!(
        a.snapshot().session,
        SessionState::Failed {
            error: SessionError::PullFailed
        }
    );
    let retry = a.press(Nav::Confirm).unwrap();
    assert!(matches!(session_effect(&retry), SessionEffect::Pull { .. }));
}

#[test]
fn unexpected_session_event_changes_nothing() {
    let mut a = app(true);
    let SessionEffect::Pull { operation } = session_effect(&app(true).press(Nav::Confirm).unwrap())
    else {
        panic!()
    };
    let before = a.snapshot();
    assert_eq!(
        a.apply(AppEvent::Session(SessionEvent::PushCompleted { operation })),
        None
    );
    assert_eq!(a.snapshot(), before);
}

#[test]
fn settings_page_edits_apply_only_on_confirm() {
    let mut a = app(true);
    // Down focuses Settings on Continue; Confirm opens the page.
    press(&mut a, &[Nav::Down, Nav::Confirm]);
    let snap = a.snapshot();
    assert_eq!(snap.page, LauncherPage::Settings);
    assert_eq!(snap.continue_focus, Focus::Apply);
    assert_eq!(snap.draft_settings, Some(Settings::default()));

    let draft = settings(FrameCap::Fps30, Upscaler::PlatformDefault);
    assert!(a.set_draft_settings(draft));
    assert_eq!(a.snapshot().settings, Settings::default());

    let effect = a.press(Nav::Confirm).unwrap();
    assert_eq!(effect, AppEffect::ApplySettings(draft));
    let snap = a.snapshot();
    assert_eq!(snap.settings, draft);
    assert_eq!(snap.page, LauncherPage::Continue);
    assert_eq!(snap.draft_settings, None);
}

#[test]
fn set_draft_settings_is_refused_while_settings_is_closed() {
    let mut a = app(true);
    assert!(!a.set_draft_settings(settings(FrameCap::Fps30, Upscaler::Off)));
    assert_eq!(a.snapshot().draft_settings, None);
}

#[test]
fn back_on_settings_discards_the_draft() {
    let mut a = app(true);
    a.press(Nav::Menu);
    assert_eq!(a.snapshot().page, LauncherPage::Settings);
    a.set_draft_settings(settings(FrameCap::Fps30, Upscaler::Off));
    a.press(Nav::Back);
    let snap = a.snapshot();
    assert_eq!(snap.page, LauncherPage::Continue);
    assert_eq!(snap.settings, Settings::default());
    assert_eq!(snap.draft_settings, None);
}

#[test]
fn menu_toggles_settings_and_leaving_by_shoulder_drops_draft() {
    let mut a = app(true);
    a.press(Nav::Menu);
    assert_eq!(a.snapshot().page, LauncherPage::Settings);
    a.press(Nav::Menu);
    assert_eq!(a.snapshot().page, LauncherPage::Continue);

    a.press(Nav::Menu);
    a.set_draft_settings(settings(FrameCap::Fps30, Upscaler::Off));
    a.press(Nav::PageNext);
    let snap = a.snapshot();
    assert_eq!(snap.page, LauncherPage::Saves);
    assert_eq!(snap.draft_settings, None);
    // Coming back reopens a fresh draft of the committed settings.
    a.press(Nav::PagePrev);
    let snap = a.snapshot();
    assert_eq!(snap.page, LauncherPage::Settings);
    assert_eq!(snap.draft_settings, Some(Settings::default()));
}

#[test]
fn saves_page_backup_restore_and_exit() {
    let mut a = app(true);
    a.select_page(LauncherPage::Saves);
    assert_eq!(a.snapshot().saves.focus, SavesFocus::Slot(0));

    // Slot -> select, then Backup control.
    assert_eq!(a.press(Nav::Confirm), None);
    assert_eq!(a.snapshot().saves.focus, SavesFocus::Backup);
    assert_eq!(
        a.press(Nav::Confirm),
        Some(AppEffect::Saves(SavesEffect::BackupSlot { slot_index: 0 }))
    );

    // Restore needs two confirms.
    a.press(Nav::Down);
    assert_eq!(a.snapshot().saves.focus, SavesFocus::Restore);
    assert_eq!(a.press(Nav::Confirm), None);
    assert_eq!(a.snapshot().saves.pending_restore_confirm, Some(0));
    assert_eq!(
        a.press(Nav::Confirm),
        Some(AppEffect::Saves(SavesEffect::RestoreBackup {
            backup_index: 0
        }))
    );

    // Back leaves to Continue.
    assert_eq!(a.press(Nav::Back), None);
    assert_eq!(a.snapshot().page, LauncherPage::Continue);
}

#[test]
fn saves_retry_is_reachable_after_a_sync_event() {
    let mut a = app(true);
    a.apply(AppEvent::SyncStatus(SaveSyncStatus::OfflineDeferred));
    assert_eq!(
        a.snapshot().saves.sync_status,
        SaveSyncStatus::OfflineDeferred
    );
    a.select_page(LauncherPage::Saves);
    // Slot, Backup, Restore, Retry
    press(&mut a, &[Nav::Down, Nav::Down, Nav::Down]);
    assert_eq!(a.snapshot().saves.focus, SavesFocus::Retry);
    assert_eq!(
        a.press(Nav::Confirm),
        Some(AppEffect::Saves(SavesEffect::RetrySync))
    );
}

#[test]
fn about_page_toggles_license_and_exits() {
    let mut a = app(true);
    a.select_page(LauncherPage::About);
    let snap = a.snapshot();
    assert_eq!(snap.about.focus, AboutFocus::LicenseDetails);
    assert!(!snap.about.license_expanded);
    assert_eq!(snap.about.app_version, "0.1.0");
    assert_eq!(snap.about.platform, "Linux (X86_64, Desktop)");

    assert_eq!(a.press(Nav::Confirm), None);
    assert!(a.snapshot().about.license_expanded);
    // Back first collapses, then exits.
    a.press(Nav::Back);
    assert!(!a.snapshot().about.license_expanded);
    assert_eq!(a.snapshot().page, LauncherPage::About);
    a.press(Nav::Back);
    assert_eq!(a.snapshot().page, LauncherPage::Continue);
}

#[test]
fn directions_map_consistently_and_are_inert_on_setup() {
    let mut a = app(true);
    a.press(Nav::Right);
    assert_eq!(a.snapshot().continue_focus, Focus::Settings);
    a.press(Nav::Left);
    assert_eq!(a.snapshot().continue_focus, Focus::Continue);
    a.press(Nav::Down);
    assert_eq!(a.snapshot().continue_focus, Focus::Settings);
    a.press(Nav::Up);
    assert_eq!(a.snapshot().continue_focus, Focus::Continue);

    a.select_page(LauncherPage::Setup);
    let before = a.snapshot();
    for key in [Nav::Up, Nav::Down, Nav::Left, Nav::Right, Nav::Confirm] {
        assert_eq!(a.press(key), None);
    }
    assert_eq!(a.snapshot(), before);
}

#[test]
fn verified_generation_starts_with_setup_ready_and_ignores_unsolicited_events() {
    let mut a = app(true);
    let attempt = a.snapshot().setup_attempt;
    assert_eq!(a.snapshot().setup, SetupState::Ready { attempt });
    assert_eq!(a.start(), None);

    let before = a.snapshot();
    for stage in [SetupStage::CopyVerification, SetupStage::SyntheticBuild] {
        assert_eq!(
            a.apply(AppEvent::Setup(SetupEvent::StageCompleted {
                attempt,
                stage
            })),
            None
        );
        assert_eq!(
            a.apply(AppEvent::Setup(SetupEvent::Cancelled { attempt, stage })),
            None
        );
    }
    assert_eq!(a.snapshot(), before);

    a.select_page(LauncherPage::Setup);
    assert_eq!(a.press(Nav::Confirm), None);
    assert_eq!(a.snapshot().setup, SetupState::Ready { attempt });
}

#[test]
fn continue_card_shows_relay_metadata_and_mtime_only() {
    let mut a = app(true);
    let card = &a.snapshot().continue_card;
    assert!(card.has_save);
    assert_eq!(card.save_name.as_deref(), Some("Slot"));
    assert_eq!(card.progress_summary.as_deref(), Some("Authored"));
    assert_eq!(card.last_device.as_deref(), Some("device-a"));
    assert_eq!(card.updated_at_utc.as_deref(), Some("2026-01-01T00:00:00Z"));
    assert_eq!(card.file_mtime_unix_secs, None);
    assert!(card.can_continue);

    a.apply(AppEvent::SaveMtime(Some(1_734_000_000)));
    assert_eq!(
        a.snapshot().continue_card.file_mtime_unix_secs,
        Some(1_734_000_000)
    );
}

#[test]
fn setup_view_surfaces_stage_progress_refusal_and_toolchain_consent() {
    use oot_contracts::setup_progress::CopyRefusalReason;
    use oot_contracts::{SetupFocus, ToolchainConsent};

    let mut a = app(false);
    a.set_toolchain_consent(ToolchainConsent::Pending);
    assert_eq!(
        a.start(),
        None,
        "cannot start build before toolchain consent"
    );
    assert_eq!(
        a.snapshot().setup_view.toolchain_consent,
        ToolchainConsent::Pending
    );

    // Confirming PrimaryAction while consent is Pending routes focus to ToolchainConsent.
    assert_eq!(a.press(Nav::Confirm), None);
    assert_eq!(a.snapshot().setup_view.focus, SetupFocus::ToolchainConsent);
    // Confirming ToolchainConsent grants consent; moving to PrimaryAction starts setup.
    assert_eq!(a.press(Nav::Confirm), None);
    assert_eq!(
        a.snapshot().setup_view.toolchain_consent,
        ToolchainConsent::Granted
    );
    assert_eq!(a.press(Nav::Down), None);
    assert_eq!(a.snapshot().setup_view.focus, SetupFocus::PrimaryAction);
    let effect = a.press(Nav::Confirm).expect("setup starts once consented");
    let attempt = a.snapshot().setup_attempt;
    assert_eq!(effect, AppEffect::StartSetup { attempt });

    a.apply(AppEvent::SetupProgress {
        attempt,
        progress_per_mille: 400,
    });
    assert_eq!(a.snapshot().setup_view.progress_per_mille, 400);

    a.apply(AppEvent::Setup(SetupEvent::Failed {
        attempt,
        failure: SetupFailure::CopyRejected {
            reason: CopyRefusalReason::WrongUpdate,
        },
    }));
    let sv = &a.snapshot().setup_view;
    assert_eq!(sv.refusal_reason, Some(CopyRefusalReason::WrongUpdate));
    assert!(sv.refusal_message.is_some());
}

#[test]
fn settings_page_supports_per_field_controller_editing() {
    use oot_contracts::SettingsFocus;

    let mut a = app(true);
    a.press(Nav::Menu);
    assert_eq!(a.snapshot().page, LauncherPage::Settings);
    assert_eq!(a.snapshot().settings_view.focus, SettingsFocus::Apply);
    assert_eq!(a.snapshot().settings_view.resolution_scale, 1);
    assert_eq!(a.snapshot().settings_view.upscaling_filter, 0);
    assert_eq!(a.snapshot().settings_view.hos_fps_cap, 0);
    assert!(!a.snapshot().settings_view.extras_enabled);

    // Down -> Back -> ResolutionScale
    press(&mut a, &[Nav::Down, Nav::Down]);
    assert_eq!(
        a.snapshot().settings_view.focus,
        SettingsFocus::ResolutionScale
    );
    a.press(Nav::Right);
    assert_eq!(a.snapshot().settings_view.resolution_scale, 2);

    // Down -> UpscalingFilter
    a.press(Nav::Down);
    assert_eq!(
        a.snapshot().settings_view.focus,
        SettingsFocus::UpscalingFilter
    );
    a.press(Nav::Right);
    assert_eq!(a.snapshot().settings_view.upscaling_filter, 1);

    // Down -> FrameCap -> toggle to 30 FPS (HOS_FPS_CAP=30)
    a.press(Nav::Down);
    assert_eq!(a.snapshot().settings_view.focus, SettingsFocus::FrameCap);
    a.press(Nav::Confirm);
    assert_eq!(a.snapshot().settings_view.hos_fps_cap, 30);

    // Down -> Extras -> stays off unless toggled
    a.press(Nav::Down);
    assert_eq!(a.snapshot().settings_view.focus, SettingsFocus::Extras);
    assert!(!a.snapshot().settings_view.extras_enabled);

    // Down -> Apply -> Confirm commits
    a.press(Nav::Down);
    assert_eq!(a.snapshot().settings_view.focus, SettingsFocus::Apply);
    let effect = a.press(Nav::Confirm).expect("apply settings");
    let AppEffect::ApplySettings(applied) = effect else {
        panic!("expected ApplySettings, got {effect:?}");
    };
    assert_eq!(applied.frame_cap(), FrameCap::Fps30);
    assert_eq!(applied.upscaler(), Upscaler::PlatformDefault);
    assert!(!applied.extras_enabled());
    assert_eq!(a.snapshot().settings, applied);
    assert_eq!(a.snapshot().page, LauncherPage::Continue);
}

#[test]
fn game_mode_opens_directly_on_continue_screen_with_continue_focused() {
    use oot_contracts::{LaunchMode, SteamAction, SteamShortcutState};
    use oot_launcher::SteamSnapshot;

    let saves = SavesViewModel::new(vec![slot("s1")], vec![backup("b1")], SaveSyncStatus::Synced);
    let mut unverified_gm = App::with_launch_mode(
        Settings::default(),
        saves.clone(),
        about(),
        false,
        LaunchMode::GameMode,
    );
    let snap = unverified_gm.snapshot();
    assert_eq!(snap.launch_mode, LaunchMode::GameMode);
    assert_eq!(snap.page, LauncherPage::Continue);
    assert_eq!(snap.continue_focus, Focus::Continue);
    assert!(!snap.continue_card.can_continue);
    assert_eq!(snap.continue_card.primary_label, "Setup Required");
    // Confirming Continue when unverified routes to Setup without launching.
    assert_eq!(unverified_gm.press(Nav::Confirm), None);
    assert_eq!(unverified_gm.snapshot().page, LauncherPage::Setup);

    let mut verified_gm = App::with_launch_mode(
        Settings::default(),
        saves,
        about(),
        true,
        LaunchMode::GameMode,
    );
    let snap = verified_gm.snapshot();
    assert_eq!(snap.launch_mode, LaunchMode::GameMode);
    assert_eq!(snap.page, LauncherPage::Continue);
    assert_eq!(snap.continue_focus, Focus::Continue);
    assert!(snap.continue_card.can_continue);
    assert_eq!(snap.continue_card.primary_label, "Continue");
    let effect = verified_gm.press(Nav::Confirm).unwrap();
    assert!(matches!(
        session_effect(&effect),
        SessionEffect::Pull { .. }
    ));

    // Steam shortcut trigger/event round-trip.
    assert_eq!(
        verified_gm.trigger_steam(SteamAction::AddToSteam),
        AppEffect::Steam(SteamAction::AddToSteam)
    );
    verified_gm.apply(AppEvent::Steam(SteamSnapshot {
        state: SteamShortcutState::Registered,
        artwork_complete: true,
        restart_required: false,
    }));
    assert_eq!(
        verified_gm.snapshot().steam.state,
        SteamShortcutState::Registered
    );
    assert!(verified_gm.snapshot().steam.artwork_complete);
    assert!(!verified_gm.snapshot().steam.restart_required);
}

#[test]
fn setup_select_copy_emits_browse_copy_effect() {
    use oot_contracts::SetupFocus;

    let mut a = app(false);
    assert_eq!(a.snapshot().page, LauncherPage::Setup);
    assert_eq!(a.snapshot().setup_view.focus, SetupFocus::PrimaryAction);
    a.press(Nav::Up);
    assert_eq!(a.snapshot().setup_view.focus, SetupFocus::SelectCopy);
    assert_eq!(a.press(Nav::Confirm), Some(AppEffect::BrowseCopy));
}

#[test]
fn interactive_start_setup_without_auto_setup_fires_once_and_resets_when_unstarted() {
    let mut a = app(false);
    let attempt = a.snapshot().setup_attempt;
    assert_eq!(a.snapshot().page, LauncherPage::Setup);

    // Without calling `a.start()` (no `--auto-setup`), confirming PrimaryAction dispatches StartSetup.
    assert_eq!(
        a.press(Nav::Confirm),
        Some(AppEffect::StartSetup { attempt })
    );
    // While in flight, duplicate Confirm presses are ignored.
    assert_eq!(a.press(Nav::Confirm), None);

    // If prerequisites were missing (e.g. no NUP chosen yet), marking unstarted allows re-dispatch.
    a.mark_setup_unstarted();
    assert_eq!(
        a.press(Nav::Confirm),
        Some(AppEffect::StartSetup { attempt })
    );
}
