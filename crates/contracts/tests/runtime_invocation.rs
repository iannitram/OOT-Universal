use std::ffi::OsString;
use std::fs;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use oot_contracts::options_ini::{apply_file, apply_file_exact, merge, merge_exact, IniEdit};
use oot_contracts::relink_invocation::{InvocationError, RendererDiagnostics, RuntimeInvocation};
use oot_contracts::{FrameCap, Resolution, RuntimeLaunchConfig, Settings, Upscaler};

// Absolute paths in the host platform's own form: a leading `/` is not
// absolute on Windows, where these tests also run.
#[cfg(not(windows))]
const EXE: &str = "/opt/game/bin/relink";
#[cfg(not(windows))]
const USER: &str = "/data/oot-universal/saves";
#[cfg(windows)]
const EXE: &str = r"C:\opt\game\bin\relink";
#[cfg(windows)]
const USER: &str = r"C:\data\oot-universal\saves";

fn exe_dir() -> PathBuf {
    Path::new(EXE).parent().unwrap().to_path_buf()
}

fn config(settings: Settings) -> RuntimeLaunchConfig {
    RuntimeLaunchConfig::from_settings(&settings).unwrap()
}

fn invocation(settings: Settings) -> RuntimeInvocation {
    RuntimeInvocation::new(&config(settings), Path::new(EXE), Path::new(USER)).unwrap()
}

fn env_value<'a>(inv: &'a RuntimeInvocation, key: &str) -> Option<&'a str> {
    inv.env
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn explicit(w: u32, h: u32, cap: FrameCap, up: Upscaler, extras: bool) -> Settings {
    Settings::new(
        1,
        Resolution::Explicit {
            width: NonZeroU32::new(w).unwrap(),
            height: NonZeroU32::new(h).unwrap(),
        },
        cap,
        up,
        extras,
    )
    .unwrap()
}

#[test]
fn argv_is_image_romfs_and_user_and_never_carries_launch_config_flags() {
    let inv = invocation(explicit(
        1920,
        1080,
        FrameCap::Fps30,
        Upscaler::PlatformDefault,
        true,
    ));
    assert_eq!(
        inv.args,
        vec![
            OsString::from("image.bin"),
            OsString::from("--romfs"),
            exe_dir().join("romfs").into_os_string(),
            OsString::from("--user"),
            OsString::from(USER)
        ]
    );
    assert_eq!(inv.executable, PathBuf::from(EXE));
    assert_eq!(inv.cwd, exe_dir());
    let flags = config(Settings::default()).to_args();
    for arg in &inv.args {
        assert!(!flags.iter().any(|f| OsString::from(f) == *arg));
        assert!(!arg.to_string_lossy().starts_with("--resolution"));
    }
}

#[test]
fn default_settings_map_to_sixty_native_no_filter_and_update_check_off() {
    let inv = invocation(Settings::default());
    assert_eq!(env_value(&inv, "HOS_FPS_CAP"), Some("0"));
    assert_eq!(env_value(&inv, "HOS_FPS_UNLOCKED"), Some("0"));
    assert_eq!(env_value(&inv, "RELINK_NO_UPDATE_CHECK"), Some("1"));
    assert_eq!(env_value(&inv, "HOS_WINDOW_SIZE"), None);
    assert_eq!(inv.options_ini_path, exe_dir().join("relink_options.ini"));
    assert_eq!(inv.env_file_path, exe_dir().join("relink_env.txt"));
    assert!(inv
        .options_ini_edits
        .contains(&IniEdit::set("resolution", "1")));
    assert!(inv
        .options_ini_edits
        .contains(&IniEdit::set("upscaling", "0")));
    assert!(inv
        .options_ini_edits
        .contains(&IniEdit::set("frame_generation", "0")));
    assert!(inv
        .env_file_edits
        .contains(&IniEdit::remove("HOS_WINDOW_SIZE")));
}

