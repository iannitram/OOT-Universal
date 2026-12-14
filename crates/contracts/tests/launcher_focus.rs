use std::num::NonZeroU32;

use oot_contracts::launcher_focus::{Action, Effect, Focus, LauncherFocus};
use oot_contracts::{FrameCap, Resolution, Settings, Upscaler};

fn nondefault_settings() -> Settings {
    Settings::new(
        1,
        Resolution::Explicit {
            width: NonZeroU32::new(1280).unwrap(),
            height: NonZeroU32::new(720).unwrap(),
        },
        FrameCap::Fps30,
        Upscaler::PlatformDefault,
        true,
    )
    .unwrap()
}

#[test]
fn navigation_wraps_on_continue_and_settings_screens() {
    let mut launcher = LauncherFocus::new(Settings::default());
    assert_eq!(launcher.focus(), Focus::Continue);

    assert_eq!(launcher.handle(Action::Previous), None);
    assert_eq!(launcher.focus(), Focus::Settings);
    assert_eq!(launcher.handle(Action::Next), None);
    assert_eq!(launcher.focus(), Focus::Continue);

    assert_eq!(launcher.handle(Action::Next), None);
    assert_eq!(launcher.focus(), Focus::Settings);
    assert_eq!(launcher.handle(Action::Previous), None);
    assert_eq!(launcher.focus(), Focus::Continue);
    assert_eq!(launcher.handle(Action::Next), None);
    assert_eq!(launcher.focus(), Focus::Settings);
    assert_eq!(launcher.handle(Action::Confirm), None);
    assert_eq!(launcher.focus(), Focus::Apply);

    assert_eq!(launcher.handle(Action::Previous), None);
    assert_eq!(launcher.focus(), Focus::Back);
    assert_eq!(launcher.handle(Action::Next), None);
    assert_eq!(launcher.focus(), Focus::Apply);
    assert_eq!(launcher.handle(Action::Next), None);
    assert_eq!(launcher.focus(), Focus::Back);
    assert_eq!(launcher.handle(Action::Previous), None);
    assert_eq!(launcher.focus(), Focus::Apply);
}

#[test]
fn continue_action_is_synthetic_and_back_on_continue_is_inert() {
    let mut launcher = LauncherFocus::new(Settings::default());

    assert_eq!(launcher.handle(Action::Back), None);
    assert_eq!(launcher.focus(), Focus::Continue);
    assert_eq!(launcher.handle(Action::Confirm), Some(Effect::Continue));
    assert_eq!(launcher.focus(), Focus::Continue);
}

#[test]
fn canceling_settings_discards_draft_and_reopening_starts_at_apply() {
    let initial = Settings::default();
    let mut launcher = LauncherFocus::new(initial);
    let edited = nondefault_settings();

    assert_eq!(launcher.handle(Action::Next), None);
    assert_eq!(launcher.handle(Action::Confirm), None);
    assert!(launcher.set_draft_settings(edited));
    assert_eq!(launcher.draft_settings(), Some(edited));
    assert_eq!(launcher.settings(), initial);
    assert_eq!(launcher.handle(Action::Back), None);
    assert_eq!(launcher.focus(), Focus::Settings);
    assert_eq!(launcher.settings(), initial);
    assert_eq!(launcher.draft_settings(), None);
    assert!(!launcher.set_draft_settings(edited));

    assert_eq!(launcher.handle(Action::Confirm), None);
    assert_eq!(launcher.focus(), Focus::Apply);
    assert_eq!(launcher.draft_settings(), Some(initial));
    assert_eq!(launcher.handle(Action::Previous), None);
    assert_eq!(launcher.focus(), Focus::Back);
    assert!(launcher.set_draft_settings(edited));
    assert_eq!(launcher.handle(Action::Confirm), None);
    assert_eq!(launcher.focus(), Focus::Settings);
    assert_eq!(launcher.settings(), initial);
    assert_eq!(launcher.draft_settings(), None);
}

