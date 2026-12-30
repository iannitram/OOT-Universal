// SPDX-License-Identifier: MIT
// Copyright (c) 2026 iannitram
// Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
// Copyright (c) 2026 ACNHRecomp contributors
// Adapted from iannitram/universal-libs crates/android/src/keyboard.rs and
// crates/android/src/lib.rs (v0.5.0+ @ 3c544c4315b9d536cca45dd7652ce38d79566e42, MIT).
// See licenses/universal-libs-MIT.txt for the retained copyright and permission notice.

//! Android input-source masks, hardware keyboard detection, and NDK `AKEYCODE_*` constants.
//!
//! All values are Android's published numbers from `android.view.InputDevice`,
//! `android.content.res.Configuration`, and the NDK's `android/keycodes.h`. Every rule here is a
//! pure function over those numbers so this module stays std-only and `cfg`-free.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

// ---- InputDevice source masks (from `crates/android/src/lib.rs`) --------------------------

// A source is a class bit OR'd into a type, and a device's mask is the OR of its sources, so the
// bits overlap: a touchscreen that also reports keys (0x1103) and a keyboard (0x101) carry the
// class-button bit 0x1 that SOURCE_GAMEPAD (0x401) is built on. Only a compare of the whole mask
// tells a pad from a touchscreen or a keyboard, never `src & 0x1`.

/// `InputDevice.SOURCE_KEYBOARD` (`SOURCE_CLASS_BUTTON | 0x100`).
pub const SOURCE_KEYBOARD: i32 = 0x0000_0101;
/// `InputDevice.SOURCE_DPAD` (`SOURCE_CLASS_BUTTON | 0x200`).
pub const SOURCE_DPAD: i32 = 0x0000_0201;
/// `InputDevice.SOURCE_GAMEPAD`.
pub const SOURCE_GAMEPAD: i32 = 0x0000_0401;
/// `InputDevice.SOURCE_TOUCHSCREEN`.
pub const SOURCE_TOUCHSCREEN: i32 = 0x0000_1002;
/// `InputDevice.SOURCE_JOYSTICK`.
pub const SOURCE_JOYSTICK: i32 = 0x0100_0010;

/// A source that is a game controller: positive device/event source mask (`src > 0`, rejecting
/// `SOURCE_ANY = -256` and `-1` error sentinels) containing every bit of [`SOURCE_GAMEPAD`] or
/// every bit of [`SOURCE_JOYSTICK`].
pub const fn is_pad_source(src: i32) -> bool {
    src > 0
        && ((src & SOURCE_GAMEPAD) == SOURCE_GAMEPAD || (src & SOURCE_JOYSTICK) == SOURCE_JOYSTICK)
}

/// A physical pad: a pad source on a device that is not virtual (the on-screen controls, a
/// remote desktop's pad). `is_virtual` is `InputDevice.isVirtual()`.
pub const fn is_physical_pad(src: i32, is_virtual: bool) -> bool {
    !is_virtual && is_pad_source(src)
}

/// Events from a touchscreen (`src > 0`) with no pad source in the mask are fingers, never a controller.
pub const fn is_touch_only_source(src: i32) -> bool {
    src > 0 && (src & SOURCE_TOUCHSCREEN) == SOURCE_TOUCHSCREEN && !is_pad_source(src)
}

// ---- Keyboard types & Configuration fields ------------------------------------------------

/// `InputDevice.KEYBOARD_TYPE_NONE`.
pub const KEYBOARD_TYPE_NONE: i32 = 0;
/// `InputDevice.KEYBOARD_TYPE_NON_ALPHABETIC` (GPIO power/volume buttons, media remotes, pads).
pub const KEYBOARD_TYPE_NON_ALPHABETIC: i32 = 1;
/// `InputDevice.KEYBOARD_TYPE_ALPHABETIC` (full physical QWERTY / alphabetic keyboards).
pub const KEYBOARD_TYPE_ALPHABETIC: i32 = 2;

/// `Configuration.KEYBOARD_NOKEYS` (`ACONFIGURATION_KEYBOARD_NOKEYS`).
pub const CONFIG_KEYBOARD_NOKEYS: i32 = 1;
/// `Configuration.KEYBOARD_QWERTY` (`ACONFIGURATION_KEYBOARD_QWERTY`).
pub const CONFIG_KEYBOARD_QWERTY: i32 = 2;
/// `Configuration.KEYBOARD_12KEY` (`ACONFIGURATION_KEYBOARD_12KEY`).
pub const CONFIG_KEYBOARD_12KEY: i32 = 3;

