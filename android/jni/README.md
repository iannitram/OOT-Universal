# Android JNI glue (templates/android/jni)

Game-neutral C++ a NativeActivity port builds into its native library: immersive mode, the orientation rule, the on-screen keyboard, Game Mode, the window frame rate, back to the launcher, the native-library folder, and the native side of the folder picker. The Java views it drives are in [`../java/`](../java/README.md), which also explains where Android templates live.

## Files

| File | What it gives the port |
|---|---|
| `universal_android_jni.h` | The port's hooks (below) and the template's functions, in `namespace uandroid`. |
| `ui_thread.cpp` | `ANativeActivity_onCreate`, which registers a pipe with the UI thread's looper (`ALooper_addFd`) and then calls the NDK glue's entry point. Through the pipe: `request_system_bars()` hides the status and navigation bars and applies the orientation rule; `request_keyboard(show)` shows or hides `TextInput`, whose native methods it registers through the activity's class loader (`RegisterNatives`). |
| `activity.cpp` | `game_mode_sync(app)`, `window_frame_rate(window)`, `open_launcher(app, why)`, `native_library_dir(app)`. |
| `input.cpp` | `query_input_device(app, device_id, out)` (reads `InputDevice` vendor/product ids, sources, keyboard type, virtual flag, and name) and `has_hardware_keyboard(app)` (scans `InputDevice.getDeviceIds()` for a physical alphabetic keyboard, with `AConfiguration` fallback). Inline source/keyboard classifiers live in `universal_android_jni.h`. |
| `picker.cpp` | `pick_folder(app)`, `pick_result(id, path)`, `open_folder(app, path)`, for `Picker.java`. |

## Placeholders

The same names as the manifest template and the Java views (`templates/android/tools/render.sh`):

| Placeholder | Used in | What goes there |
|---|---|---|
| `io.github.iannitram.oot_universal` | `ui_thread.cpp` (`io.github.iannitram.oot_universal.TextInput`), `picker.cpp` (`io.github.iannitram.oot_universal.Picker`), `activity.cpp` | The app's package |
| `io.github.iannitram.oot_universal.Launcher` | `activity.cpp` (`open_launcher`) | The launcher activity's full class name |

```bash
for f in templates/android/jni/*; do
    sed -e 's|io.github.iannitram.oot_universal|org.example.universal|g' -e 's|io.github.iannitram.oot_universal.Launcher|org.example.universal.Launcher|g' \
        "$f" > "src/android/$(basename "$f")"
done
```

## Hooks the port defines

All `extern "C"`, declared in `universal_android_jni.h`. A missing one is a link error, never a silent no-op.

