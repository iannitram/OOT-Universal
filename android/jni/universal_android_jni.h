// SPDX-License-Identifier: MIT
// iannitram/universal-libs templates/android/jni/universal_android_jni.h, written for iannitram/universal-libs around
// the JNI glue taken from iannitram/ACNH-Universal runtime/src/platform_android_wrapper.cpp at b7cc8f74405e32454a227ebd36d80239091b688a
// (MIT, Copyright (c) 2026 BelmanteGu; Copyright (c) 2026 ACNHRecomp contributors).
//
// The Android JNI glue a NativeActivity port needs, game-neutral. Copy templates/android/jni/ into the port, replace
// the @...@ placeholders (templates/android/jni/README.md) and build the .cpp files into the port's native library
// with android_native_app_glue. The port defines the hooks below; the template defines everything else.
#pragma once

#include <android/native_activity.h>
#include <android/native_window.h>
#include <android_native_app_glue.h>

#include <cstdint>
#include <string>

// ---- hooks: the port defines these, the template calls them -------------------------------------------------------
extern "C" {
// One finished log line (no newline), from any thread.
void uandroid_log(const char* line);
// Text typed into the port's focused text field, UTF-8, at its cursor. On the UI thread.
void uandroid_text_typed(const char* utf8);
// An editing key for the focused field: AKEYCODE_DEL (backspace), AKEYCODE_FORWARD_DEL or AKEYCODE_ENTER. On the UI
// thread.
void uandroid_text_key(int keycode);
// GameManager.getGameMode() (API 31+): 1 standard, 2 performance, 3 battery, 4 custom. universal-android's
// GameMode::from_raw and game_mode_hint turn it into the port's settings. On the thread that called game_mode_sync.
void uandroid_game_mode(int mode);
// The frame rate the port renders at now: its device class's target, read at run time (30 on phones and foldables,
// 60 on computers and tablets; universal-core's device class), never a fixed config default.
int uandroid_frame_rate(void);
// The port's window frame-rate setting: "auto" (or anything else) sets it, "off", "0" or "false" skip it.
// universal-android's should_set_window_frame_rate is the same rule.
const char* uandroid_window_frame_rate_mode(void);
}