#[test]
fn thirty_fps_explicit_size_and_filter_map_to_the_runtime_inputs() {
    let inv = invocation(explicit(
        1280,
        800,
        FrameCap::Fps30,
        Upscaler::PlatformDefault,
        false,
    ));
    assert_eq!(env_value(&inv, "HOS_FPS_CAP"), Some("30"));
    assert_eq!(env_value(&inv, "HOS_FPS_UNLOCKED"), Some("0"));
    assert_eq!(env_value(&inv, "HOS_WINDOW_SIZE"), Some("1280x800"));
    assert!(inv
        .options_ini_edits
        .contains(&IniEdit::set("upscaling", "1")));
    assert!(inv
        .env_file_edits
        .contains(&IniEdit::set("HOS_FPS_CAP", "30")));
    assert!(inv
        .env_file_edits
        .contains(&IniEdit::set("HOS_WINDOW_SIZE", "1280x800")));
    assert!(inv
        .env_file_edits
        .contains(&IniEdit::set("RELINK_NO_UPDATE_CHECK", "1")));

    let high = invocation(explicit(1280, 800, FrameCap::Fps60, Upscaler::High, false));
    assert!(high
        .options_ini_edits
        .contains(&IniEdit::set("upscaling", "2")));
}

#[test]
fn extras_enabled_leaves_frame_generation_alone_and_disabled_forces_it_off() {
    let on = invocation(explicit(1280, 720, FrameCap::Fps60, Upscaler::Off, true));
    assert!(!on
        .options_ini_edits
        .iter()
        .any(|e| e.key == "frame_generation"));
    let off = invocation(explicit(1280, 720, FrameCap::Fps60, Upscaler::Off, false));
    assert!(off
        .options_ini_edits
        .contains(&IniEdit::set("frame_generation", "0")));
}

#[test]
fn window_size_below_runtime_minimum_is_not_emitted() {
    let inv = invocation(explicit(32, 720, FrameCap::Fps60, Upscaler::Off, false));
    assert_eq!(env_value(&inv, "HOS_WINDOW_SIZE"), None);
    assert!(inv
        .env_file_edits
        .contains(&IniEdit::remove("HOS_WINDOW_SIZE")));
}

#[test]
fn relative_or_nameless_paths_are_rejected() {
    let c = config(Settings::default());
    assert_eq!(
        RuntimeInvocation::new(&c, Path::new("relink"), Path::new(USER)).unwrap_err(),
        InvocationError::RelativeExecutable
    );
    assert_eq!(
        RuntimeInvocation::new(&c, Path::new(EXE), Path::new("saves")).unwrap_err(),
        InvocationError::RelativeUserDir
    );
    assert_eq!(
        RuntimeInvocation::new(&c, Path::new("/"), Path::new(USER)).unwrap_err(),
        InvocationError::RelativeExecutable
    );
}

const AUTHORED_INI: &str = "\
# authored fixture\r\n\
options_version=3\r\n\
fullscreen=1\r\n\
resolution=3\r\n\
pad_a=4\r\n\
key_a=65,0\r\n\
upscaling=2\r\n\
resolution=2\r\n\
unknown_future_key=xyz\r\n";

#[test]
fn merge_preserves_unmanaged_lines_replaces_in_place_and_drops_duplicates() {
    let merged = merge(
        AUTHORED_INI,
        &[
            IniEdit::set("resolution", "1"),
            IniEdit::set("upscaling", "0"),
            IniEdit::set("frame_generation", "0"),
        ],
    );
    assert_eq!(
        merged,
        "# authored fixture\r\noptions_version=3\r\nfullscreen=1\r\nresolution=1\r\npad_a=4\r\nkey_a=65,0\r\nupscaling=0\r\nunknown_future_key=xyz\r\nframe_generation=0\r\n"
    );
}

#[test]
fn merge_is_idempotent_and_remove_drops_every_copy() {
    let edits = [
        IniEdit::set("HOS_FPS_CAP", "30"),
        IniEdit::remove("HOS_WINDOW_SIZE"),
    ];
    let once = merge(
        "# note\nHOS_WINDOW_SIZE=640x480\nA=b\nHOS_WINDOW_SIZE=1x1",
        &edits,
    );
    assert_eq!(once, "# note\nA=b\nHOS_FPS_CAP=30\n");
    assert_eq!(merge(&once, &edits), once);
}

