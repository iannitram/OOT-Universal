use oot_contracts::{FrameCap, Resolution, Settings, Upscaler};
use std::{
    ffi::CStr,
    fs,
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
        let settings_root = files.join("OotStorageProbe").join(run_id);
        let build_fixture = no_backup.join("OotStorageProbe").join(run_id);
        fs::create_dir_all(&settings_root).map_err(|_| ())?;
        fs::create_dir_all(&build_fixture).map_err(|_| ())?;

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

        let invalid =
            oot_settings_codec::android_path::resolve_files_dir(Path::new("relative/path"));
        if invalid.is_ok() {
            return Err(());
        }
        if oot_platform_support::android_paths::resolve_android_build_root(Path::new(
            "relative/path",
        ))
        .is_ok()
        {
            return Err(());
        }
        let build_root =
            oot_platform_support::android_paths::resolve_android_build_root(&build_fixture)
                .map_err(|_| ())?;
        let staging = build_root.join(format!("staging-{run_id}"));
        let publication = build_root.join(format!("generation-{run_id}"));
        if staging.parent() != Some(build_root.as_path())
            || publication.parent() != Some(build_root.as_path())
            || staging == publication
        {
            return Err(());
        }
        if !staging.starts_with(&build_fixture) || !publication.starts_with(&build_fixture) {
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
