//! Integration tests for `SetupService`, `SyntheticSetupService`, and `FilePicker` (E4).

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use oot_contracts::setup_progress::{CopyRefusalReason, SetupStage, SetupState};
use oot_contracts::{
    AboutSummary, Architecture, CopyIdentity, LauncherPage, LicenseInfo, SaveSyncStatus,
    SavesViewModel, Settings, TargetPlatform, TargetProfile, ToolchainConsent,
};
use oot_launcher::file_picker::{
    FilePicker, FilePickerEffect, FilePickerError, PickerEntryKind, PickerLimits,
};
use oot_launcher::services::{
    SetupRequest, SetupService, SetupServiceError, SyntheticScenario, SyntheticSetupService,
};
use oot_launcher::{App, AppEffect, AppEvent, Nav};

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "oot-setup-svc-{prefix}-{}-{}-{seq}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy_identity() -> CopyIdentity {
    CopyIdentity::new("0400486024DEC000", "v131072", "E0F3CCFA").unwrap()
}

fn unverified_app() -> App {
    let target = TargetProfile::new(Architecture::X86_64, TargetPlatform::Linux).unwrap();
    let about = AboutSummary::new(
        "0.1.0",
        copy_identity(),
        target,
        LicenseInfo::gpl_v3_default(),
    )
    .unwrap();
    let saves = SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::Synced);
    App::new(Settings::default(), saves, about, false)
}

#[test]
fn synthetic_setup_service_drives_app_to_ready_and_unlocks_continue() {
    let mut app = unverified_app();
    let Some(AppEffect::StartSetup { attempt }) = app.start() else {
        panic!("expected initial StartSetup");
    };

    let mut svc = SyntheticSetupService::new();
    let mut updates = Vec::new();
    let outcome = svc
        .run_setup(
            &SetupRequest::synthetic(attempt, ToolchainConsent::NotRequired),
            &mut |u| updates.push(u),
        )
        .unwrap();

    assert!(outcome.generation_verified);
    assert!(!updates.is_empty());
    for update in &updates {
        if let Some(ev) = update.event {
            app.apply(AppEvent::Setup(ev));
        }
        app.apply(AppEvent::SetupProgress {
            attempt,
            progress_per_mille: update.progress_per_mille,
        });
    }

    let snap = app.snapshot();
    assert!(snap.generation_verified);
    assert_eq!(snap.page, LauncherPage::Continue);
    assert!(matches!(snap.setup, SetupState::Ready { .. }));
    assert_eq!(snap.setup_view.progress_per_mille, 1000);
}

#[test]
fn synthetic_setup_service_surfaces_refusal_reasons_and_allows_retry() {
    let mut app = unverified_app();
    let Some(AppEffect::StartSetup { attempt }) = app.start() else {
        panic!("expected StartSetup");
    };

    let mut svc = SyntheticSetupService::with_scenario(SyntheticScenario::CopyRejected(
        CopyRefusalReason::WrongBuild,
    ));
    let outcome = svc
        .run_setup(
            &SetupRequest::synthetic(attempt, ToolchainConsent::Granted),
            &mut |_| {},
        )
        .unwrap();
    assert!(!outcome.generation_verified);
    for ev in outcome.events {
        app.apply(AppEvent::Setup(ev));
    }

    let snap = app.snapshot();
    assert!(!snap.generation_verified);
    assert_eq!(snap.page, LauncherPage::Setup);
    assert_eq!(
        snap.setup_view.refusal_reason,
        Some(CopyRefusalReason::WrongBuild)
    );
    assert!(snap.setup_view.refusal_message.is_some());

    // Retry with succeeding scenario.
    let Some(AppEffect::StartSetup { attempt: retry }) = app.press(Nav::Confirm) else {
        panic!("expected retry StartSetup");
    };
    assert_ne!(attempt, retry);
    svc.set_scenario(SyntheticScenario::Succeed);
    let outcome = svc
        .run_setup(
            &SetupRequest::synthetic(retry, ToolchainConsent::Granted),
            &mut |_| {},
        )
        .unwrap();
    for ev in outcome.events {
        app.apply(AppEvent::Setup(ev));
    }
    assert!(app.snapshot().generation_verified);
    assert_eq!(app.snapshot().page, LauncherPage::Continue);
}

