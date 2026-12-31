//! On-device Linux toolchain provisioning planner and bounded runner (R5).
//!
//! Plans and executes user-level Flatpak SDK installation
//! (`org.freedesktop.Sdk//26.08` and `org.freedesktop.Sdk.Extension.llvm22//26.08`)
//! plus isolated Python venv/wheel setup. Execution is fail-closed without
//! explicit [`ProvisionConsent::Granted`] and runs every step through the
//! bounded, process-group-contained worker runner.

use crate::prepare_cpm::{
    prepare_cpm_headers_with_options, resolve_git_in_tool_path, validate_cpm_pins,
    validate_cpm_spec, CpmPackagePin, CpmProvisionError, CpmProvisionOptions, CpmProvisionSpec,
    DEFAULT_CPM_PINS, PREPARE_CPM_HEADERS_LOG_NAME,
};
use crate::toolchain::{
    ToolchainFailure, ToolchainReport, DEFAULT_FLATPAK_BRANCH, DEFAULT_FLATPAK_REMOTE,
    FLATPAK_LLVM_EXTENSION_REF, FLATPAK_SDK_REF, REQUIRED_PYTHON_MODULES,
};
use crate::worker::{run_worker, LineObserver, WorkerSpec};
use crate::BuildError;
use std::ffi::OsString;
use std::fmt;
use std::fs::{self, DirBuilder};
use std::io;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

static NEXT_LOG_ID: AtomicU64 = AtomicU64::new(0);

const DEFAULT_MAX_LOG_BYTES: u64 = 64 * 1024;
const DEFAULT_STEP_DEADLINE: Duration = Duration::from_secs(1800);

/// Upper bound on per-step retained stdout/stderr log bytes (16 MiB).
pub const MAX_PROVISION_LOG_BYTES: u64 = 16 * 1024 * 1024;
/// Upper bound on per-step worker timeout (4 hours).
pub const MAX_STEP_DEADLINE: Duration = Duration::from_secs(4 * 3600);
/// Upper bound on Python package entries in one provisioning spec.
pub const MAX_PYTHON_PACKAGES: usize = 64;
/// Upper bound on `PATH` entries in one provisioning spec.
pub const MAX_TOOL_PATH_ENTRIES: usize = 32;

/// Explicit user consent required before mutating the device or invoking
/// provisioning commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProvisionConsent {
    #[default]
    NotGranted,
    Denied,
    Granted,
}

/// Callback receiving bounded, line-chopped stdout/stderr output per step.
pub type ProvisionObserver = Arc<dyn Fn(ProvisionStepKind, &str) + Send + Sync>;

/// Explicit configuration for on-device toolchain provisioning.
#[derive(Debug, Clone)]
pub struct ProvisionSpec {
    /// Absolute path to the `flatpak` binary.
    pub flatpak: PathBuf,
    /// Flatpak remote name (defaults to `flathub`).
    pub flatpak_remote: String,
    /// User Flatpak SDK ref (defaults to `org.freedesktop.Sdk//26.08`).
    pub sdk_ref: String,
    /// User Flatpak LLVM extension ref (defaults to `org.freedesktop.Sdk.Extension.llvm22//26.08`).
    pub llvm_extension_ref: String,
    /// Target architecture inside the Flatpak layout (defaults to `x86_64`).
    pub arch: String,
    /// SDK branch (defaults to `26.08`).
    pub branch: String,
    /// Explicit `HOME` passed to `flatpak --user`.
    pub home: PathBuf,
    /// Explicit `XDG_DATA_HOME` passed to `flatpak --user`.
    pub data_home: PathBuf,
    /// Optional `XDG_RUNTIME_DIR` passed to `flatpak --user`.
    pub runtime_dir: Option<PathBuf>,
    /// Explicit `python3` binary used to create the isolated venv directly on the
    /// host. When `None`, venv creation and package installation run inside the
    /// user Flatpak SDK (`flatpak run --user --devel ... --command=/usr/bin/python3`)
    /// so the SDK's `python3` always executes against its own glibc/runtime rather
    /// than the host's (preventing `GLIBC_2.44` mismatch crashes on SteamOS).
    pub python: Option<PathBuf>,
    /// Destination directory for the isolated Python virtual environment.
    pub venv_dir: PathBuf,
    /// Optional local wheelhouse directory (`--no-index --find-links <dir>`).
    pub wheel_dir: Option<PathBuf>,
    /// Python packages installed into the isolated venv.
    pub python_packages: Vec<String>,
    /// Minimal `PATH` entries passed inside the cleared worker environment.
    pub tool_path: Vec<PathBuf>,
    /// Private directory for bounded per-step worker logs.
    pub log_dir: PathBuf,
    /// Maximum runtime per provisioning step.
    pub step_deadline: Duration,
    /// Maximum stdout and stderr bytes retained per step log.
    pub max_log_bytes: u64,
    /// Optional SHA-pinned `RX_CPM` header directory provisioning configuration.
    pub cpm: Option<CpmProvisionSpec>,
    /// Optional override table of `RX_CPM` package pins (defaults to [`DEFAULT_CPM_PINS`]).
    pub cpm_pins: Option<Vec<CpmPackagePin>>,
}

