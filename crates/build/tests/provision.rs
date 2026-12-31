#![cfg(target_os = "linux")]
//! On-device Linux toolchain provisioning planner and runner tests.
//! All tests use fake shell scripts in temporary directories; never runs real
//! `flatpak` or accesses the network.

use oot_build_probe::provision::{
    plan_provisioning, run_provisioning, ProvisionConsent, ProvisionError, ProvisionSpec,
    ProvisionStepKind, MAX_PROVISION_LOG_BYTES, MAX_PYTHON_PACKAGES, MAX_STEP_DEADLINE,
    MAX_TOOL_PATH_ENTRIES,
};
use oot_build_probe::toolchain::{
    probe_toolchain, FfmpegSource, ToolchainFailure, ToolchainReport, ToolchainSpec,
    FLATPAK_LLVM_EXTENSION_REF, FLATPAK_SDK_REF, REQUIRED_PYTHON_MODULES,
};
use oot_build_probe::{CompilerIdentity, TargetTriple};
use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let base = fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir());
        let path = base.join(format!(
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
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent).unwrap();
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".tmp-script-{}-{id}", std::process::id()));
    {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&tmp)
            .unwrap();
        f.write_all(format!("#!/bin/sh\nset -eu\n{body}\n").as_bytes())
            .unwrap();
        f.set_permissions(fs::Permissions::from_mode(0o755))
            .unwrap();
    }
    fs::rename(&tmp, path).unwrap();
}