#[test]
fn synthetic_setup_service_requires_toolchain_consent_when_pending_or_declined() {
    let app = unverified_app();
    let attempt = app.snapshot().setup_attempt;
    let mut svc = SyntheticSetupService::new();

    for consent in [ToolchainConsent::Pending, ToolchainConsent::Declined] {
        let err = svc
            .run_setup(&SetupRequest::synthetic(attempt, consent), &mut |_| {})
            .unwrap_err();
        assert_eq!(err, SetupServiceError::ToolchainConsentRequired);
    }

    let ok = svc
        .run_setup(
            &SetupRequest::synthetic(attempt, ToolchainConsent::Granted),
            &mut |_| {},
        )
        .unwrap();
    assert!(ok.generation_verified);
}

#[test]
fn synthetic_setup_service_verifies_authored_copy_fixture_directory() {
    const MANIFEST: &[u8] = b"oot-synthetic-fixture-v1\n";
    const PAYLOAD: &[u8] = &[0x4f, 0x4f, 0x54, 0x00, 0x01, 0x7f, 0x80, 0xff];

    let dir = TempDir::new("fixture");
    let valid_dir = dir.0.join("valid");
    fs::create_dir_all(valid_dir.join("fixture")).unwrap();
    fs::write(valid_dir.join("fixture/manifest.bin"), MANIFEST).unwrap();
    fs::write(valid_dir.join("fixture/payload.bin"), PAYLOAD).unwrap();

    let app = unverified_app();
    let attempt = app.snapshot().setup_attempt;
    let mut svc = SyntheticSetupService::new();
    let ok = svc
        .run_setup(
            &SetupRequest::with_fixture(
                attempt,
                copy_identity(),
                valid_dir,
                ToolchainConsent::NotRequired,
            ),
            &mut |_| {},
        )
        .unwrap();
    assert!(ok.generation_verified);

    // Damaged bytes produce CopyRejected(Damaged).
    let bad_dir = dir.0.join("damaged");
    fs::create_dir_all(bad_dir.join("fixture")).unwrap();
    fs::write(bad_dir.join("fixture/manifest.bin"), b"corrupt").unwrap();
    fs::write(bad_dir.join("fixture/payload.bin"), PAYLOAD).unwrap();

    let rejected = svc
        .run_setup(
            &SetupRequest::with_fixture(
                attempt,
                copy_identity(),
                bad_dir,
                ToolchainConsent::NotRequired,
            ),
            &mut |_| {},
        )
        .unwrap();
    assert!(!rejected.generation_verified);
    assert!(matches!(
        rejected.events.as_slice(),
        [oot_contracts::setup_progress::SetupEvent::Failed {
            failure: oot_contracts::setup_progress::SetupFailure::CopyRejected {
                reason: CopyRefusalReason::Damaged
            },
            ..
        }]
    ));
}

#[test]
fn synthetic_setup_service_handles_cancellation_and_build_failure() {
    let app = unverified_app();
    let attempt = app.snapshot().setup_attempt;
    let mut svc = SyntheticSetupService::with_scenario(SyntheticScenario::BuildFailed);
    let failed = svc
        .run_setup(
            &SetupRequest::synthetic(attempt, ToolchainConsent::NotRequired),
            &mut |_| {},
        )
        .unwrap();
    assert!(!failed.generation_verified);
    assert_eq!(failed.events.len(), 2);

    svc.set_scenario(SyntheticScenario::Cancelled(SetupStage::SyntheticBuild));
    let cancelled = svc
        .run_setup(
            &SetupRequest::synthetic(attempt, ToolchainConsent::NotRequired),
            &mut |_| {},
        )
        .unwrap();
    assert!(!cancelled.generation_verified);
}

#[test]
fn file_picker_bounds_entries_and_navigates_without_walking_subdirs() {
    let dir = TempDir::new("picker-bound");
    let sub = dir.0.join("sub");
    fs::create_dir_all(&sub).unwrap();
    for i in 0..5 {
        fs::write(dir.0.join(format!("file-{i}.nup")), b"x").unwrap();
        fs::write(sub.join(format!("nested-{i}.nup")), b"y").unwrap();
    }

    // Bounded entry count caps entries read from a single directory without walking subdirs.
    let limits = PickerLimits::new(3).unwrap();
    let bounded = FilePicker::open(&dir.0, limits).unwrap();
    assert_eq!(bounded.entries().len(), 3);
    assert!(bounded.truncated());
    assert!(bounded.at_root());

    // With sufficient limit, directory is sorted first and nested files are only read upon entry.
    let mut picker = FilePicker::open(&dir.0, PickerLimits::default()).unwrap();
    assert!(!picker.truncated());
    assert_eq!(picker.entries()[0].kind, PickerEntryKind::Directory);
    assert_eq!(picker.entries()[0].name, "sub");
    assert_eq!(picker.entries().len(), 6);

    // Confirm on "sub" enters the subdirectory.
    assert_eq!(
        picker.press(Nav::Confirm).unwrap(),
        Some(FilePickerEffect::EnteredDirectory)
    );
    assert!(!picker.at_root());
    assert_eq!(picker.entries().len(), 5);
    assert!(picker
        .entries()
        .iter()
        .all(|e| e.name.starts_with("nested-")));

    // Select a file inside subdir.
    let selected = picker.press(Nav::Confirm).unwrap();
    assert!(matches!(selected, Some(FilePickerEffect::SelectedFile(_))));

    // Back returns to root; another Back cancels without escaping root.
    assert_eq!(
        picker.press(Nav::Back).unwrap(),
        Some(FilePickerEffect::EnteredDirectory)
    );
    assert!(picker.at_root());
    assert_eq!(
        picker.press(Nav::Back).unwrap(),
        Some(FilePickerEffect::Cancelled)
    );

    // Traversal names are refused.
    assert_eq!(
        picker.enter_child("..").unwrap_err(),
        FilePickerError::PathEscape
    );
    assert_eq!(
        picker.select_file("../outside.nup").unwrap_err(),
        FilePickerError::PathEscape
    );
}

