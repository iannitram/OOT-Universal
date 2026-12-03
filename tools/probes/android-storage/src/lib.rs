use oot_contracts::{FrameCap, Resolution, Settings, Upscaler};
use std::{
    ffi::CStr,
    fs, io,
    os::raw::c_char,
    path::{Path, PathBuf},
};

fn path_arg(value: *const c_char) -> Result<PathBuf, ()> {
    if value.is_null() {
        return Err(());
    }
    let bytes = unsafe { CStr::from_ptr(value) }.to_bytes();
    let text = std::str::from_utf8(bytes).map_err(|_| ())?;
    Ok(PathBuf::from(text))
}

#[no_mangle]
/// Runs the bounded settings and build-path checks using Context-owned roots.
///
/// # Safety
/// Each pointer must address a live NUL-terminated UTF-8 string for this call.
pub unsafe extern "C" fn oot_storage_probe(
    files: *const c_char,
    no_backup: *const c_char,
    run_id: *const c_char,
) -> i32 {
    let result = || -> Result<(), ()> {
        let files = path_arg(files)?;
        let no_backup = path_arg(no_backup)?;
        if run_id.is_null() {
            return Err(());
        }
        let run_id = CStr::from_ptr(run_id).to_str().map_err(|_| ())?;
        if run_id.len() != 32 || !run_id.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(());
        }

        // Validate both Context roots before creating even the fixture parents.
        oot_settings_codec::android_path::resolve_files_dir(&files).map_err(|_| ())?;
        oot_platform_support::android_paths::resolve_android_build_root(&no_backup)
            .map_err(|_| ())?;
        let settings_parent = files.join("OotStorageProbe");
        let build_parent = no_backup.join("OotStorageProbe");
        let settings_root = settings_parent.join(run_id);
        let build_fixture = build_parent.join(run_id);
        oot_settings_codec::android_path::resolve_files_dir(&settings_root).map_err(|_| ())?;
        let build_root =
            oot_platform_support::android_paths::resolve_android_build_root(&build_fixture)
                .map_err(|_| ())?;
        let expected_build_root = build_fixture.join("oot-universal").join("synthetic-build");
        if build_root != expected_build_root {
            return Err(());
        }

        // A nonce directory must be new in both app-private stores. Check both
        // before any writes, then use create_dir (not create_dir_all) as the
        // ownership claim. Roll back the first claim if the second fails.
        ensure_missing(&settings_root)?;
        ensure_missing(&build_fixture)?;
        fs::create_dir_all(&settings_parent).map_err(|_| ())?;
        fs::create_dir_all(&build_parent).map_err(|_| ())?;
        fs::create_dir(&settings_root).map_err(|_| ())?;
        if fs::create_dir(&build_fixture).is_err() {
            let _ = fs::remove_dir(&settings_root);
            return Err(());
        }

        if oot_settings_codec::android_store::load_from_files_dir(&settings_root).map_err(|_| ())?
            != Settings::default()
        {
            return Err(());
        }
        let settings = Settings::new(
            1,
            Resolution::Explicit {
                width: std::num::NonZeroU32::new(1280).ok_or(())?,
                height: std::num::NonZeroU32::new(720).ok_or(())?,
            },
            FrameCap::Fps30,
            Upscaler::PlatformDefault,
            true,
        )
        .map_err(|_| ())?;
        oot_settings_codec::android_store::save_to_files_dir(&settings_root, &settings)
            .map_err(|_| ())?;
        if oot_settings_codec::android_store::load_from_files_dir(&settings_root).map_err(|_| ())?
            != settings
        {
            return Err(());
        }

        let resolved_fixture_build =
            oot_platform_support::android_paths::resolve_android_build_root(&build_fixture)
                .map_err(|_| ())?;
        if resolved_fixture_build != expected_build_root {
            return Err(());
        }
        let staging = build_root.join(format!("staging-{run_id}"));
        let publication = build_root.join(format!("generation-{run_id}"));
        if staging.parent() != Some(build_root.as_path())
            || publication.parent() != Some(build_root.as_path())
            || staging == publication
        {
            return Err(());
        }
        Ok(())
    };
    if result().is_ok() {
        0
    } else {
        1
    }
}

fn ensure_missing(path: &Path) -> Result<(), ()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(()),
    }
}

#[cfg(test)]
mod tests {
    use super::oot_storage_probe;
    use std::{
        ffi::CString,
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "oot-storage-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn invoke(files: &str, no_backup: &str, id: &str) -> i32 {
        let f = CString::new(files).unwrap();
        let b = CString::new(no_backup).unwrap();
        let n = CString::new(id).unwrap();
        unsafe { oot_storage_probe(f.as_ptr(), b.as_ptr(), n.as_ptr()) }
    }
    #[test]
    fn invalid_context_roots_fail_before_any_write() {
        let root = Temp::new();
        let files = root.0.join("files");
        let backup = root.0.join("backup");
        fs::create_dir(&files).unwrap();
        fs::create_dir(&backup).unwrap();
        assert_ne!(
            invoke(
                "",
                backup.to_str().unwrap(),
                "0123456789abcdef0123456789abcdef"
            ),
            0
        );
        assert_eq!(fs::read_dir(&files).unwrap().count(), 0);
        assert_ne!(
            invoke(
                "relative/files",
                backup.to_str().unwrap(),
                "0123456789abcdef0123456789abcdef"
            ),
            0
        );
        assert_eq!(fs::read_dir(&files).unwrap().count(), 0);
        assert_ne!(
            invoke(
                files.to_str().unwrap(),
                "relative/no-backup",
                "0123456789abcdef0123456789abcdef"
            ),
            0
        );
        assert_eq!(fs::read_dir(&files).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&backup).unwrap().count(), 0);
        assert_ne!(
            invoke(
                files.to_str().unwrap(),
                "",
                "0123456789abcdef0123456789abcdef"
            ),
            0
        );
        assert_eq!(fs::read_dir(&files).unwrap().count(), 0);
        assert_eq!(fs::read_dir(&backup).unwrap().count(), 0);
    }

    #[test]
    fn duplicate_nonce_is_rejected_without_claiming_the_other_store() {
        let id = "0123456789abcdef0123456789abcdef";
        for collision_in_files in [false, true] {
            let root = Temp::new();
            let files = root.0.join("files");
            let backup = root.0.join("backup");
            fs::create_dir(&files).unwrap();
            fs::create_dir(&backup).unwrap();
            let collision_root = if collision_in_files { &files } else { &backup };
            let collision = collision_root.join("OotStorageProbe").join(id);
            fs::create_dir_all(&collision).unwrap();
            assert_ne!(
                invoke(files.to_str().unwrap(), backup.to_str().unwrap(), id),
                0
            );
            let other_root = if collision_in_files { &backup } else { &files };
            assert!(!other_root.join("OotStorageProbe").exists());
            assert!(collision.is_dir());
        }
    }

    #[test]
    fn owned_nonce_roots_are_fresh_and_helpers_round_trip() {
        let root = Temp::new();
        let files = root.0.join("files");
        let backup = root.0.join("backup");
        fs::create_dir(&files).unwrap();
        fs::create_dir(&backup).unwrap();
        let id = "0123456789abcdef0123456789abcdef";
        let fixture = backup.join("OotStorageProbe").join(id);
        assert_eq!(
            oot_platform_support::android_paths::resolve_android_build_root(&fixture).unwrap(),
            fixture.join("oot-universal").join("synthetic-build")
        );
        assert_eq!(
            invoke(files.to_str().unwrap(), backup.to_str().unwrap(), id),
            0
        );
    }
}
