# templates/android

The Android app shell every -Universal port starts from: the manifest, the resources NativeActivity needs, the Android Game Mode settings, and a lint a port runs on its own copy. Cut down from iannitram/ACNH-Universal at b7cc8f74405e32454a227ebd36d80239091b688a (`android/AndroidManifest.xml`, `android/res/`, `tests/android_app_check.sh`, MIT); see NOTICE.

| File | What it is |
|---|---|
| `AndroidManifest.xml.in` | One launcher activity (the icon) that starts `NativeActivity`, which runs the port's native library. A game app: private storage only, landscape, live resize for every aspect (6:5 foldable, 3:2, 16:9, 16:10, up to `max_aspect` 3.0), Vulkan 1.1, Game Mode. |
| `res/values/styles.xml` | `Game`: full screen, drawn under the camera cutout. |
| `res/xml/data_extraction_rules.xml.in` | No backup and no device-to-device copy of anything, the game folder named on its own. |
| `res/xml/game_mode_config.xml` | Performance and battery modes on; no OS downscaling, frame-rate override or ANGLE, so the runtime keeps my targets (potn-dev `reference/game-targets.md`). |
| `res/xml/shortcuts.xml.in`, `res/values/strings.xml` | Optional: a long-press "Change game folder" shortcut to the launcher. Drop both and the `android.app.shortcuts` line if the port has no such flow. |
| `tools/render.sh` | Fills in the names below and writes the tree to a folder. |
| `tools/check_android_app.sh` | The lint. |
| `tools/selftest.sh` | Renders the sample, lints it, then breaks one rule at a time and checks the lint refuses each. CI runs it. |

`universal_android::CONFIG_CHANGES` and `MAX_ASPECT` are the values the manifest and the lint must carry; `cargo test -p universal-android` fails if the three drift apart, or if the template names a game, takes a save-relay permission or service, or holds a BROWSABLE filter.

## Placeholders