impl ProvisionSpec {
    /// Construct a spec with the R5 defaults for Flatpak 26.08 + LLVM 22 and
    /// required Python modules.
    pub fn new(
        flatpak: PathBuf,
        home: PathBuf,
        data_home: PathBuf,
        venv_dir: PathBuf,
        log_dir: PathBuf,
    ) -> Self {
        Self {
            flatpak,
            flatpak_remote: DEFAULT_FLATPAK_REMOTE.to_owned(),
            sdk_ref: FLATPAK_SDK_REF.to_owned(),
            llvm_extension_ref: FLATPAK_LLVM_EXTENSION_REF.to_owned(),
            arch: "x86_64".to_owned(),
            branch: DEFAULT_FLATPAK_BRANCH.to_owned(),
            home,
            data_home,
            runtime_dir: None,
            python: None,
            venv_dir,
            wheel_dir: None,
            python_packages: REQUIRED_PYTHON_MODULES
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
            tool_path: vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")],
            log_dir,
            step_deadline: DEFAULT_STEP_DEADLINE,
            max_log_bytes: DEFAULT_MAX_LOG_BYTES,
            cpm: None,
            cpm_pins: None,
        }
    }

    /// Attaches an optional SHA-pinned `RX_CPM` header provisioning specification.
    pub fn with_cpm(mut self, cpm: CpmProvisionSpec) -> Self {
        self.cpm = Some(cpm);
        self
    }

    /// Overrides the `RX_CPM` header pin table (primarily for offline bare-Git tests).
    pub fn with_cpm_pins(mut self, pins: Vec<CpmPackagePin>) -> Self {
        self.cpm_pins = Some(pins);
        self
    }
}

/// Ordered provisioning step kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProvisionStepKind {
    /// Install the user-level `org.freedesktop.Sdk//26.08` Flatpak runtime.
    InstallFlatpakSdk,
    /// Install the user-level `org.freedesktop.Sdk.Extension.llvm22//26.08` Flatpak extension.
    InstallFlatpakLlvmExtension,
    /// Create the isolated `--clear` Python virtual environment.
    CreatePythonVenv,
    /// Install required Python build modules into the isolated virtual environment.
    InstallPythonPackages,
    /// Fetch, SHA-verify, and stage missing `RX_CPM` C/C++ header trees via `git`.
    PrepareCpmHeaders,
}

/// One planned, bounded worker invocation. Fields are read-only so callers
/// cannot mutate a plan after [`plan_provisioning`] validates it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionStep {
    kind: ProvisionStepKind,
    program: PathBuf,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    summary: String,
}

impl ProvisionStep {
    /// Return which provisioning phase this step performs.
    pub fn kind(&self) -> ProvisionStepKind {
        self.kind
    }

    /// Return the executable path invoked for this step.
    pub fn program(&self) -> &Path {
        &self.program
    }

    /// Return the exact argv list passed to `program`.
    pub fn args(&self) -> &[OsString] {
        &self.args
    }

    /// Return the isolated key=value environment passed to the worker.
    pub fn env(&self) -> &[(OsString, OsString)] {
        &self.env
    }

    /// Return a short human-readable summary of this step without private paths.
    pub fn summary(&self) -> &str {
        &self.summary
    }
}

/// Ordered provisioning plan produced by [`plan_provisioning`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionPlan {
    steps: Vec<ProvisionStep>,
    venv_dir: PathBuf,
}

impl ProvisionPlan {
    /// Return the ordered provisioning steps to execute.
    pub fn steps(&self) -> &[ProvisionStep] {
        &self.steps
    }

    /// Return the target directory for the isolated Python virtual environment.
    pub fn venv_dir(&self) -> &Path {
        &self.venv_dir
    }

    /// Return `true` when zero provisioning steps are scheduled (note: non-provisionable probe failures also yield an empty plan).
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }

    /// Return the ordered list of [`ProvisionStepKind`] values in this plan.
    pub fn step_kinds(&self) -> Vec<ProvisionStepKind> {
        self.steps.iter().map(|step| step.kind).collect()
    }
}