fn base_spec(root: &Path) -> ProvisionSpec {
    let flatpak = root.join("bin/flatpak");
    let python = root.join("bin/python3");
    let mut spec = ProvisionSpec::new(
        flatpak,
        root.join("home"),
        root.join("data_home"),
        root.join("venv/env"),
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

fn write_passing_probe_base(
    root: &Path,
    bin: &Path,
    with_all_python_modules: bool,
) -> ToolchainSpec {
    fs::create_dir_all(bin).unwrap();
    let py_body = if with_all_python_modules {
        "echo 'python 3 14'\nshift 3\nfor m in \"$@\"; do echo \"ok $m\"; done"
    } else {
        "echo 'python 3 14'\nshift 3\nfor m in \"$@\"; do echo \"missing $m\"; done"
    };
    write_script(&bin.join("python3"), py_body);
    write_script(
        &bin.join("pkg-config"),
        "case \"$2\" in sdl2) echo 2.32.74;; *) echo 60.26.103;; esac",
    );
    write_script(
        &bin.join("df"),
        "echo 'Filesystem 1024-blocks Used Available Capacity Mounted on'\necho 'fake 999999 1 80000000 1% /fake'",
    );
    let cpm = root.join("cpm");
    for rel in [
        "vk/include/vulkan/vulkan.h",
        "sp/include/spirv/unified1/spirv.h",
        "vma/include/vk_mem_alloc.h",
    ] {
        let p = cpm.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, "").unwrap();
    }
    let cpuinfo = root.join("cpuinfo");
    fs::write(&cpuinfo, "flags : avx2\n").unwrap();
    let mut probe_spec = ToolchainSpec::new(vec![bin.to_path_buf()], cpm, root.to_path_buf());
    probe_spec.cpuinfo_path = cpuinfo;
    probe_spec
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
    let probe_spec = write_passing_probe_base(&temp.0, &fake_bin, false);
    let clang_script = "case \"$1\" in --version) echo 'clang version 22.1.8';; -dumpmachine) echo x86_64-unknown-linux-gnu;; esac";
    write_script(&fake_bin.join("clang"), clang_script);
    write_script(&fake_bin.join("clang++"), clang_script);
    write_script(&fake_bin.join("ld.lld"), "echo 'LLD 22.1.8'");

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
fn planner_schedules_only_llvm_extension_when_only_llvm_is_missing_or_old() {
    let temp = TempDir::new();
    let spec = base_spec(&temp.0);

    // Case 1: SDK tools pass (python3 + modules, pkg-config, sdl2, ffmpeg, df),
    // but clang, clang++, ld.lld are absent.
    let bin_missing = temp.0.join("bin-missing-llvm");
    let probe_missing = write_passing_probe_base(&temp.0, &bin_missing, true);
    let res_missing = probe_toolchain(&probe_missing);
    let failure_missing = res_missing.as_ref().unwrap_err();
    assert!(!failure_missing.needs_flatpak_sdk());
    assert!(failure_missing.needs_llvm_extension());
    assert!(!failure_missing.needs_python_venv());
    let plan_missing = plan_provisioning(&spec, Some(&res_missing)).unwrap();
    assert_eq!(
        plan_missing.step_kinds(),
        vec![ProvisionStepKind::InstallFlatpakLlvmExtension]
    );

    // Case 2: clang/clang++/ld.lld exist but report LLVM 20 (below 22).
    let bin_old = temp.0.join("bin-old-llvm");
    let probe_old = write_passing_probe_base(&temp.0, &bin_old, true);
    let old_clang = "case \"$1\" in --version) echo 'clang version 20.1.0';; -dumpmachine) echo x86_64-unknown-linux-gnu;; esac";
    write_script(&bin_old.join("clang"), old_clang);
    write_script(&bin_old.join("clang++"), old_clang);
    write_script(&bin_old.join("ld.lld"), "echo 'LLD 20.1.0'");
    let res_old = probe_toolchain(&probe_old);
    let failure_old = res_old.as_ref().unwrap_err();
    assert!(!failure_old.needs_flatpak_sdk());
    assert!(failure_old.needs_llvm_extension());
    assert!(!failure_old.needs_python_venv());
    let plan_old = plan_provisioning(&spec, Some(&res_old)).unwrap();
    assert_eq!(
        plan_old.step_kinds(),
        vec![ProvisionStepKind::InstallFlatpakLlvmExtension]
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
         if [ \"$1\" = \"-I\" ] && [ \"$2\" = \"-m\" ] && [ \"$3\" = \"venv\" ] && [ \"$4\" = \"--clear\" ]; then\n\
           rm -rf \"$5\"\n\
           mkdir -p \"$5/bin\"\n\
           cat > \"$5/bin/python3\" <<'INNER'\n\
#!/bin/sh\n\
set -eu\n\
echo \"venv-python args=$* PIP_NO_CACHE_DIR=${{PIP_NO_CACHE_DIR-unset}}\" >> '{}'\n\
echo \"pip-ok\"\n\
INNER\n\
           chmod 0755 \"$5/bin/python3\"\n\
         fi\n",
        record_file.display(),
        record_file.display(),
    );
    write_script(&python_path, &python_script);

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

    // Newly created log_dir and venv_dir parent are 0o700.
    assert_eq!(
        fs::metadata(&spec.log_dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        fs::metadata(spec.venv_dir.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );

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
        "python args=-I -m venv --clear {}",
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
    )
    .unwrap();
    assert_eq!(dirs[0], report.venv_bin);
    assert!(dirs[1].ends_with(
        "flatpak/runtime/org.freedesktop.Sdk.Extension.llvm22/x86_64/26.08/active/files/bin"
    ));
}

#[test]
fn venv_clear_recovers_from_dangling_symlink_and_partial_files() {
    let temp = TempDir::new();
    let spec = base_spec(&temp.0);

    // Pre-populate venv_dir as a real directory containing a dangling bin/python3
    // symlink and a stale file from an interrupted attempt.
    fs::create_dir_all(spec.venv_dir.join("bin")).unwrap();
    symlink(
        temp.0.join("missing-target"),
        spec.venv_dir.join("bin/python3"),
    )
    .unwrap();
    fs::write(spec.venv_dir.join("stale.txt"), b"partial").unwrap();

    write_script(&spec.flatpak, "exit 0");
    write_script(
        spec.python.as_ref().unwrap(),
        "if [ \"$1\" = \"-I\" ] && [ \"$2\" = \"-m\" ] && [ \"$3\" = \"venv\" ] && [ \"$4\" = \"--clear\" ]; then\n\
           rm -rf \"$5\"\n\
           mkdir -p \"$5/bin\"\n\
           printf '#!/bin/sh\\nexit 0\\n' > \"$5/bin/python3\"\n\
           chmod 0755 \"$5/bin/python3\"\n\
         else\n\
           exit 99\n\
         fi",
    );

    let plan = plan_provisioning(&spec, None).unwrap();
    let report = run_provisioning(&spec, &plan, ProvisionConsent::Granted, None, || false).unwrap();
    assert_eq!(report.executed_steps.len(), 4);
    assert!(!spec.venv_dir.join("stale.txt").exists());
    assert!(spec.venv_dir.join("bin/python3").is_file());
}

#[test]
fn runner_rejects_flag_injection_traversal_bounds_and_symlinks() {
    let temp = TempDir::new();

    let mut bad_remote = base_spec(&temp.0);
    bad_remote.flatpak_remote = "--evil".to_owned();
    assert!(matches!(
        plan_provisioning(&bad_remote, None),
        Err(ProvisionError::InvalidSpec(_))
    ));

    // '.' and '..' tokens are rejected.
    for bad_token in [".", "..", "-x"] {
        let mut s = base_spec(&temp.0);
        s.flatpak_remote = bad_token.to_owned();
        assert!(matches!(
            plan_provisioning(&s, None),
            Err(ProvisionError::InvalidSpec(_))
        ));

        let mut s = base_spec(&temp.0);
        s.arch = bad_token.to_owned();
        assert!(matches!(
            plan_provisioning(&s, None),
            Err(ProvisionError::InvalidSpec(_))
        ));

        let mut s = base_spec(&temp.0);
        s.branch = bad_token.to_owned();
        assert!(matches!(
            plan_provisioning(&s, None),
            Err(ProvisionError::InvalidSpec(_))
        ));

        let mut s = base_spec(&temp.0);
        s.sdk_ref = format!("org.freedesktop.Sdk/{bad_token}/26.08");
        assert!(matches!(
            plan_provisioning(&s, None),
            Err(ProvisionError::InvalidSpec(_))
        ));
    }

    // ToolchainSpec flatpak_user_dirs validation rejects '.', '..', '/', '\', '\0'.
    for bad in [".", "..", "x86_64/../../etc", "a\\b", "26.08\0x", "-flag"] {
        assert!(ToolchainSpec::try_flatpak_user_dirs(&temp.0, bad, "26.08").is_none());
        assert!(ToolchainSpec::try_flatpak_user_dirs(&temp.0, "x86_64", bad).is_none());
        assert!(ToolchainSpec::flatpak_user_dirs(&temp.0, bad, "26.08").is_empty());
        assert!(ToolchainSpec::flatpak_user_dirs_with_venv(
            &temp.0.join("venv/bin"),
            &temp.0,
            bad,
            "26.08"
        )
        .is_none());
    }
    assert!(ToolchainSpec::flatpak_user_dirs_with_venv(
        Path::new("/tmp/a/../b"),
        &temp.0,
        "x86_64",
        "26.08"
    )
    .is_none());

    // ParentDir ('..') rejected in absolute paths.
    let mut parent_dir_path = base_spec(&temp.0);
    parent_dir_path.venv_dir = temp.0.join("a/../venv");
    assert!(matches!(
        plan_provisioning(&parent_dir_path, None),
        Err(ProvisionError::InvalidSpec(_))
    ));

    // Upper bounds enforced.
    let mut big_log = base_spec(&temp.0);
    big_log.max_log_bytes = MAX_PROVISION_LOG_BYTES + 1;
    assert!(matches!(
        plan_provisioning(&big_log, None),
        Err(ProvisionError::InvalidSpec(_))
    ));

    let mut big_deadline = base_spec(&temp.0);
    big_deadline.step_deadline = MAX_STEP_DEADLINE + Duration::from_secs(1);
    assert!(matches!(
        plan_provisioning(&big_deadline, None),
        Err(ProvisionError::InvalidSpec(_))
    ));

    let mut too_many_pkgs = base_spec(&temp.0);
    too_many_pkgs.python_packages = vec!["numpy".to_owned(); MAX_PYTHON_PACKAGES + 1];
    assert!(matches!(
        plan_provisioning(&too_many_pkgs, None),
        Err(ProvisionError::InvalidSpec(_))
    ));

    let mut too_many_paths = base_spec(&temp.0);
    too_many_paths.tool_path = vec![PathBuf::from("/usr/bin"); MAX_TOOL_PATH_ENTRIES + 1];
    assert!(matches!(
        plan_provisioning(&too_many_paths, None),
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

    // Mismatched plan vs spec is rejected.
    let spec_a = base_spec(&temp.0.join("a"));
    let spec_b = base_spec(&temp.0.join("b"));
    let plan_a = plan_provisioning(&spec_a, None).unwrap();
    assert!(matches!(
        run_provisioning(&spec_b, &plan_a, ProvisionConsent::Granted, None, || false),
        Err(ProvisionError::InvalidSpec(_))
    ));

    // Symlink directories are refused for log_dir, venv_dir, venv_dir parent, and wheel_dir.
    let target_dir = temp.0.join("real-target");
    fs::create_dir_all(&target_dir).unwrap();

    let sym_log_spec = base_spec(&temp.0.join("sym-log"));
    fs::create_dir_all(sym_log_spec.log_dir.parent().unwrap()).unwrap();
    symlink(&target_dir, &sym_log_spec.log_dir).unwrap();
    let sym_log_plan = plan_provisioning(&sym_log_spec, None).unwrap();
    assert!(matches!(
        run_provisioning(
            &sym_log_spec,
            &sym_log_plan,
            ProvisionConsent::Granted,
            None,
            || false
        ),
        Err(ProvisionError::UnsafePath(_))
    ));

    let sym_venv_spec = base_spec(&temp.0.join("sym-venv"));
    fs::create_dir_all(sym_venv_spec.venv_dir.parent().unwrap()).unwrap();
    symlink(&target_dir, &sym_venv_spec.venv_dir).unwrap();
    let sym_venv_plan = plan_provisioning(&sym_venv_spec, None).unwrap();
    assert!(matches!(
        run_provisioning(
            &sym_venv_spec,
            &sym_venv_plan,
            ProvisionConsent::Granted,
            None,
            || false
        ),
        Err(ProvisionError::UnsafePath(_))
    ));

    let sym_parent_spec = base_spec(&temp.0.join("sym-parent"));
    fs::create_dir_all(sym_parent_spec.venv_dir.parent().unwrap().parent().unwrap()).unwrap();
    symlink(&target_dir, sym_parent_spec.venv_dir.parent().unwrap()).unwrap();
    let sym_parent_plan = plan_provisioning(&sym_parent_spec, None).unwrap();
    assert!(matches!(
        run_provisioning(
            &sym_parent_spec,
            &sym_parent_plan,
            ProvisionConsent::Granted,
            None,
            || false
        ),
        Err(ProvisionError::UnsafePath(_))
    ));

    let mut sym_wheel_spec = base_spec(&temp.0.join("sym-wheel"));
    let sym_wheel = temp.0.join("wheel-link");
    symlink(&target_dir, &sym_wheel).unwrap();
    sym_wheel_spec.wheel_dir = Some(sym_wheel);
    let sym_wheel_plan = plan_provisioning(&sym_wheel_spec, None).unwrap();
    assert!(matches!(
        run_provisioning(
            &sym_wheel_spec,
            &sym_wheel_plan,
            ProvisionConsent::Granted,
            None,
            || false
        ),
        Err(ProvisionError::UnsafePath(_))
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
    assert_eq!(plan.steps()[2].kind(), ProvisionStepKind::CreatePythonVenv);
    assert_eq!(plan.steps()[2].program(), spec.flatpak.as_path());
    assert!(plan.steps()[2]
        .args()
        .iter()
        .any(|arg| arg == "--command=/usr/bin/python3"));
    assert!(plan.steps()[2]
        .args()
        .iter()
        .any(|arg| arg == FLATPAK_SDK_REF));
    assert_eq!(
        plan.steps()[3].kind(),
        ProvisionStepKind::InstallPythonPackages
    );
    assert_eq!(plan.steps()[3].program(), spec.flatpak.as_path());
    assert!(!plan.steps()[3]
        .args()
        .iter()
        .any(|arg| arg == "--no-index" || arg == "--find-links"));
}

#[test]
fn prepare_cpm_headers_plans_last_and_stages_bare_git_headers_to_05_log() {
    use oot_build_probe::prepare_cpm::{
        CpmProvisionSpec, PREPARE_CPM_HEADERS_LOG_NAME, SPIRV_HEADERS_PIN, VULKAN_HEADERS_PIN,
        VULKAN_MEMORY_ALLOCATOR_PIN,
    };
    use std::process::Command;

    fn git_run(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Fixture")
            .env("GIT_AUTHOR_EMAIL", "fixture@users.noreply.github.com")
            .env("GIT_COMMITTER_NAME", "Fixture")
            .env("GIT_COMMITTER_EMAIL", "fixture@users.noreply.github.com")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed: {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn create_bare(remotes: &Path, slug: &str, marker: &str) -> String {
        let work = remotes.join("src").join(slug);
        fs::create_dir_all(work.join(Path::new(marker).parent().unwrap())).unwrap();
        git_run(&work, &["init", "--quiet"]);
        fs::write(work.join(marker), format!("// {slug}\n")).unwrap();
        git_run(&work, &["add", "."]);
        git_run(&work, &["commit", "--quiet", "-m", "fixture"]);
        let sha = git_run(&work, &["rev-parse", "HEAD"]);
        let bare = remotes.join("bare").join(slug);
        fs::create_dir_all(bare.parent().unwrap()).unwrap();
        git_run(
            remotes,
            &[
                "clone",
                "--quiet",
                "--bare",
                work.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
        );
        sha
    }

    let temp = TempDir::new();
    let remotes = temp.0.join("remotes");
    let vk = create_bare(
        &remotes,
        "KhronosGroup/Vulkan-Headers",
        "include/vulkan/vulkan.h",
    );
    let sp = create_bare(
        &remotes,
        "KhronosGroup/SPIRV-Headers",
        "include/spirv/unified1/spirv.h",
    );
    let vma = create_bare(
        &remotes,
        "GPUOpen-LibrariesAndSDKs/VulkanMemoryAllocator",
        "include/vk_mem_alloc.h",
    );

    write_script(&temp.0.join("bin/flatpak"), "exit 0");
    write_script(
        &temp.0.join("bin/python3"),
        r#"if [ "${3:-}" = "venv" ]; then
    mkdir -p "$5/bin"
    cat > "$5/bin/python3" << 'EOS'
#!/bin/sh
exit 0
EOS
    chmod 755 "$5/bin/python3"
fi
exit 0"#,
    );

    let rx_cpm = temp.0.join("rx_cpm");
    let mut spec = base_spec(&temp.0)
        .with_cpm(
            CpmProvisionSpec::new(rx_cpm.clone())
                .with_base_url(format!("file://{}", remotes.join("bare").display())),
        )
        .with_cpm_pins(vec![
            VULKAN_HEADERS_PIN.with_sha(vk),
            SPIRV_HEADERS_PIN.with_sha(sp),
            VULKAN_MEMORY_ALLOCATOR_PIN.with_sha(vma),
        ]);
    spec.tool_path = vec![
        temp.0.join("bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
    ];

    let full_plan = plan_provisioning(&spec, None).unwrap();
    assert_eq!(
        full_plan.step_kinds(),
        vec![
            ProvisionStepKind::InstallFlatpakSdk,
            ProvisionStepKind::InstallFlatpakLlvmExtension,
            ProvisionStepKind::CreatePythonVenv,
            ProvisionStepKind::InstallPythonPackages,
            ProvisionStepKind::PrepareCpmHeaders,
        ]
    );

    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_sink = seen.clone();
    let observer = Arc::new(move |step: ProvisionStepKind, line: &str| {
        seen_sink.lock().unwrap().push((step, line.to_owned()));
    });

    let report = run_provisioning(
        &spec,
        &full_plan,
        ProvisionConsent::Granted,
        Some(observer),
        || false,
    )
    .unwrap();
    assert_eq!(
        report.executed_steps.last(),
        Some(&ProvisionStepKind::PrepareCpmHeaders)
    );
    assert!(spec.log_dir.join(PREPARE_CPM_HEADERS_LOG_NAME).is_file());
    assert!(rx_cpm
        .join("vulkanheaders/v1.4.345/include/vulkan/vulkan.h")
        .is_file());
    assert!(rx_cpm
        .join("spirv-headers/vulkan-sdk-1.4.341.0/include/spirv/unified1/spirv.h")
        .is_file());
    assert!(rx_cpm
        .join("vulkanmemoryallocator/v3.3.0/include/vk_mem_alloc.h")
        .is_file());
    assert!(seen
        .lock()
        .unwrap()
        .iter()
        .any(|(step, line)| *step == ProvisionStepKind::PrepareCpmHeaders
            && line.contains("RX_CPM ready")));
}

#[test]
fn default_python_runs_venv_and_pip_inside_flatpak_sdk_runtime() {
    let temp = TempDir::new();
    let mut spec = base_spec(&temp.0);
    spec.python = None;

    // Online pip mode (no wheel_dir): venv creation unshares network, pip retains network.
    let plan = plan_provisioning(&spec, None).unwrap();
    let venv_step = plan
        .steps()
        .iter()
        .find(|s| s.kind() == ProvisionStepKind::CreatePythonVenv)
        .unwrap();
    let pip_step = plan
        .steps()
        .iter()
        .find(|s| s.kind() == ProvisionStepKind::InstallPythonPackages)
        .unwrap();

    assert_eq!(venv_step.program(), spec.flatpak.as_path());
    let venv_args: Vec<String> = venv_step
        .args()
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    for want in [
        "run".to_owned(),
        "--user".to_owned(),
        "--devel".to_owned(),
        "--unshare=network".to_owned(),
        "--nofilesystem=host".to_owned(),
        "--nofilesystem=home".to_owned(),
        format!("--filesystem={}", spec.venv_dir.parent().unwrap().display()),
        "--command=/usr/bin/python3".to_owned(),
        FLATPAK_SDK_REF.to_owned(),
        "-I".to_owned(),
        "-m".to_owned(),
        "venv".to_owned(),
        "--clear".to_owned(),
        spec.venv_dir.display().to_string(),
    ] {
        assert!(
            venv_args.iter().any(|a| a == &want),
            "missing {want} in {venv_args:?}"
        );
    }

    assert_eq!(pip_step.program(), spec.flatpak.as_path());
    let pip_args: Vec<String> = pip_step
        .args()
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(
        !pip_args.iter().any(|a| a == "--unshare=network"),
        "online pip install must not pass --unshare=network"
    );
    assert!(
        pip_args.iter().any(|a| a == "--share=network"),
        "online pip install inside org.freedesktop.Sdk must explicitly pass --share=network"
    );
    for want in [
        "run".to_owned(),
        "--user".to_owned(),
        "--devel".to_owned(),
        "--share=network".to_owned(),
        "--nofilesystem=host".to_owned(),
        "--nofilesystem=home".to_owned(),
        format!("--filesystem={}", spec.venv_dir.display()),
        "--env=PIP_NO_CACHE_DIR=1".to_owned(),
        "--env=PIP_DISABLE_PIP_VERSION_CHECK=1".to_owned(),
        format!("--command={}/bin/python3", spec.venv_dir.display()),
        FLATPAK_SDK_REF.to_owned(),
    ] {
        assert!(
            pip_args.iter().any(|a| a == &want),
            "missing {want} in {pip_args:?}"
        );
    }

    // Offline wheelhouse mode: pip install unshares network and mounts wheel_dir read-only.
    let wheel_dir = temp.0.join("wheels");
    fs::create_dir_all(&wheel_dir).unwrap();
    spec.wheel_dir = Some(wheel_dir.clone());
    let offline_plan = plan_provisioning(&spec, None).unwrap();
    let offline_pip = offline_plan
        .steps()
        .iter()
        .find(|s| s.kind() == ProvisionStepKind::InstallPythonPackages)
        .unwrap();
    let offline_args: Vec<String> = offline_pip
        .args()
        .iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(offline_args.iter().any(|a| a == "--unshare=network"));
    assert!(
        !offline_args.iter().any(|a| a == "--share=network"),
        "offline wheelhouse pip install must not pass --share=network"
    );
    assert!(offline_args
        .iter()
        .any(|a| a == &format!("--filesystem={}:ro", wheel_dir.display())));
    assert!(offline_args.iter().any(|a| a == "--no-index"));

    // Reject ':' in venv_dir when mounting into Flatpak.
    let mut bad = base_spec(&temp.0);
    bad.python = None;
    bad.venv_dir = temp.0.join("bad:venv");
    assert!(matches!(
        plan_provisioning(&bad, None),
        Err(ProvisionError::InvalidSpec(_))
    ));
}
