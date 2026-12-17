//! Platform regression and cross-platform runtime resolution tests for `oot-launcher` (E5).

use std::fs;
#[cfg(windows)]
use std::io::Write;
use std::path::PathBuf;
#[cfg(any(unix, windows))]
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use std::process::Command;
#[cfg(windows)]
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use oot_contracts::LauncherPage;
#[cfg(any(target_os = "linux", windows))]
use oot_launcher::headless::HeadlessConfig;
use oot_launcher::headless::HeadlessError;

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new(prefix: &str) -> Self {
        let seq = NEXT.fetch_add(1, Ordering::Relaxed);
        #[cfg(windows)]
        let base = std::env::temp_dir();
        #[cfg(not(windows))]
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let dir = base.join(format!(
            "oot-headless-plat-{prefix}-{}-{}-{seq}",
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

#[cfg(target_os = "linux")]
mod linux_pr295_regressions {
    use super::*;
    use oot_contracts::continue_session::{
        Effect as SessionEffect, Event as SessionEvent, Exit as SessionExit, PullResult,
        SessionError, State as SessionState,
    };
    use oot_contracts::{LauncherPage, SaveSyncStatus};
    use oot_launcher::headless::{
        build_production_setup_service, execute_saves_effect, resolve_linux_layout_for_config,
        run_linux_session_push_blocking, HeadlessConfig, HeadlessError,
    };
    use oot_launcher::services::SetupServiceError;
    use oot_launcher::{AppEffect, AppEvent, Nav};
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn linux_patch_manifest_refuses_symlink_and_special_file() {
        let dir = TempDir::new("manifest-symlink");
        let extracted = dir.0.join("extracted");
        let git_dir = dir.0.join("git");
        let patch_dir = dir.0.join("patches");
        let staging = dir.0.join("staging");
        let out = dir.0.join("out");
        let cpm = dir.0.join("cpm");
        let work = dir.0.join("work");
        let bin = dir.0.join("bin");
        for d in [
            &extracted, &git_dir, &patch_dir, &staging, &out, &cpm, &work, &bin,
        ] {
            fs::create_dir_all(d).unwrap();
        }
        let real_manifest = dir.0.join("real.manifest");
        fs::write(
            &real_manifest,
            format!("pin={}\n", "16cba0845075868d211c63674156fa37401d852e"),
        )
        .unwrap();
        let link_manifest = dir.0.join("link.manifest");
        symlink(&real_manifest, &link_manifest).unwrap();

        let base_cfg = HeadlessConfig {
            production_setup: true,
            extracted_dir: Some(extracted),
            git_dir: Some(git_dir),
            patch_dir: Some(patch_dir),
            patch_manifest: Some(link_manifest),
            source_staging_root: Some(staging),
            output_root: Some(out),
            rx_cpm: Some(cpm),
            toolchain_work_dir: Some(work),
            tool_search_dirs: vec![bin],
            ..HeadlessConfig::default()
        };
        let err = build_production_setup_service(&base_cfg, None).unwrap_err();
        assert!(matches!(
            err,
            HeadlessError::Setup(SetupServiceError::InvalidConfig(_))
        ));

        // Directory or special file (e.g. /dev/null) is also refused before reading.
        let mut dev_cfg = base_cfg;
        dev_cfg.patch_manifest = Some(PathBuf::from("/dev/null"));
        let dev_err = build_production_setup_service(&dev_cfg, None).unwrap_err();
        assert!(matches!(
            dev_err,
            HeadlessError::Setup(SetupServiceError::InvalidConfig(_))
        ));
    }

    #[test]
    fn linux_restore_backup_stages_beside_user_dir_and_preserves_0700_mode() {
        let dir = TempDir::new("restore-0700");
        let data = dir.0.join("xdg-data");
        let state = dir.0.join("xdg-state");
        let custom_parent = dir.0.join("separate-mount/container");
        let custom_saves = custom_parent.join("saves");
        fs::create_dir_all(&custom_saves).unwrap();
        fs::write(custom_saves.join("slot1.sav"), b"golden-save").unwrap();

        let cfg = HeadlessConfig {
            data_home: Some(data.clone()),
            state_home: Some(state),
            user_dir: Some(custom_saves.clone()),
            ..HeadlessConfig::default()
        };
        let layout = resolve_linux_layout_for_config(&cfg).unwrap().unwrap();
        assert_eq!(layout.saves, custom_saves);

        execute_saves_effect(
            oot_contracts::SavesEffect::BackupSlot { slot_index: 0 },
            SaveSyncStatus::Synced,
            Some(&layout),
        )
        .unwrap();

        fs::write(custom_saves.join("slot1.sav"), b"corrupted").unwrap();
        execute_saves_effect(
            oot_contracts::SavesEffect::RestoreBackup { backup_index: 0 },
            SaveSyncStatus::Synced,
            Some(&layout),
        )
        .unwrap();

        assert_eq!(
            fs::read(custom_saves.join("slot1.sav")).unwrap(),
            b"golden-save"
        );
        let mode = fs::symlink_metadata(&custom_saves)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(
            mode, 0o700,
            "restored saves dir must preserve 0700 mode, got {mode:o}"
        );

        // Symlinked --user-dir is rejected cleanly with redacted Display.
        let link_saves = dir.0.join("symlink-saves");
        symlink(&custom_saves, &link_saves).unwrap();
        let bad_cfg = HeadlessConfig {
            data_home: Some(data),
            state_home: Some(dir.0.join("xdg-state-2")),
            user_dir: Some(link_saves),
            ..HeadlessConfig::default()
        };
        let err = resolve_linux_layout_for_config(&bad_cfg).unwrap_err();
        assert!(matches!(err, HeadlessError::Layout(_)));
        assert!(!err.to_string().contains('/'));
    }

    #[test]
    fn linux_session_push_retry_handles_push_effect_and_recovers_failed_push_state() {
        let dir = TempDir::new("session-push-retry");
        let data = dir.0.join("data");
        let state = dir.0.join("state");
        let cfg = HeadlessConfig {
            data_home: Some(data),
            state_home: Some(state.clone()),
            ..HeadlessConfig::default()
        };
        let layout = resolve_linux_layout_for_config(&cfg).unwrap().unwrap();
        layout.ensure_layout().unwrap();
        fs::write(layout.saves.join("slot1.sav"), b"post-exit-save").unwrap();

        let sess_state = oot_saves::RelaySessionState {
            pending_push: true,
            ..Default::default()
        };
        oot_saves::write_session_state_atomic(&layout.session_state, &sess_state).unwrap();

        // Walk an `App` into `SessionError::PushFailed`, press Confirm -> emits `SessionEffect::Push`.
        let about = oot_contracts::AboutSummary::new(
            "0.1.0",
            oot_contracts::CopyIdentity::new("0400486024DEC000", "v131072", "E0F3CCFA").unwrap(),
            oot_contracts::TargetProfile::new(
                oot_contracts::Architecture::X86_64,
                oot_contracts::TargetPlatform::Linux,
            )
            .unwrap(),
            oot_contracts::LicenseInfo::gpl_v3_default(),
        )
        .unwrap();
        let saves_vm =
            oot_contracts::SavesViewModel::new(Vec::new(), Vec::new(), SaveSyncStatus::PendingPush);
        let mut app =
            oot_launcher::App::new(oot_contracts::Settings::default(), saves_vm, about, true);

        let Some(AppEffect::Session(SessionEffect::Pull { operation: pull_op })) =
            app.press(Nav::Confirm)
        else {
            panic!("expected Pull");
        };
        let Some(AppEffect::Session(SessionEffect::Launch {
            operation: launch_op,
        })) = app.apply(AppEvent::Session(SessionEvent::PullCompleted {
            operation: pull_op,
            result: PullResult::Usable,
        }))
        else {
            panic!("expected Launch");
        };
        app.apply(AppEvent::Session(SessionEvent::LaunchCompleted {
            operation: launch_op,
        }));
        let Some(AppEffect::Session(SessionEffect::Push { operation: push_op })) =
            app.apply(AppEvent::Session(SessionEvent::Exited {
                operation: launch_op,
                outcome: SessionExit::Clean,
            }))
        else {
            panic!("expected Push");
        };
        app.apply(AppEvent::Session(SessionEvent::PushFailed {
            operation: push_op,
        }));
        assert_eq!(
            app.snapshot().session,
            SessionState::Failed {
                error: SessionError::PushFailed
            }
        );

        // Retrying Continue from PushFailed emits SessionEffect::Push (NOT Pull).
        let Some(AppEffect::Session(SessionEffect::Push {
            operation: retry_push_op,
        })) = app.press(Nav::Confirm)
        else {
            panic!("expected retry Push effect");
        };
        let outcome = run_linux_session_push_blocking(&layout, retry_push_op);
        assert_eq!(
            outcome.event,
            SessionEvent::PushCompleted {
                operation: retry_push_op
            }
        );
        assert_eq!(outcome.sync_status, SaveSyncStatus::OfflineDeferred);
        app.apply(AppEvent::Session(outcome.event));
        app.apply(AppEvent::SyncStatus(outcome.sync_status));
        assert_eq!(app.snapshot().session, SessionState::Idle);
        assert_eq!(
            app.snapshot().continue_card.sync_status,
            SaveSyncStatus::OfflineDeferred
        );
        assert_eq!(app.snapshot().page, LauncherPage::Continue);
    }

    #[test]
    fn saves_effects_detect_nested_saves_refresh_slots_and_enforce_atomic_restore_staging() {
        use oot_launcher::headless::{
            build_saves_view_model, execute_saves_effect, resolve_linux_layout_for_config,
            run_headless, HeadlessConfig,
        };
        use oot_launcher::read_latest_save_mtime_unix_secs;

        let dir = TempDir::new("nested-saves-slots");
        let data = dir.0.join("data");
        let state = dir.0.join("state");
        let backup_cfg = HeadlessConfig {
            auto_setup: true,
            data_home: Some(data),
            state_home: Some(state),
            ..HeadlessConfig::default()
        };
        let layout = resolve_linux_layout_for_config(&backup_cfg)
            .unwrap()
            .unwrap();
        layout.ensure_layout().unwrap();

        // 1. Nested save file with no top-level files in `layout.saves` is detected by mtime & slots.
        let nested_file = layout.saves.join("nand/user/save/0000/slot0.sav");
        std::fs::create_dir_all(nested_file.parent().unwrap()).unwrap();
        std::fs::write(&nested_file, b"nested-oot-save-bytes").unwrap();

        assert!(
            read_latest_save_mtime_unix_secs(&layout.saves)
                .unwrap()
                .is_some(),
            "nested save file must report mtime"
        );
        let initial_vm = build_saves_view_model(Some(&layout.saves), Some(&layout));
        assert_eq!(initial_vm.slots().len(), 1);
        assert!(!initial_vm.slots()[0].has_backup);
        assert!(initial_vm.backups().is_empty());

        // 2. BackupSlot refreshes `slots[0].has_backup` to `true` and populates `backups`.
        let backup_res = execute_saves_effect(
            oot_contracts::SavesEffect::BackupSlot { slot_index: 0 },
            SaveSyncStatus::Synced,
            Some(&layout),
        )
        .unwrap();
        assert_eq!(backup_res.slots.len(), 1);
        assert!(backup_res.slots[0].has_backup);
        assert_eq!(backup_res.backups.len(), 1);

        // 3. Remove `layout.saves` completely so startup `slots` is empty, then RestoreBackup via headless Nav!
        std::fs::remove_dir_all(&layout.saves).unwrap();
        let pre_restore_vm = build_saves_view_model(Some(&layout.saves), Some(&layout));
        assert!(pre_restore_vm.slots().is_empty());
        assert_eq!(pre_restore_vm.backups().len(), 1);

        // On ContinuePage: focus starts at Continue -> Down (Settings) -> Down (Saves) -> Confirm opens SavesPage.
        // With 0 slots and 1 backup, initial SavesFocus is Backup(0); Down moves to RestoreBackup, then two Confirms restore!
        let restored_outcome = run_headless(
            &backup_cfg,
            &[Nav::PagePrev, Nav::PagePrev, Nav::Confirm, Nav::Confirm],
        )
        .unwrap();
        assert_eq!(restored_outcome.snapshot.page, LauncherPage::Saves);
        assert_eq!(restored_outcome.snapshot.saves.slot_count, 1);
        assert_eq!(restored_outcome.snapshot.saves.selected_slot, Some(0));
        assert_eq!(restored_outcome.snapshot.saves.backup_count, 1);
        assert_eq!(restored_outcome.snapshot.saves.selected_backup, Some(0));
        assert_eq!(
            std::fs::read(&nested_file).unwrap(),
            b"nested-oot-save-bytes"
        );
        let saves_mode = std::fs::symlink_metadata(&layout.saves)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(saves_mode, 0o700);
    }
}

#[cfg(all(unix, not(any(target_os = "android", target_os = "ios"))))]
fn output_retrying_etxtbsy(cmd: &mut Command) -> std::process::Output {
    for attempt in 0..20 {
        match cmd.output() {
            Ok(out) => return out,
            Err(err) if err.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 19 => {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(err) => panic!("failed to execute command: {err}"),
        }
    }
    unreachable!("loop returns on success or final error")
}

#[cfg(all(unix, not(any(target_os = "android", target_os = "ios"))))]
#[test]
fn launcher_delegates_to_sibling_ui_when_graphical_and_honors_headless_flag() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{SystemTime, UNIX_EPOCH};

    let tmp_base =
        std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
    let scratch = tmp_base.join(format!(
        "oot-e2e-gui-exec-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let bin_dir = scratch.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();

    let copied_launcher = bin_dir.join("oot-universal");
    std::fs::copy(env!("CARGO_BIN_EXE_oot-launcher"), &copied_launcher).unwrap();
    std::fs::set_permissions(&copied_launcher, std::fs::Permissions::from_mode(0o755)).unwrap();

    let marker = scratch.join("delegated.txt");
    let sibling_ui = bin_dir.join("oot-launcher-ui");
    let script = format!(
        "#!/bin/sh\nprintf 'ui-args:%s\\n' \"$*\" > '{}'\nexit 0\n",
        marker.display()
    );
    std::fs::write(&sibling_ui, &script).unwrap();
    std::fs::set_permissions(&sibling_ui, std::fs::Permissions::from_mode(0o755)).unwrap();

    // 1. Wayland graphical session with no arguments -> opens GUI (`ui-args:`) per 2026-12-15 owner ruling.
    let mut no_arg_cmd = Command::new(&copied_launcher);
    no_arg_cmd
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env_remove("DISPLAY")
        .env_remove("OOT_NO_GUI");
    let no_arg_out = output_retrying_etxtbsy(&mut no_arg_cmd);
    assert!(no_arg_out.status.success(), "{no_arg_out:?}");
    assert_eq!(std::fs::read_to_string(&marker).unwrap().trim(), "ui-args:");

    // 2. X11 `DISPLAY` graphical session with `--game-mode` -> execs sibling `oot-launcher-ui` forwarding args.
    let _ = std::fs::remove_file(&marker);
    let mut x11_cmd = Command::new(&copied_launcher);
    x11_cmd
        .arg("--game-mode")
        .env_remove("WAYLAND_DISPLAY")
        .env("DISPLAY", ":0")
        .env_remove("OOT_NO_GUI");
    let x11_out = output_retrying_etxtbsy(&mut x11_cmd);
    assert!(x11_out.status.success(), "{x11_out:?}");
    assert_eq!(
        std::fs::read_to_string(&marker).unwrap().trim(),
        "ui-args:--game-mode"
    );

    // 3. Passing `--headless` suppresses delegation even when `WAYLAND_DISPLAY` is set.
    let _ = std::fs::remove_file(&marker);
    let mut headless_cmd = Command::new(&copied_launcher);
    headless_cmd
        .args(["--headless", "--game-mode"])
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env_remove("OOT_NO_GUI");
    let headless_out = output_retrying_etxtbsy(&mut headless_cmd);
    assert!(headless_out.status.success(), "{headless_out:?}");
    assert!(!marker.exists(), "--headless must not exec oot-launcher-ui");

    // 4a. Setting `OOT_NO_GUI=1` stays in-process on all desktop Unix targets (including macOS).
    let mut no_gui_cmd = Command::new(&copied_launcher);
    no_gui_cmd
        .arg("--game-mode")
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env("OOT_NO_GUI", "1");
    let no_gui_out = output_retrying_etxtbsy(&mut no_gui_cmd);
    assert!(no_gui_out.status.success(), "{no_gui_out:?}");
    assert!(
        !marker.exists(),
        "OOT_NO_GUI=1 must not exec oot-launcher-ui"
    );

    // 4b. On non-macOS Unix (Wayland/X11), unsetting both `WAYLAND_DISPLAY` and `DISPLAY` stays in-process.
    #[cfg(not(target_os = "macos"))]
    {
        let mut no_disp_cmd = Command::new(&copied_launcher);
        no_disp_cmd
            .arg("--game-mode")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env_remove("OOT_NO_GUI");
        let no_disp = output_retrying_etxtbsy(&mut no_disp_cmd);
        assert!(no_disp.status.success(), "{no_disp:?}");
        assert!(!marker.exists(), "no display must not exec oot-launcher-ui");
    }

    // 5. Non-executable sibling stays in-process.
    std::fs::set_permissions(&sibling_ui, std::fs::Permissions::from_mode(0o644)).unwrap();
    let mut non_exec_cmd = Command::new(&copied_launcher);
    non_exec_cmd
        .arg("--game-mode")
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env_remove("OOT_NO_GUI");
    let non_exec = output_retrying_etxtbsy(&mut non_exec_cmd);
    assert!(non_exec.status.success(), "{non_exec:?}");
    assert!(!marker.exists(), "non-executable sibling must not exec");

    // 6. Symlink sibling stays in-process.
    std::fs::remove_file(&sibling_ui).unwrap();
    let real_target = scratch.join("real-ui");
    std::fs::write(&real_target, &script).unwrap();
    std::fs::set_permissions(&real_target, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::os::unix::fs::symlink(&real_target, &sibling_ui).unwrap();
    let mut sym_cmd = Command::new(&copied_launcher);
    sym_cmd
        .arg("--game-mode")
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env_remove("OOT_NO_GUI");
    let sym_out = output_retrying_etxtbsy(&mut sym_cmd);
    assert!(sym_out.status.success(), "{sym_out:?}");
    assert!(!marker.exists(), "symlink sibling must not exec");

    // 7. Missing sibling stays in-process.
    std::fs::remove_file(&sibling_ui).unwrap();
    let mut missing_cmd = Command::new(&copied_launcher);
    missing_cmd
        .arg("--game-mode")
        .env("WAYLAND_DISPLAY", "wayland-0")
        .env_remove("OOT_NO_GUI");
    let missing_out = output_retrying_etxtbsy(&mut missing_cmd);
    assert!(missing_out.status.success(), "{missing_out:?}");
    assert!(!marker.exists());

    let _ = std::fs::remove_dir_all(&scratch);
}

#[cfg(target_os = "linux")]
#[test]
fn udmabuf_helpers_attach_hint_only_on_non_ready_failures() {
    use oot_launcher::headless::{
        enrich_session_error_with_udmabuf, udmabuf_remediation_for_session_failure,
    };
    use oot_platform_support::linux_udmabuf::UdmabufStatus;
    use oot_session::ExitClass;

    assert!(udmabuf_remediation_for_session_failure(
        false,
        Some(ExitClass::Clean),
        UdmabufStatus::DeviceMissing
    )
    .is_none());

    assert!(udmabuf_remediation_for_session_failure(
        true,
        Some(ExitClass::Code(1)),
        UdmabufStatus::Ready { size_limit_mb: 64 }
    )
    .is_none());

    let hint = udmabuf_remediation_for_session_failure(
        false,
        Some(ExitClass::Code(1)),
        UdmabufStatus::DeviceMissing,
    )
    .expect("non-zero exit on non-Ready host yields udmabuf hint");
    assert!(hint.contains("modprobe udmabuf"));

    let enriched = enrich_session_error_with_udmabuf(
        Some("runtime launch failed".to_owned()),
        UdmabufStatus::PermissionDenied,
    )
    .unwrap();
    assert!(enriched.contains("usermod -aG kvm"));
}

#[test]
fn cli_production_and_synthetic_setup_flags_parse_and_validate() {
    use oot_launcher::headless::{parse_args, run_headless};

    let dir = TempDir::new("cli-prod-flags");
    let nup = dir.0.join("copy.nup");
    let source = dir.0.join("source-staging");
    let build_root = dir.0.join("build-root");

    let parsed = parse_args(
        [
            "--production-setup",
            "--nup",
            nup.to_str().unwrap(),
            "--source",
            source.to_str().unwrap(),
            "--build-root",
            build_root.to_str().unwrap(),
            "--prepare-shaders",
            "--grant-toolchain-consent",
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .unwrap();
    assert!(parsed.production_setup);
    assert!(!parsed.synthetic_setup);
    assert_eq!(parsed.setup_nup.as_deref(), Some(nup.as_path()));
    assert_eq!(
        parsed.source_staging_root.as_deref(),
        Some(source.as_path())
    );
    assert_eq!(parsed.output_root.as_deref(), Some(build_root.as_path()));
    assert!(parsed.prepare_shaders);
    assert!(parsed.grant_toolchain_consent);
    assert!(!parsed.should_delegate_to_gui());

    let conflict = parse_args(
        ["--production-setup", "--synthetic-setup"]
            .into_iter()
            .map(str::to_owned),
    )
    .unwrap_err();
    assert!(matches!(conflict, HeadlessError::Usage(_)));

    let syn_cfg = parse_args(
        [
            "--synthetic-setup",
            "--auto-setup",
            "--nup",
            nup.to_str().unwrap(),
        ]
        .into_iter()
        .map(str::to_owned),
    )
    .unwrap();
    assert!(syn_cfg.synthetic_setup);
    assert!(!syn_cfg.should_delegate_to_gui());
    let syn_outcome = run_headless(&syn_cfg, &[]).unwrap();
    assert!(syn_outcome.snapshot.generation_verified);
    assert_eq!(syn_outcome.snapshot.page, LauncherPage::Continue);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_saves_effect_reports_status_and_import_legacy_saves_handles_missing_and_nonempty() {
    let dir = TempDir::new("linux-saves-wave2b");
    let data = dir.0.join("data");
    let state = dir.0.join("state");
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&state).unwrap();

    // 1. --import-legacy-saves fails cleanly when no legacy `relink` folder exists.
    let missing_err = oot_launcher::headless::run_headless(
        &HeadlessConfig {
            import_legacy_saves: true,
            data_home: Some(data.clone()),
            state_home: Some(state.clone()),
            ..HeadlessConfig::default()
        },
        &[],
    )
    .unwrap_err();
    assert!(matches!(missing_err, HeadlessError::Layout(_)));

    // 2. --import-legacy-saves refuses to overwrite non-empty launcher saves.
    let legacy = data.join("relink");
    let saves = data.join("oot-universal/saves");
    fs::create_dir_all(&legacy).unwrap();
    fs::create_dir_all(&saves).unwrap();
    fs::write(legacy.join("slot1.sav"), b"legacy-save").unwrap();
    fs::write(saves.join("slot1.sav"), b"existing-save").unwrap();

    let nonempty_err = oot_launcher::headless::run_headless(
        &HeadlessConfig {
            import_legacy_saves: true,
            data_home: Some(data.clone()),
            state_home: Some(state.clone()),
            ..HeadlessConfig::default()
        },
        &[],
    )
    .unwrap_err();
    assert!(matches!(nonempty_err, HeadlessError::Layout(_)));
    assert_eq!(fs::read(saves.join("slot1.sav")).unwrap(), b"existing-save");

    // 3. AppEffect::Saves reports save-root / backup / sync status in render_state and CLI stdout.
    let out_state = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
        .arg("--verified")
        .arg("--print-state")
        .arg("--data-home")
        .arg(&data)
        .arg("--state-home")
        .arg(&state)
        .args([
            "--nav", "PagePrev", "--nav", "PagePrev", "--nav", "Confirm", "--nav", "Confirm",
        ])
        .output()
        .unwrap();
    assert!(
        out_state.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out_state.stderr)
    );
    let state_stdout = String::from_utf8_lossy(&out_state.stdout);
    assert!(
        state_stdout.contains("saves.slot_count=1"),
        "{state_stdout}"
    );
    assert!(
        state_stdout.contains("saves.backup_count=1"),
        "{state_stdout}"
    );
    assert!(
        state_stdout.contains("saves.sync_status=Synced"),
        "{state_stdout}"
    );
    assert!(
        state_stdout.contains("saves_action=backup:1"),
        "{state_stdout}"
    );

    // Without --print-state, CLI still reports `saves_action=...`.
    let out_no_state = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
        .arg("--verified")
        .arg("--data-home")
        .arg(&data)
        .arg("--state-home")
        .arg(&state)
        .args([
            "--nav", "PagePrev", "--nav", "PagePrev", "--nav", "Confirm", "--nav", "Confirm",
        ])
        .output()
        .unwrap();
    assert!(out_no_state.status.success());
    let no_state_stdout = String::from_utf8_lossy(&out_no_state.stdout);
    assert!(
        no_state_stdout.contains("saves_action=backup:1"),
        "{no_state_stdout}"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_production_setup_with_prepare_shaders_runs_hook_and_fails_closed() {
    use oot_build_probe::relink_source::{FileHash, PatchEntry, PatchManifest};
    use oot_build_probe::toolchain::ToolchainSpec;
    use oot_contracts::setup_progress::SetupState;
    use oot_copy::nup::crc32_ieee;
    use oot_launcher::headless::run_headless_with_production_setup;
    use oot_launcher::services::ProductionSetupConfig;
    use sha2::{Digest, Sha256};
    use std::os::unix::fs::PermissionsExt;

    const PROGRAM: u64 = 0x0400_4860_24de_c000;
    const VERSION: u32 = 131_072;
    const BUILD: [u8; 4] = [0xe0, 0xf3, 0xcc, 0xfa];
    const HEADER: usize = 0x80;
    const TOC_HEADER: usize = 0x30;
    const TITLE: usize = 0x40;
    const DIR: usize = 24;
    const FILE: usize = 80;
    const TABLE: &[u8] = b"ResourceSizeTable.Product.111.Nin_Ounce_NVN2.rsizetable.zs";
    const REQUIRED_ASSET: &str = "Pack/sub/data.bin";

    fn put32(bytes: &mut [u8], at: usize, value: u32) {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    fn put64(bytes: &mut [u8], at: usize, value: u64) {
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    }
    fn sha_hex(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }
    fn raw_zstd_frame(payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(9 + payload.len());
        out.extend_from_slice(&0xFD2F_B528_u32.to_le_bytes());
        out.push(0x20);
        out.push(payload.len() as u8);
        let block_hdr = ((payload.len() as u32) << 3) | 1;
        out.extend_from_slice(&block_hdr.to_le_bytes()[..3]);
        out.extend_from_slice(payload);
        out
    }
    fn npdm() -> Vec<u8> {
        let mut bytes = vec![0; 0x200];
        bytes[..4].copy_from_slice(b"META");
        put32(&mut bytes, 0x70, 0x80);
        put32(&mut bytes, 0x74, 0x40);
        put32(&mut bytes, 0x78, 0xc0);
        put32(&mut bytes, 0x7c, 0x80);
        bytes[0x80..0x84].copy_from_slice(b"ACI0");
        put64(&mut bytes, 0x90, PROGRAM);
        bytes
    }
    fn nso(build: [u8; 4], extra: u8) -> Vec<u8> {
        let mut bytes = vec![extra; 256];
        bytes[..4].copy_from_slice(b"NSO0");
        bytes[0x40..0x44].copy_from_slice(&build);
        bytes
    }
    fn restbl(names: &[(&[u8], u32)]) -> Vec<u8> {
        let mut out = b"RESTBL".to_vec();
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&64u32.to_le_bytes());
        let crc = [(crc32_ieee(b"authored/crc.bin"), 4096u32)];
        out.extend_from_slice(&(crc.len() as u32).to_le_bytes());
        out.extend_from_slice(&(names.len() as u32).to_le_bytes());
        for (c, s) in crc {
            out.extend_from_slice(&c.to_le_bytes());
            out.extend_from_slice(&s.to_le_bytes());
        }
        for &(name, size) in names {
            let mut slot = vec![0u8; 64];
            slot[..name.len()].copy_from_slice(name);
            out.extend_from_slice(&slot);
            out.extend_from_slice(&size.to_le_bytes());
        }
        out
    }
    fn assemble_nup() -> Vec<u8> {
        let table_bytes = raw_zstd_frame(&restbl(&[(REQUIRED_ASSET.as_bytes(), 128)]));
        let dirs: [(&[u8], Vec<u32>); 7] = [
            (b"root", vec![1, 2]),
            (b"exefs", vec![7, 8, 9]),
            (b"romfs", vec![3, 5]),
            (b"System", vec![4]),
            (b"Resource", vec![10]),
            (b"Pack", vec![6]),
            (b"sub", vec![11]),
        ];
        let files: [(&[u8], Vec<u8>); 5] = [
            (b"main", nso(BUILD, 0x11)),
            (b"main.npdm", npdm()),
            (b"sdk", nso([1, 2, 3, 4], 0x22)),
            (TABLE, table_bytes),
            (b"data.bin", b"authored-data".to_vec()),
        ];
        let mut names = Vec::new();
        let mut dir_names = Vec::new();
        for (n, _) in &dirs {
            dir_names.push((names.len(), n.len()));
            names.extend_from_slice(n);
        }
        let mut file_names = Vec::new();
        for (n, _) in &files {
            file_names.push((names.len(), n.len()));
            names.extend_from_slice(n);
        }
        let children: Vec<u32> = dirs.iter().flat_map(|(_, c)| c.iter().copied()).collect();
        let dirs_at = TOC_HEADER + TITLE;
        let files_at = dirs_at + dirs.len() * DIR;
        let children_at = files_at + files.len() * FILE;
        let names_at = children_at + children.len() * 4;
        let toc_size = names_at + names.len();
        let blob = (HEADER + toc_size).next_multiple_of(16);
        let mut bytes = vec![0; blob];
        let mut extents = Vec::new();
        for (_, data) in &files {
            let at = bytes.len().next_multiple_of(16);
            bytes.resize(at, 0);
            extents.push((at as u64, data.len() as u64));
            bytes.extend_from_slice(data);
        }
        bytes[..4].copy_from_slice(b"NUP\x01");
        put64(&mut bytes, 8, HEADER as u64);
        put64(&mut bytes, 16, toc_size as u64);
        put64(&mut bytes, 0x38, blob as u64);
        let total_len = bytes.len() as u64;
        put64(&mut bytes, 0x40, total_len);
        let toc = HEADER;
        bytes[toc..toc + 4].copy_from_slice(b"TOC\x01");
        put32(&mut bytes, toc + 4, 1);
        put64(&mut bytes, toc + 8, dirs.len() as u64);
        put64(&mut bytes, toc + 16, files.len() as u64);
        put64(&mut bytes, toc + 24, names_at as u64);
        put64(&mut bytes, toc + 32, names.len() as u64);
        let title = toc + TOC_HEADER;
        put64(&mut bytes, title, PROGRAM);
        put32(&mut bytes, title + 8, 0);
        put32(&mut bytes, title + 12, 1);
        put32(&mut bytes, title + 16, 2);
        put32(&mut bytes, title + 20, VERSION);
        let mut first = 0u32;
        for (i, (_, ch)) in dirs.iter().enumerate() {
            let off = toc + dirs_at + i * DIR;
            let (no, nl) = dir_names[i];
            put32(&mut bytes, off, no as u32);
            put32(&mut bytes, off + 4, nl as u32);
            put32(&mut bytes, off + 8, first);
            put32(&mut bytes, off + 12, ch.len() as u32);
            first += ch.len() as u32;
        }
        for (i, &c) in children.iter().enumerate() {
            put32(&mut bytes, toc + children_at + i * 4, c);
        }
        bytes[toc + names_at..toc + names_at + names.len()].copy_from_slice(&names);
        for (i, (_, data)) in files.iter().enumerate() {
            let off = toc + files_at + i * FILE;
            let (no, nl) = file_names[i];
            let (offset, size) = extents[i];
            let digest: [u8; 32] = Sha256::digest(data).into();
            put32(&mut bytes, off, no as u32);
            put32(&mut bytes, off + 4, nl as u32);
            put64(&mut bytes, off + 8, size);
            put64(&mut bytes, off + 16, offset);
            put64(&mut bytes, off + 24, size);
            bytes[off + 32..off + 64].copy_from_slice(&digest);
            bytes[off + 64] = 0;
        }
        let digest = Sha256::digest(&bytes[HEADER..HEADER + toc_size]);
        bytes[0x18..0x38].copy_from_slice(&digest);
        bytes
    }
    fn write_exec(path: &std::path::Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    fn git(dir: &std::path::Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .args([
                "-c",
                "core.autocrlf=false",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    let root = TempDir::new("prod-shader-e2e");
    let base = &root.0;
    let nup_path = base.join("copy.nup");
    fs::write(&nup_path, assemble_nup()).unwrap();

    let repo = base.join("repo");
    fs::create_dir_all(repo.join("nx2")).unwrap();
    git(&repo, &["init", "-q"]);
    let before = "# donor\nV=1\n";
    let after = "# donor\nV=2\n";
    let patch_text = "diff --git a/nx2/make_game.py b/nx2/make_game.py\n--- a/nx2/make_game.py\n+++ b/nx2/make_game.py\n@@ -1,2 +1,2 @@\n # donor\n-V=1\n+V=2\n";
    fs::write(repo.join("nx2/make_game.py"), before).unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "pin"]);
    let pin = git(&repo, &["rev-parse", "HEAD"]);
    let patch_dir = base.join("patches");
    fs::create_dir_all(&patch_dir).unwrap();
    fs::write(patch_dir.join("0001.patch"), patch_text).unwrap();
    let manifest = PatchManifest {
        pin,
        patches: vec![PatchEntry {
            name: "0001.patch".to_owned(),
            sha256: sha_hex(patch_text.as_bytes()),
            before: vec![FileHash {
                path: "nx2/make_game.py".to_owned(),
                sha256: sha_hex(before.as_bytes()),
            }],
            after: vec![FileHash {
                path: "nx2/make_game.py".to_owned(),
                sha256: sha_hex(after.as_bytes()),
            }],
        }],
    };

    let bin_dir = base.join("bin");
    let clang_body = "case \"$1\" in --version) echo 'clang version 22.1.8';; -dumpmachine) echo x86_64-unknown-linux-gnu;; *) exit 3;; esac";
    write_exec(&bin_dir.join("clang"), clang_body);
    write_exec(&bin_dir.join("clang++"), clang_body);
    write_exec(&bin_dir.join("ld.lld"), "echo 'LLD 22.1.8'");
    write_exec(
        &bin_dir.join("pkg-config"),
        "case \"$2\" in sdl2) echo 2.32.74;; *) echo 60.26.103;; esac",
    );
    write_exec(&bin_dir.join("df"), "echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\necho 'fake 999999999 1 80000000 1% /fake'");

    fn host_tool(name: &str) -> PathBuf {
        let path_var = std::env::var_os("PATH").expect("PATH must be set");
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return candidate;
            }
        }
        panic!("required host POSIX utility `{name}` not found on PATH");
    }
    fn elf_so(salt: u8) -> Vec<u8> {
        let kinds: &[u32] = &[1, 2];
        let table_end = 64 + 56 * kinds.len();
        let total = table_end + 16;
        let mut bytes = vec![0_u8; total];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes[4] = 2;
        bytes[5] = 1;
        bytes[6] = 1;
        bytes[16..18].copy_from_slice(&3_u16.to_le_bytes());
        bytes[18..20].copy_from_slice(&62_u16.to_le_bytes());
        bytes[20..24].copy_from_slice(&1_u32.to_le_bytes());
        bytes[32..40].copy_from_slice(&64_u64.to_le_bytes());
        bytes[52..54].copy_from_slice(&64_u16.to_le_bytes());
        bytes[54..56].copy_from_slice(&56_u16.to_le_bytes());
        bytes[56..58].copy_from_slice(&(kinds.len() as u16).to_le_bytes());
        for (index, kind) in kinds.iter().enumerate() {
            let at = 64 + 56 * index;
            bytes[at..at + 4].copy_from_slice(&kind.to_le_bytes());
            bytes[at + 32..at + 40].copy_from_slice(&(total as u64).to_le_bytes());
            bytes[at + 40..at + 48].copy_from_slice(&(total as u64).to_le_bytes());
        }
        bytes[total - 1] = salt;
        bytes
    }

    let relink_src = base.join("fake-relink");
    fs::copy(host_tool("true"), &relink_src).unwrap();
    fs::set_permissions(&relink_src, fs::Permissions::from_mode(0o755)).unwrap();
    let image_src = base.join("fake-image.bin");
    fs::write(&image_src, b"image-payload").unwrap();
    let vk_src = base.join("fake-relink_vk.so");
    fs::write(&vk_src, elf_so(2)).unwrap();

    write_exec(
        &bin_dir.join("python3"),
        &format!(
            "if [ \"${{1:-}}\" = \"-I\" ] && [ \"${{2:-}}\" = \"-c\" ]; then\n\
             echo 'python 3 14'\n\
             shift 3\n\
             for m in \"$@\"; do\n\
               if [ \"$m\" = \"unicorn\" ]; then echo \"missing $m\"; else echo \"ok $m\"; fi\n\
             done\n\
             exit 0\n\
             fi\n\
             out=\"\"\n\
             while [ $# -gt 0 ]; do case \"$1\" in --out) out=\"$2\"; shift 2;; *) shift;; esac; done\n\
             '{}' -p \"$out/romfs\"\n\
             '{}' '{}' \"$out/relink\"\n\
             '{}' 0755 \"$out/relink\"\n\
             '{}' '{}' \"$out/relink_vk.so\"\n\
             '{}' '{}' \"$out/image.bin\"\n\
             echo '@@done'\n",
            host_tool("mkdir").display(),
            host_tool("cp").display(),
            relink_src.display(),
            host_tool("chmod").display(),
            host_tool("cp").display(),
            vk_src.display(),
            host_tool("cp").display(),
            image_src.display(),
        ),
    );

    let rx_cpm = base.join("rx_cpm");
    for rel in [
        "vk/include/vulkan/vulkan.h",
        "sp/include/spirv/unified1/spirv.h",
        "vma/include/vk_mem_alloc.h",
    ] {
        let hp = rx_cpm.join(rel);
        fs::create_dir_all(hp.parent().unwrap()).unwrap();
        fs::write(hp, "").unwrap();
    }
    let work_dir = base.join("work");
    fs::create_dir_all(&work_dir).unwrap();
    let cpuinfo = base.join("cpuinfo");
    fs::write(&cpuinfo, "flags : fpu sse4_2 avx avx2 bmi2\n").unwrap();
    let mut tc = ToolchainSpec::new(vec![bin_dir], rx_cpm, work_dir);
    tc.cpuinfo_path = cpuinfo;

    let output_root = base.join("build-root");
    let data = base.join("data");
    let state = base.join("state");
    fs::create_dir_all(&data).unwrap();
    fs::create_dir_all(&state).unwrap();

    let prod_cfg = ProductionSetupConfig::new(
        base.join("extracted"),
        tc,
        repo.join(".git"),
        manifest,
        patch_dir,
        base.join("source-staging"),
        output_root.clone(),
    );

    // 1. Happy path with --prepare-shaders runs RuntimeShaderPrepHook and verifies generation.
    let ok_cfg = HeadlessConfig {
        auto_setup: true,
        production_setup: true,
        prepare_shaders: true,
        setup_nup: Some(nup_path.clone()),
        data_home: Some(data.clone()),
        state_home: Some(state.clone()),
        ..HeadlessConfig::default()
    };
    let ok = run_headless_with_production_setup(&ok_cfg, &[], prod_cfg.clone()).unwrap();
    assert!(
        ok.snapshot.generation_verified,
        "setup failed: {:?}",
        ok.snapshot.setup_view
    );
    assert_eq!(ok.snapshot.page, LauncherPage::Continue);
    // RuntimeShaderPrepHook creates `<generation>/cache` when invoked.
    let gen_dir = fs::read_dir(&output_root)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.is_dir())
        .expect("verified generation directory");
    assert!(
        gen_dir.join("cache").is_dir(),
        "RuntimeShaderPrepHook must have created <generation>/cache"
    );

    // 2. Failing --prepare-shaders hook fails closed and preserves prior published generation.
    let prior_gen = output_root.join("generation-prior");
    fs::create_dir_all(&prior_gen).unwrap();
    fs::write(prior_gen.join("sentinel.txt"), b"keep-me").unwrap();
    fs::copy(host_tool("false"), &relink_src).unwrap();
    fs::set_permissions(&relink_src, fs::Permissions::from_mode(0o755)).unwrap();

    // Remove previously built generation so a fresh generation is built and then fails shader prep.
    for entry in fs::read_dir(&output_root).unwrap() {
        let p = entry.unwrap().path();
        if p != prior_gen {
            let _ = fs::remove_dir_all(&p);
        }
    }

    let fail_out = run_headless_with_production_setup(&ok_cfg, &[], prod_cfg).unwrap();
    assert!(!fail_out.snapshot.generation_verified);
    assert!(matches!(fail_out.snapshot.setup, SetupState::Failed { .. }));
    assert_eq!(
        fs::read(prior_gen.join("sentinel.txt")).unwrap(),
        b"keep-me"
    );
    let remaining: Vec<_> = fs::read_dir(&output_root)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(
        remaining.len(),
        1,
        "failed generation must be cleaned up: {remaining:?}"
    );
}

#[test]
fn cross_platform_continue_without_runtime_and_windows_path_redaction_behave_consistently() {
    use oot_launcher::headless::redact_host_paths;

    #[cfg(any(target_os = "linux", windows))]
    {
        use oot_launcher::headless::run_headless;

        let dir = TempDir::new("xplat-missing-runtime");
        let data = dir.0.join("data");
        let state = dir.0.join("state");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&state).unwrap();

        let err = run_headless(
            &HeadlessConfig {
                verified: true,
                trigger_continue: true,
                data_home: Some(data),
                state_home: Some(state),
                runtime: None,
                ..HeadlessConfig::default()
            },
            &[],
        )
        .unwrap_err();
        assert!(matches!(err, HeadlessError::MissingRuntimePath));
    }

    for sample in [
        r"save step failed: C:\Users\ExamplePlayer\AppData\Roaming\OOT-Universal\saves\slot1.sav",
        r"I/O error: \\fileserver\share\OOT-Universal\state\save.lock",
    ] {
        let redacted = redact_host_paths(sample);
        assert!(!redacted.contains("ExamplePlayer"), "{redacted}");
        assert!(!redacted.contains("fileserver"), "{redacted}");
        assert!(!redacted.contains('\\'), "{redacted}");
    }
}

#[cfg(windows)]
mod windows_e2e {
    use super::*;
    use oot_contracts::continue_session::{
        ContinueSession, Effect as SessionEffect, Event as SessionEvent,
    };
    use oot_contracts::SaveSyncStatus;
    use oot_launcher::headless::{
        build_saves_view_model, execute_saves_effect, init_settings_service,
        prepare_windows_session_invocation, resolve_user_dir_for_config,
        resolve_windows_layout_for_config, run_windows_session_push_blocking,
    };
    use oot_launcher::services::SettingsStore;

    /// Writes a minimal `.cmd` fake runtime script on Windows for CLI Continue tests.
    fn write_windows_fake_runtime(path: &std::path::Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("@echo off\r\n{body}\r\n")).unwrap();
    }

    #[test]
    fn windows_layout_settings_store_saves_effects_and_push_retry_round_trip() {
        let dir = TempDir::new("win-layout-saves");
        let data = dir.0.join("LocalData");
        let cfg_home = dir.0.join("LocalCfg");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&cfg_home).unwrap();

        // 1. `--data-home` without `--state-home` defaults state_dir to `<data_home>\OOT-Universal\state`.
        let cfg = HeadlessConfig {
            config_home: Some(cfg_home.clone()),
            data_home: Some(data.clone()),
            ..HeadlessConfig::default()
        };
        let layout = resolve_windows_layout_for_config(&cfg)
            .expect("resolve windows layout")
            .expect("layout present");
        assert_eq!(layout.saves, data.join(r"OOT-Universal\saves"));
        assert_eq!(layout.backups, data.join(r"OOT-Universal\save-backups"));
        assert_eq!(layout.state_dir, data.join(r"OOT-Universal\state"));

        let user_dir = resolve_user_dir_for_config(&cfg, Some(&layout));
        assert_eq!(user_dir.as_deref(), Some(layout.saves.as_path()));

        // 2. `init_settings_service` uses `SettingsStore::WindowsLocalAppData(Some(cfg_home))`.
        let mut settings_svc = init_settings_service(&cfg, user_dir.as_deref())
            .expect("init settings")
            .expect("settings service active");
        assert!(matches!(
            settings_svc.store(),
            SettingsStore::WindowsLocalAppData(Some(_))
        ));
        settings_svc
            .apply(oot_contracts::Settings::default())
            .expect("persist settings");
        assert!(cfg_home.join(r"OOT-Universal\settings.json").is_file());

        // 3. Nested save backup, non-reparse directory restore, RetrySync, and push retry.
        layout.ensure_layout().unwrap();
        let nested = layout.saves.join(r"nand\user\save\slot1.sav");
        fs::create_dir_all(nested.parent().unwrap()).unwrap();
        fs::write(&nested, b"ocarina-win-v1").unwrap();

        let vm_before = build_saves_view_model(Some(&layout.saves), Some(&layout));
        assert_eq!(vm_before.slots().len(), 1);
        assert!(!vm_before.slots()[0].has_backup);

        let backup_res = execute_saves_effect(
            oot_contracts::SavesEffect::BackupSlot { slot_index: 0 },
            SaveSyncStatus::Synced,
            Some(&layout),
        )
        .unwrap();
        assert_eq!(backup_res.summary, "backup:1");
        assert_eq!(backup_res.backups.len(), 1);

        fs::write(&nested, b"corrupted-win-v2").unwrap();
        let restore_res = execute_saves_effect(
            oot_contracts::SavesEffect::RestoreBackup { backup_index: 0 },
            SaveSyncStatus::Synced,
            Some(&layout),
        )
        .unwrap();
        assert_eq!(restore_res.summary, "restore:1");
        assert_eq!(fs::read(&nested).unwrap(), b"ocarina-win-v1");

        oot_saves::write_session_state_atomic(
            &layout.session_state,
            &oot_saves::RelaySessionState {
                pending_push: true,
                ..Default::default()
            },
        )
        .unwrap();
        let retry_res = execute_saves_effect(
            oot_contracts::SavesEffect::RetrySync,
            SaveSyncStatus::PendingPush,
            Some(&layout),
        )
        .unwrap();
        assert_eq!(retry_res.sync_status, SaveSyncStatus::OfflineDeferred);

        let Some(SessionEffect::Pull { operation: op }) = ContinueSession::new().start().ok()
        else {
            panic!("expected Pull operation id");
        };
        let push_out = run_windows_session_push_blocking(&layout, op);
        assert_eq!(
            push_out.event,
            SessionEvent::PushCompleted { operation: op }
        );
        assert_eq!(push_out.sync_status, SaveSyncStatus::OfflineDeferred);

        let game_gen = dir.0.join("game");
        fs::create_dir_all(game_gen.join("bin")).unwrap();
        let binned_exe = game_gen.join(r"bin\relink-game.exe");
        fs::write(&binned_exe, b"MZ-fake-relink-game").unwrap();
        let resolved_exe = oot_launcher::headless::resolve_generation_runtime_executable(&game_gen);
        assert_eq!(resolved_exe, binned_exe);
        let inv = prepare_windows_session_invocation(
            &resolved_exe,
            &layout,
            Some(&settings_svc),
            &oot_contracts::Settings::default(),
        )
        .unwrap();
        assert_eq!(inv.executable, binned_exe);
    }

    #[test]
    fn windows_cli_continue_sanitizes_fossilize_env_and_delivers_settings() {
        let dir = TempDir::new("win-cli-continue");
        let data = dir.0.join("DataHome");
        let state = dir.0.join("StateHome");
        let cfg_home = dir.0.join("ConfigHome");
        let game = dir.0.join("game");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&state).unwrap();
        fs::create_dir_all(&cfg_home).unwrap();
        fs::create_dir_all(game.join("romfs")).unwrap();

        let runtime = game.join("fake-runtime.cmd");
        write_windows_fake_runtime(
            &runtime,
            ">env_seen.txt echo %ENABLE_VK_LAYER_VALVE_steam_fossilize_1%:%STEAM_DISABLE_SHADER_PRECACHE%:%HOS_FPS_CAP%:%RELINK_NO_UPDATE_CHECK%\r\nexit /b 0",
        );

        let script = "Menu\nDown\nDown\nDown\nDown\nConfirm\nDown\nDown\nConfirm\n";
        let mut child = Command::new(env!("CARGO_BIN_EXE_oot-launcher"))
            .env("SteamAppId", "12345")
            .env("ENABLE_VK_LAYER_VALVE_steam_fossilize_1", "1")
            .arg("--verified")
            .arg("--stdin")
            .arg("--continue")
            .arg("--print-state")
            .arg("--config-home")
            .arg(&cfg_home)
            .arg("--data-home")
            .arg(&data)
            .arg("--state-home")
            .arg(&state)
            .arg("--runtime")
            .arg(&runtime)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(script.as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("session_report.exit=Clean"), "{stdout}");
        assert!(
            stdout.contains("continue_card.sync_status=OfflineDeferred"),
            "{stdout}"
        );
        assert_eq!(
            fs::read_to_string(game.join("env_seen.txt"))
                .unwrap()
                .trim(),
            "0:1:30:1"
        );
        assert!(cfg_home.join(r"OOT-Universal\settings.json").is_file());
    }
}

#[test]
fn cross_platform_windows_generation_runtime_resolver_prioritizes_relink_game_exe_and_fails_closed()
{
    use oot_launcher::headless::{
        resolve_generation_runtime_executable, resolve_windows_game_executable,
        resolve_windows_generation_runtime_executable,
    };
    use std::io::ErrorKind;

    let dir = TempDir::new("win-gen-exe");
    let gen_dir = dir.0.join("generation-01");
    fs::create_dir_all(gen_dir.join("bin")).unwrap();

    // Missing all candidates: raw resolver returns NotFound; runtime helper defaults to `relink-game.exe`.
    assert_eq!(
        resolve_windows_game_executable(&gen_dir)
            .unwrap_err()
            .kind(),
        ErrorKind::NotFound
    );
    assert_eq!(
        resolve_windows_generation_runtime_executable(&gen_dir),
        gen_dir.join("relink-game.exe")
    );

    let direct = gen_dir.join("relink-game.exe");
    let in_bin = gen_dir.join("bin").join("relink-game.exe");
    let legacy = gen_dir.join("relink.exe");
    fs::write(&direct, b"MZ-direct").unwrap();
    fs::write(&in_bin, b"MZ-in-bin").unwrap();
    fs::write(&legacy, b"MZ-legacy").unwrap();

    // 1. `<gen>/relink-game.exe` has top priority.
    assert_eq!(
        resolve_windows_generation_runtime_executable(&gen_dir),
        direct
    );

    // 2. `<gen>/bin/relink-game.exe` is second priority.
    fs::remove_file(&direct).unwrap();
    assert_eq!(
        resolve_windows_generation_runtime_executable(&gen_dir),
        in_bin
    );

    // 3. `<gen>/relink.exe` is third priority.
    fs::remove_file(&in_bin).unwrap();
    assert_eq!(
        resolve_windows_generation_runtime_executable(&gen_dir),
        legacy
    );

    // 4. Platform-dispatched `resolve_generation_runtime_executable` returns `relink` on Linux/other,
    // `relink-game` (fallback when no macOS binary is present) on macOS, and the resolved Windows executable on Windows.
    #[cfg(not(any(windows, target_os = "macos", target_os = "android", target_os = "ios")))]
    assert_eq!(
        resolve_generation_runtime_executable(&gen_dir),
        gen_dir.join("relink")
    );
    #[cfg(target_os = "macos")]
    assert_eq!(
        resolve_generation_runtime_executable(&gen_dir),
        gen_dir.join("relink-game")
    );
    #[cfg(target_os = "android")]
    assert_eq!(
        resolve_generation_runtime_executable(&gen_dir),
        gen_dir.join("librelink_game.so")
    );
    #[cfg(target_os = "ios")]
    assert_eq!(
        resolve_generation_runtime_executable(&gen_dir),
        gen_dir.join("OOT-Universal")
    );
    #[cfg(windows)]
    assert_eq!(resolve_generation_runtime_executable(&gen_dir), legacy);

    // 5. Poisoned symlink in `bin/relink-game.exe` must NOT fall through to `relink.exe`;
    // `resolve_windows_generation_runtime_executable` defaults back to `<gen>/relink-game.exe`.
    #[cfg(unix)]
    {
        let outside = dir.0.join("outside.exe");
        fs::write(&outside, b"MZ-outside").unwrap();
        std::os::unix::fs::symlink(&outside, &in_bin).unwrap();
        assert_eq!(
            resolve_windows_game_executable(&gen_dir)
                .unwrap_err()
                .kind(),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            resolve_windows_generation_runtime_executable(&gen_dir),
            direct
        );
    }
}
