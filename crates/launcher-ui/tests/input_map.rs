//! Pure unit tests for the gilrs gamepad-to-Nav adapter (E9).
//!
//! Uses synthetic `gilrs::EventType` and `GamepadInput` values — no physical
//! controller is required.

#![cfg(not(any(target_os = "android", target_os = "ios")))]

use std::time::Duration;

use gilrs::{Axis, Button, EventType};
use oot_launcher::Nav;
use oot_launcher_ui::input::{
    map_button_to_nav, GamepadConfig, GamepadInput, GamepadMapper, GamepadPoller,
    MAX_EVENTS_PER_POLL,
};

fn code(button: Button) -> gilrs::ev::Code {
    button
        .to_nec()
        .expect("standard gamepad button has an event code")
}

fn ms(millis: u64) -> Duration {
    Duration::from_millis(millis)
}

#[test]
fn dpad_face_menu_and_shoulders_map_to_expected_nav() {
    assert_eq!(map_button_to_nav(Button::DPadUp), Some(Nav::Up));
    assert_eq!(map_button_to_nav(Button::DPadDown), Some(Nav::Down));
    assert_eq!(map_button_to_nav(Button::DPadLeft), Some(Nav::Left));
    assert_eq!(map_button_to_nav(Button::DPadRight), Some(Nav::Right));
    assert_eq!(map_button_to_nav(Button::South), Some(Nav::Confirm));
    assert_eq!(map_button_to_nav(Button::East), Some(Nav::Back));
    assert_eq!(map_button_to_nav(Button::Start), Some(Nav::Menu));
    assert_eq!(map_button_to_nav(Button::RightTrigger), Some(Nav::PageNext));
    assert_eq!(map_button_to_nav(Button::LeftTrigger), Some(Nav::PagePrev));

    // Unmapped buttons produce None.
    assert_eq!(map_button_to_nav(Button::North), None);
    assert_eq!(map_button_to_nav(Button::West), None);
    assert_eq!(map_button_to_nav(Button::Select), None);
    assert_eq!(map_button_to_nav(Button::Unknown), None);
}

#[test]
fn synthetic_gilrs_button_events_debounce_and_do_not_repeat_non_directions() {
    let cfg = GamepadConfig {
        debounce: ms(50),
        repeat_delay: ms(300),
        repeat_interval: ms(100),
        ..GamepadConfig::default()
    };
    let mut mapper = GamepadMapper::new(cfg);

    let south_code = code(Button::South);
    assert_eq!(
        mapper.handle_event(&EventType::ButtonPressed(Button::South, south_code), ms(0)),
        Some(Nav::Confirm)
    );
    // Duplicate press while held or within debounce window is ignored.
    assert_eq!(
        mapper.handle_event(&EventType::ButtonPressed(Button::South, south_code), ms(10)),
        None
    );
    assert_eq!(
        mapper.handle_event(
            &EventType::ButtonRepeated(Button::South, south_code),
            ms(400)
        ),
        None
    );
    assert_eq!(mapper.tick(ms(500)), None);

    // Release and press too quickly (inside 50ms debounce) is ignored.
    assert_eq!(
        mapper.handle_event(
            &EventType::ButtonReleased(Button::South, south_code),
            ms(510)
        ),
        None
    );
    assert_eq!(
        mapper.handle_event(
            &EventType::ButtonPressed(Button::South, south_code),
            ms(525)
        ),
        None
    );

    // After debounce window elapses, a fresh press succeeds.
    assert_eq!(
        mapper.handle_event(
            &EventType::ButtonPressed(Button::South, south_code),
            ms(570)
        ),
        Some(Nav::Confirm)
    );
}

