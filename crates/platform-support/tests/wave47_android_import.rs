// SPDX-License-Identifier: GPL-3.0-only
//! Wave 47 integration tests for MIT-imported `universal-libs` Android helpers
//! (`android_keyboard`, `android_saf_tree`), rendered `android/` app shell, and
//! `tools/android/` packaging scripts.

#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;

use oot_platform_support::android_keyboard::{
    has_hardware_keyboard, has_keyboard_source, is_hardware_keyboard, is_hardware_keyboard_config,
    is_keyboard_event_source, is_pad_source, is_physical_pad, is_system_passthrough_key,
    is_touch_only_source, AKEYCODE_A, AKEYCODE_APP_SWITCH, AKEYCODE_BACK, AKEYCODE_BRIGHTNESS_DOWN,
    AKEYCODE_BRIGHTNESS_UP, AKEYCODE_BUTTON_A, AKEYCODE_BUTTON_B, AKEYCODE_BUTTON_L1,
    AKEYCODE_BUTTON_L2, AKEYCODE_BUTTON_R1, AKEYCODE_BUTTON_R2, AKEYCODE_BUTTON_SELECT,
    AKEYCODE_BUTTON_START, AKEYCODE_BUTTON_THUMBL, AKEYCODE_BUTTON_THUMBR, AKEYCODE_BUTTON_X,
    AKEYCODE_BUTTON_Y, AKEYCODE_CTRL_LEFT, AKEYCODE_CTRL_RIGHT, AKEYCODE_D, AKEYCODE_DEL,
    AKEYCODE_DPAD_DOWN, AKEYCODE_DPAD_LEFT, AKEYCODE_DPAD_RIGHT, AKEYCODE_DPAD_UP, AKEYCODE_E,
    AKEYCODE_ENTER, AKEYCODE_ESCAPE, AKEYCODE_F, AKEYCODE_F1, AKEYCODE_F10, AKEYCODE_FORWARD_DEL,
    AKEYCODE_HOME, AKEYCODE_NUMPAD_ENTER, AKEYCODE_PAGE_DOWN, AKEYCODE_PAGE_UP, AKEYCODE_POWER,
    AKEYCODE_Q, AKEYCODE_R, AKEYCODE_S, AKEYCODE_SHIFT_LEFT, AKEYCODE_SHIFT_RIGHT, AKEYCODE_SPACE,
    AKEYCODE_TAB, AKEYCODE_V, AKEYCODE_VOLUME_DOWN, AKEYCODE_VOLUME_MUTE, AKEYCODE_VOLUME_UP,
    AKEYCODE_W, AKEYCODE_X, CONFIG_KEYBOARD_12KEY, CONFIG_KEYBOARD_NOKEYS, CONFIG_KEYBOARD_QWERTY,
    HARDKEYBOARDHIDDEN_NO, HARDKEYBOARDHIDDEN_YES, KEYBOARD_TYPE_ALPHABETIC, KEYBOARD_TYPE_NONE,
    KEYBOARD_TYPE_NON_ALPHABETIC, SOURCE_DPAD, SOURCE_GAMEPAD, SOURCE_JOYSTICK, SOURCE_KEYBOARD,
    SOURCE_TOUCHSCREEN,
};
use oot_platform_support::android_saf_tree::{
    saf_document_id, saf_tree_path, EXTERNAL_STORAGE_AUTHORITY, MAX_SAF_TREE_PATH_BYTES,
    STORAGE_MOUNTS,
};

const SOURCE_MOUSE: i32 = 0x0000_2002;
const SOURCE_TOUCHPAD: i32 = 0x0010_0008;
const SAF_ROOT: &str = "/storage/emulated/0";
const EXPECTED_CONFIG_CHANGES: &str =
    "orientation|keyboardHidden|keyboard|screenSize|screenLayout|smallestScreenSize|uiMode|density|navigation";

fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("workspace root")
}

fn strip_xml_comments(xml: &str) -> String {
    let mut out = String::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        rest = rest[start..]
            .find("-->")
            .map_or("", |end| &rest[start + end + 3..]);
    }
    out + rest
}