/// Typed failure from planning or executing provisioning. Error text never echoes
/// private host paths from invalid input fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProvisionError {
    ConsentRequired,
    InvalidSpec(&'static str),
    UnsafePath(&'static str),
    Cancelled {
        step: Option<ProvisionStepKind>,
    },
    Timeout {
        step: ProvisionStepKind,
    },
    StepFailed {
        step: ProvisionStepKind,
        status: Option<i32>,
        diagnostics: String,
    },
    Launch {
        step: ProvisionStepKind,
        detail: String,
    },
    Drain {
        step: ProvisionStepKind,
        detail: String,
    },
    Diagnostics {
        step: ProvisionStepKind,
        detail: String,
    },
    Io(String),
}

impl fmt::Display for ProvisionError {
    // Format a path-redacted provisioning error for logs and UI status reporting.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConsentRequired => {
                f.write_str("explicit ProvisionConsent::Granted is required before provisioning")
            }
            Self::InvalidSpec(reason) => write!(f, "invalid provisioning spec: {reason}"),
            Self::UnsafePath(reason) => write!(f, "unsafe provisioning path: {reason}"),
            Self::Cancelled { step: Some(step) } => {
                write!(f, "provisioning cancelled during {step:?}")
            }
            Self::Cancelled { step: None } => f.write_str("provisioning cancelled"),
            Self::Timeout { step } => write!(f, "provisioning step {step:?} timed out"),
            Self::StepFailed {
                step,
                status,
                diagnostics,
            } => write!(
                f,
                "provisioning step {step:?} failed ({status:?}): {diagnostics}"
            ),
            Self::Launch { step, detail } => {
                write!(f, "failed to launch provisioning step {step:?}: {detail}")
            }
            Self::Drain { step, detail } => {
                write!(
                    f,
                    "failed to drain descendants after provisioning step {step:?}: {detail}"
                )
            }
            Self::Diagnostics { step, detail } => {
                write!(
                    f,
                    "failed to capture diagnostics for provisioning step {step:?}: {detail}"
                )
            }
            Self::Io(detail) => write!(f, "provisioning I/O error: {detail}"),
        }
    }
}

impl std::error::Error for ProvisionError {}

/// Outcome of a completed provisioning run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProvisionReport {
    pub executed_steps: Vec<ProvisionStepKind>,
    pub venv_dir: PathBuf,
    pub venv_bin: PathBuf,
    pub diagnostics: Vec<(ProvisionStepKind, String)>,
}

