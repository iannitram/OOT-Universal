# Android Java views (templates/android/java)

Game-neutral Java pieces a NativeActivity port needs next to its native library. I copy them into a port, fill in the placeholders, and build them with the port's other Java (`build_apk.sh --java DIR`). The JNI side that drives them is in [`../jni/`](../jni/README.md).

Every Android template lives under `templates/android/`: the app shell (manifest, `res/`), the APK build, these Java views and the JNI glue. Kotlin or Java bridges that other units bring (the foldable bridge that `docs/platforms/android/FoldBridge.kt` holds today, say) belong here too, and `docs/platforms/android.md` links here rather than keeping its own copy.

## Files

| File | What it does | Needs Android |
|---|---|---|
| `TextInput.java` | A 1 x 1 view that takes the focus and the on-screen keyboard while one of the port's own text fields is edited, and sends what is typed to native code (`nativeText`, `nativeKey`, registered by `jni/ui_thread.cpp`). | yes |
| `Picker.java` | The system folder picker and "open folder" for a NativeActivity, which gets no activity results: the answer goes through a file the native side polls (`jni/picker.cpp`). Folders only: it copies no file in. | yes |
| `NativeLib.java` | Loads the port's native library only when the processor has what it was compiled for (`CPU_MISSING`). | yes (`System.loadLibrary`) |
| `CpuFeatures.java` | The processor check: the first feature `/proc/cpuinfo` lacks. Same rule as universal-android's `cpu_missing`. | no |
| `HomeArrival.java` | What the launcher activity does when it comes up while a game may be running: never a second NativeActivity on a running game's window. | no |
| `InputClassifier.java` | Classifies Android `InputDevice` source masks, keyboard types, and `Configuration` keyboard flags (pad vs touch vs physical alphabetic hardware keyboard). Same rules as `universal-android` and `jni/universal_android_jni.h`. | no |
| `TreePath.java` | A picked folder as a path, and a path back to its document id. Same rule as universal-android's `saf_tree_path` and `saf_document_id`. | no |
| `tests/*Test.java` | Plain-Java tests of the four classes with no Android in them. | no |

The launcher activity itself (the icon, its screens, how it starts the game) is the port's own, or the install front end's. It calls `NativeLib`, `HomeArrival` and `TreePath`, but it is not templated here.

## Placeholders

The same names `templates/android/tools/render.sh` fills in the manifest, so one set of values serves the whole app:

| Placeholder | What goes there | Example |
|---|---|---|
| `io.github.iannitram.oot_universal` | The app's package: the manifest's `package`, and the Java package of these files | `org.example.universal` |
| `oot_launcher` | The native library's name without `lib` and `.so`: the manifest's `android.app.lib_name` | `example` |
| `io.github.iannitram.oot_universal.Launcher` | The launcher activity's full class name (used by `jni/activity.cpp`) | `org.example.universal.Launcher` |

```bash
mkdir -p java/org/example/universal
for f in templates/android/java/*.java; do
    sed -e 's|io.github.iannitram.oot_universal|org.example.universal|g' -e 's|oot_launcher|example|g' \
        -e 's|io.github.iannitram.oot_universal.Launcher|org.example.universal.Launcher|g' "$f" > "java/org/example/universal/$(basename "$f")"
done
```

## Manifest entries

The app template's manifest declares NativeActivity. For `TextInput` its activity element also needs `android:windowSoftInputMode="stateAlwaysHidden|adjustNothing"` (the keyboard goes over the game, which keeps its window size, and only comes up when asked). `Picker` needs its own entry:

```xml
<activity android:name="io.github.iannitram.oot_universal.Picker" android:exported="false"
          android:theme="@android:style/Theme.Translucent.NoTitleBar"
          android:configChanges="orientation|keyboardHidden|keyboard|screenSize|screenLayout|smallestScreenSize|uiMode|density|navigation"/>
```

## The processor check

`CpuFeatures.ARMV8_1` asks for `atomics`, which is right for a library built with `-march=armv8.1-a` or later, `armv8.2-a+crypto` included. A port built for another `-march` (the settings in potn-dev's `templates/universal/docs/toolchain.md`) changes that list to match. The check must stay in Java: an older processor stops with an illegal instruction as the library loads, before any native code could check anything.

## Tests

```bash
bash templates/android/tools/java_tests.sh
```

It needs a JDK, not the Android SDK. It fails on game or port names in `java/` and `jni/` (outside the lines that credit where the code came from) and on a library name written out instead of `oot_launcher`, then copies `HomeArrival`, `TreePath`, `CpuFeatures`, `InputClassifier` and their tests to a scratch folder with `io.github.iannitram.oot_universal` set to a stand-in package, compiles them with `javac` and runs each test with `java`. CI runs it in the `android-templates` job. `TextInput`, `Picker` and `NativeLib` need `android.jar`, so the port's own APK build is where they compile.

## Where it came from

From iannitram/ACNH-Universal at b7cc8f74405e32454a227ebd36d80239091b688a (MIT), its `android/java` folder and `tests/` folder; each file's header names its source. Credits: [universal-libs-MIT.txt](../../crates/platform-support/licenses/universal-libs-MIT.txt).
