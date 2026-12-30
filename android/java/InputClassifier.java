// SPDX-License-Identifier: MIT
// Written for iannitram/universal-libs (issue #84).
//
// Classifies Android InputDevice source masks, keyboard types, and Configuration keyboard flags without importing
// android.*, so templates/android/tools/java_tests.sh checks it on any computer with a plain JDK. Matches
// universal_android's input/keyboard classifiers and templates/android/jni/universal_android_jni.h.
package io.github.iannitram.oot_universal;

final class InputClassifier {
    private InputClassifier() {}

    // android.view.InputDevice source masks.
    static final int SOURCE_KEYBOARD = 0x00000101;
    static final int SOURCE_DPAD = 0x00000201;
    static final int SOURCE_GAMEPAD = 0x00000401;
    static final int SOURCE_TOUCHSCREEN = 0x00001002;
    static final int SOURCE_JOYSTICK = 0x01000010;

    // android.view.InputDevice keyboard types.
    static final int KEYBOARD_TYPE_NONE = 0;
    static final int KEYBOARD_TYPE_NON_ALPHABETIC = 1;
    static final int KEYBOARD_TYPE_ALPHABETIC = 2;

    // android.content.res.Configuration keyboard fields.
    public static final int CONFIG_KEYBOARD_NOKEYS = 1;
    public static final int CONFIG_KEYBOARD_QWERTY = 2;
    public static final int CONFIG_KEYBOARD_12KEY = 3;
    public static final int HARDKEYBOARDHIDDEN_NO = 1;
    public static final int HARDKEYBOARDHIDDEN_YES = 2;

    // A source is a game controller when src > 0 and all bits of SOURCE_GAMEPAD or SOURCE_JOYSTICK are present.
    static boolean isPadSource(int src) {
        return src > 0 && ((src & SOURCE_GAMEPAD) == SOURCE_GAMEPAD || (src & SOURCE_JOYSTICK) == SOURCE_JOYSTICK);
    }

    // A physical game controller: a pad source on a non-virtual InputDevice.
    static boolean isPhysicalPad(int src, boolean isVirtual) {
        return !isVirtual && isPadSource(src);
    }

    // Events from a touchscreen (src > 0) with no pad source in the mask are touch input, never a controller.
    static boolean isTouchOnlySource(int src) {
        return src > 0 && (src & SOURCE_TOUCHSCREEN) == SOURCE_TOUCHSCREEN && !isPadSource(src);
    }

    // A physical alphabetic hardware keyboard (USB, Bluetooth, or tablet keyboard cover with optional touchpad).
    // Excludes virtual keyboards, GPIO power/volume keys (NON_ALPHABETIC), touchscreens with keys, and gamepads.
    static boolean isHardwareKeyboard(int src, int keyboardType, boolean isVirtual) {
        return !isVirtual
                && src > 0
                && keyboardType == KEYBOARD_TYPE_ALPHABETIC
                && (src & SOURCE_KEYBOARD) == SOURCE_KEYBOARD
                && !isPadSource(src)
                && (src & SOURCE_TOUCHSCREEN) != SOURCE_TOUCHSCREEN;
    }

    // Configuration fallback when InputDevice enumeration is unavailable: QWERTY keyboard attached and not hidden.
    static boolean isHardwareKeyboardConfig(int keyboard, int hardKeyboardHidden) {
        return keyboard == CONFIG_KEYBOARD_QWERTY && hardKeyboardHidden == HARDKEYBOARDHIDDEN_NO;
    }

    /**
     * Returns true when a key event's source mask looks like a keyboard rather than a gamepad, joystick, or
     * touchscreen. Necessary but not sufficient on its own to switch prompts or hide touch controls (GPIO volume/power
     * keys and virtual Back gestures also carry SOURCE_KEYBOARD): callers must also verify {@link #isHardwareKeyboard}
     * for the event's device and require a mapped game key to be consumed.
     */
    static boolean isKeyboardEventSource(int src) {
        return src > 0
                && (src & SOURCE_KEYBOARD) == SOURCE_KEYBOARD
                && !isPadSource(src)
                && (src & SOURCE_TOUCHSCREEN) != SOURCE_TOUCHSCREEN;
    }
}