/// Build an ordered provisioning plan from `spec` and an optional prior
/// [`probe_toolchain`](crate::toolchain::probe_toolchain) result.
pub fn plan_provisioning(
    spec: &ProvisionSpec,
    probe: Option<&Result<ToolchainReport, ToolchainFailure>>,
) -> Result<ProvisionPlan, ProvisionError> {
    // 1. Validate spec paths/tokens/bounds before inspecting probe findings.
    validate_spec(spec)?;

    // Reinstalling/installing the Flatpak SDK invalidates any pre-existing venv,
    // so `sdk` forces Python venv creation and package installation too.
    let (need_sdk, need_llvm, need_python, need_cpm) = match probe {
        Some(Ok(_)) => (false, false, false, false),
        Some(Err(failure)) => {
            let sdk = failure.needs_flatpak_sdk();
            let llvm = failure.needs_llvm_extension();
            let python = failure.needs_python_venv() || sdk;
            let cpm = spec.cpm.is_some() && failure.needs_cpm_headers();
            (sdk, llvm, python, cpm)
        }
        None => (true, true, true, spec.cpm.is_some()),
    };

    let mut steps = Vec::new();
    let flatpak_env = flatpak_worker_env(spec)?;
    if need_sdk {
        steps.push(flatpak_install_step(
            ProvisionStepKind::InstallFlatpakSdk,
            &spec.flatpak,
            &spec.flatpak_remote,
            &spec.sdk_ref,
            &flatpak_env,
        ));
    }
    if need_llvm {
        steps.push(flatpak_install_step(
            ProvisionStepKind::InstallFlatpakLlvmExtension,
            &spec.flatpak,
            &spec.flatpak_remote,
            &spec.llvm_extension_ref,
            &flatpak_env,
        ));
    }
    if need_python {
        let mut pip_args = vec![
            OsString::from("-I"),
            OsString::from("-m"),
            OsString::from("pip"),
            OsString::from("install"),
            OsString::from("--no-input"),
        ];
        if let Some(wheel_dir) = &spec.wheel_dir {
            pip_args.push(OsString::from("--no-index"));
            pip_args.push(OsString::from("--find-links"));
            pip_args.push(wheel_dir.clone().into_os_string());
        }
        for pkg in &spec.python_packages {
            pip_args.push(OsString::from(pkg));
        }
        let pip_summary = format!(
            "install Python packages into venv ({})",
            spec.python_packages.join(", ")
        );

        if let Some(host_python) = &spec.python {
            let py_env = python_worker_env(spec)?;
            steps.push(ProvisionStep {
                kind: ProvisionStepKind::CreatePythonVenv,
                program: host_python.clone(),
                args: vec![
                    OsString::from("-I"),
                    OsString::from("-m"),
                    OsString::from("venv"),
                    OsString::from("--clear"),
                    spec.venv_dir.clone().into_os_string(),
                ],
                env: py_env.clone(),
                summary: "create isolated Python virtual environment".to_owned(),
            });
            steps.push(ProvisionStep {
                kind: ProvisionStepKind::InstallPythonPackages,
                program: spec.venv_dir.join("bin/python3"),
                args: pip_args,
                env: py_env,
                summary: pip_summary,
            });
        } else {
            // Run SDK Python inside `flatpak run --user --devel` so it links against
            // the Flatpak runtime's glibc rather than the host OS's (e.g. SteamOS glibc 2.43
            // vs Freedesktop SDK 26.08 glibc 2.44).
            let venv_mount = spec
                .venv_dir
                .parent()
                .filter(|p| p.parent().is_some())
                .map(|p| flatpak_fs_arg(p, ""))
                .unwrap_or_else(|| flatpak_fs_arg(&spec.venv_dir, ":create"))?;
            let venv_args = vec![
                OsString::from("run"),
                OsString::from("--user"),
                OsString::from("--devel"),
                OsString::from("--unshare=network"),
                OsString::from("--nofilesystem=host"),
                OsString::from("--nofilesystem=home"),
                venv_mount,
                OsString::from("--env=LC_ALL=C"),
                OsString::from("--command=/usr/bin/python3"),
                OsString::from(&spec.sdk_ref),
                OsString::from("-I"),
                OsString::from("-m"),
                OsString::from("venv"),
                OsString::from("--clear"),
                spec.venv_dir.clone().into_os_string(),
            ];
            steps.push(ProvisionStep {
                kind: ProvisionStepKind::CreatePythonVenv,
                program: spec.flatpak.clone(),
                args: venv_args,
                env: flatpak_env.clone(),
                summary: "create isolated Python virtual environment".to_owned(),
            });

            let venv_python_path = spec.venv_dir.join("bin/python3");
            let venv_python_str = plain_utf8_path(
                &venv_python_path,
                "venv_dir must be valid UTF-8 without ':' for Flatpak",
            )?;
            let mut fp_pip_args = vec![
                OsString::from("run"),
                OsString::from("--user"),
                OsString::from("--devel"),
            ];
            if spec.wheel_dir.is_some() {
                fp_pip_args.push(OsString::from("--unshare=network"));
            } else {
                // `org.freedesktop.Sdk` does not grant network access by default; online
                // PyPI wheel installs require an explicit `--share=network` opt-in.
                fp_pip_args.push(OsString::from("--share=network"));
            }
            fp_pip_args.push(OsString::from("--nofilesystem=host"));
            fp_pip_args.push(OsString::from("--nofilesystem=home"));
            fp_pip_args.push(flatpak_fs_arg(&spec.venv_dir, "")?);
            if let Some(wheel_dir) = &spec.wheel_dir {
                fp_pip_args.push(flatpak_fs_arg(wheel_dir, ":ro")?);
            }
            fp_pip_args.push(OsString::from("--env=LC_ALL=C"));
            fp_pip_args.push(OsString::from("--env=PIP_NO_CACHE_DIR=1"));
            fp_pip_args.push(OsString::from("--env=PIP_DISABLE_PIP_VERSION_CHECK=1"));
            fp_pip_args.push(OsString::from(format!("--command={venv_python_str}")));
            fp_pip_args.push(OsString::from(&spec.sdk_ref));
            fp_pip_args.extend(pip_args);

            steps.push(ProvisionStep {
                kind: ProvisionStepKind::InstallPythonPackages,
                program: spec.flatpak.clone(),
                args: fp_pip_args,
                env: flatpak_env.clone(),
                summary: pip_summary,
            });
        }
    }

    if need_cpm {
        if let Some(cpm) = &spec.cpm {
            let git_program = resolve_git_in_tool_path(&spec.tool_path)
                .unwrap_or_else(|| spec.tool_path[0].join("git"));
            let cpm_env = cpm_worker_env(spec)?;
            steps.push(ProvisionStep {
                kind: ProvisionStepKind::PrepareCpmHeaders,
                program: git_program,
                args: vec![
                    OsString::from("--rx-cpm-dir"),
                    cpm.rx_cpm_dir.clone().into_os_string(),
                    OsString::from("--base-url"),
                    OsString::from(&cpm.base_url),
                ],
                env: cpm_env,
                summary: "prepare SHA-pinned RX_CPM C/C++ headers".to_owned(),
            });
        }
    }

    Ok(ProvisionPlan {
        steps,
        venv_dir: spec.venv_dir.clone(),
    })
}