/// `Configuration.HARDKEYBOARDHIDDEN_NO` (`ACONFIGURATION_KEYSHIDDEN_NO`): hardware keyboard
/// attached and exposed for use.
pub const HARDKEYBOARDHIDDEN_NO: i32 = 1;
/// `Configuration.HARDKEYBOARDHIDDEN_YES` (`ACONFIGURATION_KEYSHIDDEN_YES`): hardware keyboard
/// detached, folded behind the tablet, or hidden.
pub const HARDKEYBOARDHIDDEN_YES: i32 = 2;

// ---- Detection predicates -----------------------------------------------------------------

/// Whether a positive `InputDevice` or `KeyEvent` source bitmask (`src > 0`) includes every bit of
/// [`SOURCE_KEYBOARD`].
pub const fn has_keyboard_source(src: i32) -> bool {
    src > 0 && (src & SOURCE_KEYBOARD) == SOURCE_KEYBOARD
}

/// Whether an `InputDevice` is a real physical alphabetic keyboard.
///
/// Rejects:
/// - virtual keyboards (`is_virtual == true`, such as Android's virtual key device or soft IME),
/// - GPIO power/volume/hardware button devices (which set [`SOURCE_KEYBOARD`] but report
///   [`KEYBOARD_TYPE_NON_ALPHABETIC`]),
/// - touchscreens with auxiliary key bits (which do not report [`KEYBOARD_TYPE_ALPHABETIC`]),
/// - game controllers that also set [`SOURCE_KEYBOARD`] (`!is_pad_source(src)`).
///
/// Accepts pogo-pin keyboard covers (such as tablet Book Cover Keyboards), USB keyboards, and
/// Bluetooth keyboards even when the same composite device also advertises touchpad or mouse
/// source bits.
pub const fn is_hardware_keyboard(src: i32, keyboard_type: i32, is_virtual: bool) -> bool {
    !is_virtual
        && has_keyboard_source(src)
        && keyboard_type == KEYBOARD_TYPE_ALPHABETIC
        && !is_pad_source(src)
        && (src & SOURCE_TOUCHSCREEN) != SOURCE_TOUCHSCREEN
}

/// Fallback hardware keyboard check from `Configuration.keyboard` and
/// `Configuration.hardKeyboardHidden` (or NDK `AConfiguration_getKeyboard` /
/// `AConfiguration_getKeysHidden`).
pub const fn is_hardware_keyboard_config(keyboard: i32, hard_keyboard_hidden: i32) -> bool {
    keyboard == CONFIG_KEYBOARD_QWERTY && hard_keyboard_hidden == HARDKEYBOARDHIDDEN_NO
}

/// Whether a key event's `AInputEvent_getSource` comes from a keyboard rather than a gamepad or
/// touchscreen-with-keys (`0x1103`).
///
/// Checking `is_keyboard_event_source(AInputEvent_getSource(event))` is necessary but not
/// sufficient on its own to switch prompts to `Keyboard` or hide touch controls, because
/// `gpio-keys` (volume/power buttons) and virtual Back gestures also carry `0x101`. Callers should
/// also verify [`is_hardware_keyboard`] for the event's device id and require a mapped gameplay key
/// before switching active prompts to keyboard.
pub const fn is_keyboard_event_source(src: i32) -> bool {
    has_keyboard_source(src)
        && !is_pad_source(src)
        && (src & SOURCE_TOUCHSCREEN) != SOURCE_TOUCHSCREEN
}

/// Whether any connected `InputDevice` tuple `(sources, keyboard_type, is_virtual)` is a real
/// physical alphabetic keyboard.
pub fn has_hardware_keyboard(devices: &[(i32, i32, bool)]) -> bool {
    devices
        .iter()
        .any(|&(src, kb_type, is_virtual)| is_hardware_keyboard(src, kb_type, is_virtual))
}

// ---- Android NDK key codes (`android/keycodes.h`) -----------------------------------------

