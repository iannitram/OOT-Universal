// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! Cross-OS integration tests for `oot_settings_codec::macos_path` and `macos_store`.

use oot_contracts::{FrameCap, Resolution, Settings, Upscaler};
use oot_settings_codec::{
    file::FileError,
    macos_path::macos_settings_path,
    macos_store::{load_from_home, MacosSettingsStore, StoreError},
    CodecError, MAX_SETTINGS_BYTES,
};
use std::{
    fs, io,
    num::NonZeroU32,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static TEST_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let path = base.join(format!(
            "oot-macos-settings-{}-{}-{sequence}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn explicit_settings() -> Settings {
    Settings::new(
        1,
        Resolution::Explicit {
            width: NonZeroU32::new(1920).unwrap(),
            height: NonZeroU32::new(1080).unwrap(),
        },
        FrameCap::Fps30,
        Upscaler::High,
        true,
    )
    .unwrap()
}

#[test]
fn resolves_application_support_settings_path() {
    let root = TestDir::new();
    let expected = root
        .0
        .join("Library")
        .join("Application Support")
        .join("OOT-Universal")
        .join("settings.json");
    assert_eq!(macos_settings_path(&root.0).unwrap(), expected);
}

#[test]
fn rejects_empty_relative_traversal_root_and_control_byte_paths() {
    assert!(matches!(
        macos_settings_path(Path::new("")),
        Err(CodecError::InvalidPath(_))
    ));
    assert!(matches!(
        macos_settings_path(Path::new("relative/home")),
        Err(CodecError::InvalidPath(_))
    ));
    let fs_root = if cfg!(windows) {
        Path::new("C:/")
    } else {
        Path::new("/")
    };
    assert!(matches!(
        macos_settings_path(fs_root),
        Err(CodecError::InvalidPath(_))
    ));
    assert!(matches!(
        macos_settings_path(&fs_root.join("Users/alice/../bob")),
        Err(CodecError::InvalidPath(_))
    ));
    assert!(matches!(
        macos_settings_path(&fs_root.join("Users/alice\0bob")),
        Err(CodecError::InvalidPath(_))
    ));
    assert!(matches!(
        macos_settings_path(&fs_root.join("Users/alice\nbob")),
        Err(CodecError::InvalidPath(_))
    ));
    assert!(matches!(
        macos_settings_path(&fs_root.join("Users/alice\rbob")),
        Err(CodecError::InvalidPath(_))
    ));
}

#[test]
fn absent_settings_returns_defaults_without_creating_directories() {
    let root = TestDir::new();
    let store = MacosSettingsStore::from_home(&root.0);
    assert_eq!(store.load().unwrap(), Settings::default());
    assert_eq!(fs::read_dir(&root.0).unwrap().count(), 0);
}

#[test]
fn save_and_load_round_trip_atomically() {
    let root = TestDir::new();
    let store = MacosSettingsStore::from_home(&root.0);
    let value = explicit_settings();
    store.save(&Settings::default()).unwrap();
    store.save(&value).unwrap();
    assert_eq!(store.load().unwrap(), value);
    assert_eq!(load_from_home(&root.0).unwrap(), value);

    let persisted = store.path().unwrap();
    assert_eq!(
        fs::read(&persisted).unwrap(),
        oot_settings_codec::encode(&value).unwrap()
    );
}

#[test]
fn rejects_oversized_and_malformed_settings_files() {
    let root = TestDir::new();
    let path = macos_settings_path(&root.0).unwrap();
    fs::create_dir_all(path.parent().unwrap()).unwrap();

    fs::write(&path, vec![b' '; MAX_SETTINGS_BYTES + 1]).unwrap();
    assert!(matches!(
        load_from_home(&root.0),
        Err(StoreError::File(FileError::Codec(
            CodecError::TooLarge { .. }
        )))
    ));

    fs::write(&path, b"{broken").unwrap();
    assert!(matches!(
        load_from_home(&root.0),
        Err(StoreError::File(FileError::Codec(CodecError::Json(_))))
    ));
    assert_eq!(fs::read(&path).unwrap(), b"{broken");
}

#[test]
fn file_in_place_of_app_support_dir_is_typed_io_error() {
    let root = TestDir::new();
    fs::write(root.0.join("Library"), b"not a dir").unwrap();
    assert!(matches!(
        load_from_home(&root.0),
        Err(StoreError::File(FileError::Io(err))) if err.kind() == io::ErrorKind::NotADirectory
    ));
}

#[cfg(unix)]
#[test]
fn rejects_symlink_ancestors_and_symlink_settings_file() {
    use oot_settings_codec::macos_store::save_to_home;
    use std::os::unix::fs::symlink;

    // 1. Symlink home ancestor
    let root = TestDir::new();
    let real_home = root.0.join("real-home");
    fs::create_dir(&real_home).unwrap();
    let link_home = root.0.join("link-home");
    symlink(&real_home, &link_home).unwrap();
    assert!(matches!(
        macos_settings_path(&link_home),
        Err(CodecError::InvalidPath(_))
    ));
    assert!(matches!(
        save_to_home(&link_home, &Settings::default()),
        Err(StoreError::Path(CodecError::InvalidPath(_)))
    ));

    // 2. Symlink Application Support directory
    let root2 = TestDir::new();
    let lib_dir = root2.0.join("Library");
    fs::create_dir(&lib_dir).unwrap();
    let outside = root2.0.join("outside");
    fs::create_dir(&outside).unwrap();
    symlink(&outside, lib_dir.join("Application Support")).unwrap();
    assert!(matches!(
        macos_settings_path(&root2.0),
        Err(CodecError::InvalidPath(_))
    ));
    assert!(matches!(
        load_from_home(&root2.0),
        Err(StoreError::Path(CodecError::InvalidPath(_)))
    ));

    // 3. Symlink settings.json file
    let root3 = TestDir::new();
    let app_dir = root3
        .0
        .join("Library")
        .join("Application Support")
        .join("OOT-Universal");
    fs::create_dir_all(&app_dir).unwrap();
    let target_file = root3.0.join("target.json");
    fs::write(
        &target_file,
        oot_settings_codec::encode(&Settings::default()).unwrap(),
    )
    .unwrap();
    symlink(&target_file, app_dir.join("settings.json")).unwrap();
    assert!(matches!(
        macos_settings_path(&root3.0),
        Err(CodecError::InvalidPath(_))
    ));
}
