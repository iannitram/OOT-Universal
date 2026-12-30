// SPDX-License-Identifier: MIT
// Written for iannitram/universal-libs (issue #84).
//
// Plain-Java unit tests for InputClassifier.java (no android.jar required; run by templates/android/tools/java_tests.sh).
package io.github.iannitram.oot_universal;

public class InputClassifierTest {
    private static int failed;

    private static void check(boolean cond, String what) {
        if (cond) return;
        failed++;
        System.err.println("FAILED: " + what);
    }

    public static void main(String[] args) {
        final int sourceMouse = 0x00002002;
        final int sourceTouchpad = 0x00100008;

        // Tablet Book Cover Keyboard with integrated touchpad/mouse.
        int bookCover = InputClassifier.SOURCE_KEYBOARD | sourceMouse | sourceTouchpad;
        check(InputClassifier.isHardwareKeyboard(bookCover, InputClassifier.KEYBOARD_TYPE_ALPHABETIC, false),
                "tablet Book Cover Keyboard with touchpad is a hardware keyboard");
        check(InputClassifier.isKeyboardEventSource(bookCover),
                "tablet Book Cover Keyboard event source is keyboard");
        check(!InputClassifier.isPadSource(bookCover), "Book Cover Keyboard is not a pad");
        check(!InputClassifier.isTouchOnlySource(bookCover), "Book Cover Keyboard is not touch-only");

        // Bluetooth keyboard (plain SOURCE_KEYBOARD).
        check(InputClassifier.isHardwareKeyboard(
                InputClassifier.SOURCE_KEYBOARD, InputClassifier.KEYBOARD_TYPE_ALPHABETIC, false),
                "Bluetooth keyboard is a hardware keyboard");
        check(InputClassifier.isKeyboardEventSource(InputClassifier.SOURCE_KEYBOARD),
                "Bluetooth keyboard event source is keyboard");

        // USB keyboard (SOURCE_KEYBOARD | SOURCE_DPAD).
        int usbKeyboard = InputClassifier.SOURCE_KEYBOARD | InputClassifier.SOURCE_DPAD;
        check(InputClassifier.isHardwareKeyboard(usbKeyboard, InputClassifier.KEYBOARD_TYPE_ALPHABETIC, false),
                "USB keyboard is a hardware keyboard");
        check(InputClassifier.isKeyboardEventSource(usbKeyboard), "USB keyboard event source is keyboard");

        // Virtual keyboard (deviceId -1, isVirtual = true): never a hardware keyboard.
        check(!InputClassifier.isHardwareKeyboard(
                InputClassifier.SOURCE_KEYBOARD, InputClassifier.KEYBOARD_TYPE_ALPHABETIC, true),
                "virtual keyboard is not a hardware keyboard");

        // GPIO power/volume keys (SOURCE_KEYBOARD + KEYBOARD_TYPE_NON_ALPHABETIC).
        check(!InputClassifier.isHardwareKeyboard(
                InputClassifier.SOURCE_KEYBOARD, InputClassifier.KEYBOARD_TYPE_NON_ALPHABETIC, false),
                "GPIO keys (non-alphabetic) are not a hardware keyboard");
        check(!InputClassifier.isHardwareKeyboard(
                InputClassifier.SOURCE_KEYBOARD, InputClassifier.KEYBOARD_TYPE_NONE, false),
                "device with KEYBOARD_TYPE_NONE is not a hardware keyboard");

        // Touchscreen with capacitive keys (0x1103 = SOURCE_TOUCHSCREEN | SOURCE_KEYBOARD).
        int touchWithKeys = InputClassifier.SOURCE_TOUCHSCREEN | InputClassifier.SOURCE_KEYBOARD;
        check(InputClassifier.isTouchOnlySource(touchWithKeys), "touchscreen with keys is touch-only");
        check(!InputClassifier.isPadSource(touchWithKeys), "touchscreen with keys is not a pad");
        check(!InputClassifier.isHardwareKeyboard(
                touchWithKeys, InputClassifier.KEYBOARD_TYPE_NON_ALPHABETIC, false),
                "touchscreen with non-alphabetic keys is not a hardware keyboard");
        check(!InputClassifier.isHardwareKeyboard(
                touchWithKeys, InputClassifier.KEYBOARD_TYPE_ALPHABETIC, false),
                "touchscreen with alphabetic keys is still not a hardware keyboard");
        check(!InputClassifier.isKeyboardEventSource(touchWithKeys),
                "touchscreen with keys event source is not a keyboard");

        // Gamepad with keyboard bits (SOURCE_GAMEPAD | SOURCE_KEYBOARD | SOURCE_DPAD | SOURCE_JOYSTICK).
        int gamepadWithKeys = InputClassifier.SOURCE_GAMEPAD
                | InputClassifier.SOURCE_KEYBOARD
                | InputClassifier.SOURCE_DPAD
                | InputClassifier.SOURCE_JOYSTICK;
        check(InputClassifier.isPadSource(gamepadWithKeys), "gamepad with keyboard bits is a pad");
        check(InputClassifier.isPhysicalPad(gamepadWithKeys, false), "physical gamepad");
        check(!InputClassifier.isPhysicalPad(gamepadWithKeys, true), "virtual gamepad is not physical");
        check(!InputClassifier.isHardwareKeyboard(
                gamepadWithKeys, InputClassifier.KEYBOARD_TYPE_ALPHABETIC, false),
                "gamepad with keyboard bits is never a hardware keyboard");
        check(!InputClassifier.isKeyboardEventSource(gamepadWithKeys),
                "gamepad with keyboard bits event source is not a keyboard");

        // Configuration fallback (AConfiguration / Configuration).
        check(InputClassifier.isHardwareKeyboardConfig(
                InputClassifier.CONFIG_KEYBOARD_QWERTY, InputClassifier.HARDKEYBOARDHIDDEN_NO),
                "QWERTY + not hidden is hardware keyboard");
        check(!InputClassifier.isHardwareKeyboardConfig(
                InputClassifier.CONFIG_KEYBOARD_QWERTY, InputClassifier.HARDKEYBOARDHIDDEN_YES),
                "QWERTY + hidden is not active hardware keyboard");
        check(!InputClassifier.isHardwareKeyboardConfig(
                InputClassifier.CONFIG_KEYBOARD_NOKEYS, InputClassifier.HARDKEYBOARDHIDDEN_NO),
                "NOKEYS is not hardware keyboard");
        check(!InputClassifier.isHardwareKeyboardConfig(
                InputClassifier.CONFIG_KEYBOARD_12KEY, InputClassifier.HARDKEYBOARDHIDDEN_NO),
                "12KEY is not QWERTY hardware keyboard");

        // Signed negative i32 edge cases (SOURCE_ANY = -256, -1 sentinel, Integer.MIN_VALUE | SOURCE_KEYBOARD).
        for (int neg : new int[] {0, -1, -256, -255, Integer.MIN_VALUE, Integer.MIN_VALUE | InputClassifier.SOURCE_KEYBOARD}) {
            check(!InputClassifier.isPadSource(neg), "non-positive mask is not pad: " + neg);
            check(!InputClassifier.isTouchOnlySource(neg), "non-positive mask is not touch: " + neg);
            check(!InputClassifier.isHardwareKeyboard(neg, InputClassifier.KEYBOARD_TYPE_ALPHABETIC, false),
                    "non-positive mask is not hardware keyboard: " + neg);
            check(!InputClassifier.isKeyboardEventSource(neg), "non-positive mask is not keyboard event: " + neg);
        }

        if (failed > 0) {
            System.err.println(failed + " failed");
            System.exit(1);
        }
        System.out.println("InputClassifierTest: all passed");
    }
}