/// Execute `plan` using the bounded worker runner.
///
/// Fails closed with [`ProvisionError::ConsentRequired`] unless `consent` is
/// [`ProvisionConsent::Granted`] before any directory is created or worker
/// process is spawned. Also binds `plan` to `spec` and refuses symlinks at
/// target directories.
pub fn run_provisioning<F>(
    spec: &ProvisionSpec,
    plan: &ProvisionPlan,
    consent: ProvisionConsent,
    observer: Option<ProvisionObserver>,
    mut cancelled: F,
) -> Result<ProvisionReport, ProvisionError>
where
    F: FnMut() -> bool,
{
    // 1. Fail closed unless consent was explicitly granted and the plan matches `spec`.
    if consent != ProvisionConsent::Granted {
        return Err(ProvisionError::ConsentRequired);
    }
    validate_spec(spec)?;
    verify_plan_matches_spec(spec, plan)?;
    if cancelled() {
        return Err(ProvisionError::Cancelled { step: None });
    }
    if plan.is_empty() {
        return Ok(ProvisionReport {
            executed_steps: Vec::new(),
            venv_dir: plan.venv_dir.clone(),
            venv_bin: plan.venv_dir.join("bin"),
            diagnostics: Vec::new(),
        });
    }

    // 2. Refuse symlinks/non-dirs at `wheel_dir`, `log_dir`, and `venv_dir` before spawning.
    if let Some(wheel_dir) = &spec.wheel_dir {
        reject_symlink_or_non_dir(wheel_dir, "wheel_dir")?;
    }
    ensure_private_dir(&spec.log_dir, "log_dir")?;
    reject_symlink_or_non_dir(&spec.venv_dir, "venv_dir")?;
    if plan
        .steps
        .iter()
        .any(|s| s.kind == ProvisionStepKind::CreatePythonVenv)
    {
        if let Some(parent) = spec.venv_dir.parent().filter(|p| !p.as_os_str().is_empty()) {
            ensure_private_dir(parent, "venv_dir parent")?;
        }
    }

    // 3. Execute each planned step sequentially inside a cleared-env contained worker.
    let mut executed_steps = Vec::with_capacity(plan.steps.len());
    let mut diagnostics = Vec::with_capacity(plan.steps.len());

    for (index, step) in plan.steps.iter().enumerate() {
        if cancelled() {
            return Err(ProvisionError::Cancelled {
                step: Some(step.kind),
            });
        }
        let step_kind = step.kind;
        if step_kind == ProvisionStepKind::PrepareCpmHeaders {
            let cpm = spec
                .cpm
                .as_ref()
                .ok_or(ProvisionError::InvalidSpec("missing cpm provisioning spec"))?;
            let git_program = resolve_git_in_tool_path(&spec.tool_path).ok_or_else(|| {
                ProvisionError::Launch {
                    step: step_kind,
                    detail: "git was not found in tool_path".to_owned(),
                }
            })?;
            let cpm_options = CpmProvisionOptions {
                git_program: Some(git_program),
                tool_path: spec.tool_path.clone(),
                home: Some(spec.home.clone()),
                clear_env: true,
                step_deadline: spec.step_deadline,
                max_log_bytes: spec.max_log_bytes,
                log_path: Some(spec.log_dir.join(PREPARE_CPM_HEADERS_LOG_NAME)),
            };
            let default_pins = DEFAULT_CPM_PINS;
            let pins = spec.cpm_pins.as_deref().unwrap_or(&default_pins);
            let step_observer = observer.as_ref().map(|obs| {
                let obs = obs.clone();
                move |line: &str| {
                    obs(step_kind, line);
                }
            });
            let obs_ref: Option<&dyn Fn(&str)> = step_observer
                .as_ref()
                .map(|closure| closure as &dyn Fn(&str));
            let cpm_report =
                prepare_cpm_headers_with_options(cpm, pins, &cpm_options, obs_ref, &mut cancelled)
                    .map_err(|err| map_cpm_error(step_kind, err))?;
            executed_steps.push(step_kind);
            diagnostics.push((step_kind, cpm_report.diagnostics));
            continue;
        }

        let log_id = NEXT_LOG_ID.fetch_add(1, Ordering::Relaxed);
        let log_path = spec.log_dir.join(format!(
            "provision-step-{index}-{}-{log_id}.log",
            std::process::id()
        ));
        let line_observer: Option<LineObserver> = observer.as_ref().map(|obs| {
            let obs = obs.clone();
            let observer: LineObserver = Arc::new(move |_stream, line| {
                obs(step_kind, line);
            });
            observer
        });

        let worker_spec = WorkerSpec {
            program: step.program.clone(),
            args: step.args.clone(),
            current_dir: spec.log_dir.clone(),
            clear_env: true,
            env: step.env.clone(),
            deadline: spec.step_deadline,
            log_path,
            max_log_bytes: spec.max_log_bytes,
            observer: line_observer,
        };

        let report = run_worker(&worker_spec, &mut cancelled)
            .map_err(|err| map_worker_error(step_kind, err))?;
        if !report.status.success() {
            return Err(ProvisionError::StepFailed {
                step: step_kind,
                status: report.status.code(),
                diagnostics: report.diagnostics,
            });
        }
        executed_steps.push(step_kind);
        diagnostics.push((step_kind, report.diagnostics));
    }

    Ok(ProvisionReport {
        executed_steps,
        venv_dir: plan.venv_dir.clone(),
        venv_bin: plan.venv_dir.join("bin"),
        diagnostics,
    })
}