/// Home key.
pub const AKEYCODE_HOME: i32 = 3;
/// Back key (system back gesture, or select/view on some gamepads).
pub const AKEYCODE_BACK: i32 = 4;
/// D-pad up.
pub const AKEYCODE_DPAD_UP: i32 = 19;
/// D-pad down.
pub const AKEYCODE_DPAD_DOWN: i32 = 20;
/// D-pad left.
pub const AKEYCODE_DPAD_LEFT: i32 = 21;
/// D-pad right.
pub const AKEYCODE_DPAD_RIGHT: i32 = 22;
/// Volume up.
pub const AKEYCODE_VOLUME_UP: i32 = 24;
/// Volume down.
pub const AKEYCODE_VOLUME_DOWN: i32 = 25;
/// Power button.
pub const AKEYCODE_POWER: i32 = 26;
/// `A` key.
pub const AKEYCODE_A: i32 = 29;
/// `D` key.
pub const AKEYCODE_D: i32 = 32;
/// `E` key.
pub const AKEYCODE_E: i32 = 33;
/// `F` key.
pub const AKEYCODE_F: i32 = 34;
/// `Q` key.
pub const AKEYCODE_Q: i32 = 45;
/// `R` key.
pub const AKEYCODE_R: i32 = 46;
/// `S` key.
pub const AKEYCODE_S: i32 = 47;
/// `V` key.
pub const AKEYCODE_V: i32 = 50;
/// `W` key.
pub const AKEYCODE_W: i32 = 51;
/// `X` key.
pub const AKEYCODE_X: i32 = 52;
/// Left Shift modifier.
pub const AKEYCODE_SHIFT_LEFT: i32 = 59;
/// Right Shift modifier.
pub const AKEYCODE_SHIFT_RIGHT: i32 = 60;
/// Tab key.
pub const AKEYCODE_TAB: i32 = 61;
/// Space bar.
pub const AKEYCODE_SPACE: i32 = 62;
/// Enter / Return key.
pub const AKEYCODE_ENTER: i32 = 66;
/// Backspace key (`AKEYCODE_DEL` in Android NDK).
pub const AKEYCODE_DEL: i32 = 67;
/// Page Up key.
pub const AKEYCODE_PAGE_UP: i32 = 92;
/// Page Down key.
pub const AKEYCODE_PAGE_DOWN: i32 = 93;
/// South face button (Android names it A regardless of printed glyph).
pub const AKEYCODE_BUTTON_A: i32 = 96;
/// East face button.
pub const AKEYCODE_BUTTON_B: i32 = 97;
/// West face button.
pub const AKEYCODE_BUTTON_X: i32 = 99;
/// North face button.
pub const AKEYCODE_BUTTON_Y: i32 = 100;
/// Left shoulder button.
pub const AKEYCODE_BUTTON_L1: i32 = 102;
/// Right shoulder button.
pub const AKEYCODE_BUTTON_R1: i32 = 103;
/// Left trigger button.
pub const AKEYCODE_BUTTON_L2: i32 = 104;
/// Right trigger button.
pub const AKEYCODE_BUTTON_R2: i32 = 105;
/// Left stick press.
pub const AKEYCODE_BUTTON_THUMBL: i32 = 106;
/// Right stick press.
pub const AKEYCODE_BUTTON_THUMBR: i32 = 107;
/// Start / menu button.
pub const AKEYCODE_BUTTON_START: i32 = 108;
/// Select / view button.
pub const AKEYCODE_BUTTON_SELECT: i32 = 109;
/// Escape key.
pub const AKEYCODE_ESCAPE: i32 = 111;
/// Forward Delete key.
pub const AKEYCODE_FORWARD_DEL: i32 = 112;
/// Left Control modifier.
pub const AKEYCODE_CTRL_LEFT: i32 = 113;
/// Right Control modifier.
pub const AKEYCODE_CTRL_RIGHT: i32 = 114;
/// Function key F1.
pub const AKEYCODE_F1: i32 = 131;
/// Function key F10.
pub const AKEYCODE_F10: i32 = 140;
/// Numeric keypad Enter key.
pub const AKEYCODE_NUMPAD_ENTER: i32 = 160;
/// Volume mute.
pub const AKEYCODE_VOLUME_MUTE: i32 = 164;
/// Overview / recent apps switcher.
pub const AKEYCODE_APP_SWITCH: i32 = 187;
/// Display brightness down.
pub const AKEYCODE_BRIGHTNESS_DOWN: i32 = 220;
/// Display brightness up.
pub const AKEYCODE_BRIGHTNESS_UP: i32 = 221;

/// Keys that must always pass through to Android rather than being consumed by the game or
/// launcher: volume, power, home, recents, display brightness, and hardware media controls
/// (`AKEYCODE_MEDIA_PLAY_PAUSE..=AKEYCODE_MEDIA_FAST_FORWARD` 85..=90 and
/// `AKEYCODE_MEDIA_PLAY..=AKEYCODE_MEDIA_RECORD` 126..=130).
pub const fn is_system_passthrough_key(keycode: i32) -> bool {
    matches!(
        keycode,
        AKEYCODE_HOME
            | AKEYCODE_VOLUME_UP
            | AKEYCODE_VOLUME_DOWN
            | AKEYCODE_POWER
            | AKEYCODE_VOLUME_MUTE
            | AKEYCODE_APP_SWITCH
            | AKEYCODE_BRIGHTNESS_DOWN
            | AKEYCODE_BRIGHTNESS_UP
            | 85..=90
            | 126..=130
    )
}