#[test]
fn analog_stick_respects_deadzone_hysteresis_and_polarity() {
    let mut mapper = GamepadMapper::new(GamepadConfig::default());
    let dummy_code = code(Button::DPadUp);

    // Values within activation deadzone (0.55) do not fire.
    assert_eq!(
        mapper.handle_event(
            &EventType::AxisChanged(Axis::LeftStickY, 0.25, dummy_code),
            ms(0)
        ),
        None
    );
    assert_eq!(
        mapper.handle_event(
            &EventType::AxisChanged(Axis::LeftStickY, 0.54, dummy_code),
            ms(16)
        ),
        None
    );

    // Crossing above +0.55 on LeftStickY activates Nav::Up.
    assert_eq!(
        mapper.handle_event(
            &EventType::AxisChanged(Axis::LeftStickY, 0.80, dummy_code),
            ms(32)
        ),
        Some(Nav::Up)
    );
    // Staying above release threshold (0.35) does not re-trigger or drop.
    assert_eq!(
        mapper.handle_event(
            &EventType::AxisChanged(Axis::LeftStickY, 0.42, dummy_code),
            ms(48)
        ),
        None
    );
    // Dropping below release threshold (0.35) releases direction, allowing re-activation.
    assert_eq!(
        mapper.handle_event(
            &EventType::AxisChanged(Axis::LeftStickY, 0.20, dummy_code),
            ms(64)
        ),
        None
    );
    // Wait past debounce and tilt down (-Y).
    assert_eq!(
        mapper.handle_event(
            &EventType::AxisChanged(Axis::LeftStickY, -0.75, dummy_code),
            ms(120)
        ),
        Some(Nav::Down)
    );

    // Release Y, test X polarity (-X = Left, +X = Right).
    mapper.handle_event(
        &EventType::AxisChanged(Axis::LeftStickY, 0.0, dummy_code),
        ms(140),
    );
    assert_eq!(
        mapper.handle_event(
            &EventType::AxisChanged(Axis::LeftStickX, -0.9, dummy_code),
            ms(200)
        ),
        Some(Nav::Left)
    );
    mapper.handle_event(
        &EventType::AxisChanged(Axis::LeftStickX, 0.0, dummy_code),
        ms(220),
    );
    assert_eq!(
        mapper.handle_event(
            &EventType::AxisChanged(Axis::LeftStickX, 0.9, dummy_code),
            ms(280)
        ),
        Some(Nav::Right)
    );

    // Non-finite values are safely ignored.
    assert_eq!(
        mapper.handle_event(
            &EventType::AxisChanged(Axis::LeftStickX, f32::NAN, dummy_code),
            ms(300)
        ),
        None
    );
    assert_eq!(
        mapper.handle_event(
            &EventType::AxisChanged(Axis::LeftStickY, f32::INFINITY, dummy_code),
            ms(316)
        ),
        None
    );
}

#[test]
fn held_dpad_and_stick_repeat_on_schedule_and_disconnect_resets() {
    let cfg = GamepadConfig {
        debounce: ms(30),
        repeat_delay: ms(350),
        repeat_interval: ms(100),
        ..GamepadConfig::default()
    };
    let mut mapper = GamepadMapper::new(cfg);

    // Hold D-pad Down at t=100ms.
    assert_eq!(
        mapper.handle_input(GamepadInput::ButtonDown(Button::DPadDown), ms(100)),
        Some(Nav::Down)
    );
    // Before repeat_delay (100 + 350 = 450): no repeat.
    assert_eq!(mapper.tick(ms(449)), None);
    // At repeat_delay: emits repeat.
    assert_eq!(mapper.tick(ms(450)), Some(Nav::Down));
    // Before next interval (450 + 100 = 550): none.
    assert_eq!(mapper.tick(ms(540)), None);
    assert_eq!(mapper.tick(ms(550)), Some(Nav::Down));

    // Releasing stops repeat.
    assert_eq!(
        mapper.handle_input(GamepadInput::ButtonUp(Button::DPadDown), ms(560)),
        None
    );
    assert_eq!(mapper.tick(ms(800)), None);

    // Hold LeftStickX Right at t=1000ms and verify repeat, then Disconnected clears it.
    assert_eq!(
        mapper.handle_input(GamepadInput::Axis(Axis::LeftStickX, 0.9), ms(1000)),
        Some(Nav::Right)
    );
    assert_eq!(mapper.tick(ms(1350)), Some(Nav::Right));
    assert_eq!(
        mapper.handle_event(&EventType::Disconnected, ms(1360)),
        None
    );
    assert_eq!(mapper.tick(ms(2000)), None);
}