fn has_unrendered_placeholder(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let start = i + 1;
            if start < bytes.len() && bytes[start].is_ascii_uppercase() {
                let mut j = start;
                while j < bytes.len() && (bytes[j].is_ascii_uppercase() || bytes[j] == b'_') {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'@' {
                    return Some(text[i..=j].to_owned());
                }
            }
        }
        i += 1;
    }
    None
}

#[test]
fn android_keyboard_detects_real_keyboards_and_rejects_noise() {
    let cover_src = SOURCE_KEYBOARD | SOURCE_DPAD | SOURCE_MOUSE | SOURCE_TOUCHPAD;
    assert!(has_keyboard_source(cover_src));
    assert!(is_hardware_keyboard(
        cover_src,
        KEYBOARD_TYPE_ALPHABETIC,
        false
    ));
    assert!(is_keyboard_event_source(cover_src));
    assert!(is_hardware_keyboard(
        SOURCE_KEYBOARD,
        KEYBOARD_TYPE_ALPHABETIC,
        false
    ));
    assert!(is_hardware_keyboard(
        SOURCE_KEYBOARD | SOURCE_DPAD,
        KEYBOARD_TYPE_ALPHABETIC,
        false
    ));

    // Reject GPIO buttons, virtual keyboards, touchscreens-with-keys, and gamepads.
    assert!(!is_hardware_keyboard(
        SOURCE_KEYBOARD,
        KEYBOARD_TYPE_NON_ALPHABETIC,
        false
    ));
    assert!(!is_hardware_keyboard(
        SOURCE_KEYBOARD,
        KEYBOARD_TYPE_NONE,
        false
    ));
    assert!(!is_hardware_keyboard(
        SOURCE_KEYBOARD,
        KEYBOARD_TYPE_ALPHABETIC,
        true
    ));

    let touch_with_keys = SOURCE_TOUCHSCREEN | SOURCE_KEYBOARD;
    assert_eq!(touch_with_keys, 0x1103);
    assert!(is_touch_only_source(touch_with_keys));
    assert!(!is_pad_source(touch_with_keys));
    assert!(!is_hardware_keyboard(
        touch_with_keys,
        KEYBOARD_TYPE_ALPHABETIC,
        false
    ));
    assert!(!is_keyboard_event_source(touch_with_keys));

    let pad_with_kb = SOURCE_GAMEPAD | SOURCE_KEYBOARD;
    let stick_with_kb = SOURCE_JOYSTICK | SOURCE_KEYBOARD;
    assert!(is_pad_source(pad_with_kb));
    assert!(is_physical_pad(pad_with_kb, false));
    assert!(!is_physical_pad(pad_with_kb, true));
    assert!(!is_touch_only_source(pad_with_kb | SOURCE_TOUCHSCREEN));
    assert!(!is_hardware_keyboard(
        pad_with_kb,
        KEYBOARD_TYPE_ALPHABETIC,
        false
    ));
    assert!(!is_hardware_keyboard(
        stick_with_kb,
        KEYBOARD_TYPE_ALPHABETIC,
        false
    ));
    assert!(!is_keyboard_event_source(pad_with_kb));
    assert!(!is_keyboard_event_source(stick_with_kb));

    // Partial bit masks and signed negative / zero i32 masks (SOURCE_ANY = -256, -1 sentinel) must not match.
    assert!(!has_keyboard_source(0x1));
    assert!(!has_keyboard_source(0x100));
    assert!(!is_pad_source(0x400));
    assert!(!is_pad_source(0x10));
    for neg in [0, -1, -256, -255, i32::MIN, i32::MIN | SOURCE_KEYBOARD] {
        assert!(
            !has_keyboard_source(neg),
            "unexpected keyboard source: {neg}"
        );
        assert!(!is_pad_source(neg), "unexpected pad source: {neg}");
        assert!(
            !is_physical_pad(neg, false),
            "unexpected physical pad: {neg}"
        );
        assert!(!is_touch_only_source(neg), "unexpected touch source: {neg}");
        assert!(
            !is_hardware_keyboard(neg, KEYBOARD_TYPE_ALPHABETIC, false),
            "unexpected hardware keyboard: {neg}"
        );
        assert!(
            !is_keyboard_event_source(neg),
            "unexpected keyboard event source: {neg}"
        );
    }

    let no_kb_tablet = [
        (SOURCE_KEYBOARD, KEYBOARD_TYPE_ALPHABETIC, true),
        (SOURCE_KEYBOARD, KEYBOARD_TYPE_NON_ALPHABETIC, false),
        (SOURCE_TOUCHSCREEN, KEYBOARD_TYPE_NONE, false),
        (pad_with_kb, KEYBOARD_TYPE_ALPHABETIC, false),
    ];
    assert!(!has_hardware_keyboard(&no_kb_tablet));
    assert!(!has_hardware_keyboard(&[]));
    assert!(has_hardware_keyboard(&[
        (SOURCE_KEYBOARD, KEYBOARD_TYPE_NON_ALPHABETIC, false),
        (cover_src, KEYBOARD_TYPE_ALPHABETIC, false),
    ]));

    assert!(is_hardware_keyboard_config(
        CONFIG_KEYBOARD_QWERTY,
        HARDKEYBOARDHIDDEN_NO
    ));
    assert!(!is_hardware_keyboard_config(
        CONFIG_KEYBOARD_QWERTY,
        HARDKEYBOARDHIDDEN_YES
    ));
    assert!(!is_hardware_keyboard_config(
        CONFIG_KEYBOARD_NOKEYS,
        HARDKEYBOARDHIDDEN_NO
    ));
    assert!(!is_hardware_keyboard_config(
        CONFIG_KEYBOARD_12KEY,
        HARDKEYBOARDHIDDEN_NO
    ));
}

