//! Round 4 review: game folder layout, the Notepad double-extension fallback,
//! bounded reads and permission handling of the file merge.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use oot_contracts::options_ini::{apply_file_exact, IniEdit};
use oot_contracts::relink_invocation::RuntimeInvocation;
use oot_contracts::{RuntimeLaunchConfig, Settings};

#[cfg(not(windows))]
const USER: &str = "/data/oot-universal/saves";
#[cfg(windows)]
const USER: &str = r"C:\data\oot-universal\saves";

fn config() -> RuntimeLaunchConfig {
    RuntimeLaunchConfig::from_settings(&Settings::default()).unwrap()
}

fn invocation(exe: &Path) -> RuntimeInvocation {
    RuntimeInvocation::new(&config(), exe, Path::new(USER)).unwrap()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("oot-invfiles-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn packaged_bin_layout_uses_the_folder_above_for_cwd_romfs_and_both_files() {
    let root = scratch("packaged");
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(root.join("image.bin"), b"authored placeholder").unwrap();
    let exe = bin.join("relink");

    let inv = invocation(&exe);
    assert_eq!(inv.executable, exe);
    assert_eq!(inv.cwd, root);
    assert_eq!(inv.args[0], OsString::from("image.bin"));
    assert_eq!(inv.args[2], root.join("romfs").into_os_string());
    assert_eq!(inv.options_ini_path, root.join("relink_options.ini"));
    assert_eq!(inv.env_file_path, root.join("relink_env.txt"));
    inv.write_files().unwrap();
    assert!(root.join("relink_env.txt").is_file());
    assert!(!bin.join("relink_env.txt").exists());
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn bin_folder_without_an_image_above_stays_the_development_layout() {
    let root = scratch("dev-bin");
    let bin = root.join("bin");
    fs::create_dir_all(&bin).unwrap();
    let inv = invocation(&bin.join("relink"));
    assert_eq!(inv.cwd, bin);
    assert_eq!(inv.env_file_path, bin.join("relink_env.txt"));
    fs::remove_dir_all(&root).unwrap();
}

#[test]
fn write_files_updates_the_double_extension_file_the_runtime_falls_back_to() {
    let dir = scratch("txt-txt");
    let inv = invocation(&dir.join("relink"));
    fs::write(dir.join("relink_env.txt.txt"), "RX_VK_NOOPT=1\n").unwrap();
    inv.write_files().unwrap();
    assert!(!dir.join("relink_env.txt").exists());
    let env = fs::read_to_string(dir.join("relink_env.txt.txt")).unwrap();
    assert!(env.starts_with("RX_VK_NOOPT=1\n"));
    assert!(env.contains("HOS_FPS_CAP=0\n"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn plain_env_file_wins_over_the_double_extension_file() {
    let dir = scratch("txt-both");
    let inv = invocation(&dir.join("relink"));
    fs::write(dir.join("relink_env.txt.txt"), "OLD=1\n").unwrap();
    fs::write(dir.join("relink_env.txt"), "KEEP=1\n").unwrap();
    inv.write_files().unwrap();
    assert_eq!(
        fs::read_to_string(dir.join("relink_env.txt.txt")).unwrap(),
        "OLD=1\n"
    );
    assert!(fs::read_to_string(dir.join("relink_env.txt"))
        .unwrap()
        .starts_with("KEEP=1\n"));
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn apply_file_refuses_an_oversized_existing_file() {
    let dir = scratch("oversize");
    let path = dir.join("relink_options.ini");
    fs::write(&path, vec![b'#'; 3 * 1024 * 1024]).unwrap();
    let error = apply_file_exact(&path, &[IniEdit::set("resolution", "1")]).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(fs::metadata(&path).unwrap().len(), 3 * 1024 * 1024);
    fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn apply_file_refuses_a_device_and_a_fifo_instead_of_hanging() {
    use std::sync::mpsc;
    let dir = scratch("special");

    let zero = dir.join("zero.ini");
    std::os::unix::fs::symlink("/dev/zero", &zero).unwrap();
    let fifo = dir.join("fifo.ini");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);

    for path in [Some(zero), made.then_some(fifo)].into_iter().flatten() {
        let (tx, rx) = mpsc::channel();
        let probe = path.clone();
        std::thread::spawn(move || {
            let _ = tx.send(apply_file_exact(&probe, &[IniEdit::set("resolution", "1")]));
        });
        let result = rx
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("apply_file_exact hung on a special file");
        assert!(result.is_err(), "{} was accepted", path.display());
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
#[test]
fn replaced_file_keeps_a_regular_files_mode_but_never_borrows_a_symlink_targets() {
    use std::os::unix::fs::PermissionsExt;
    let dir = scratch("modes");

    let path = dir.join("relink_options.ini");
    fs::write(&path, "pad_a=2\n").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
    assert!(apply_file_exact(&path, &[IniEdit::set("resolution", "1")]).unwrap());
    let mode = fs::metadata(&path).unwrap().permissions().mode();
    assert_eq!(mode & 0o7777, 0o640);

    let victim = dir.join("victim.txt");
    fs::write(&victim, "keep me\n").unwrap();
    fs::set_permissions(&victim, fs::Permissions::from_mode(0o666)).unwrap();
    let linked = dir.join("linked.ini");
    std::os::unix::fs::symlink(&victim, &linked).unwrap();
    assert!(apply_file_exact(&linked, &[IniEdit::set("resolution", "1")]).unwrap());
    assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me\n");
    let victim_mode = fs::metadata(&victim).unwrap().permissions().mode();
    assert_eq!(victim_mode & 0o7777, 0o666);
    let linked_mode = fs::symlink_metadata(&linked).unwrap().permissions().mode();
    assert_eq!(linked_mode & 0o7777, 0o600);
    fs::remove_dir_all(&dir).unwrap();
}

// The Linux runtime learns its own folder from `readlink /proc/self/exe`, so a
// symlinked executable belongs to the folder of its target.
#[cfg(target_os = "linux")]
#[test]
fn symlinked_executable_uses_the_targets_game_folder() {
    let root = scratch("linked-exe");
    let real = root.join("real");
    let bin = real.join("bin");
    let links = root.join("links");
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&links).unwrap();
    fs::write(real.join("image.bin"), b"authored placeholder").unwrap();
    fs::write(bin.join("relink"), b"").unwrap();
    let link = links.join("relink");
    std::os::unix::fs::symlink(bin.join("relink"), &link).unwrap();

    let real = fs::canonicalize(&real).unwrap();
    let inv = invocation(&link);
    assert_eq!(inv.executable, link);
    assert_eq!(inv.cwd, real);
    assert_eq!(inv.args[2], real.join("romfs").into_os_string());
    assert_eq!(inv.options_ini_path, real.join("relink_options.ini"));
    assert_eq!(inv.env_file_path, real.join("relink_env.txt"));
    inv.write_files().unwrap();
    assert!(real.join("relink_env.txt").is_file());
    assert!(!links.join("relink_env.txt").exists());
    fs::remove_dir_all(&root).unwrap();
}
