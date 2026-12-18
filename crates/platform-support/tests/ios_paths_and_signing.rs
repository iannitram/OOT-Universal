// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
//! Integration tests for iOS container layout resolution, flat `.app` bundle verification,
//! and the 3-step Apple signing/re-sign runner state machine (`U11`, `M10`, `M17`, `R28`).
//!
//! These tests exercise host-side invariants and deterministic fake command runners.
//! Physical iPhone/iPad UIKit sandbox URL wiring and live `devicectl` install remain gated
//! on `M17` hardware verification.

#[cfg(not(target_os = "macos"))]
use oot_platform_support::apple_signing::SystemSigningCommandRunner;
use oot_platform_support::apple_signing::{
    run_ios_signing_and_install, scrub_signing_diagnostics, AppleSigningFailureKind,
    IosResignRequest, SigningCommandOutput, SigningCommandRequest, SigningCommandRunner,
    SigningRetryStep, SigningRunnerError,
};
use oot_platform_support::macos_paths::{
    resolve_ios_container_layout, verify_ios_app_bundle_dir, verify_ios_app_bundle_entries,
    MacosPathError, MacosReleaseEntry, MacosReleaseVerifyError, IOS_OPTIONAL_BUNDLE_FILES,
    IOS_REQUIRED_BUNDLE_FILES,
};
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        #[cfg(windows)]
        let base = std::env::temp_dir();
        #[cfg(not(windows))]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let path = base.join(format!("oot-ios-test-{label}-{nanos}-{id}"));
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct FakeSigningRunner {
    responses: VecDeque<Result<SigningCommandOutput, SigningRunnerError>>,
    recorded: Vec<SigningCommandRequest>,
}

impl FakeSigningRunner {
    fn new(responses: Vec<Result<SigningCommandOutput, SigningRunnerError>>) -> Self {
        Self {
            responses: responses.into(),
            recorded: Vec::new(),
        }
    }
}

impl SigningCommandRunner for FakeSigningRunner {
    fn run(
        &mut self,
        req: &SigningCommandRequest,
    ) -> Result<SigningCommandOutput, SigningRunnerError> {
        self.recorded.push(req.clone());
        self.responses
            .pop_front()
            .expect("fake runner exhausted before signing loop finished")
    }
}

fn ok_out() -> Result<SigningCommandOutput, SigningRunnerError> {
    Ok(SigningCommandOutput {
        exit_code: 0,
        stdout: "ok".to_owned(),
        stderr: String::new(),
        timed_out: false,
    })
}

fn err_out(stderr: &str) -> Result<SigningCommandOutput, SigningRunnerError> {
    Ok(SigningCommandOutput {
        exit_code: 1,
        stdout: String::new(),
        stderr: stderr.to_owned(),
        timed_out: false,
    })
}

#[test]
fn resolve_ios_container_layout_valid_and_optional_app_group() {
    let dir = TempDir::new("layout-valid");
    let container = dir.path().join("AppContainer");
    let group = dir.path().join("AppGroup");
    fs::create_dir_all(&container).unwrap();
    fs::create_dir_all(&group).unwrap();

    let layout = resolve_ios_container_layout(&container, Some(&group)).unwrap();
    assert_eq!(layout.app_container, container);
    assert_eq!(layout.documents, container.join("Documents"));
    assert_eq!(
        layout.app_support,
        container
            .join("Library")
            .join("Application Support")
            .join("OOT-Universal")
    );
    assert_eq!(layout.saves, layout.app_support.join("saves"));
    assert_eq!(layout.backups, layout.app_support.join("save-backups"));
    assert_eq!(layout.settings_dir, layout.app_support);
    assert_eq!(
        layout.settings_file(),
        layout.app_support.join("settings.json")
    );
    assert_eq!(
        layout.metal_cache,
        container
            .join("Library")
            .join("Caches")
            .join("OOT-Universal")
            .join("metal-shader-cache")
    );
    assert_eq!(layout.builds, layout.app_support.join("builds"));
    assert_eq!(layout.lock_file, layout.app_support.join("save.lock"));
    assert_eq!(
        layout.session_state,
        layout.app_support.join("relay-session.json")
    );
    assert_eq!(layout.app_group_root, Some(group));

    let without_group = resolve_ios_container_layout(&container, None).unwrap();
    assert!(without_group.app_group_root.is_none());
}