#[test]
fn android_keyboard_keycodes_and_passthrough_rules_match_ndk() {
    assert_eq!(AKEYCODE_HOME, 3);
    assert_eq!(AKEYCODE_BACK, 4);
    assert_eq!(
        [
            AKEYCODE_DPAD_UP,
            AKEYCODE_DPAD_DOWN,
            AKEYCODE_DPAD_LEFT,
            AKEYCODE_DPAD_RIGHT
        ],
        [19, 20, 21, 22]
    );
    assert_eq!(
        [
            AKEYCODE_BUTTON_A,
            AKEYCODE_BUTTON_B,
            AKEYCODE_BUTTON_X,
            AKEYCODE_BUTTON_Y,
            AKEYCODE_BUTTON_L1,
            AKEYCODE_BUTTON_R1,
            AKEYCODE_BUTTON_L2,
            AKEYCODE_BUTTON_R2,
            AKEYCODE_BUTTON_THUMBL,
            AKEYCODE_BUTTON_THUMBR,
            AKEYCODE_BUTTON_START,
            AKEYCODE_BUTTON_SELECT,
        ],
        [96, 97, 99, 100, 102, 103, 104, 105, 106, 107, 108, 109]
    );
    assert_eq!(
        [
            AKEYCODE_VOLUME_UP,
            AKEYCODE_VOLUME_DOWN,
            AKEYCODE_POWER,
            AKEYCODE_A,
            AKEYCODE_D,
            AKEYCODE_E,
            AKEYCODE_F,
            AKEYCODE_Q,
            AKEYCODE_R,
            AKEYCODE_S,
            AKEYCODE_V,
            AKEYCODE_W,
            AKEYCODE_X,
            AKEYCODE_SHIFT_LEFT,
            AKEYCODE_SHIFT_RIGHT,
            AKEYCODE_TAB,
            AKEYCODE_SPACE,
            AKEYCODE_ENTER,
            AKEYCODE_DEL,
            AKEYCODE_PAGE_UP,
            AKEYCODE_PAGE_DOWN,
            AKEYCODE_ESCAPE,
            AKEYCODE_FORWARD_DEL,
            AKEYCODE_CTRL_LEFT,
            AKEYCODE_CTRL_RIGHT,
            AKEYCODE_F1,
            AKEYCODE_F10,
            AKEYCODE_NUMPAD_ENTER,
            AKEYCODE_VOLUME_MUTE,
            AKEYCODE_APP_SWITCH,
            AKEYCODE_BRIGHTNESS_DOWN,
            AKEYCODE_BRIGHTNESS_UP,
        ],
        [
            24, 25, 26, 29, 32, 33, 34, 45, 46, 47, 50, 51, 52, 59, 60, 61, 62, 66, 67, 92, 93,
            111, 112, 113, 114, 131, 140, 160, 164, 187, 220, 221,
        ]
    );

    for kc in [
        AKEYCODE_HOME,
        AKEYCODE_VOLUME_UP,
        AKEYCODE_VOLUME_DOWN,
        AKEYCODE_POWER,
        AKEYCODE_VOLUME_MUTE,
        AKEYCODE_APP_SWITCH,
        AKEYCODE_BRIGHTNESS_DOWN,
        AKEYCODE_BRIGHTNESS_UP,
        85,
        86,
        87,
        88,
        89,
        90,
        126,
        127,
        128,
        129,
        130,
    ] {
        assert!(is_system_passthrough_key(kc), "expected passthrough: {kc}");
    }
    for kc in [
        AKEYCODE_W,
        AKEYCODE_A,
        AKEYCODE_S,
        AKEYCODE_D,
        AKEYCODE_ENTER,
        AKEYCODE_SPACE,
        AKEYCODE_ESCAPE,
        AKEYCODE_BACK,
        84,
        91,
        125,
        131,
    ] {
        assert!(
            !is_system_passthrough_key(kc),
            "unexpected passthrough: {kc}"
        );
    }
}