#[test]
fn axis_dpad_maps_to_directions_cleanly() {
    let mut mapper = GamepadMapper::new(GamepadConfig::default());
    let dummy_code = code(Button::DPadLeft);

    assert_eq!(
        mapper.handle_event(
            &EventType::AxisChanged(Axis::DPadX, -1.0, dummy_code),
            ms(0)
        ),
        Some(Nav::Left)
    );
    assert_eq!(
        mapper.handle_event(
            &EventType::AxisChanged(Axis::DPadX, 0.0, dummy_code),
            ms(20)
        ),
        None
    );
    assert_eq!(
        mapper.handle_event(
            &EventType::AxisChanged(Axis::DPadY, -1.0, dummy_code),
            ms(80)
        ),
        Some(Nav::Down)
    );
}

#[test]
fn poller_initializes_gracefully_without_physical_hardware() {
    let mut poller = GamepadPoller::try_new(GamepadConfig::default());
    let _ = poller.poll(ms(16));
}

#[test]
fn poll_events_caps_drain_at_max_events_per_poll() {
    let cfg = GamepadConfig {
        debounce: Duration::ZERO,
        ..GamepadConfig::default()
    };
    let mut mapper = GamepadMapper::new(cfg);
    let south_code = code(Button::South);
    let mut remaining = 500usize;
    let emitted = mapper.poll_events(ms(10), || {
        if remaining == 0 {
            return None;
        }
        let step = 500 - remaining;
        remaining -= 1;
        let ev = if step.is_multiple_of(2) {
            EventType::ButtonPressed(Button::South, south_code)
        } else {
            EventType::ButtonReleased(Button::South, south_code)
        };
        Some((0, ev))
    });

    assert_eq!(500 - remaining, MAX_EVENTS_PER_POLL);
    assert_eq!(emitted.len(), MAX_EVENTS_PER_POLL / 2);
}

#[test]
fn stick_jitter_preserves_repeat_timer_and_neutral_dpad_axis_preserves_button_hold() {
    let cfg = GamepadConfig {
        debounce: ms(20),
        repeat_delay: ms(380),
        repeat_interval: ms(100),
        ..GamepadConfig::default()
    };
    let mut mapper = GamepadMapper::new(cfg);

    // Tilt LeftStickX right at t=0 -> repeat scheduled for 380ms.
    assert_eq!(
        mapper.handle_input(GamepadInput::Axis(Axis::LeftStickX, 0.85), ms(0)),
        Some(Nav::Right)
    );
    // Jitter within active direction (0.72) and orthogonal sub-threshold Y (0.25) must NOT reset timer.
    assert_eq!(
        mapper.handle_input(GamepadInput::Axis(Axis::LeftStickX, 0.72), ms(200)),
        None
    );
    assert_eq!(
        mapper.handle_input(GamepadInput::Axis(Axis::LeftStickY, 0.25), ms(300)),
        None
    );
    assert_eq!(mapper.tick(ms(379)), None);
    assert_eq!(mapper.tick(ms(380)), Some(Nav::Right));

    // Release stick, then hold digital DPadDown and send neutral DPadX=0.0 axis jitter.
    mapper.handle_input(GamepadInput::Axis(Axis::LeftStickX, 0.0), ms(400));
    assert_eq!(
        mapper.handle_input(GamepadInput::ButtonDown(Button::DPadDown), ms(500)),
        Some(Nav::Down)
    );
    assert_eq!(
        mapper.handle_input(GamepadInput::Axis(Axis::DPadX, 0.0), ms(550)),
        None
    );
    assert_eq!(mapper.tick(ms(880)), Some(Nav::Down));
}

#[test]
fn releasing_newer_dpad_button_falls_back_to_still_held_dpad_button() {
    let cfg = GamepadConfig {
        debounce: ms(20),
        repeat_delay: ms(300),
        repeat_interval: ms(100),
        ..GamepadConfig::default()
    };
    let mut mapper = GamepadMapper::new(cfg);

    assert_eq!(
        mapper.handle_input(GamepadInput::ButtonDown(Button::DPadDown), ms(0)),
        Some(Nav::Down)
    );
    assert_eq!(
        mapper.handle_input(GamepadInput::ButtonDown(Button::DPadRight), ms(50)),
        Some(Nav::Right)
    );
    // Releasing DPadRight while DPadDown is still held restores Nav::Down repeat.
    assert_eq!(
        mapper.handle_input(GamepadInput::ButtonUp(Button::DPadRight), ms(100)),
        None
    );
    assert_eq!(mapper.tick(ms(399)), None);
    assert_eq!(mapper.tick(ms(400)), Some(Nav::Down));
}