#[test]
fn resolve_ios_container_layout_rejects_relative_traversal_and_redacts_paths() {
    let rel = Path::new("relative/ios/container");
    let err = resolve_ios_container_layout(rel, None).unwrap_err();
    assert!(matches!(err, MacosPathError::RelativeHome(_)));
    let msg = err.to_string();
    assert!(
        !msg.contains("relative/ios/container"),
        "M10 violation: error leaked raw path: {msg}"
    );

    let dir = TempDir::new("layout-traversal");
    let traversal = dir.path().join("a").join("..").join("b");
    let err = resolve_ios_container_layout(&traversal, None).unwrap_err();
    assert!(matches!(err, MacosPathError::Traversal(_)));
    assert!(!err.to_string().contains(&dir.path().display().to_string()));

    let bad_group = Path::new("relative/group");
    let err = resolve_ios_container_layout(dir.path(), Some(bad_group)).unwrap_err();
    assert!(matches!(err, MacosPathError::RelativeHome(_)));
}

#[cfg(unix)]
#[test]
fn resolve_ios_container_layout_refuses_symlinks_with_path_free_error() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new("layout-symlink");
    let real = dir.path().join("real-container");
    let link = dir.path().join("symlink-container");
    fs::create_dir_all(&real).unwrap();
    symlink(&real, &link).unwrap();

    let err = resolve_ios_container_layout(&link, None).unwrap_err();
    assert!(matches!(err, MacosPathError::SymlinkAncestor(_)));
    assert!(
        !err.to_string().contains("symlink-container"),
        "M10 violation: symlink error leaked raw path: {err}"
    );

    // Also reject a symlinked `saves` child inside a real container.
    let container = dir.path().join("real-app");
    let app_support = container
        .join("Library")
        .join("Application Support")
        .join("OOT-Universal");
    let decoy = dir.path().join("decoy-saves");
    fs::create_dir_all(&app_support).unwrap();
    fs::create_dir_all(&decoy).unwrap();
    symlink(&decoy, app_support.join("saves")).unwrap();

    let err = resolve_ios_container_layout(&container, None).unwrap_err();
    assert!(matches!(err, MacosPathError::SymlinkAncestor(_)));
    assert!(!err.to_string().contains("real-app"));
}

#[test]
fn verify_ios_app_bundle_entries_accepts_required_and_optional_files() {
    let mut entries: Vec<MacosReleaseEntry> = IOS_REQUIRED_BUNDLE_FILES
        .iter()
        .map(|f| MacosReleaseEntry::regular_file(*f, 128))
        .collect();
    for opt in IOS_OPTIONAL_BUNDLE_FILES {
        entries.push(MacosReleaseEntry::regular_file(opt, 64));
    }

    let report = verify_ios_app_bundle_entries(&entries).unwrap();
    assert_eq!(
        report.verified_files.len(),
        IOS_REQUIRED_BUNDLE_FILES.len() + IOS_OPTIONAL_BUNDLE_FILES.len()
    );
    assert!(report.total_bytes > 0);
}

#[test]
fn verify_ios_app_bundle_entries_rejects_r28_contraband_symlinks_and_collisions() {
    let base: Vec<MacosReleaseEntry> = IOS_REQUIRED_BUNDLE_FILES
        .iter()
        .map(|f| MacosReleaseEntry::regular_file(*f, 64))
        .collect();

    for forbidden in [
        "relink-game",
        "librelink_game.dylib",
        "relink_metal.dylib",
        "relink_vk.dylib",
        "prod.keys",
        "game.nsp",
        "oot.z64",
    ] {
        let mut entries = base.clone();
        entries.push(MacosReleaseEntry::regular_file(forbidden, 32));
        let err = verify_ios_app_bundle_entries(&entries).unwrap_err();
        assert!(
            matches!(err, MacosReleaseVerifyError::ForbiddenContraband(_)),
            "expected contraband rejection for {forbidden}, got {err:?}"
        );
    }

    let mut with_symlink = base.clone();
    with_symlink.push(MacosReleaseEntry::symlink("embedded.mobileprovision"));
    assert!(matches!(
        verify_ios_app_bundle_entries(&with_symlink),
        Err(MacosReleaseVerifyError::ForbiddenNonRegularEntry(_))
    ));

    let mut with_collision = base;
    with_collision.push(MacosReleaseEntry::regular_file("info.plist", 16));
    assert!(matches!(
        verify_ios_app_bundle_entries(&with_collision),
        Err(MacosReleaseVerifyError::CaseCollision { .. })
    ));
}

