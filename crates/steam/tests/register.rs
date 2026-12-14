//! Register, unregister and status over authored fake Steam trees only.
//!
//! Unix only: the shortcut writer accepts only `/`-rooted paths (Steam shortcuts
//! are a Linux feature), so these trees cannot be built with Windows paths.
#![cfg(unix)]

use oot_steam::{
    compute_shortcut_game_id, register, status, unregister, RegisterError, Registration,
    RunningError, ShortcutSpec, ShortcutState, ShortcutsVdf, SteamProbe, UpsertAction, APP_NAME,
};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

static SEQ: AtomicUsize = AtomicUsize::new(0);

struct Tree(PathBuf);

impl Tree {
    fn new() -> Self {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("oot-steam-register-{}-{seq}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn steam_root(&self) -> PathBuf {
        self.0.join("steam")
    }

    fn user(&self, id: u32) -> PathBuf {
        let config = self
            .steam_root()
            .join("userdata")
            .join(id.to_string())
            .join("config");
        fs::create_dir_all(&config).unwrap();
        config
    }

    fn exe(&self) -> PathBuf {
        self.0.join("install").join("current").join("oot-universal")
    }

    fn registration(&self) -> Registration {
        Registration::new(self.steam_root(), self.exe())
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Probe {
    running: bool,
}

impl SteamProbe for Probe {
    fn read_pid_file(&self) -> io::Result<Option<String>> {
        Ok(self.running.then(|| "4242".to_owned()))
    }

    fn read_comm(&self, _pid: u32) -> io::Result<Option<String>> {
        Ok(self.running.then(|| "steam\n".to_owned()))
    }
}

const IDLE: Probe = Probe { running: false };
const RUNNING: Probe = Probe { running: true };

fn other_spec() -> ShortcutSpec {
    ShortcutSpec::for_executable(
        "Unrelated Tool",
        std::env::temp_dir().join("unrelated-tool"),
    )
}

fn seed_unrelated(config: &Path) {
    let mut vdf = ShortcutsVdf::empty();
    vdf.upsert(&other_spec()).unwrap();
    fs::write(config.join("shortcuts.vdf"), vdf.to_bytes().unwrap()).unwrap();
}

fn artwork_files(config: &Path) -> usize {
    fs::read_dir(config.join("grid")).map_or(0, |dir| dir.count())
}

fn no_backups(config: &Path) -> bool {
    fs::read_dir(config).unwrap().all(|e| {
        !e.unwrap()
            .file_name()
            .to_string_lossy()
            .contains("oot-backup")
    })
}

#[test]
fn fresh_tree_gets_shortcut_and_all_five_artwork_slots() {
    let tree = Tree::new();
    let config = tree.user(1001);
    let report = register(&tree.registration(), &IDLE, false).unwrap();

    assert_eq!(report.users.len(), 1);
    assert_eq!(report.users[0].user_id, 1001);
    assert_eq!(report.users[0].action, UpsertAction::Inserted);
    assert!(!report.restart_required);
    assert_eq!(report.game_id, compute_shortcut_game_id(report.app_id));
    assert_eq!(artwork_files(&config), 5);
    assert!(config
        .join("grid")
        .join(format!("{}_icon.png", report.app_id))
        .is_file());

    let vdf = ShortcutsVdf::read_file(config.join("shortcuts.vdf")).unwrap();
    assert_eq!(vdf.entries.len(), 1);
    assert_eq!(tree.registration().spec.app_name, APP_NAME);
}

#[test]
fn unrelated_entries_survive_register_and_unregister() {
    let tree = Tree::new();
    let config = tree.user(1001);
    seed_unrelated(&config);

    register(&tree.registration(), &IDLE, false).unwrap();
    let vdf = ShortcutsVdf::read_file(config.join("shortcuts.vdf")).unwrap();
    assert_eq!(vdf.entries.len(), 2);

    let report = unregister(&tree.registration(), &IDLE, false).unwrap();
    assert_eq!(report.users[0].removed, 1);
    assert_eq!(report.users[0].artwork_removed.len(), 5);
    assert_eq!(artwork_files(&config), 0);
    let vdf = ShortcutsVdf::read_file(config.join("shortcuts.vdf")).unwrap();
    assert_eq!(vdf.entries.len(), 1);
}

#[test]
fn rerun_is_unchanged_and_writes_no_new_backup() {
    let tree = Tree::new();
    let config = tree.user(1001);
    register(&tree.registration(), &IDLE, false).unwrap();
    let before = fs::read(config.join("shortcuts.vdf")).unwrap();

    let again = register(&tree.registration(), &IDLE, false).unwrap();
    assert_eq!(again.users[0].action, UpsertAction::Unchanged);
    assert_eq!(fs::read(config.join("shortcuts.vdf")).unwrap(), before);
    assert!(again.users[0].backup.is_none());
}

#[test]
fn corrupt_vdf_is_refused_and_nothing_is_written_for_any_user() {
    let tree = Tree::new();
    let good = tree.user(1001);
    let bad = tree.user(1002);
    fs::write(bad.join("shortcuts.vdf"), b"not a vdf").unwrap();

    let error = register(&tree.registration(), &IDLE, false).unwrap_err();
    assert!(matches!(
        error,
        RegisterError::Shortcut { user_id: 1002, .. }
    ));
    assert!(!good.join("shortcuts.vdf").exists());
    assert!(!good.join("grid").exists());
    assert_eq!(fs::read(bad.join("shortcuts.vdf")).unwrap(), b"not a vdf");
    assert!(no_backups(&bad));
    assert!(!bad.join("grid").exists());
}

fn symlinked_grid_tree() -> (Tree, PathBuf, PathBuf) {
    let tree = Tree::new();
    let good = tree.user(1001);
    let bad = tree.user(1002);
    let elsewhere = tree.0.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, bad.join("grid")).unwrap();
    (tree, good, bad)
}

#[test]
fn unusable_artwork_dir_refuses_register_before_any_write() {
    let (tree, good, bad) = symlinked_grid_tree();

    let error = register(&tree.registration(), &IDLE, false).unwrap_err();
    assert!(matches!(
        error,
        RegisterError::Artwork { user_id: 1002, .. }
    ));
    assert!(!good.join("shortcuts.vdf").exists());
    assert!(!good.join("grid").exists());
    assert!(!bad.join("shortcuts.vdf").exists());
    assert!(no_backups(&good) && no_backups(&bad));
}

#[test]
fn unusable_artwork_slot_refuses_register_before_any_write() {
    let tree = Tree::new();
    let good = tree.user(1001);
    let bad = tree.user(1002);
    let app_id = tree.registration().spec.app_id().unwrap();
    fs::create_dir_all(bad.join("grid").join(format!("{app_id}_icon.png"))).unwrap();

    let error = register(&tree.registration(), &IDLE, false).unwrap_err();
    assert!(matches!(
        error,
        RegisterError::Artwork { user_id: 1002, .. }
    ));
    assert!(!good.join("shortcuts.vdf").exists());
    assert!(!bad.join("shortcuts.vdf").exists());
}

#[test]
fn unusable_artwork_dir_refuses_unregister_before_any_write() {
    let tree = Tree::new();
    let good = tree.user(1001);
    register(&tree.registration(), &IDLE, false).unwrap();
    let bad = tree.user(1002);
    let elsewhere = tree.0.join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, bad.join("grid")).unwrap();
    let before = fs::read(good.join("shortcuts.vdf")).unwrap();

    let error = unregister(&tree.registration(), &IDLE, false).unwrap_err();
    assert!(matches!(
        error,
        RegisterError::Artwork { user_id: 1002, .. }
    ));
    assert_eq!(fs::read(good.join("shortcuts.vdf")).unwrap(), before);
    assert_eq!(artwork_files(&good), 5);
}

#[test]
fn every_user_is_registered_and_existing_files_are_backed_up() {
    let tree = Tree::new();
    let a = tree.user(1001);
    let b = tree.user(2002);
    seed_unrelated(&b);

    let report = register(&tree.registration(), &IDLE, false).unwrap();
    assert_eq!(report.users.len(), 2);
    assert_eq!(report.users[0].user_id, 1001);
    assert_eq!(report.users[1].user_id, 2002);
    assert!(report.users[0].backup.is_none());
    assert!(report.users[1].backup.is_some());
    assert_eq!(artwork_files(&a), 5);
    assert_eq!(artwork_files(&b), 5);
}

#[test]
fn single_user_selection_leaves_others_alone() {
    let tree = Tree::new();
    let a = tree.user(1001);
    let b = tree.user(2002);
    let mut registration = tree.registration();
    registration.user = Some(2002);

    let report = register(&registration, &IDLE, false).unwrap();
    assert_eq!(report.users.len(), 1);
    assert!(!a.join("shortcuts.vdf").exists());
    assert!(b.join("shortcuts.vdf").exists());

    registration.user = Some(9);
    assert!(matches!(
        register(&registration, &IDLE, false),
        Err(RegisterError::UserNotFound(9))
    ));
}

#[test]
fn running_steam_is_refused_before_any_write_unless_overridden() {
    let tree = Tree::new();
    let config = tree.user(1001);

    let error = register(&tree.registration(), &RUNNING, false).unwrap_err();
    assert!(matches!(
        error,
        RegisterError::Running(RunningError::SteamRunning)
    ));
    assert!(!config.join("shortcuts.vdf").exists());
    assert!(!config.join("grid").exists());

    let report = register(&tree.registration(), &RUNNING, true).unwrap();
    assert!(report.restart_required);
    assert!(config.join("shortcuts.vdf").exists());

    assert!(matches!(
        unregister(&tree.registration(), &RUNNING, false),
        Err(RegisterError::Running(RunningError::SteamRunning))
    ));
}

#[test]
fn status_reports_absent_registered_and_outdated_without_writing() {
    let tree = Tree::new();
    let config = tree.user(1001);

    let report = status(&tree.registration(), &RUNNING).unwrap();
    assert!(report.steam_running);
    assert_eq!(report.users[0].state, ShortcutState::Absent);
    assert!(!config.join("shortcuts.vdf").exists());

    register(&tree.registration(), &IDLE, false).unwrap();
    let report = status(&tree.registration(), &IDLE).unwrap();
    assert_eq!(report.users[0].state, ShortcutState::Registered);
    assert!(report.users[0].artwork_complete);

    let mut changed = tree.registration();
    changed.spec.launch_options = changed.spec.launch_options.with_arg("--changed");
    let report = status(&changed, &IDLE).unwrap();
    assert_eq!(report.users[0].state, ShortcutState::Outdated);
}

#[test]
fn missing_userdata_users_is_an_error_not_a_write() {
    let tree = Tree::new();
    fs::create_dir_all(tree.steam_root().join("userdata")).unwrap();
    assert!(matches!(
        register(&tree.registration(), &IDLE, false),
        Err(RegisterError::NoUsers)
    ));
}

mod cli {
    use super::*;
    use std::process::{Command, Output};

