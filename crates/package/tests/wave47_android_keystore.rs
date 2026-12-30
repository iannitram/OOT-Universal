// SPDX-License-Identifier: GPL-3.0-only
//! Wave 47 integration tests for the MIT-adapted shared Hangar Android release
//! keystore resolver (`oot_package::android::keystore`).

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use oot_package::android::{
    keystore_env_prefix, resolve_android_keystore_for_os, validate_keystore_slug,
    AndroidKeystoreError, AndroidKeystoreSource, HostConfigLayout, DEFAULT_DEBUG_KEY_ALIAS,
    DEFAULT_HANGAR_RELEASE_ALIAS, HANGAR_KEYSTORE_PASS_ENV, PER_APP_KEYSTORE_FILE,
    SHARED_HANGAR_ENV_FILE, SHARED_HANGAR_KEYSTORE_FILE, SHARED_HANGAR_KEY_SUBDIR,
};

static NEXT_DIR_ID: AtomicUsize = AtomicUsize::new(0);

struct TempKeystoreDir(PathBuf);

impl TempKeystoreDir {
    fn new(tag: &str) -> Self {
        let seq = NEXT_DIR_ID.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("oot-ks-test-{tag}-{}-{seq}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp keystore dir");
        Self(dir)
    }
}

impl Drop for TempKeystoreDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn env_lookup(map: &BTreeMap<String, String>) -> impl Fn(&str) -> Option<String> + '_ {
    move |key| map.get(key).cloned()
}

fn write_dummy_keystore(path: &Path) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create parent");
    }
    fs::write(path, b"synthetic-non-secret-keystore-marker").expect("write dummy keystore");
}

#[test]
fn slug_validation_and_env_prefix_match_build_apk_rules() {
    assert!(validate_keystore_slug("oot").is_ok());
    assert!(validate_keystore_slug("my-game-2").is_ok());
    assert_eq!(keystore_env_prefix("oot"), "OOT_ANDROID");
    assert_eq!(keystore_env_prefix("my-game-2"), "MY_GAME_2_ANDROID");

    for bad in ["", "OOT", "-oot", "oot_universal", "oot/game", "oot game"] {
        assert!(
            matches!(
                validate_keystore_slug(bad),
                Err(AndroidKeystoreError::InvalidSlug(_))
            ),
            "expected InvalidSlug for {bad:?}"
        );
    }
}

