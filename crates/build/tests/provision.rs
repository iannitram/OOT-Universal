#![cfg(target_os = "linux")]
//! On-device Linux toolchain provisioning planner and runner tests.
//! All tests use fake shell scripts in temporary directories; never runs real
//! `flatpak` or accesses the network.

use oot_build_probe::provision::{
    plan_provisioning, run_provisioning, ProvisionConsent, ProvisionError, ProvisionSpec,
    ProvisionStepKind,
};
use oot_build_probe::toolchain::{
    probe_toolchain, FfmpegSource, ToolchainFailure, ToolchainReport, ToolchainSpec,
    FLATPAK_LLVM_EXTENSION_REF, FLATPAK_SDK_REF, REQUIRED_PYTHON_MODULES,
};
use oot_build_probe::{CompilerIdentity, TargetTriple};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "oot-provision-test-{}-{}",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn write_script(path: &Path, body: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn base_spec(root: &Path) -> ProvisionSpec {
    let flatpak = root.join("bin/flatpak");
    let python = root.join("bin/python3");
    let mut spec = ProvisionSpec::new(
        flatpak,
        root.join("home"),
        root.join("data_home"),
        root.join("venv"),
        root.join("logs"),
    );
    spec.python = Some(python);
    spec.tool_path = vec![
        root.join("bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
    ];
    spec
}

#[test]
fn consent_must_be_granted_failing_closed_without_side_effects() {
    let temp = TempDir::new();
    let spec = base_spec(&temp.0);
    let plan = plan_provisioning(&spec, None).unwrap();
    assert!(!plan.is_empty());

    for consent in [
        ProvisionConsent::default(),
        ProvisionConsent::NotGranted,
        ProvisionConsent::Denied,
    ] {
        let err = run_provisioning(&spec, &plan, consent, None, || false).unwrap_err();
        assert_eq!(err, ProvisionError::ConsentRequired);
        assert!(
            !spec.log_dir.exists(),
            "log_dir must not be created without consent"
        );
        assert!(
            !spec.venv_dir.exists(),
            "venv_dir must not be created without consent"
        );
    }
}

#[test]
fn planner_skips_satisfied_steps_and_orders_missing_ones() {
    let temp = TempDir::new();
    let spec = base_spec(&temp.0);

    // Full plan when no probe result is supplied.
    let full = plan_provisioning(&spec, None).unwrap();
    assert_eq!(
        full.step_kinds(),
        vec![
            ProvisionStepKind::InstallFlatpakSdk,
            ProvisionStepKind::InstallFlatpakLlvmExtension,
            ProvisionStepKind::CreatePythonVenv,
            ProvisionStepKind::InstallPythonPackages,
        ]
    );

    // Ready toolchain -> empty plan.
    let ready_report = ToolchainReport {
        compiler: CompilerIdentity::new("clang version 22.1.8").unwrap(),
        target: TargetTriple::new("x86_64-unknown-linux-gnu").unwrap(),
        llvm_major: 22,
        python_version: (3, 14),
        unicorn_present: false,
        sdl2_version: "2.32.74".to_owned(),
        ffmpeg: FfmpegSource::PkgConfig,
        free_bytes: 80 * 1024 * 1024 * 1024,
    };
    let empty_plan = plan_provisioning(&spec, Some(&Ok(ready_report))).unwrap();
    assert!(empty_plan.is_empty());

    // Probe a fake root missing only Python modules.
    let fake_bin = temp.0.join("probe-bin");
    fs::create_dir_all(&fake_bin).unwrap();
    let clang_script = "case \"$1\" in --version) echo 'clang version 22.1.8';; -dumpmachine) echo x86_64-unknown-linux-gnu;; esac";
    write_script(&fake_bin.join("clang"), clang_script);
    write_script(&fake_bin.join("clang++"), clang_script);
    write_script(&fake_bin.join("ld.lld"), "echo 'LLD 22.1.8'");
    write_script(
        &fake_bin.join("python3"),
        "echo 'python 3 14'\nshift 3\nfor m in \"$@\"; do echo \"missing $m\"; done",
    );
    write_script(
        &fake_bin.join("pkg-config"),
        "case \"$2\" in sdl2) echo 2.32.74;; *) echo 60.26.103;; esac",
    );
    write_script(
        &fake_bin.join("df"),
        "echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\necho 'fake 999999 1 80000000 1% /fake'",
    );
    let cpm = temp.0.join("cpm");
    for rel in [
        "vk/include/vulkan/vulkan.h",
        "sp/include/spirv/unified1/spirv.h",
        "vma/include/vk_mem_alloc.h",
    ] {
        let p = cpm.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "").unwrap();
    }
    let cpuinfo = temp.0.join("cpuinfo");
    fs::write(&cpuinfo, "flags : avx2\n").unwrap();
    let mut probe_spec = ToolchainSpec::new(vec![fake_bin], cpm, temp.0.clone());
    probe_spec.cpuinfo_path = cpuinfo;
    let probe_err: Result<ToolchainReport, ToolchainFailure> = probe_toolchain(&probe_spec);
    let failure = probe_err.as_ref().unwrap_err();
    assert!(!failure.needs_flatpak_sdk());
    assert!(!failure.needs_llvm_extension());
    assert!(failure.needs_python_venv());

    let py_only_plan = plan_provisioning(&spec, Some(&probe_err)).unwrap();
    assert_eq!(
        py_only_plan.step_kinds(),
        vec![
            ProvisionStepKind::CreatePythonVenv,
            ProvisionStepKind::InstallPythonPackages,
        ]
    );
}

#[test]
fn runner_executes_user_flatpak_and_isolated_venv_with_wheelhouse() {
    let temp = TempDir::new();
    let mut spec = base_spec(&temp.0);
    let wheel_dir = temp.0.join("wheels");
    fs::create_dir_all(&wheel_dir).unwrap();
    spec.wheel_dir = Some(wheel_dir.clone());

    let record_file = temp.0.join("invocations.txt");
    let flatpak_script = format!(
        "echo \"flatpak args=$* HOME=${{HOME-unset}} XDG_DATA_HOME=${{XDG_DATA_HOME-unset}} LEAK=${{OOT_PROVISION_AMBIENT_SECRET-unset}}\" >> '{}'\n\
         echo \"flatpak-ok $*\"\n",
        record_file.display()
    );
    write_script(&spec.flatpak, &flatpak_script);

    let python_path = spec.python.clone().unwrap();
    let venv_python = spec.venv_dir.join("bin/python3");
    let python_script = format!(
        "echo \"python args=$* LEAK=${{OOT_PROVISION_AMBIENT_SECRET-unset}}\" >> '{}'\n\
         if [ \"$1\" = \"-I\" ] && [ \"$2\" = \"-m\" ] && [ \"$3\" = \"venv\" ]; then\n\
           mkdir -p \"$4/bin\"\n\
           cat > \"$4/bin/python3\" <<'INNER'\n\
#!/bin/sh\n\
set -eu\n\
echo \"venv-python args=$* PIP_NO_CACHE_DIR=${{PIP_NO_CACHE_DIR-unset}}\" >> '{}'\n\
echo \"pip-ok\"\n\
INNER\n\
           chmod 0755 \"$4/bin/python3\"\n\
         fi\n",
        record_file.display(),
        record_file.display(),
    );
    write_script(&python_path, &python_script);

    // Ensure ambient environment variables do not leak into the bounded worker.
    let plan = plan_provisioning(&spec, None).unwrap();
    let observed: Arc<Mutex<Vec<(ProvisionStepKind, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let observed_sink = observed.clone();
    let observer = Arc::new(move |step, line: &str| {
        observed_sink.lock().unwrap().push((step, line.to_owned()));
    });

    let report = run_provisioning(
        &spec,
        &plan,
        ProvisionConsent::Granted,
        Some(observer),
        || false,
    )
    .unwrap();

    assert_eq!(
        report.executed_steps,
        vec![
            ProvisionStepKind::InstallFlatpakSdk,
            ProvisionStepKind::InstallFlatpakLlvmExtension,
            ProvisionStepKind::CreatePythonVenv,
            ProvisionStepKind::InstallPythonPackages,
        ]
    );
    assert_eq!(report.venv_dir, spec.venv_dir);
    assert_eq!(report.venv_bin, spec.venv_dir.join("bin"));
    assert!(venv_python.is_file());

    let recorded = fs::read_to_string(&record_file).unwrap();
    let lines: Vec<&str> = recorded.lines().collect();
    assert_eq!(lines.len(), 4);
    assert!(lines[0].contains(&format!(
        "flatpak args=install --user --noninteractive flathub {FLATPAK_SDK_REF}"
    )));
    assert!(lines[0].contains(&format!("HOME={}", spec.home.display())));
    assert!(lines[0].contains(&format!("XDG_DATA_HOME={}", spec.data_home.display())));
    assert!(lines[0].contains("LEAK=unset"));
    assert!(lines[1].contains(&format!(
        "flatpak args=install --user --noninteractive flathub {FLATPAK_LLVM_EXTENSION_REF}"
    )));
    assert!(lines[2].contains(&format!(
        "python args=-I -m venv {}",
        spec.venv_dir.display()
    )));
    let expected_pkgs = REQUIRED_PYTHON_MODULES.join(" ");
    assert!(lines[3].contains(&format!(
        "venv-python args=-I -m pip install --no-input --no-index --find-links {} {expected_pkgs}",
        wheel_dir.display()
    )));
    assert!(lines[3].contains("PIP_NO_CACHE_DIR=1"));

    let obs = observed.lock().unwrap();
    assert!(obs
        .iter()
        .any(|(step, line)| *step == ProvisionStepKind::InstallFlatpakSdk
            && line.contains("flatpak-ok")));
    assert!(obs.iter().any(
        |(step, line)| *step == ProvisionStepKind::InstallPythonPackages && line.contains("pip-ok")
    ));

    // Verify ToolchainSpec::flatpak_user_dirs_with_venv puts venv_bin first.
    let dirs = ToolchainSpec::flatpak_user_dirs_with_venv(
        &report.venv_bin,
        &spec.data_home,
        "x86_64",
        "26.08",
    );
    assert_eq!(dirs[0], report.venv_bin);
    assert!(dirs[1].ends_with(
        "flatpak/runtime/org.freedesktop.Sdk.Extension.llvm22/x86_64/26.08/active/files/bin"
    ));
}

#[test]
fn runner_rejects_flag_injection_and_relative_paths() {
    let temp = TempDir::new();

    let mut bad_remote = base_spec(&temp.0);
    bad_remote.flatpak_remote = "--evil".to_owned();
    assert!(matches!(
        plan_provisioning(&bad_remote, None),
        Err(ProvisionError::InvalidSpec(_))
    ));

    let mut bad_pkg = base_spec(&temp.0);
    bad_pkg.python_packages = vec!["--index-url=https://bad.example".to_owned()];
    assert!(matches!(
        plan_provisioning(&bad_pkg, None),
        Err(ProvisionError::InvalidSpec(_))
    ));

    let mut bad_path = base_spec(&temp.0);
    bad_path.venv_dir = PathBuf::from("relative/venv");
    assert!(matches!(
        plan_provisioning(&bad_path, None),
        Err(ProvisionError::InvalidSpec(_))
    ));

    let mut empty_pkgs = base_spec(&temp.0);
    empty_pkgs.python_packages.clear();
    assert!(matches!(
        plan_provisioning(&empty_pkgs, None),
        Err(ProvisionError::InvalidSpec(_))
    ));
}

#[test]
fn runner_handles_step_failure_timeout_and_cancellation() {
    let temp = TempDir::new();
    let spec = base_spec(&temp.0);

    // Non-zero exit from flatpak stops before creating venv.
    write_script(&spec.flatpak, "echo 'network disabled' >&2; exit 42");
    write_script(spec.python.as_ref().unwrap(), "exit 0");
    let plan = plan_provisioning(&spec, None).unwrap();
    let err =
        run_provisioning(&spec, &plan, ProvisionConsent::Granted, None, || false).unwrap_err();
    match err {
        ProvisionError::StepFailed {
            step,
            status,
            diagnostics,
        } => {
            assert_eq!(step, ProvisionStepKind::InstallFlatpakSdk);
            assert_eq!(status, Some(42));
            assert!(diagnostics.contains("network disabled"));
        }
        other => panic!("expected StepFailed, got {other:?}"),
    }
    assert!(!spec.venv_dir.exists());

    // Timeout drains and returns Timeout.
    let mut timeout_spec = base_spec(&temp.0);
    timeout_spec.step_deadline = Duration::from_millis(120);
    write_script(&timeout_spec.flatpak, "sleep 60");
    let timeout_plan = plan_provisioning(&timeout_spec, None).unwrap();
    let started = Instant::now();
    let err = run_provisioning(
        &timeout_spec,
        &timeout_plan,
        ProvisionConsent::Granted,
        None,
        || false,
    )
    .unwrap_err();
    assert_eq!(
        err,
        ProvisionError::Timeout {
            step: ProvisionStepKind::InstallFlatpakSdk
        }
    );
    assert!(started.elapsed() < Duration::from_secs(5));

    // Cancellation during running worker stops cleanly.
    let cancel_spec = base_spec(&temp.0);
    write_script(&cancel_spec.flatpak, "sleep 60");
    let cancel_plan = plan_provisioning(&cancel_spec, None).unwrap();
    let flag = AtomicBool::new(false);
    let cancel_start = Instant::now();
    let err = run_provisioning(
        &cancel_spec,
        &cancel_plan,
        ProvisionConsent::Granted,
        None,
        || {
            if cancel_start.elapsed() > Duration::from_millis(120) {
                flag.store(true, Ordering::SeqCst);
            }
            flag.load(Ordering::SeqCst)
        },
    )
    .unwrap_err();
    assert_eq!(
        err,
        ProvisionError::Cancelled {
            step: Some(ProvisionStepKind::InstallFlatpakSdk)
        }
    );

    // Pre-start cancellation does not create log_dir or venv_dir.
    let pre_cancel_spec = base_spec(&temp.0.join("pre-cancel"));
    let pre_plan = plan_provisioning(&pre_cancel_spec, None).unwrap();
    let err = run_provisioning(
        &pre_cancel_spec,
        &pre_plan,
        ProvisionConsent::Granted,
        None,
        || true,
    )
    .unwrap_err();
    assert_eq!(err, ProvisionError::Cancelled { step: None });
    assert!(!pre_cancel_spec.log_dir.exists());
    assert!(!pre_cancel_spec.venv_dir.exists());
}

#[test]
fn planner_defaults_python_to_user_flatpak_sdk_and_handles_online_pip_mode() {
    let temp = TempDir::new();
    let mut spec = base_spec(&temp.0);
    spec.python = None;
    spec.wheel_dir = None;

    let plan = plan_provisioning(&spec, None).unwrap();
    assert_eq!(plan.steps[2].kind, ProvisionStepKind::CreatePythonVenv);
    assert_eq!(
        plan.steps[2].program,
        spec.data_home
            .join("flatpak/runtime/org.freedesktop.Sdk/x86_64/26.08/active/files/bin/python3")
    );
    assert_eq!(plan.steps[3].kind, ProvisionStepKind::InstallPythonPackages);
    assert!(!plan.steps[3]
        .args
        .iter()
        .any(|arg| arg == "--no-index" || arg == "--find-links"));
}
