#![cfg(windows)]

use oot_settings_codec::{file, windows_path};
use std::{
    ffi::OsStr,
    fs,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

static TEST_SEQUENCE: AtomicUsize = AtomicUsize::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let sequence = TEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "oot-settings-路径 with spaces-{}-{}-{sequence}",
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

#[test]
fn rejects_missing_empty_relative_rooted_and_device_paths() {
    assert_eq!(
        windows_path::resolve_local_app_data(None),
        Err(windows_path::SettingsPathError::MissingLocalAppData)
    );
    assert_eq!(
        windows_path::resolve_local_app_data(Some(OsStr::new(""))),
        Err(windows_path::SettingsPathError::EmptyLocalAppData)
    );
    for value in [
        r"relative\Local",
        r"C:Users\Example\AppData\Local",
        r"\Users\Example\AppData\Local",
        r"\\server",
        r"\\server\",
        r"\\?\C:\Users\Example\AppData\Local",
        r"\\.\C:\Users\Example\AppData\Local",
        r"\\?\UNC\server\share\Local",
        r"C:\Local\..\Elsewhere",
        r"C:\Local\directory:stream",
        r"C:\Local\directory. ",
        r"C:\Local\NUL.txt",
        r"C:\Local\lpt²",
        "C:\\Local\0Truncated",
    ] {
        assert_eq!(
            windows_path::resolve_local_app_data(Some(OsStr::new(value))),
            Err(windows_path::SettingsPathError::InvalidLocalAppData),
            "accepted {value:?}"
        );
    }
}

#[test]
fn accepts_drive_and_unc_absolute_paths_without_losing_native_text() {
    let drive = windows_path::resolve_local_app_data(Some(OsStr::new(
        r"C:\Users\Zoë\AppData\Local with spaces",
    )))
    .unwrap();
    assert_eq!(
        drive,
        PathBuf::from(r"C:\Users\Zoë\AppData\Local with spaces\OOT-Universal\settings.json")
    );

    let unc =
        windows_path::resolve_local_app_data(Some(OsStr::new(r"\\server\share\local"))).unwrap();
    assert_eq!(
        unc,
        PathBuf::from(r"\\server\share\local\OOT-Universal\settings.json")
    );
}

#[test]
fn explicit_path_round_trips_through_codec_without_resolver_side_effects() {
    let directory = TestDir::new();
    let destination = windows_path::resolve_local_app_data(Some(directory.0.as_os_str())).unwrap();
    let app_directory = destination.parent().unwrap();
    assert!(
        !app_directory.exists(),
        "resolver created the settings directory"
    );

    fs::create_dir_all(app_directory).unwrap();
    let settings = oot_contracts::Settings::default();
    file::write_atomic(&destination, &settings).unwrap();
    assert_eq!(file::read(&destination).unwrap(), settings);
}