#[cfg(unix)]
#[test]
fn file_picker_refuses_symlink_escapes() {
    use std::os::unix::fs::symlink;

    let root = TempDir::new("picker-root");
    let outside = TempDir::new("picker-outside");
    let secret_file = outside.0.join("secret.nup");
    fs::write(&secret_file, b"secret").unwrap();
    let outside_dir = outside.0.join("dir");
    fs::create_dir_all(&outside_dir).unwrap();

    fs::write(root.0.join("good.nup"), b"ok").unwrap();
    symlink(&secret_file, root.0.join("escape-file.nup")).unwrap();
    symlink(&outside_dir, root.0.join("escape-dir")).unwrap();
    symlink(&outside.0, root.0.join("root-link")).unwrap();

    // Symlink root itself is refused.
    assert_eq!(
        FilePicker::open(root.0.join("root-link"), PickerLimits::default()).unwrap_err(),
        FilePickerError::SymlinkEscape
    );

    let picker = FilePicker::open(&root.0, PickerLimits::default()).unwrap();
    assert_eq!(picker.skipped_symlinks(), 3);
    assert_eq!(picker.entries().len(), 1);
    assert_eq!(picker.entries()[0].name, "good.nup");

    let mut picker = picker;
    assert_eq!(
        picker.enter_child("escape-dir").unwrap_err(),
        FilePickerError::SymlinkEscape
    );
    assert_eq!(
        picker.select_file("escape-file.nup").unwrap_err(),
        FilePickerError::SymlinkEscape
    );
    let good = picker.select_file("good.nup").unwrap();
    assert_eq!(good.file_name().unwrap(), "good.nup");

    // Drive-relative / stream colons are refused.
    assert_eq!(
        picker.select_file("C:secret.nup").unwrap_err(),
        FilePickerError::PathEscape
    );
}

#[cfg(unix)]
#[test]
fn file_picker_bounds_symlink_flood_and_preserves_state_on_unreadable_dir() {
    use std::os::unix::fs::{symlink, PermissionsExt};

    let root = TempDir::new("picker-flood");
    let target = root.0.join("target.nup");
    fs::write(&target, b"ok").unwrap();
    for i in 0..20 {
        symlink(&target, root.0.join(format!("link-{i:02}.nup"))).unwrap();
    }

    // max_entries = 3 -> raw scan cap is 12, so a flood of 20 symlinks stops and marks truncated.
    let picker = FilePicker::open(&root.0, PickerLimits::new(3).unwrap()).unwrap();
    assert!(picker.truncated());
    assert!(picker.skipped_symlinks() <= 12);

    // Unreadable child directory leaves picker state intact without current_dir desync.
    let nav_root = TempDir::new("picker-unreadable");
    fs::write(nav_root.0.join("keep.nup"), b"keep").unwrap();
    let locked = nav_root.0.join("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();

    struct RestorePerms(PathBuf);
    impl Drop for RestorePerms {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        }
    }
    let _restore = RestorePerms(locked.clone());

    let mut nav_picker = FilePicker::open(&nav_root.0, PickerLimits::default()).unwrap();
    let before = nav_picker.clone();
    // Only assert PermissionDenied when OS enforces mode 000 (non-root).
    if fs::read_dir(&locked).is_err() {
        let err = nav_picker.enter_child("locked").unwrap_err();
        assert!(matches!(err, FilePickerError::Io(_)));
        assert_eq!(nav_picker, before);
        assert!(nav_picker.at_root());
    }
}