#[test]
fn merge_into_empty_text_and_missing_trailing_newline() {
    assert_eq!(merge("", &[IniEdit::set("a", "1")]), "a=1\n");
    assert_eq!(merge("x=1", &[IniEdit::set("a", "1")]), "x=1\na=1\n");
    assert_eq!(
        merge("\u{feff}a=0\n", &[IniEdit::set("a", "1")]),
        "\u{feff}a=1\n"
    );
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oot-invocation-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn apply_file_writes_atomically_creates_missing_files_and_reports_changes() {
    let dir = scratch("apply");
    let path = dir.join("relink_options.ini");
    let edits = [IniEdit::set("resolution", "1")];

    assert!(apply_file(&path, &edits).unwrap());
    assert_eq!(fs::read_to_string(&path).unwrap(), "resolution=1\n");
    assert!(!apply_file(&path, &edits).unwrap());

    fs::write(&path, "pad_b=7\nresolution=4\n").unwrap();
    assert!(apply_file(&path, &edits).unwrap());
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        "pad_b=7\nresolution=1\n"
    );

    let leftovers: Vec<_> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(leftovers, vec![OsString::from("relink_options.ini")]);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn write_files_applies_both_files_beside_the_executable() {
    let dir = scratch("write");
    let exe = dir.join("relink");
    let inv = RuntimeInvocation::new(&config(Settings::default()), &exe, Path::new(USER)).unwrap();
    fs::write(dir.join("relink_options.ini"), "pad_a=2\n").unwrap();
    inv.write_files().unwrap();
    let ini = fs::read_to_string(dir.join("relink_options.ini")).unwrap();
    assert!(ini.starts_with("pad_a=2\n"));
    assert!(ini.contains("upscaling=0\n"));
    let env = fs::read_to_string(dir.join("relink_env.txt")).unwrap();
    assert!(env.contains("RELINK_NO_UPDATE_CHECK=1\n"));
    assert!(env.contains("HOS_FPS_CAP=0\n"));
    fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn apply_file_never_follows_a_planted_symlink_at_the_old_temp_name() {
    let dir = scratch("symlink");
    let victim = dir.join("victim.txt");
    fs::write(&victim, "keep me\n").unwrap();
    let path = dir.join("relink_options.ini");
    let planted = dir.join(format!(".relink_options.ini.tmp-{}", std::process::id()));
    std::os::unix::fs::symlink(&victim, &planted).unwrap();

    assert!(apply_file(&path, &[IniEdit::set("resolution", "1")]).unwrap());

    assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me\n");
    assert!(!fs::symlink_metadata(&path)
        .unwrap()
        .file_type()
        .is_symlink());
    assert_eq!(fs::read_to_string(&path).unwrap(), "resolution=1\n");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn concurrent_apply_file_calls_on_one_path_never_corrupt_it() {
    let dir = scratch("concurrent");
    let path = dir.join("relink_options.ini");
    let handles: Vec<_> = (0..8)
        .map(|i| {
            let path = path.clone();
            std::thread::spawn(move || {
                for n in 0..40 {
                    let value = format!("{}", i * 100 + n);
                    apply_file(&path, &[IniEdit::set("resolution", &value)]).unwrap();
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("resolution=") && text.ends_with('\n'));
    assert_eq!(text.lines().count(), 1, "{text:?}");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn inherited_overrides_are_cleared_from_the_process_environment() {
    let native = invocation(Settings::default());
    assert!(native.env_remove.contains(&"HOS_WINDOW_SIZE".to_owned()));
    assert!(native.env_remove.contains(&"HOS_ENV_FILE".to_owned()));

    let sized = invocation(explicit(1280, 800, FrameCap::Fps60, Upscaler::Off, false));
    assert!(!sized.env_remove.contains(&"HOS_WINDOW_SIZE".to_owned()));
    assert!(sized.env_remove.contains(&"HOS_ENV_FILE".to_owned()));
    for inv in [&native, &sized] {
        for key in &inv.env_remove {
            assert_eq!(env_value(inv, key), None);
        }
    }
}

#[test]
fn window_size_above_the_sane_maximum_is_not_emitted() {
    for (w, h) in [
        (3_000_000_000, 1080),
        (60_000, 60_000),
        (u32::MAX, u32::MAX),
    ] {
        let inv = invocation(explicit(w, h, FrameCap::Fps60, Upscaler::Off, false));
        assert_eq!(env_value(&inv, "HOS_WINDOW_SIZE"), None, "{w}x{h}");
        assert!(inv
            .env_file_edits
            .contains(&IniEdit::remove("HOS_WINDOW_SIZE")));
        assert!(inv.env_remove.contains(&"HOS_WINDOW_SIZE".to_owned()));
    }
    let edge = invocation(explicit(
        16384,
        16384,
        FrameCap::Fps60,
        Upscaler::Off,
        false,
    ));
    assert_eq!(env_value(&edge, "HOS_WINDOW_SIZE"), Some("16384x16384"));
}

#[test]
fn managed_overrides_are_dropped_from_env_and_relink_env_file() {
    let off = invocation(explicit(1280, 720, FrameCap::Fps60, Upscaler::Off, false));
    for key in ["HOS_DYNRES", "RX_VK_UPSCALE", "RX_VK_FRAMEGEN_MULT"] {
        assert!(off.env_remove.contains(&key.to_owned()), "{key}");
        assert!(off.env_file_edits.contains(&IniEdit::remove(key)), "{key}");
        assert_eq!(env_value(&off, key), None);
    }
    let on = invocation(explicit(1280, 720, FrameCap::Fps60, Upscaler::Off, true));
    for key in ["HOS_DYNRES", "RX_VK_UPSCALE"] {
        assert!(on.env_remove.contains(&key.to_owned()), "{key}");
    }
    assert!(!on.env_remove.contains(&"RX_VK_FRAMEGEN_MULT".to_owned()));
    assert!(!on
        .env_file_edits
        .contains(&IniEdit::remove("RX_VK_FRAMEGEN_MULT")));
}

#[test]
fn write_files_strips_player_override_lines_from_relink_env() {
    let dir = scratch("override-lines");
    let exe = dir.join("relink");
    let inv = RuntimeInvocation::new(
        &config(explicit(1280, 720, FrameCap::Fps60, Upscaler::Off, false)),
        &exe,
        Path::new(USER),
    )
    .unwrap();
    fs::write(
        dir.join("relink_env.txt"),
        "RX_VK_FRAMEGEN_MULT=2\nHOS_DYNRES=1\nRX_VK_UPSCALE=2\nRX_VK_NOOPT=1\n",
    )
    .unwrap();
    inv.write_files().unwrap();
    let env = fs::read_to_string(dir.join("relink_env.txt")).unwrap();
    for key in ["RX_VK_FRAMEGEN_MULT", "HOS_DYNRES", "RX_VK_UPSCALE"] {
        assert!(!env.contains(key), "{key} survived in {env:?}");
    }
    assert!(env.contains("RX_VK_NOOPT=1\n"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn exact_merge_appends_where_the_runtime_will_see_the_key() {
    let edits = [
        IniEdit::set("upscaling", "0"),
        IniEdit::set("resolution", "1"),
    ];
    let merged = merge_exact(
        "  upscaling=2\n\u{feff}resolution=4\nupscaling =3\npad_a=1\n",
        &edits,
    );
    assert_eq!(
        merged,
        "  upscaling=2\n\u{feff}resolution=4\nupscaling =3\npad_a=1\nupscaling=0\nresolution=1\n"
    );
    // Exact lines are still replaced in place, duplicates dropped, removals honoured.
    assert_eq!(
        merge_exact("upscaling=2\nupscaling=1\n", &edits[..1]),
        "upscaling=0\n"
    );
    assert_eq!(
        merge_exact("a=1\n  a=2\n", &[IniEdit::remove("a")]),
        "  a=2\n"
    );
    // The tolerant merge used for relink_env.txt keeps normalising.
    assert_eq!(merge("  upscaling=2\n", &edits[..1]), "  upscaling=0\n");
}

#[test]
fn write_files_makes_options_ini_keys_visible_to_the_exact_reader() {
    let dir = scratch("exact-ini");
    let exe = dir.join("relink");
    let inv = RuntimeInvocation::new(&config(Settings::default()), &exe, Path::new(USER)).unwrap();
    fs::write(
        dir.join("relink_options.ini"),
        "\u{feff}resolution=4\n  upscaling=2\n",
    )
    .unwrap();
    inv.write_files().unwrap();
    let ini = fs::read_to_string(dir.join("relink_options.ini")).unwrap();
    assert!(ini.lines().any(|l| l == "resolution=1"), "{ini:?}");
    assert!(ini.lines().any(|l| l == "upscaling=0"), "{ini:?}");
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn apply_file_exact_is_idempotent() {
    let dir = scratch("exact-idem");
    let path = dir.join("relink_options.ini");
    let edits = [IniEdit::set("resolution", "1")];
    assert!(apply_file_exact(&path, &edits).unwrap());
    assert!(!apply_file_exact(&path, &edits).unwrap());
    fs::remove_dir_all(&dir).unwrap();
}

fn apply_either(path: &Path, edits: &[IniEdit], exact: bool) -> bool {
    if exact {
        apply_file_exact(path, edits).unwrap()
    } else {
        apply_file(path, edits).unwrap()
    }
}

#[test]
fn apply_file_keeps_non_utf8_bytes_of_a_hand_edited_file() {
    for exact in [false, true] {
        let dir = scratch(if exact { "ansi-exact" } else { "ansi" });
        let path = dir.join("relink_env.txt");
        // Latin-1 note, as an ANSI-code-page editor would save it.
        let original: &[u8] = b"# Fenstergr\xf6\xdfe\r\nHOS_FPS_CAP=30\r\nOTHER=caf\xe9\r\n";
        fs::write(&path, original).unwrap();
        let edits = [IniEdit::set("HOS_FPS_CAP", "60")];
        assert!(apply_either(&path, &edits, exact));
        assert_eq!(
            fs::read(&path).unwrap(),
            b"# Fenstergr\xf6\xdfe\r\nHOS_FPS_CAP=60\r\nOTHER=caf\xe9\r\n".to_vec()
        );
        assert!(!apply_either(&path, &edits, exact));
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn apply_file_writes_utf8_values_into_a_non_utf8_file_as_utf8() {
    let dir = scratch("ansi-utf8-value");
    let path = dir.join("relink_env.txt");
    fs::write(&path, b"# \xf6\n").unwrap();
    apply_file(&path, &[IniEdit::set("NOTE", "caf\u{e9}")]).unwrap();
    assert_eq!(
        fs::read(&path).unwrap(),
        b"# \xf6\nNOTE=caf\xc3\xa9\n".to_vec()
    );
    fs::remove_dir_all(&dir).unwrap();
}

const DIAG_KEYS: [&str; 3] = ["RX_VK_FAST_SYNC", "RX_VK_FRAME_LOG", "RX_VK_WAIT_GPU"];

#[cfg(not(windows))]
const FRAME_LOG: &str = "/data/captures/frames.csv";
#[cfg(windows)]
const FRAME_LOG: &str = r"C:\data\captures\frames.csv";

#[test]
fn renderer_diagnostics_are_untouched_by_default_and_by_every_setting() {
    for settings in [
        Settings::default(),
        explicit(1920, 1080, FrameCap::Fps30, Upscaler::PlatformDefault, true),
    ] {
        let inv = invocation(settings);
        for key in DIAG_KEYS {
            assert_eq!(env_value(&inv, key), None);
            assert!(!inv.env_remove.iter().any(|k| k == key));
            assert!(!inv.env_file_edits.iter().any(|e| e.key == key));
        }
    }
}

#[test]
fn renderer_diagnostics_write_each_switch_into_env_file_and_process_env() {
    let inv = invocation(Settings::default())
        .with_renderer_diagnostics(&RendererDiagnostics {
            wait_gpu: Some(false),
            fast_sync: Some(true),
            frame_log: Some(PathBuf::from(FRAME_LOG)),
        })
        .unwrap();
    assert_eq!(env_value(&inv, "RX_VK_WAIT_GPU"), Some("0"));
    assert_eq!(env_value(&inv, "RX_VK_FAST_SYNC"), Some("1"));
    assert_eq!(env_value(&inv, "RX_VK_FRAME_LOG"), Some(FRAME_LOG));
    assert!(inv
        .env_file_edits
        .contains(&IniEdit::set("RX_VK_WAIT_GPU", "0")));
    // The settings mapping is unchanged and the lists stay sorted.
    assert_eq!(env_value(&inv, "HOS_FPS_CAP"), Some("0"));
    assert!(inv.env.windows(2).all(|w| w[0] <= w[1]));
    assert!(inv.env_file_edits.windows(2).all(|w| w[0].key <= w[1].key));
    assert!(inv.env_remove.windows(2).all(|w| w[0] <= w[1]));
    assert!(inv.env_remove.iter().all(|k| env_value(&inv, k).is_none()));
}

#[test]
fn renderer_diagnostics_default_value_clears_stale_lines_and_inherited_variables() {
    let inv = invocation(Settings::default())
        .with_renderer_diagnostics(&RendererDiagnostics::default())
        .unwrap();
    for key in DIAG_KEYS {
        assert_eq!(env_value(&inv, key), None);
        assert!(inv.env_remove.iter().any(|k| k == key));
        assert!(inv.env_file_edits.contains(&IniEdit::remove(key)));
    }
    let merged = merge(
        "RX_VK_WAIT_GPU=0\nRX_VK_FRAME_LOG=/old.csv\nOTHER=1\n",
        &inv.env_file_edits,
    );
    assert!(merged.contains("OTHER=1\n"));
    assert!(!merged.contains("RX_VK_"));
}

#[test]
fn renderer_diagnostics_reach_the_env_file_on_disk() {
    let dir = std::env::temp_dir().join(format!("oot-diag-env-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("relink");
    let log = dir.join("frames.csv");
    let inv = RuntimeInvocation::new(&config(Settings::default()), &exe, &dir.join("saves"))
        .unwrap()
        .with_renderer_diagnostics(&RendererDiagnostics {
            wait_gpu: Some(false),
            fast_sync: None,
            frame_log: Some(log.clone()),
        })
        .unwrap();
    inv.write_files().unwrap();
    let text = fs::read_to_string(dir.join("relink_env.txt")).unwrap();
    assert!(text.contains("RX_VK_WAIT_GPU=0"));
    assert!(text.contains(&format!("RX_VK_FRAME_LOG={}", log.display())));
    assert!(!text.contains("RX_VK_FAST_SYNC"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn renderer_diagnostics_reject_unusable_frame_log_paths() {
    let bad = [
        PathBuf::from("frames.csv"),
        exe_dir().join("a\nHOS_ENV_FILE=x"),
    ];
    for path in bad {
        let err = invocation(Settings::default())
            .with_renderer_diagnostics(&RendererDiagnostics {
                frame_log: Some(path),
                ..RendererDiagnostics::default()
            })
            .unwrap_err();
        assert_eq!(err, InvocationError::InvalidFrameLogPath);
    }
}

#[test]
fn prepare_shaders_builds_exact_argv_env_and_cwd() {
    let dir = scratch("prepare-shaders-bin");
    let bin_dir = dir.join("bin");
    fs::create_dir_all(&bin_dir).unwrap();
    fs::write(dir.join("image.bin"), b"img").unwrap();
    let exe = bin_dir.join("relink");
    let user = dir.join("cache");

    let inv = RuntimeInvocation::prepare_shaders(&exe, &user).unwrap();
    assert_eq!(inv.executable, exe);
    assert_eq!(inv.cwd, dir);
    assert_eq!(
        inv.args,
        vec![
            OsString::from("image.bin"),
            OsString::from("--romfs"),
            dir.join("romfs").into_os_string(),
            OsString::from("--user"),
            user.into_os_string(),
            OsString::from("--prepare-shaders"),
        ]
    );
    assert_eq!(env_value(&inv, "RELINK_NO_UPDATE_CHECK"), Some("1"));
    assert!(inv.env_remove.contains(&"HOS_ENV_FILE".to_owned()));
    assert!(inv.env_remove.contains(&"HOS_DYNRES".to_owned()));
    assert!(inv.env_remove.contains(&"RX_VK_UPSCALE".to_owned()));

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn prepare_shaders_validates_bounded_paths_without_host_leaks() {
    let exe_err =
        RuntimeInvocation::prepare_shaders(Path::new("relink"), Path::new(USER)).unwrap_err();
    assert_eq!(exe_err, InvocationError::RelativeExecutable);
    assert!(!exe_err.to_string().contains("relink"));

    let user_err =
        RuntimeInvocation::prepare_shaders(Path::new(EXE), Path::new("cache")).unwrap_err();
    assert_eq!(user_err, InvocationError::RelativeUserDir);
    assert!(!user_err.to_string().contains("cache"));

    let traversal_exe = PathBuf::from(EXE).join("..").join("secret");
    let trav_err = RuntimeInvocation::prepare_shaders(&traversal_exe, Path::new(USER)).unwrap_err();
    assert_eq!(trav_err, InvocationError::InvalidPath);
    assert!(!trav_err.to_string().contains("secret"));

    let traversal_user = PathBuf::from(USER).join("..").join("escape");
    let trav_user_err =
        RuntimeInvocation::prepare_shaders(Path::new(EXE), &traversal_user).unwrap_err();
    assert_eq!(trav_user_err, InvocationError::InvalidPath);
    assert!(!trav_user_err.to_string().contains("escape"));

    let newline_user = PathBuf::from(format!("{USER}\nRELINK_NO_UPDATE_CHECK=0"));
    assert_eq!(
        RuntimeInvocation::prepare_shaders(Path::new(EXE), &newline_user).unwrap_err(),
        InvocationError::InvalidPath
    );

    let overlong_seg = "a".repeat(4200);
    let overlong_user = Path::new(USER).join(overlong_seg);
    assert_eq!(
        RuntimeInvocation::prepare_shaders(Path::new(EXE), &overlong_user).unwrap_err(),
        InvocationError::InvalidPath
    );
}