/// Re-derives the full plan from `spec` and confirms `plan` contains a strictly
/// ordered, unmodified subset of steps targeting `spec.venv_dir`.
fn verify_plan_matches_spec(
    spec: &ProvisionSpec,
    plan: &ProvisionPlan,
) -> Result<(), ProvisionError> {
    if plan.venv_dir != spec.venv_dir {
        return Err(ProvisionError::InvalidSpec(
            "provisioning plan venv_dir does not match spec",
        ));
    }
    let expected = plan_provisioning(spec, None)?;
    let mut prev_kind: Option<ProvisionStepKind> = None;
    for step in &plan.steps {
        if let Some(prev) = prev_kind {
            if step.kind <= prev {
                return Err(ProvisionError::InvalidSpec(
                    "provisioning plan steps are out of order or duplicated",
                ));
            }
        }
        prev_kind = Some(step.kind);
        let Some(expected_step) = expected.steps.iter().find(|s| s.kind == step.kind) else {
            return Err(ProvisionError::InvalidSpec(
                "provisioning plan contains an unexpected step",
            ));
        };
        let step_matches = if step.kind == ProvisionStepKind::PrepareCpmHeaders {
            step.args == expected_step.args
                && step.env == expected_step.env
                && step.summary == expected_step.summary
                && (step.program == expected_step.program
                    || spec.tool_path.iter().any(|d| d.join("git") == step.program))
        } else {
            step == expected_step
        };
        if !step_matches {
            return Err(ProvisionError::InvalidSpec(
                "provisioning plan step does not match spec",
            ));
        }
    }
    Ok(())
}

/// Check `path` via `lstat`: returns `Ok(true)` if an existing real directory,
/// `Ok(false)` if absent, or `Err(UnsafePath)` if symlink or non-directory.
fn reject_symlink_or_non_dir(path: &Path, label: &'static str) -> Result<bool, ProvisionError> {
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(ProvisionError::UnsafePath(match label {
                    "log_dir" => "log_dir must not be a symlink",
                    "venv_dir" => "venv_dir must not be a symlink",
                    "venv_dir parent" => "venv_dir parent must not be a symlink",
                    "wheel_dir" => "wheel_dir must not be a symlink",
                    _ => "provisioning directory must not be a symlink",
                }));
            }
            if !meta.file_type().is_dir() {
                return Err(ProvisionError::UnsafePath(match label {
                    "log_dir" => "log_dir exists as a non-directory",
                    "venv_dir" => "venv_dir exists as a non-directory",
                    "venv_dir parent" => "venv_dir parent exists as a non-directory",
                    "wheel_dir" => "wheel_dir exists as a non-directory",
                    _ => "provisioning path exists as a non-directory",
                }));
            }
            Ok(true)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(ProvisionError::Io(format!("inspecting {label}: {err}"))),
    }
}

// Ensure `path` exists as a real non-symlink directory; when creating a missing directory, also reject a symlinked parent and set mode `0o700`.
fn ensure_private_dir(path: &Path, label: &'static str) -> Result<(), ProvisionError> {
    if reject_symlink_or_non_dir(path, label)? {
        return Ok(());
    }
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        if let Ok(meta) = fs::symlink_metadata(parent) {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(ProvisionError::UnsafePath(
                    "parent directory must be a real directory, not a symlink",
                ));
            }
        }
    }
    let mut builder = DirBuilder::new();
    builder.recursive(true).mode(0o700);
    builder
        .create(path)
        .map_err(|err| ProvisionError::Io(format!("creating {label}: {err}")))?;
    if !reject_symlink_or_non_dir(path, label)? {
        return Err(ProvisionError::Io(format!(
            "{label} missing after creation"
        )));
    }
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|err| ProvisionError::Io(format!("setting {label} permissions: {err}")))?;
    Ok(())
}

// Validate a path as UTF-8 without `:` (Flatpak `--filesystem=` uses `:` for suffixes).
fn plain_utf8_path<'a>(path: &'a Path, reason: &'static str) -> Result<&'a str, ProvisionError> {
    let text = path.to_str().ok_or(ProvisionError::InvalidSpec(reason))?;
    if text.contains(':') {
        return Err(ProvisionError::InvalidSpec(reason));
    }
    Ok(text)
}

// Build a `--filesystem=<path><suffix>` Flatpak bind-mount argument.
fn flatpak_fs_arg(path: &Path, suffix: &str) -> Result<OsString, ProvisionError> {
    let text = plain_utf8_path(path, "Flatpak filesystem path must be UTF-8 without ':'")?;
    Ok(OsString::from(format!("--filesystem={text}{suffix}")))
}