namespace uandroid {

// ---- ui_thread.cpp: requests the UI thread runs (any thread may ask) ---------------------------------------------
// Hide the status and navigation bars (immersive mode) and apply the orientation rule. Ask on APP_CMD_INIT_WINDOW,
// APP_CMD_GAINED_FOCUS, APP_CMD_CONFIG_CHANGED and APP_CMD_WINDOW_RESIZED.
void request_system_bars();
// Show the on-screen keyboard for a text field the port's UI is editing (TextInput.java), or put it away.
void request_keyboard(bool show);

// ---- activity.cpp ------------------------------------------------------------------------------------------------
// Android's Game Mode to the port (uandroid_game_mode), and "uninterruptible gameplay" (API 33+). Call on
// APP_CMD_INIT_WINDOW and APP_CMD_RESUME, on android_main's thread.
void game_mode_sync(android_app* app);
// The window's frame rate (API 30+), from uandroid_frame_rate. Call on APP_CMD_INIT_WINDOW.
void window_frame_rate(ANativeWindow* window);
// Start the port's launcher activity, with `why` as its "error" extra when not empty. False when it did not start.
bool open_launcher(android_app* app, const char* why);
// ApplicationInfo.nativeLibraryDir: where the APK's .so files are unpacked. "" when it cannot be read.
std::string native_library_dir(android_app* app);

// ---- picker.cpp: the folder picker and "open folder" (Picker.java) ----------------------------------------------
// Ask for a folder. Returns the request's id; a newer request replaces an older one.
uint32_t pick_folder(android_app* app);
// Show `path` in the system's file manager (or its path in a toast when it is the app's own folder).
void open_folder(android_app* app, const std::string& path);
// The answer to request `id`: false while there is none yet (cheap to call every frame). True with `path` set: the
// folder's path, or "" when cancelled, when the folder is none on a disk, or when `id` was replaced.
bool pick_result(uint32_t id, std::string& path);

// ---- input.cpp: input-device metadata and hardware keyboard detection --------------------------------------------
// Android InputDevice source masks, keyboard types, and Configuration constants (matching universal-android and
// InputClassifier.java).
constexpr int32_t SOURCE_KEYBOARD = 0x00000101;
constexpr int32_t SOURCE_DPAD = 0x00000201;
constexpr int32_t SOURCE_GAMEPAD = 0x00000401;
constexpr int32_t SOURCE_TOUCHSCREEN = 0x00001002;
constexpr int32_t SOURCE_JOYSTICK = 0x01000010;
constexpr int32_t KEYBOARD_TYPE_NONE = 0;
constexpr int32_t KEYBOARD_TYPE_NON_ALPHABETIC = 1;
constexpr int32_t KEYBOARD_TYPE_ALPHABETIC = 2;
constexpr int32_t CONFIG_KEYBOARD_NOKEYS = 1;
constexpr int32_t CONFIG_KEYBOARD_QWERTY = 2;
constexpr int32_t CONFIG_KEYBOARD_12KEY = 3;
constexpr int32_t HARDKEYBOARDHIDDEN_NO = 1;
constexpr int32_t HARDKEYBOARDHIDDEN_YES = 2;

inline constexpr bool is_pad_source(int32_t src) {
    return src > 0 && ((src & SOURCE_GAMEPAD) == SOURCE_GAMEPAD || (src & SOURCE_JOYSTICK) == SOURCE_JOYSTICK);
}

inline constexpr bool is_physical_pad(int32_t src, bool is_virtual) {
    return !is_virtual && is_pad_source(src);
}

inline constexpr bool is_touch_only_source(int32_t src) {
    return src > 0 && (src & SOURCE_TOUCHSCREEN) == SOURCE_TOUCHSCREEN && !is_pad_source(src);
}

inline constexpr bool is_hardware_keyboard(int32_t src, int32_t keyboard_type, bool is_virtual) {
    return !is_virtual && src > 0 && keyboard_type == KEYBOARD_TYPE_ALPHABETIC &&
           (src & SOURCE_KEYBOARD) == SOURCE_KEYBOARD && !is_pad_source(src) &&
           (src & SOURCE_TOUCHSCREEN) != SOURCE_TOUCHSCREEN;
}

inline constexpr bool is_hardware_keyboard_config(int32_t keyboard, int32_t hard_keyboard_hidden) {
    return keyboard == CONFIG_KEYBOARD_QWERTY && hard_keyboard_hidden == HARDKEYBOARDHIDDEN_NO;
}

// Necessary check for a keyboard key event (excludes pads and touchscreens), NOT sufficient on its own to switch
// prompts or hide touch controls: gpio-keys (volume/power) and virtual Back gestures also carry SOURCE_KEYBOARD.
// Callers must additionally confirm is_hardware_keyboard(...) on the device and consume a mapped game key.
inline constexpr bool is_keyboard_event_source(int32_t src) {
    return src > 0 && (src & SOURCE_KEYBOARD) == SOURCE_KEYBOARD && !is_pad_source(src) &&
           (src & SOURCE_TOUCHSCREEN) != SOURCE_TOUCHSCREEN;
}

struct InputDeviceInfo {
    int32_t id = -1;
    int32_t vendor_id = 0;
    int32_t product_id = 0;
    int32_t sources = 0;
    int32_t keyboard_type = 0;
    bool is_virtual = false;
    std::string name;
};

// Query android.view.InputDevice.getDevice(device_id) for vendor/product ids, sources, keyboard type, virtual flag,
// and name. Call on android_main's thread (APP_CMD_INIT_WINDOW, APP_CMD_CONFIG_CHANGED, or from android_main's
// frame/poll loop after onInputEvent queues an unseen device_id — always outside onInputEvent, off the input-dispatch
// ANR timer path, and never holding a lock that onInputEvent also acquires).
bool query_input_device(android_app* app, int32_t device_id, InputDeviceInfo& out);

// Whether a physical alphabetic hardware keyboard is attached (InputDevice.getDeviceIds() scan, falling back to
// AConfiguration QWERTY + KEYSHIDDEN_NO if JNI enumeration fails). Call on android_main's thread outside onInputEvent,
// never holding a lock that onInputEvent also acquires.
bool has_hardware_keyboard(android_app* app);

}  // namespace uandroid