    fn run(tree: &Tree, args: &[&str]) -> Output {
        let home = tree.0.join("home");
        fs::create_dir_all(&home).unwrap();
        Command::new(env!("CARGO_BIN_EXE_oot-steam"))
            .args(args)
            .arg("--home")
            .arg(&home)
            .output()
            .unwrap()
    }

    fn with_tree(tree: &Tree, command: &str, extra: &[&str]) -> Output {
        let root = tree.steam_root();
        let exe = tree.exe();
        let mut args = vec![
            command,
            "--steam-root",
            root.to_str().unwrap(),
            "--exe",
            exe.to_str().unwrap(),
        ];
        args.extend_from_slice(extra);
        run(tree, &args)
    }

    #[test]
    fn register_status_unregister_round_trip() {
        let tree = Tree::new();
        let config = tree.user(1001);

        let out = with_tree(&tree, "register", &["--launch-arg", "--fullscreen"]);
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        assert!(text.contains("app_id: "), "{text}");
        assert!(text.contains("game_id: "), "{text}");
        assert!(text.contains("restart_required: false"), "{text}");
        assert_eq!(artwork_files(&config), 5);

        let out = with_tree(&tree, "status", &["--launch-arg", "--fullscreen"]);
        assert!(out.status.success());
        assert!(String::from_utf8(out.stdout)
            .unwrap()
            .contains("registered"));

        let out = with_tree(&tree, "unregister", &[]);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(artwork_files(&config), 0);
    }

    #[test]
    fn steam_root_is_required() {
        let tree = Tree::new();
        let exe = tree.exe();
        let out = run(&tree, &["register", "--exe", exe.to_str().unwrap()]);
        assert_eq!(out.status.code(), Some(2));
        assert!(String::from_utf8(out.stderr)
            .unwrap()
            .contains("--steam-root"));
    }

    #[test]
    fn unknown_command_and_option_are_usage_errors() {
        let tree = Tree::new();
        assert_eq!(run(&tree, &["frobnicate"]).status.code(), Some(2));
        assert_eq!(
            with_tree(&tree, "status", &["--bogus"]).status.code(),
            Some(2)
        );
    }

    #[test]
    fn corrupt_vdf_exits_one_and_writes_nothing() {
        let tree = Tree::new();
        let config = tree.user(1001);
        fs::write(config.join("shortcuts.vdf"), b"junk").unwrap();
        let out = with_tree(&tree, "register", &[]);
        assert_eq!(out.status.code(), Some(1));
        assert_eq!(fs::read(config.join("shortcuts.vdf")).unwrap(), b"junk");
        assert!(!config.join("grid").exists());
    }
}