// Build a non-interactive `flatpak install --user` worker step.
fn flatpak_install_step(
    kind: ProvisionStepKind,
    flatpak: &Path,
    remote: &str,
    flatpak_ref: &str,
    env: &[(OsString, OsString)],
) -> ProvisionStep {
    ProvisionStep {
        kind,
        program: flatpak.to_path_buf(),
        args: vec![
            OsString::from("install"),
            OsString::from("--user"),
            OsString::from("--noninteractive"),
            OsString::from(remote),
            OsString::from(flatpak_ref),
        ],
        env: env.to_vec(),
        summary: format!("flatpak install --user {remote} {flatpak_ref}"),
    }
}

// Construct the minimal isolated environment for `flatpak --user` invocations.
fn flatpak_worker_env(spec: &ProvisionSpec) -> Result<Vec<(OsString, OsString)>, ProvisionError> {
    let path_list = std::env::join_paths(&spec.tool_path)
        .map_err(|_| ProvisionError::InvalidSpec("tool_path contains an invalid PATH entry"))?;
    let mut env = vec![
        (OsString::from("PATH"), path_list),
        (OsString::from("LC_ALL"), OsString::from("C")),
        (OsString::from("HOME"), spec.home.clone().into_os_string()),
        (
            OsString::from("XDG_DATA_HOME"),
            spec.data_home.clone().into_os_string(),
        ),
    ];
    if let Some(runtime_dir) = &spec.runtime_dir {
        env.push((
            OsString::from("XDG_RUNTIME_DIR"),
            runtime_dir.clone().into_os_string(),
        ));
    }
    Ok(env)
}

// Construct the minimal isolated environment for venv creation and cacheless `pip`.
fn python_worker_env(spec: &ProvisionSpec) -> Result<Vec<(OsString, OsString)>, ProvisionError> {
    let path_list = std::env::join_paths(&spec.tool_path)
        .map_err(|_| ProvisionError::InvalidSpec("tool_path contains an invalid PATH entry"))?;
    Ok(vec![
        (OsString::from("PATH"), path_list),
        (OsString::from("LC_ALL"), OsString::from("C")),
        (OsString::from("HOME"), spec.home.clone().into_os_string()),
        (OsString::from("PIP_NO_CACHE_DIR"), OsString::from("1")),
        (
            OsString::from("PIP_DISABLE_PIP_VERSION_CHECK"),
            OsString::from("1"),
        ),
    ])
}

/// Constructs the minimal isolated environment for `PrepareCpmHeaders` `git` invocations.
fn cpm_worker_env(spec: &ProvisionSpec) -> Result<Vec<(OsString, OsString)>, ProvisionError> {
    let path_list = std::env::join_paths(&spec.tool_path)
        .map_err(|_| ProvisionError::InvalidSpec("tool_path contains an invalid PATH entry"))?;
    Ok(vec![
        (OsString::from("PATH"), path_list),
        (OsString::from("LC_ALL"), OsString::from("C")),
        (OsString::from("HOME"), spec.home.clone().into_os_string()),
        (OsString::from("GIT_CONFIG_NOSYSTEM"), OsString::from("1")),
        (
            OsString::from("GIT_CONFIG_GLOBAL"),
            OsString::from("/dev/null"),
        ),
        (OsString::from("GIT_TERMINAL_PROMPT"), OsString::from("0")),
    ])
}

/// Translates a [`CpmProvisionError`] into a step-tagged [`ProvisionError`].
fn map_cpm_error(step: ProvisionStepKind, error: CpmProvisionError) -> ProvisionError {
    match error {
        CpmProvisionError::InvalidSpec(reason) => ProvisionError::InvalidSpec(reason),
        CpmProvisionError::UnsafePath(reason) => ProvisionError::UnsafePath(reason),
        CpmProvisionError::Cancelled => ProvisionError::Cancelled { step: Some(step) },
        CpmProvisionError::Timeout => ProvisionError::Timeout { step },
        CpmProvisionError::Launch(detail) => ProvisionError::Launch { step, detail },
        CpmProvisionError::Drain(detail) => ProvisionError::Drain { step, detail },
        CpmProvisionError::StepFailed {
            status,
            diagnostics,
        } => ProvisionError::StepFailed {
            step,
            status,
            diagnostics,
        },
        CpmProvisionError::Io(detail) => ProvisionError::Io(detail),
    }
}

// Translate a generic worker runner failure into a step-tagged `ProvisionError`.
fn map_worker_error(step: ProvisionStepKind, error: BuildError) -> ProvisionError {
    match error {
        BuildError::Cancelled => ProvisionError::Cancelled { step: Some(step) },
        BuildError::SharedLibraryWorkerTimeout => ProvisionError::Timeout { step },
        BuildError::SharedLibraryWorkerLaunch(err) => ProvisionError::Launch {
            step,
            detail: err.to_string(),
        },
        BuildError::SharedLibraryWorkerDrain(err) => ProvisionError::Drain {
            step,
            detail: err.to_string(),
        },
        BuildError::SharedLibraryDiagnostics(err) => ProvisionError::Diagnostics {
            step,
            detail: err.to_string(),
        },
        other => ProvisionError::Io(other.to_string()),
    }
}