| Hook | Called | The port does |
|---|---|---|
| `void uandroid_log(const char* line)` | any thread | Writes one finished line to its log. |
| `void uandroid_text_typed(const char* utf8)` | UI thread | Types the text into its focused text field, at the cursor. |
| `void uandroid_text_key(int keycode)` | UI thread | `AKEYCODE_DEL` (backspace), `AKEYCODE_FORWARD_DEL` or `AKEYCODE_ENTER` in that field. |
| `void uandroid_game_mode(int mode)` | the caller of `game_mode_sync` | Maps `GameManager.getGameMode()` to its settings, with universal-android's `GameMode::from_raw` and `game_mode_hint`. |
| `int uandroid_frame_rate(void)` | the caller of `window_frame_rate` | Returns the frame rate it renders at: its device class's target read at run time (30 on phones and foldables, 60 on computers and tablets, from universal-core's device class), not a fixed config default. |
| `const char* uandroid_window_frame_rate_mode(void)` | the caller of `window_frame_rate` | Returns its setting: `"auto"`, or `"off"` / `"0"` / `"false"` to skip `ANativeWindow_setFrameRate` (universal-android's `should_set_window_frame_rate` is the same rule). |

The text hooks run on the UI thread while the port's game loop runs on another: they hand the text to the loop (a queue under a lock), never touch the UI's state directly.

## Wiring

```cpp
#include "universal_android_jni.h"

static void on_cmd(android_app* app, int32_t cmd) {
    switch (cmd) {
        case APP_CMD_INIT_WINDOW: {
            uandroid::request_system_bars();
            uandroid::window_frame_rate(app->window);
            uandroid::game_mode_sync(app);
            bool has_kb = uandroid::has_hardware_keyboard(app);
            on_hardware_keyboard_changed(has_kb);
            break;
        }
        case APP_CMD_GAINED_FOCUS:     // bars shown by a swipe hide again
        case APP_CMD_CONFIG_CHANGED:   // folded, unfolded, turned, or keyboard attached/detached
        case APP_CMD_WINDOW_RESIZED:
            uandroid::request_system_bars();
            if (cmd == APP_CMD_CONFIG_CHANGED) on_hardware_keyboard_changed(uandroid::has_hardware_keyboard(app));
            break;
        case APP_CMD_RESUME:           // the player may have picked another mode in the game dashboard
            uandroid::game_mode_sync(app);
            break;
    }
}
// Each frame, from the port's UI: uandroid::request_keyboard(true) once a text field is being edited (after the tap
// that started it has settled), uandroid::request_keyboard(false) when the edit ends.
```

## Building

`ui_thread.cpp` defines `ANativeActivity_onCreate` itself (it must run first, on the UI thread) and then calls `glue_ANativeActivity_onCreate`. That is the NDK's `android_native_app_glue` entry point under a new name. The glue is Apache-2.0, comes with the NDK and is not copied here; the port compiles it from the NDK with a define that renames its entry point:

```cmake
set(GLUE "${ANDROID_NDK}/sources/android/native_app_glue")
add_library(example SHARED src/android/ui_thread.cpp src/android/activity.cpp src/android/input.cpp src/android/picker.cpp
            "${GLUE}/android_native_app_glue.c" ...)
target_include_directories(example PRIVATE "${GLUE}")
# Our ANativeActivity_onCreate (ui_thread.cpp) runs first, on the UI thread, then calls the glue's.
set_source_files_properties("${GLUE}/android_native_app_glue.c" PROPERTIES
    COMPILE_DEFINITIONS "ANativeActivity_onCreate=glue_ANativeActivity_onCreate")
target_link_libraries(example PRIVATE android log)
```

Without that define the glue's own `ANativeActivity_onCreate` clashes with the template's at link time. C++17 or later; API level 29 or later (`window_frame_rate` finds `ANativeWindow_setFrameRate` at run time, so the library still loads on Android 10).

## The rules these follow

- **Orientation** (`ui_thread.cpp`): the smallest side 600 dp or more (a foldable's inner screen, a tablet) gets `SCREEN_ORIENTATION_FULL_USER`, anything smaller `SENSOR_LANDSCAPE`, asked again with each new window. That keeps every port resolution-independent: the picture follows the device's shape (6:5 foldable, 3:2 small tablet, 16:9, 16:10) instead of being letterboxed, and the renderer must take any window shape (universal-core's aspect rules). The rule is universal-android's `orientation_for`; the two must stay equal. It is only the orientation rule: the device class (30 fps / 720p on phones and foldables, 60 fps / 1080p on computers and tablets) is decided elsewhere.
- **Window frame rate** (`activity.cpp`): set on every GPU unless the port's setting says off; the rate is the port's own device-class target.
- **Game Mode** (`activity.cpp`): the mode goes to the port; on API 33 and later the app also says it is in uninterruptible gameplay.
- **Back to the launcher** (`open_launcher`): the template's own contract is one optional string extra, `"error"`, the reason the game cannot start, which the launcher shows. Nothing else is passed.
- **Input queries & locking** (`input.cpp`): call `query_input_device` and `has_hardware_keyboard` on `android_main`'s thread (`APP_CMD_INIT_WINDOW`, `APP_CMD_CONFIG_CHANGED`, or from `android_main`'s frame/poll loop after `onInputEvent` queues a previously unseen `device_id` — always *outside* `onInputEvent`, off the input-dispatch ANR timer path). Never call JNI while holding a mutex that `onInputEvent` also locks.

## Checks

`templates/android/tools/java_tests.sh` checks these files for game or port names. I do not build the C++ in CI (the runners have no NDK); it was syntax-checked with clang against stand-in NDK headers when it was added. A port that builds it is its real test.

## Where it came from

From iannitram/ACNH-Universal runtime/src/platform_android_wrapper.cpp at b7cc8f74405e32454a227ebd36d80239091b688a (MIT); each file's header names its lines. The game's own calls became the hooks above, and the game-specific pieces next to them (its game loading, its save and download glue, its profiling) are not here. Credits: [universal-libs-MIT.txt](../../crates/platform-support/licenses/universal-libs-MIT.txt).