#[test]
fn android_saf_tree_maps_external_storage_and_rejects_traversal_and_cloud() {
    assert_eq!(
        EXTERNAL_STORAGE_AUTHORITY,
        "com.android.externalstorage.documents"
    );
    assert_eq!(STORAGE_MOUNTS, "/storage");

    let path = |id: &str| {
        saf_tree_path(id, Path::new(SAF_ROOT)).map(|p| p.to_string_lossy().replace('\\', "/"))
    };

    assert_eq!(path("primary:").as_deref(), Some(SAF_ROOT));
    assert_eq!(path("primary").as_deref(), Some(SAF_ROOT));
    assert_eq!(
        path("primary:Games/Example").as_deref(),
        Some("/storage/emulated/0/Games/Example")
    );
    assert_eq!(
        path("home:").as_deref(),
        Some("/storage/emulated/0/Documents")
    );
    assert_eq!(
        path("home:Example").as_deref(),
        Some("/storage/emulated/0/Documents/Example")
    );
    assert_eq!(
        path("7EFF-EC74:Games/Example").as_deref(),
        Some("/storage/7EFF-EC74/Games/Example")
    );
    assert_eq!(path("7EFF-EC74:").as_deref(), Some("/storage/7EFF-EC74"));
    assert_eq!(path("7EFF-EC74").as_deref(), Some("/storage/7EFF-EC74"));
    assert_eq!(
        path("0123abcd-89ef-4567-0123-456789abcdef:X").as_deref(),
        Some("/storage/0123abcd-89ef-4567-0123-456789abcdef/X")
    );

    for bad in [
        "raw:/storage/emulated/0/Download/Example",
        "msf:123",
        "msd:45",
        "downloads",
        "",
        ":Games",
        "-:Games",
        "-7EFF:Games",
        "7EFF-:Games",
        "7EFF--EC74:Games",
        "a:Games",
        "primary:../x",
        "primary:a/../../x",
        "7EFF-EC74:./x",
        "primary:/x",
        "primary:a//b",
        "primary:a\\b",
        "primary:..\\..\\secret",
        "primary:C:",
        "primary:D:/secret",
        "primary::Games",
        "primary:Games\0evil",
        "primary:Games\nevil",
        "primary:Games\revil",
        "PRIMARY:Games",
        "Primary:Games",
        "HOME:Example",
    ] {
        assert_eq!(path(bad), None, "expected None for {bad:?}");
    }
    let long_vol = format!("{}:Games", "a".repeat(65));
    assert_eq!(path(&long_vol), None);
    let long_id = format!("primary:{}", "a".repeat(MAX_SAF_TREE_PATH_BYTES + 1));
    assert_eq!(path(&long_id), None);
    assert_eq!(saf_tree_path("primary:Games", Path::new("")), None);
    assert_eq!(saf_tree_path("primary:Games", Path::new("/")), None);
    assert_eq!(saf_tree_path("primary:Games", Path::new("relative")), None);

    assert_eq!(
        saf_document_id(SAF_ROOT, SAF_ROOT).as_deref(),
        Some("primary:")
    );
    assert_eq!(
        saf_document_id(SAF_ROOT, "/storage/emulated/0/").as_deref(),
        Some("primary:")
    );
    assert_eq!(
        saf_document_id(
            "/data/user/0/io.github.iannitram.oot_universal/files",
            SAF_ROOT
        ),
        None
    );
    assert_eq!(
        saf_document_id("/data/user/0/io.github.iannitram.oot_universal/files", ""),
        None
    );
    assert_eq!(
        saf_document_id("/data/user/0/io.github.iannitram.oot_universal/files", "/"),
        None
    );
    assert_eq!(saf_document_id("/storage/emulated/0/a\\b", SAF_ROOT), None);
    assert_eq!(saf_document_id("/storage/emulated/0/a\0b", SAF_ROOT), None);
    assert_eq!(saf_document_id("/storage/emulated/10/X", SAF_ROOT), None);
    assert_eq!(saf_document_id("/storage/self/primary", SAF_ROOT), None);
    assert_eq!(saf_document_id("/storage", SAF_ROOT), None);

    for id in [
        "primary:",
        "primary:Games/X",
        "7EFF-EC74:",
        "7EFF-EC74:Games/X",
    ] {
        let resolved = path(id).expect("valid tree id");
        assert_eq!(saf_document_id(&resolved, SAF_ROOT).as_deref(), Some(id));
    }
}