| Placeholder | `render.sh` option | Sample value |
|---|---|---|
| `@PACKAGE@` | `--package` | `org.example.universal` |
| `@LABEL@` | `--label` | `Example Universal` |
| `@LIB@` (`lib<name>.so`) | `--lib` | `example` |
| `@LAUNCHER_ACTIVITY@` (full class name) | `--launcher` | `org.example.universal.Launcher` |
| `@GAME_DIR@` (under the app's files) | `--game-dir` | `game` |

The game folder name has to match the folder save-relay's install puts the game in. The port supplies its own launcher activity (Java or Kotlin) and its icons (`@mipmap/ic_launcher`, `@mipmap/ic_launcher_round`).

## Render and check

Needs bash and Python 3 (on Windows, Git Bash; set `PYTHON="py -3"` if there is no `python3`). From the repo root:

```bash
bash templates/android/tools/selftest.sh

tmp=$(mktemp -d)
bash templates/android/tools/render.sh "$tmp" --package org.example.universal --launcher org.example.universal.Launcher
bash templates/android/tools/check_android_app.sh --manifest "$tmp/AndroidManifest.xml" --res "$tmp/res" \
    --package org.example.universal --launcher org.example.universal.Launcher
```

A port runs the last command on its own `android/` with its own names.

## What the lint checks

- Nothing is left unrendered (`@NAME@`), and the package is the one given.
- Private storage: `allowBackup="false"`, `dataExtractionRules` present, the game folder (`--game-dir`, default `game`) excluded from both `cloud-backup` and `device-transfer`; no `MANAGE_EXTERNAL_STORAGE` and no `requestLegacyExternalStorage`, with no way to let them in.
- Exactly one MAIN/LAUNCHER activity, the given launcher; `android.app.shortcuts` only on it, and every shortcut targets it.
- `NativeActivity` is not exported, is resizeable, has `max_aspect` 3.0 and a `lib_name`; it and the launcher declare the full `configChanges`.
- Game Mode is declared, with downscaling, frame-rate override and ANGLE off.
- Default deny for save-relay's pieces: no BROWSABLE filter (`--allow-browsable CLASS`), no service (`--allow-service CLASS`), and none of the background-download permissions `FOREGROUND_SERVICE`, `FOREGROUND_SERVICE_DATA_SYNC`, `POST_NOTIFICATIONS`, `RECEIVE_BOOT_COMPLETED`, `RUN_USER_INITIATED_JOBS`, `WAKE_LOCK`, `ACCESS_NETWORK_STATE` (`--allow-permission NAME`). A port that takes save-relay's sign-in return or download service lets each one in by name.

## Not here

Save sync, the cloud sign-in return and the game download (services, notifications, permissions) are save-relay's; the install screens a player sees are Hangar's. Network access (`android.permission.INTERNET`) is left out; a port that opens its own sockets adds it.

## The APK build

Two bash files a -Universal port copies into its own repo (for example `tools/android/`) to pack and sign its arm64 APK. MIT ([../LICENSE](../LICENSE)). They hold nothing of any game and nothing of the save sync or the game download: those come from the port and from save-relay.

| File | What it does |
|---|---|
| `android_env.sh` | Sourced by the port's build: finds the SDK, NDK and build-tools on this computer, counts compile jobs (`JOBS`), exports the cargo settings that link Rust for the phone with the NDK's clang (API 29), and defines `android_preflight`. |
| `build_apk.sh` | Packs ready-built `.so` files, Java sources, resources, assets and licence texts into an APK, aligns it (`zipalign -P 16`, for 16 KB pages) and signs it with the port's one key. It never builds native code. |

### How a port uses them

```bash
. tools/android/android_env.sh
android_preflight || exit 1
cargo build --release --target aarch64-linux-android -p <my-crate> -j "$JOBS"   # and/or CMake with the NDK toolchain file
tools/android/build_apk.sh --slug <slug> --manifest android/AndroidManifest.xml \
  --lib target/aarch64-linux-android/release/lib<name>.so --java android/java --res android/res \
  --version-name "$VNAME" --version-code "$VCODE" --license LICENSE --licenses build/licenses \
  --out build/apk
```

`build_apk.sh --help` lists every option. `build_apk.sh --preflight` checks the toolchain alone and prints each missing piece with its install line.

### Build computers

Linux (the AMD handheld, the Strix Halo tablet), a Mac, and Windows under Git Bash or MSYS2 (the NDK's `windows-x86_64` tools, `d8.bat`, `apksigner.bat`). On Windows, Git Bash has no `zip`: the preflight says so, and WSL or MSYS2 fills the gap.

### The signing key

One key per port, outside every checkout: `<SLUG>_ANDROID_KEYSTORE` when set, else `<config>/<slug>-universal/android.keystore`, the path `universal_core::platform::AppDirs::android_keystore` gives (Linux `${XDG_CONFIG_HOME:-~/.config}`, a Mac `~/Library/Application Support`, Windows `%APPDATA%`). Password and alias come from `<SLUG>_ANDROID_KEYSTORE_PASS` (default `android`) and `<SLUG>_ANDROID_KEY_ALIAS` (default `debug`), and reach keytool and apksigner through the environment only. With no key there the build stops; `--new-key` makes one, for a port's very first build only. A phone takes an update only when the key matches, so I back that file up.

### Keeping the copies in step

- The toolchain versions (NDK 28.2.13676358, build-tools 35.0.0, platform 35, minimum API 29) are also `universal_android::{NDK_VERSION, BUILD_TOOLS, PLATFORM_API, MIN_API}`, and a test in `crates/android` fails when they differ.
- The job count rule is also `universal_core::platform::compile_jobs`: change both together.
- potn-dev's `templates/universal/tools/check_toolchain.py` stays the full toolchain check (emulator, adb, system images, AVDs); `android_preflight` checks only what an APK build needs, with the same SDK search order (`ANDROID_HOME`, `ANDROID_SDK_ROOT`, then Android Studio's default folder).