#[test]
fn verify_ios_app_bundle_dir_validates_on_disk_flat_bundle() {
    let dir = TempDir::new("bundle-dir");
    let app_dir = dir.path().join("OOT-Universal.app");
    fs::create_dir_all(&app_dir).unwrap();
    for file in IOS_REQUIRED_BUNDLE_FILES {
        fs::write(app_dir.join(file), b"payload-bytes").unwrap();
    }
    let report = verify_ios_app_bundle_dir(&app_dir).unwrap();
    assert_eq!(report.verified_files.len(), IOS_REQUIRED_BUNDLE_FILES.len());

    fs::write(app_dir.join("librelink_game.dylib"), b"prebuilt").unwrap();
    assert!(matches!(
        verify_ios_app_bundle_dir(&app_dir),
        Err(MacosReleaseVerifyError::ForbiddenContraband(_))
    ));
}

#[test]
fn run_ios_signing_and_install_succeeds_on_step1() {
    let dir = TempDir::new("sign-step1");
    let app = dir.path().join("OOT-Universal.app");
    fs::create_dir_all(&app).unwrap();
    let req = IosResignRequest {
        app_bundle_dir: app,
        base_bundle_id: "io.github.iannitram.oot-universal".to_owned(),
        team_id: "TEAM123456".to_owned(),
        device_udid: "00008120-0011223344556677".to_owned(),
        staged_mobileprovision: None,
        signing_identity: "Apple Development".to_owned(),
        timeout_secs: 60,
    };

    let mut runner = FakeSigningRunner::new(vec![ok_out(), ok_out()]);
    let report = run_ios_signing_and_install(&req, &mut runner).unwrap();
    assert!(report.installed);
    assert!(!report.profile_rolled_back);
    assert_eq!(
        report.final_bundle_id.as_deref(),
        Some("io.github.iannitram.oot-universal")
    );
    assert_eq!(report.attempts.len(), 1);
    assert_eq!(
        report.attempts[0].step,
        SigningRetryStep::Step1PrimaryWithMemoryEntitlement
    );
    assert_eq!(runner.recorded.len(), 2);
    assert_eq!(runner.recorded[0].program, "codesign");
    assert_eq!(runner.recorded[1].program, "xcrun");
}

#[test]
fn run_ios_signing_and_install_retries_step1_to_step2_to_step3() {
    let dir = TempDir::new("sign-3step");
    let app = dir.path().join("OOT-Universal.app");
    fs::create_dir_all(&app).unwrap();
    let req = IosResignRequest {
        app_bundle_dir: app,
        base_bundle_id: "io.github.iannitram.oot-universal".to_owned(),
        team_id: "TEAM123456".to_owned(),
        device_udid: "00008120-0011223344556677".to_owned(),
        staged_mobileprovision: None,
        signing_identity: "Apple Development".to_owned(),
        timeout_secs: 60,
    };

    let mut runner = FakeSigningRunner::new(vec![
        // Step 1 fails with bundle-ID collision -> advance to Step 2
        err_out(
            "Failed to register bundle identifier: The app identifier \"io.github.iannitram.oot-universal\" cannot be registered to your development team because it is not available. /Users/alice/secret user@example.com",
        ),
        // Step 2 fails with unsupported Increased Memory Limit -> advance to Step 3
        err_out(
            "Provisioning profile doesn't include the Increased Memory Limit capability for user@example.com token=supersecret",
        ),
        // Step 3 signs and installs cleanly
        ok_out(),
        ok_out(),
    ]);

    let report = run_ios_signing_and_install(&req, &mut runner).unwrap();
    assert!(report.installed);
    assert!(!report.profile_rolled_back);
    assert_eq!(
        report.final_bundle_id.as_deref(),
        Some("io.github.iannitram.oot-universal.TEAM123456")
    );
    assert_eq!(report.attempts.len(), 3);
    assert_eq!(
        report.attempts[0].step,
        SigningRetryStep::Step1PrimaryWithMemoryEntitlement
    );
    assert_eq!(
        report.attempts[1].step,
        SigningRetryStep::Step2TeamVariantWithMemoryEntitlement
    );
    assert_eq!(
        report.attempts[2].step,
        SigningRetryStep::Step3FallbackWithoutMemoryEntitlement
    );
    assert!(!report.attempts[2].request_increased_memory_limit);

    // M10: scrubbed diagnostics must not contain paths, emails, or credential tokens.
    let line0 = report.attempts[0]
        .diagnosis
        .as_ref()
        .and_then(|d| d.matched_line.as_deref())
        .unwrap();
    assert!(!line0.contains("/Users/alice"));
    assert!(!line0.contains("user@example.com"));
    let line1 = report.attempts[1]
        .diagnosis
        .as_ref()
        .and_then(|d| d.matched_line.as_deref())
        .unwrap();
    assert!(!line1.contains("user@example.com"));
    assert!(!line1.contains("supersecret"));
}