/// Validates all paths, Flatpak refs, package specs, timeouts, and log limits in `spec`.
fn validate_spec(spec: &ProvisionSpec) -> Result<(), ProvisionError> {
    validate_abs_path(&spec.flatpak, "flatpak path must be absolute and plain")?;
    validate_abs_path(&spec.home, "home path must be absolute and plain")?;
    validate_abs_path(&spec.data_home, "data_home path must be absolute and plain")?;
    validate_abs_path(&spec.venv_dir, "venv_dir path must be absolute and plain")?;
    validate_abs_path(&spec.log_dir, "log_dir path must be absolute and plain")?;
    if let Some(runtime_dir) = &spec.runtime_dir {
        validate_abs_path(runtime_dir, "runtime_dir path must be absolute and plain")?;
    }
    if let Some(python) = &spec.python {
        validate_abs_path(python, "python path must be absolute and plain")?;
    }
    if let Some(wheel_dir) = &spec.wheel_dir {
        validate_abs_path(wheel_dir, "wheel_dir path must be absolute and plain")?;
    }
    if spec.tool_path.is_empty() || spec.tool_path.len() > MAX_TOOL_PATH_ENTRIES {
        return Err(ProvisionError::InvalidSpec(
            "tool_path length is out of bounds",
        ));
    }
    for dir in &spec.tool_path {
        validate_abs_path(dir, "tool_path entries must be absolute and plain")?;
    }
    validate_token(&spec.flatpak_remote, "invalid flatpak remote")?;
    validate_token(&spec.arch, "invalid arch")?;
    validate_token(&spec.branch, "invalid branch")?;
    validate_flatpak_ref(&spec.sdk_ref, "invalid sdk_ref")?;
    validate_flatpak_ref(&spec.llvm_extension_ref, "invalid llvm_extension_ref")?;
    if spec.python_packages.is_empty() || spec.python_packages.len() > MAX_PYTHON_PACKAGES {
        return Err(ProvisionError::InvalidSpec(
            "python_packages length is out of bounds",
        ));
    }
    for pkg in &spec.python_packages {
        validate_python_package(pkg)?;
    }
    if spec.step_deadline.is_zero() || spec.step_deadline > MAX_STEP_DEADLINE {
        return Err(ProvisionError::InvalidSpec(
            "step_deadline is out of bounds",
        ));
    }
    if spec.max_log_bytes == 0 || spec.max_log_bytes > MAX_PROVISION_LOG_BYTES {
        return Err(ProvisionError::InvalidSpec(
            "max_log_bytes is out of bounds",
        ));
    }
    if let Some(cpm) = &spec.cpm {
        validate_cpm_spec(cpm)
            .map_err(|err| map_cpm_error(ProvisionStepKind::PrepareCpmHeaders, err))?;
    }
    if let Some(pins) = &spec.cpm_pins {
        validate_cpm_pins(pins)
            .map_err(|err| map_cpm_error(ProvisionStepKind::PrepareCpmHeaders, err))?;
    }
    Ok(())
}

// Require `path` to be absolute with no NUL, CR/LF, or `..` parent traversal.
fn validate_abs_path(path: &Path, reason: &'static str) -> Result<(), ProvisionError> {
    if !path.is_absolute() {
        return Err(ProvisionError::InvalidSpec(reason));
    }
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.contains(&0) || bytes.contains(&b'\n') || bytes.contains(&b'\r') {
        return Err(ProvisionError::InvalidSpec(reason));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(ProvisionError::InvalidSpec(reason));
    }
    Ok(())
}

// Validate a plain ASCII identifier token without leading `-` or `.`/`..`.
fn validate_token(value: &str, reason: &'static str) -> Result<(), ProvisionError> {
    if value.is_empty()
        || value == "."
        || value == ".."
        || value.starts_with('-')
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(ProvisionError::InvalidSpec(reason));
    }
    Ok(())
}

// Validate a Flatpak ref (`id//branch` or `id/arch/branch`) without traversal or option flags.
fn validate_flatpak_ref(value: &str, reason: &'static str) -> Result<(), ProvisionError> {
    if value.is_empty()
        || value.starts_with('-')
        || value.starts_with('/')
        || value.ends_with('/')
        || value
            .split('/')
            .any(|seg| seg == "." || seg == ".." || seg.starts_with('-'))
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
    {
        return Err(ProvisionError::InvalidSpec(reason));
    }
    Ok(())
}

// Validate a Python package/constraint specifier, rejecting leading `-` flags.
fn validate_python_package(value: &str) -> Result<(), ProvisionError> {
    if value.is_empty()
        || value.starts_with('-')
        || !value.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'.' | b'_' | b'-' | b'=' | b'<' | b'>' | b'!' | b'~' | b','
                )
        })
    {
        return Err(ProvisionError::InvalidSpec("invalid python package spec"));
    }
    Ok(())
}