#[test]
fn lookup_precedence_slug_override_then_shared_hangar_then_per_app_fallback() {
    let scratch = TempKeystoreDir::new("precedence");
    let config_root = scratch.0.join("cfg");
    let override_ks = scratch.0.join("override.keystore");
    let shared_ks = config_root
        .join(SHARED_HANGAR_KEY_SUBDIR)
        .join(SHARED_HANGAR_KEYSTORE_FILE);
    let shared_env = config_root
        .join(SHARED_HANGAR_KEY_SUBDIR)
        .join(SHARED_HANGAR_ENV_FILE);
    let per_app_ks = config_root
        .join("oot-universal")
        .join(PER_APP_KEYSTORE_FILE);

    write_dummy_keystore(&override_ks);
    write_dummy_keystore(&shared_ks);
    fs::write(
        &shared_env,
        "HANGAR_ANDROID_KEY_ALIAS=hangar-prod\nHANGAR_ANDROID_KEYSTORE_PASS=TOP_SECRET_SENTINEL_99\n",
    )
    .expect("write env file");
    write_dummy_keystore(&per_app_ks);

    // 1. Slug env override wins over shared Hangar and per-app fallback.
    let mut env = BTreeMap::new();
    env.insert(
        "XDG_CONFIG_HOME".to_owned(),
        config_root.to_string_lossy().into_owned(),
    );
    env.insert(
        "OOT_ANDROID_KEYSTORE".to_owned(),
        override_ks.to_string_lossy().into_owned(),
    );
    env.insert(
        "OOT_ANDROID_KEY_ALIAS".to_owned(),
        "custom-alias".to_owned(),
    );
    env.insert(
        "OOT_ANDROID_KEYSTORE_PASS".to_owned(),
        "OVERRIDE_SECRET_42".to_owned(),
    );

    let cfg = resolve_android_keystore_for_os("oot", HostConfigLayout::Unix, env_lookup(&env))
        .expect("slug override resolves");
    assert_eq!(cfg.source, AndroidKeystoreSource::SlugEnvOverride);
    assert_eq!(cfg.path, override_ks);
    assert_eq!(cfg.key_alias, "custom-alias");
    assert_eq!(cfg.password_env_var, "OOT_ANDROID_KEYSTORE_PASS");
    assert!(cfg.password_present);
    assert!(cfg.exists);
    assert_eq!(cfg.env_file, None);

    // Verify Debug/Display redact secrets AND host paths (M10).
    let dbg = format!("{cfg:?}");
    let disp = format!("{cfg}");
    assert!(!dbg.contains("OVERRIDE_SECRET_42"));
    assert!(!disp.contains("OVERRIDE_SECRET_42"));
    assert!(!dbg.contains(&scratch.0.to_string_lossy().to_string()));
    assert!(!disp.contains(&scratch.0.to_string_lossy().to_string()));
    assert!(dbg.contains("<redacted>/override.keystore"));
    assert!(disp.contains("<redacted>/override.keystore"));

    // 2. Removing slug override falls back to shared Hangar release keystore.
    env.remove("OOT_ANDROID_KEYSTORE");
    env.remove("OOT_ANDROID_KEY_ALIAS");
    env.remove("OOT_ANDROID_KEYSTORE_PASS");
    let cfg = resolve_android_keystore_for_os("oot", HostConfigLayout::Unix, env_lookup(&env))
        .expect("shared Hangar resolves");
    assert_eq!(cfg.source, AndroidKeystoreSource::SharedHangarRelease);
    assert_eq!(cfg.path, shared_ks);
    assert_eq!(cfg.key_alias, "hangar-prod");
    assert_eq!(cfg.password_env_var, HANGAR_KEYSTORE_PASS_ENV);
    assert!(cfg.password_present);
    assert_eq!(cfg.env_file.as_deref(), Some(shared_env.as_path()));

    let dbg = format!("{cfg:?}");
    let disp = format!("{cfg}");
    assert!(!dbg.contains("TOP_SECRET_SENTINEL_99"));
    assert!(!disp.contains("TOP_SECRET_SENTINEL_99"));
    assert!(!dbg.contains(&scratch.0.to_string_lossy().to_string()));
    assert!(!disp.contains(&scratch.0.to_string_lossy().to_string()));

    // Without env file alias, defaults to `hangar-release`.
    fs::remove_file(&shared_env).expect("remove env file");
    let cfg = resolve_android_keystore_for_os("oot", HostConfigLayout::Unix, env_lookup(&env))
        .expect("shared Hangar without env file");
    assert_eq!(cfg.key_alias, DEFAULT_HANGAR_RELEASE_ALIAS);
    assert!(!cfg.password_present);
    assert_eq!(cfg.env_file, None);

    // 3. Removing shared Hangar keystore falls back to per-app `<config>/<slug>-universal/android.keystore`.
    fs::remove_file(&shared_ks).expect("remove shared keystore");
    let cfg = resolve_android_keystore_for_os("oot", HostConfigLayout::Unix, env_lookup(&env))
        .expect("per-app fallback resolves");
    assert_eq!(cfg.source, AndroidKeystoreSource::PerAppFallback);
    assert_eq!(cfg.path, per_app_ks);
    assert_eq!(cfg.key_alias, DEFAULT_DEBUG_KEY_ALIAS);
    assert!(cfg.exists);
}

