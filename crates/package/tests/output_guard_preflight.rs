// SPDX-License-Identifier: GPL-3.0-only
//! Integration tests for Wave 21.4 (`#433`): `output_guard` wired into `oot-package`.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use oot_package::{verify_package_output_destination, PackageError};
use oot_platform_support::output_guard::{
    require_empty_decoy_tree, OutputGuard, OutputGuardError, OutputGuardOs, SyncedFolder,
};

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "oot-pkg-outguard-{label}-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git_outside(_args: &[&str]) -> Option<(bool, String, String)> {
    Some((
        false,
        String::new(),
        "fatal: not a git repository".to_owned(),
    ))
}

fn git_inside(_args: &[&str]) -> Option<(bool, String, String)> {
    Some((true, "true\n".to_owned(), String::new()))
}

#[test]
fn package_output_guard_accepts_safe_staging_paths_across_platforms() {
    let mut run = git_outside;
    for (os, path) in [
        (OutputGuardOs::Linux, "/var/builds/linux-app"),
        (OutputGuardOs::Windows, r"C:\Builds\oot-win-release"),
        (
            OutputGuardOs::Macos,
            "/Applications/Staging/OOT-Universal.app",
        ),
        (OutputGuardOs::Android, "/var/builds/android-bundle"),
    ] {
        let guard = OutputGuard::new(os, None, None, None, vec![]);
        let res = verify_package_output_destination(Path::new(path), &guard, &mut run);
        assert!(res.is_ok(), "expected {path} to pass for {os:?}: {res:?}");
    }
}

#[test]
fn package_output_guard_rejects_git_synced_game_data_and_ci() {
    let env: HashMap<String, String> = [
        ("HOME", "/home/dev"),
        ("OneDrive", "/home/dev/OneDrive"),
        ("CI", "true"),
        ("RUNNER_TEMP", "/var/ci-runner"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect();

    let guard = OutputGuard::from_lookup(
        OutputGuardOs::Linux,
        Some(PathBuf::from("/var/ci-runner/game")),
        Some(PathBuf::from("/var/ci-runner/data")),
        vec![SyncedFolder {
            name: "CustomCloud".to_owned(),
            path: PathBuf::from("/var/ci-runner/cloud"),
        }],
        |k| env.get(k).cloned(),
    );

    let mut run_outside = git_outside;
    let mut run_inside = git_inside;

    // Inside git work tree.
    let err = verify_package_output_destination(
        Path::new("/var/ci-runner/repo-out"),
        &guard,
        &mut run_inside,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        PackageError::UnsafeOutputDestination(OutputGuardError::InsideGitRepository { .. })
    ));

    // Inside .git metadata directory.
    let err_dotgit = verify_package_output_destination(
        Path::new("/var/ci-runner/.git/pkg"),
        &guard,
        &mut run_outside,
    )
    .unwrap_err();
    assert!(matches!(
        err_dotgit,
        PackageError::UnsafeOutputDestination(OutputGuardError::InsideGitRepository { .. })
    ));

    // Outside RUNNER_TEMP in CI.
    let err_ci =
        verify_package_output_destination(Path::new("/opt/release"), &guard, &mut run_outside)
            .unwrap_err();
    assert!(matches!(
        err_ci,
        PackageError::UnsafeOutputDestination(OutputGuardError::CiOutsideRunnerTemp { .. })
    ));

    // Inside game folder, data root, and custom synced folder.
    assert!(matches!(
        verify_package_output_destination(
            Path::new("/var/ci-runner/game/pkg"),
            &guard,
            &mut run_outside
        ),
        Err(PackageError::UnsafeOutputDestination(
            OutputGuardError::InsideGameFolder { .. }
        ))
    ));
    assert!(matches!(
        verify_package_output_destination(
            Path::new("/var/ci-runner/data/pkg"),
            &guard,
            &mut run_outside
        ),
        Err(PackageError::UnsafeOutputDestination(
            OutputGuardError::InsideDataRoot { .. }
        ))
    ));
    assert!(matches!(
        verify_package_output_destination(
            Path::new("/var/ci-runner/cloud/pkg"),
            &guard,
            &mut run_outside
        ),
        Err(PackageError::UnsafeOutputDestination(
            OutputGuardError::InsideSyncedFolder { .. }
        ))
    ));
}

#[test]
fn decoy_tree_helper_passes_empty_dirs_and_rejects_unexpected_files() {
    let dir = TempDir::new("decoy");
    let sub = dir.0.join("empty/sub");
    fs::create_dir_all(&sub).unwrap();
    assert!(require_empty_decoy_tree(&dir.0, None).is_ok());

    fs::write(sub.join("payload.bin"), b"data").unwrap();
    assert!(matches!(
        require_empty_decoy_tree(&dir.0, None),
        Err(OutputGuardError::NonEmptyDecoyTree { .. })
    ));
}