#[test]
fn two_gamepads_are_isolated_from_each_other() {
    let cfg = GamepadConfig {
        debounce: ms(20),
        repeat_delay: ms(300),
        repeat_interval: ms(100),
        ..GamepadConfig::default()
    };
    let mut mapper = GamepadMapper::new(cfg);
    let dummy_code = code(Button::DPadRight);

    // Device 0 holds LeftStickX right.
    assert_eq!(
        mapper.handle_event_for_device(
            0,
            &EventType::AxisChanged(Axis::LeftStickX, 0.9, dummy_code),
            ms(0)
        ),
        Some(Nav::Right)
    );
    // Device 1 sends neutral axis jitter, ButtonUp, and Disconnected.
    assert_eq!(
        mapper.handle_event_for_device(
            1,
            &EventType::AxisChanged(Axis::LeftStickX, 0.0, dummy_code),
            ms(50)
        ),
        None
    );
    assert_eq!(
        mapper.handle_event_for_device(
            1,
            &EventType::ButtonReleased(Button::DPadRight, dummy_code),
            ms(60)
        ),
        None
    );
    assert_eq!(
        mapper.handle_event_for_device(1, &EventType::Disconnected, ms(70)),
        None
    );

    // Device 0 repeat is completely intact.
    assert_eq!(mapper.tick(ms(300)), Some(Nav::Right));
}

#[test]
fn adaptive_prompts_and_positional_buttons_switch_between_xbox_ps5_and_switch() {
    use oot_launcher::{PadKind, PadLayout};
    use oot_launcher_ui::input::map_button_to_nav_for_pad;

    let mut mapper = GamepadMapper::new(GamepadConfig::default());

    // Device 1: Xbox Wireless Controller (0x045e:0x0b12)
    assert_eq!(
        mapper.register_device_kind(1, Some(0x045e), Some(0x0b12), "Xbox Wireless Controller"),
        PadKind::Xbox
    );
    // Device 2: Sony PS5 DualSense (0x054c:0x0ce6)
    assert_eq!(
        mapper.register_device_kind(
            2,
            Some(0x054c),
            Some(0x0ce6),
            "DualSense Wireless Controller"
        ),
        PadKind::PlayStation
    );
    // Device 3: Nintendo Switch Pro Controller (0x057e:0x2009)
    assert_eq!(
        mapper.register_device_kind(3, Some(0x057e), Some(0x2009), "Switch Pro Controller"),
        PadKind::Switch
    );

    // Pressing physical South on Xbox (A) confirms and displays Xbox prompts.
    assert_eq!(
        mapper.handle_input_for_device(1, GamepadInput::ButtonDown(Button::South), ms(10)),
        Some(Nav::Confirm)
    );
    assert_eq!(mapper.active_pad_kind(), PadKind::Xbox);
    assert_eq!(
        mapper.active_prompt_hint(),
        "LB/RB: Pages • Start: Settings • A: Confirm • B: Back"
    );

    // Pressing physical South on PS5 DualSense (Cross / X, same physical location as Xbox A!)
    // confirms and adapts the prompt bar to PlayStation labels.
    assert_eq!(
        mapper.handle_input_for_device(2, GamepadInput::ButtonDown(Button::South), ms(100)),
        Some(Nav::Confirm)
    );
    assert_eq!(mapper.active_pad_kind(), PadKind::PlayStation);
    assert_eq!(
        mapper.active_prompt_hint(),
        "L1/R1: Pages • Options: Settings • Cross (X): Confirm • Circle (O): Back"
    );

    // Under Auto layout, Switch Pro Controller confirms on East (A) and shows Switch prompts;
    // under positional Xbox layout, physical South (B) confirms on Switch too.
    assert_eq!(
        mapper.handle_input_for_device(3, GamepadInput::ButtonDown(Button::East), ms(200)),
        Some(Nav::Confirm)
    );
    assert_eq!(mapper.active_pad_kind(), PadKind::Switch);
    assert_eq!(
        mapper.active_prompt_hint(),
        "L/R: Pages • +: Settings • A: Confirm • B: Back"
    );
    assert_eq!(
        map_button_to_nav_for_pad(Button::South, PadKind::Switch, PadLayout::Xbox),
        Some(Nav::Confirm)
    );
}