#[test]
fn rendered_android_shell_satisfies_invariants_without_placeholders() {
    let root = repo_root();
    let manifest_raw = fs::read_to_string(root.join("android/AndroidManifest.xml"))
        .expect("read android/AndroidManifest.xml");
    let game_mode_raw = fs::read_to_string(root.join("android/res/xml/game_mode_config.xml"))
        .expect("read android/res/xml/game_mode_config.xml");
    let rules_raw = fs::read_to_string(root.join("android/res/xml/data_extraction_rules.xml"))
        .expect("read android/res/xml/data_extraction_rules.xml");
    let shortcuts_raw = fs::read_to_string(root.join("android/res/xml/shortcuts.xml"))
        .expect("read android/res/xml/shortcuts.xml");
    let styles_raw = fs::read_to_string(root.join("android/res/values/styles.xml"))
        .expect("read android/res/values/styles.xml");
    let strings_raw = fs::read_to_string(root.join("android/res/values/strings.xml"))
        .expect("read android/res/values/strings.xml");

    for (name, content) in [
        ("AndroidManifest.xml", &manifest_raw),
        ("game_mode_config.xml", &game_mode_raw),
        ("data_extraction_rules.xml", &rules_raw),
        ("shortcuts.xml", &shortcuts_raw),
        ("styles.xml", &styles_raw),
        ("strings.xml", &strings_raw),
    ] {
        assert!(!content.contains('\r'), "{name} must use LF line endings");
        assert_eq!(
            has_unrendered_placeholder(content),
            None,
            "{name} has unrendered placeholder"
        );
    }

    let manifest = strip_xml_comments(&manifest_raw);
    for required in [
        r#"package="io.github.iannitram.oot_universal""#,
        r#"android:label="OOT-Universal""#,
        r#"android:allowBackup="false""#,
        r#"android:appCategory="game""#,
        r#"android:isGame="true""#,
        r#"android:name="android.app.NativeActivity" android:exported="false""#,
        r#"android:resizeableActivity="true""#,
        r#"android:name="android.max_aspect" android:value="3.0""#,
        r#"android:name="android.app.lib_name" android:value="oot_launcher""#,
        r#"android:name="io.github.iannitram.oot_universal.Launcher" android:exported="true""#,
        r#"android:name="io.github.iannitram.oot_universal.Picker" android:exported="false""#,
    ] {
        assert!(
            manifest.contains(required),
            "AndroidManifest.xml missing required attribute: {required}"
        );
    }
    let config_attr = format!(r#"android:configChanges="{EXPECTED_CONFIG_CHANGES}""#);
    assert_eq!(manifest.matches(&config_attr).count(), 3);

    let manifest_lower = manifest.to_ascii_lowercase();
    for banned in [
        "manage_external_storage",
        "requestlegacyexternalstorage",
        "foreground_service",
        "browsable",
        "<service",
    ] {
        assert!(
            !manifest_lower.contains(banned),
            "AndroidManifest.xml contains banned directive: {banned}"
        );
    }

    let game_mode = strip_xml_comments(&game_mode_raw);
    for attr in [
        r#"android:supportsPerformanceGameMode="true""#,
        r#"android:supportsBatteryGameMode="true""#,
        r#"android:allowGameDownscaling="false""#,
        r#"android:allowGameFpsOverride="false""#,
        r#"android:allowGameAngleDriver="false""#,
    ] {
        assert!(
            game_mode.contains(attr),
            "game_mode_config.xml missing: {attr}"
        );
    }

    let rules = strip_xml_comments(&rules_raw);
    assert_eq!(
        rules
            .matches(r#"<exclude domain="file" path="oot-universal"/>"#)
            .count(),
        2
    );
    assert_eq!(
        rules
            .matches(r#"<exclude domain="file" path="."/>"#)
            .count(),
        2
    );

    let shortcuts = strip_xml_comments(&shortcuts_raw);
    assert!(shortcuts.contains(r#"android:targetPackage="io.github.iannitram.oot_universal""#));
    assert!(
        shortcuts.contains(r#"android:targetClass="io.github.iannitram.oot_universal.Launcher""#)
    );

    // Check rendered Java/Kotlin/JNI files for zero leftover placeholders and zero host paths.
    let mut stack = vec![root.join("android")];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read android dir") {
            let entry = entry.expect("dir entry");
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let text = fs::read_to_string(&p).expect("read android file");
            assert!(
                !text.contains('\r'),
                "android file must use LF line endings: {:?}",
                p.file_name()
            );
            assert_eq!(
                has_unrendered_placeholder(&text),
                None,
                "unrendered placeholder in {:?}",
                p.file_name()
            );
            assert!(
                !text.contains("C:\\Users") && !text.contains("B:\\dev"),
                "host path leaked in {:?}",
                p.file_name()
            );
        }
    }
}

#[test]
fn tools_android_build_apk_enforces_16k_zipalign_and_hangar_keystore_lookup() {
    let root = repo_root();
    let build_apk =
        fs::read_to_string(root.join("tools/android/build_apk.sh")).expect("read build_apk.sh");
    let android_env =
        fs::read_to_string(root.join("tools/android/android_env.sh")).expect("read android_env.sh");
    let license = fs::read_to_string(root.join("tools/android/LICENSE")).expect("read LICENSE");

    assert!(!build_apk.contains('\r'));
    assert!(!android_env.contains('\r'));
    assert!(build_apk.contains("zipalign$EXE\" -f -P 16 4"));
    assert!(build_apk.contains("craft-launcher/keys"));
    assert!(build_apk.contains("android-release.keystore"));
    assert!(build_apk.contains("HANGAR_ANDROID_KEYSTORE"));
    assert!(build_apk.contains("load_hangar_env_file"));
    assert!(!build_apk.contains(". \"$SHARED_KEY_DIR/android-release.env\""));
    assert!(build_apk.contains("env:UNIVERSAL_APK_KEY_PASS"));
    assert!(build_apk.contains("SPDX-License-Identifier: MIT"));
    assert!(android_env.contains("SPDX-License-Identifier: MIT"));
    assert!(license.contains("MIT License"));

    let mut stack = vec![root.join("tools/android")];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).expect("read tools/android dir") {
            let p = entry.expect("entry").path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let text = fs::read_to_string(&p).expect("read tools/android file");
            assert!(
                !text.contains('\r'),
                "tools/android file must use LF line endings: {:?}",
                p.file_name()
            );
            assert!(
                !text.contains("C:\\Users") && !text.contains("B:\\dev"),
                "host path leaked in {:?}",
                p.file_name()
            );
        }
    }
}