#[test]
fn per_app_fallback_matches_os_specific_config_directories() {
    let scratch = TempKeystoreDir::new("os-dirs");
    let home = scratch.0.join("home");
    let appdata = scratch.0.join("appdata");
    let mut env = BTreeMap::new();
    env.insert("HOME".to_owned(), home.to_string_lossy().into_owned());
    env.insert("APPDATA".to_owned(), appdata.to_string_lossy().into_owned());

    let unix = resolve_android_keystore_for_os("oot", HostConfigLayout::Unix, env_lookup(&env))
        .expect("unix fallback");
    assert_eq!(
        unix.path,
        home.join(".config/oot-universal/android.keystore")
    );
    assert!(!unix.exists);

    let mac = resolve_android_keystore_for_os("oot", HostConfigLayout::MacOs, env_lookup(&env))
        .expect("macos fallback");
    assert_eq!(
        mac.path,
        home.join("Library/Application Support/oot-universal/android.keystore")
    );

    let win = resolve_android_keystore_for_os("oot", HostConfigLayout::Windows, env_lookup(&env))
        .expect("windows fallback");
    assert_eq!(win.path, appdata.join("oot-universal/android.keystore"));
}

#[test]
fn refuses_traversal_missing_override_directories_and_shell_expansion_env() {
    let scratch = TempKeystoreDir::new("errors");
    let mut env = BTreeMap::new();
    env.insert(
        "OOT_ANDROID_KEYSTORE".to_owned(),
        scratch
            .0
            .join("../escape.keystore")
            .to_string_lossy()
            .into_owned(),
    );
    let err = resolve_android_keystore_for_os("oot", HostConfigLayout::Unix, env_lookup(&env))
        .expect_err("traversal must fail");
    assert!(matches!(err, AndroidKeystoreError::PathTraversal(_)));
    let msg = err.to_string();
    assert!(
        !msg.contains(&scratch.0.to_string_lossy().to_string()),
        "M10 path leaked: {msg}"
    );

    // Missing explicit override fails with M10-redacted path.
    let missing = scratch.0.join("missing.keystore");
    env.insert(
        "OOT_ANDROID_KEYSTORE".to_owned(),
        missing.to_string_lossy().into_owned(),
    );
    let err = resolve_android_keystore_for_os("oot", HostConfigLayout::Unix, env_lookup(&env))
        .expect_err("missing override must fail");
    assert!(matches!(
        err,
        AndroidKeystoreError::MissingKeystore {
            source: AndroidKeystoreSource::SlugEnvOverride,
            ..
        }
    ));
    assert!(!err
        .to_string()
        .contains(&scratch.0.to_string_lossy().to_string()));

    // Directory in place of keystore file must be rejected.
    let dir_as_ks = scratch.0.join("not-a-file.keystore");
    fs::create_dir_all(&dir_as_ks).expect("create dir");
    env.insert(
        "OOT_ANDROID_KEYSTORE".to_owned(),
        dir_as_ks.to_string_lossy().into_owned(),
    );
    let err = resolve_android_keystore_for_os("oot", HostConfigLayout::Unix, env_lookup(&env))
        .expect_err("directory keystore must fail");
    assert!(matches!(err, AndroidKeystoreError::NotARegularFile(_)));

    // Shell expansion in android-release.env must be rejected.
    env.remove("OOT_ANDROID_KEYSTORE");
    let config_root = scratch.0.join("cfg");
    let shared_ks = config_root
        .join(SHARED_HANGAR_KEY_SUBDIR)
        .join(SHARED_HANGAR_KEYSTORE_FILE);
    let shared_env = config_root
        .join(SHARED_HANGAR_KEY_SUBDIR)
        .join(SHARED_HANGAR_ENV_FILE);
    write_dummy_keystore(&shared_ks);
    fs::write(&shared_env, "HANGAR_ANDROID_KEYSTORE=$(evil)\n").expect("write bad env");
    env.insert(
        "XDG_CONFIG_HOME".to_owned(),
        config_root.to_string_lossy().into_owned(),
    );
    let err = resolve_android_keystore_for_os("oot", HostConfigLayout::Unix, env_lookup(&env))
        .expect_err("shell expansion in env file must fail");
    assert!(matches!(err, AndroidKeystoreError::InvalidEnvFile(_)));
}