#[test]
fn run_ios_signing_and_install_aborts_and_rolls_back_staged_profile_on_9120_and_36607() {
    for (label, stderr, expected_kind) in [
        (
            "9120",
            "Maximum App ID limit reached (code=9120). Reset available 2026-12-24",
            AppleSigningFailureKind::FreeAccountAppIdLimit,
        ),
        (
            "36607",
            "Unable to install: error -36607 maximum number of installed apps",
            AppleSigningFailureKind::FreeAccountThreeAppLimit,
        ),
        (
            "locked",
            "The device is locked. Unlock your iPhone and try again.",
            AppleSigningFailureKind::LockedDevice,
        ),
    ] {
        let dir = TempDir::new(&format!("sign-rollback-{label}"));
        let app = dir.path().join("OOT-Universal.app");
        fs::create_dir_all(&app).unwrap();
        let staged_profile = app.join("embedded.mobileprovision");
        fs::write(&staged_profile, b"staged-profile-bytes").unwrap();

        let req = IosResignRequest {
            app_bundle_dir: app,
            base_bundle_id: "io.github.iannitram.oot-universal".to_owned(),
            team_id: "TEAM123456".to_owned(),
            device_udid: "00008120-0011223344556677".to_owned(),
            staged_mobileprovision: Some(staged_profile.clone()),
            signing_identity: "Apple Development".to_owned(),
            timeout_secs: 60,
        };

        let mut runner = FakeSigningRunner::new(vec![err_out(stderr)]);
        let report = run_ios_signing_and_install(&req, &mut runner).unwrap();
        assert!(!report.installed);
        assert!(report.profile_rolled_back);
        assert!(report.final_bundle_id.is_none());
        assert_eq!(report.attempts.len(), 1);
        assert_eq!(
            report.attempts[0].diagnosis.as_ref().unwrap().kind,
            expected_kind
        );
        assert!(
            !staged_profile.exists(),
            "staged .mobileprovision should be removed on AbortAndRollback"
        );
    }
}

#[test]
fn scrub_signing_diagnostics_redacts_paths_emails_and_secrets() {
    let scrubbed = scrub_signing_diagnostics(
        "codesign failed for /Users/dev/OOT-Universal.app account dev@apple.example password=hunter2 C:\\Users\\dev\\key",
    );
    assert!(!scrubbed.contains("/Users/dev"));
    assert!(!scrubbed.contains("dev@apple.example"));
    assert!(!scrubbed.contains("hunter2"));
    assert!(!scrubbed.contains("C:\\Users"));
    assert!(scrubbed.contains("<redacted-path>"));
    assert!(scrubbed.contains("<redacted-account>"));
    assert!(scrubbed.contains("<redacted-credential>"));
}

#[cfg(not(target_os = "macos"))]
#[test]
fn system_signing_runner_reports_unsupported_host_off_macos() {
    let mut runner = SystemSigningCommandRunner;
    let err = runner
        .run(&SigningCommandRequest {
            program: "codesign".to_owned(),
            args: vec!["--version".to_owned()],
            timeout: Duration::from_secs(5),
        })
        .unwrap_err();
    assert_eq!(err, SigningRunnerError::UnsupportedHost);
}