#[test]
fn apply_commits_exact_settings_and_returns_to_settings_focus() {
    let initial = Settings::default();
    let edited = nondefault_settings();
    let mut launcher = LauncherFocus::new(initial);

    assert_eq!(launcher.handle(Action::Next), None);
    assert_eq!(launcher.handle(Action::Confirm), None);
    assert!(launcher.set_draft_settings(edited));
    assert_eq!(
        launcher.handle(Action::Confirm),
        Some(Effect::ApplySettings(edited))
    );
    assert_eq!(launcher.settings(), edited);
    assert_eq!(launcher.draft_settings(), None);
    assert_eq!(launcher.focus(), Focus::Settings);

    assert_eq!(launcher.handle(Action::Confirm), None);
    assert_eq!(launcher.focus(), Focus::Apply);
    assert_eq!(launcher.draft_settings(), Some(edited));
}

#[test]
fn per_field_draft_editing_bounds_scale_and_filter_and_toggles_cap_and_extras() {
    use oot_contracts::launcher_focus::{
        MAX_RESOLUTION_SCALE, MAX_UPSCALING_FILTER, MIN_RESOLUTION_SCALE, MIN_UPSCALING_FILTER,
    };

    let mut launcher = LauncherFocus::new(Settings::default());
    // Refused while Settings is closed.
    assert!(!launcher.step_resolution_scale(1));
    assert!(!launcher.step_upscaling_filter(1));
    assert!(!launcher.toggle_frame_cap());
    assert!(!launcher.toggle_extras());

    // Open Settings.
    assert_eq!(launcher.handle(Action::Next), None);
    assert_eq!(launcher.handle(Action::Confirm), None);
    assert_eq!(launcher.draft_resolution_scale(), Some(1));
    assert_eq!(launcher.draft_upscaling_filter(), Some(0));

    // Resolution scale is bounded to 0..=4 (provisional R10).
    assert!(launcher.step_resolution_scale(-1));
    assert_eq!(
        launcher.draft_resolution_scale(),
        Some(MIN_RESOLUTION_SCALE)
    );
    assert!(launcher.step_resolution_scale(-1));
    assert_eq!(
        launcher.draft_resolution_scale(),
        Some(MIN_RESOLUTION_SCALE)
    );
    for expected in 1..=MAX_RESOLUTION_SCALE {
        assert!(launcher.step_resolution_scale(1));
        assert_eq!(launcher.draft_resolution_scale(), Some(expected));
    }
    assert!(launcher.step_resolution_scale(1));
    assert_eq!(
        launcher.draft_resolution_scale(),
        Some(MAX_RESOLUTION_SCALE)
    );

    // Upscaling filter is bounded to 0..=2 (provisional R10).
    for expected in 1..=MAX_UPSCALING_FILTER {
        assert!(launcher.step_upscaling_filter(1));
        assert_eq!(launcher.draft_upscaling_filter(), Some(expected));
    }
    assert!(launcher.step_upscaling_filter(1));
    assert_eq!(
        launcher.draft_upscaling_filter(),
        Some(MAX_UPSCALING_FILTER)
    );
    assert!(launcher.step_upscaling_filter(-10));
    assert_eq!(
        launcher.draft_upscaling_filter(),
        Some(MIN_UPSCALING_FILTER)
    );

    // Frame cap and extras toggle on draft only until Apply.
    assert!(launcher.toggle_frame_cap());
    assert!(launcher.toggle_extras());
    let draft = launcher.draft_settings().unwrap();
    assert_eq!(draft.frame_cap(), FrameCap::Fps30);
    assert!(draft.extras_enabled());
    assert_eq!(launcher.settings(), Settings::default());

    // Confirm Apply commits all changes.
    assert_eq!(
        launcher.handle(Action::Confirm),
        Some(Effect::ApplySettings(draft))
    );
    assert_eq!(launcher.settings(), draft);
    assert_eq!(launcher.resolution_scale(), MAX_RESOLUTION_SCALE);
    assert_eq!(launcher.upscaling_filter(), MIN_UPSCALING_FILTER);
}
