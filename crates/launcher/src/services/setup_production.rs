//! Production Linux setup service (E6, Issue #288).
//!
//! Orchestrates the full Linux setup pipeline behind [`SetupService`]:
//! 1. Copy gate: [`accept_nup_stable_with_options`] + [`extract_nup`] (bridging
//!    [`CopyRefusalReason`] onto [`SetupFailure::CopyRejected`]).
//! 2. Toolchain preflight and consent-gated provisioning: [`probe_toolchain`];
//!    when unsatisfied, requires [`ToolchainConsent::Granted`] before running
//!    [`plan_provisioning`] + [`run_provisioning`] and re-probing.
//! 3. Pinned source staging, production cache key, game build, and retention:
//!    [`stage_relink_source`] -> [`compute_production_cache_key`] ->
//!    [`build_relink_game`] (forwarding C2 `relink_progress` updates) ->
//!    [`prune_relink_game_generations`].
//! 4. Post-build [`ShaderPrepHook`] execution before declaring the generation
//!    ready.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;

use oot_build_probe::provision::{
    plan_provisioning, run_provisioning, ProvisionConsent, ProvisionError, ProvisionObserver,
    ProvisionReport, ProvisionSpec, ProvisionStepKind,
};
use oot_build_probe::relink_progress::{ProgressEvent, RelinkStage};
use oot_build_probe::relink_source::{stage_relink_source, PatchManifest, SourceProvenance};
use oot_build_probe::toolchain::{
    probe_toolchain, ToolchainFailure, ToolchainReport, ToolchainSpec,
};
use oot_build_probe::{
    build_relink_game, compute_production_cache_key, prune_relink_game_generations,
    verify_keyed_relink_game_generation, BuildError, CpuBaseline, GameBuildSpec,
    GameRetentionPolicy, GameRetentionReport, GameRetentionRequest, GameSandbox,
    ProductionCacheKey, ProductionCacheKeyInputs, DEFAULT_CPU_BASELINE, RELINK_VERSION,
};
use oot_contracts::setup_progress::{
    AttemptId, CopyRefusalReason, ProductionSetupEvent, ProductionSetupFailure,
    ProductionSetupProgress, ProductionSetupStage, SetupEvent, SetupFailure, SetupStage,
};
use oot_contracts::{copy_refusal_message, ToolchainConsent};
use oot_copy::extract::{extract_nup, ExtractError};
use oot_copy::nup::{
    accept_nup_stable_with_options, FileSource, NupMetadataError, RomFsByteBudget,
};

use super::setup::{
    NoopShaderPrepHook, SetupOutcome, SetupRequest, SetupService, SetupServiceError, SetupUpdate,
    ShaderPrepContext, ShaderPrepError, ShaderPrepHook, ShaderPrepReport,
};

static NEXT_STAGE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Explicit configuration for [`ProductionSetupService`].
#[derive(Clone, Debug)]
pub struct ProductionSetupConfig {
    /// Default NUP package path (overridden when [`SetupRequest::nup_path`] is `Some`).
    pub nup_path: Option<PathBuf>,
    /// Required RomFS asset paths verified against `RESTBL` during NUP acceptance.
    pub required_assets: Vec<String>,
    /// RomFS byte budget enforced during NUP acceptance.
    pub romfs_budget: RomFsByteBudget,
    /// Destination directory holding `exefs/`, `romfs/`, and `extract.manifest`.
    pub extracted_dir: PathBuf,
    /// Toolchain preflight specification (`probe_toolchain`).
    pub toolchain: ToolchainSpec,
    /// Optional provisioning specification (`plan_provisioning` + `run_provisioning`).
    pub provision: Option<ProvisionSpec>,
    /// Local git object directory (`.git` or bare repository) holding the pinned commit.
    pub git_dir: PathBuf,
    /// Pinned commit and ordered hash-verified patch series manifest.
    pub patch_manifest: PatchManifest,
    /// Directory containing patch files declared in `patch_manifest`.
    pub patch_dir: PathBuf,
    /// Parent directory under which temporary per-attempt source trees are staged.
    pub source_staging_root: PathBuf,
    /// Output root holding immutable `generation-*` game directories.
    pub output_root: PathBuf,
    /// Optional explicit Python 3 executable path for `build_relink_game`.
    /// When `None`, resolves `python3` from the probed/provisioned toolchain `search_dirs`.
    pub game_python: Option<PathBuf>,
    /// Additional read-only directories exposed to the game build sandbox.
    pub read_only_dirs: Vec<PathBuf>,
    /// Sandbox mode for `build_relink_game`.
    pub sandbox: GameSandbox,
    /// Parallel compile jobs (`1..=64`) for `build_relink_game`.
    pub jobs: u32,
    /// Maximum runtime for `build_relink_game`.
    pub build_deadline: Duration,
    /// CPU baseline token included in `ProductionCacheKey`.
    pub cpu_baseline: CpuBaseline,
    /// Build option tokens included in `ProductionCacheKey`.
    pub build_options: Vec<String>,
    /// Retention policy enforced by `prune_relink_game_generations`.
    pub retention_policy: GameRetentionPolicy,
    /// Prior last-good rollback generations (newest first) prioritized during retention.
    pub rollback_generations: Vec<PathBuf>,
    /// Additional generations currently in use (never deleted during retention).
    pub in_use_generations: Vec<PathBuf>,
}

impl ProductionSetupConfig {
    /// Creates a configuration with safe defaults (`Direct` sandbox, 2 jobs,
    /// `DEFAULT_CPU_BASELINE`, release options, and default retention policy).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        extracted_dir: PathBuf,
        toolchain: ToolchainSpec,
        git_dir: PathBuf,
        patch_manifest: PatchManifest,
        patch_dir: PathBuf,
        source_staging_root: PathBuf,
        output_root: PathBuf,
    ) -> Self {
        Self {
            nup_path: None,
            required_assets: Vec::new(),
            romfs_budget: RomFsByteBudget::default(),
            extracted_dir,
            toolchain,
            provision: None,
            git_dir,
            patch_manifest,
            patch_dir,
            source_staging_root,
            output_root,
            game_python: None,
            read_only_dirs: Vec::new(),
            sandbox: GameSandbox::Direct,
            jobs: 2,
            build_deadline: Duration::from_secs(3600),
            cpu_baseline: CpuBaseline::new(DEFAULT_CPU_BASELINE)
                .expect("DEFAULT_CPU_BASELINE must be valid"),
            build_options: vec![
                "RX_RELEASE=1".to_owned(),
                format!("RELINK_VERSION={RELINK_VERSION}"),
            ],
            retention_policy: GameRetentionPolicy::default(),
            rollback_generations: Vec::new(),
            in_use_generations: Vec::new(),
        }
    }
}

/// Detailed report produced by one [`ProductionSetupService`] attempt.
///
/// All diagnostic strings are redacted of host paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProductionSetupReport {
    pub outcome: SetupOutcome,
    pub accepted_digest: Option<[u8; 32]>,
    pub toolchain: Option<ToolchainReport>,
    pub provision: Option<ProvisionReport>,
    pub provenance: Option<SourceProvenance>,
    pub cache_key: Option<ProductionCacheKey>,
    pub generation: Option<PathBuf>,
    pub retention: Option<GameRetentionReport>,
    pub shader_prep: Option<ShaderPrepReport>,
    pub production_events: Vec<ProductionSetupEvent>,
    pub error_summary: Option<String>,
}

impl ProductionSetupReport {
    fn empty(attempt: AttemptId) -> Self {
        Self {
            outcome: SetupOutcome {
                attempt,
                generation_verified: false,
                events: Vec::new(),
            },
            accepted_digest: None,
            toolchain: None,
            provision: None,
            provenance: None,
            cache_key: None,
            generation: None,
            retention: None,
            shader_prep: None,
            production_events: Vec::new(),
            error_summary: None,
        }
    }
}

/// Linux production [`SetupService`] orchestrating NUP verification/extraction,
/// consent-gated toolchain provisioning, pinned source staging, keyed game
/// build, generation retention pruning, and post-build shader preparation.
#[derive(Debug)]
pub struct ProductionSetupService {
    config: ProductionSetupConfig,
    shader_hook: Box<dyn ShaderPrepHook>,
    cancel_flag: Arc<AtomicBool>,
    last_report: Option<ProductionSetupReport>,
}

impl ProductionSetupService {
    /// Creates a [`ProductionSetupService`] with the default [`NoopShaderPrepHook`].
    pub fn new(config: ProductionSetupConfig) -> Self {
        Self::with_shader_prep_hook(config, Box::new(NoopShaderPrepHook))
    }

    /// Creates a [`ProductionSetupService`] with a custom [`ShaderPrepHook`].
    pub fn with_shader_prep_hook(
        config: ProductionSetupConfig,
        shader_hook: Box<dyn ShaderPrepHook>,
    ) -> Self {
        Self {
            config,
            shader_hook,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            last_report: None,
        }
    }

    /// Replaces the post-build [`ShaderPrepHook`].
    pub fn set_shader_prep_hook(&mut self, shader_hook: Box<dyn ShaderPrepHook>) {
        self.shader_hook = shader_hook;
    }

    /// Returns a shared cancellation handle that aborts an in-flight setup run.
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel_flag)
    }

    /// Signals cancellation for the current/next setup run.
    pub fn cancel(&self) {
        self.cancel_flag.store(true, Ordering::Relaxed);
    }

    /// Returns the detailed report from the most recent setup attempt.
    pub fn last_report(&self) -> Option<&ProductionSetupReport> {
        self.last_report.as_ref()
    }

    /// Runs the full production setup pipeline and returns the detailed report.
    pub fn run_production_setup(
        &mut self,
        request: &SetupRequest,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<ProductionSetupReport, SetupServiceError> {
        let mut never = || false;
        self.run_production_setup_with_cancel(request, &mut never, on_update)
    }

    /// Runs the full production setup pipeline with an additional cancellation
    /// callback polled throughout copy verification, extraction, provisioning,
    /// build, and shader preparation.
    pub fn run_production_setup_with_cancel(
        &mut self,
        request: &SetupRequest,
        cancelled: &mut dyn FnMut() -> bool,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<ProductionSetupReport, SetupServiceError> {
        let nup_path = self.validate_config(request)?;
        let report = self.execute_pipeline(request, &nup_path, cancelled, on_update)?;
        self.last_report = Some(report.clone());
        Ok(report)
    }

    fn validate_config(&self, request: &SetupRequest) -> Result<PathBuf, SetupServiceError> {
        let nup_path = request
            .nup_path
            .as_deref()
            .or(self.config.nup_path.as_deref())
            .ok_or(SetupServiceError::InvalidConfig(
                "NUP package path is required",
            ))?;
        validate_plain_absolute(nup_path, "nup_path must be an absolute path without '..'")?;
        if let Some(parent) = nup_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            validate_no_symlink_ancestors(
                parent,
                "nup_path parent directories must not be symlinks",
            )?;
        }

        validate_non_symlink_dir(
            &self.config.extracted_dir,
            false,
            "extracted_dir must be an absolute non-symlink directory without '..'",
        )?;
        validate_non_symlink_dir(
            &self.config.git_dir,
            true,
            "git_dir must be an existing absolute non-symlink directory without '..'",
        )?;
        validate_non_symlink_dir(
            &self.config.patch_dir,
            true,
            "patch_dir must be an existing absolute non-symlink directory without '..'",
        )?;
        validate_non_symlink_dir(
            &self.config.source_staging_root,
            false,
            "source_staging_root must be an absolute non-symlink directory without '..'",
        )?;
        validate_non_symlink_dir(
            &self.config.output_root,
            false,
            "output_root must be an absolute non-symlink directory without '..'",
        )?;

        if self.config.toolchain.search_dirs.is_empty() {
            return Err(SetupServiceError::InvalidConfig(
                "toolchain.search_dirs must not be empty",
            ));
        }
        for dir in &self.config.toolchain.search_dirs {
            validate_plain_absolute(
                dir,
                "toolchain.search_dirs entries must be absolute paths without '..'",
            )?;
        }
        for dir in &self.config.toolchain.pkg_config_path {
            validate_plain_absolute(
                dir,
                "toolchain.pkg_config_path entries must be absolute paths without '..'",
            )?;
        }
        if let Some(prefix) = &self.config.toolchain.ffmpeg_prefix {
            validate_plain_absolute(
                prefix,
                "toolchain.ffmpeg_prefix must be an absolute path without '..'",
            )?;
        }
        validate_non_symlink_dir(
            &self.config.toolchain.rx_cpm,
            false,
            "toolchain.rx_cpm must be an absolute non-symlink directory without '..'",
        )?;
        validate_non_symlink_dir(
            &self.config.toolchain.work_dir,
            false,
            "toolchain.work_dir must be an absolute non-symlink directory without '..'",
        )?;
        validate_plain_absolute(
            &self.config.toolchain.cpuinfo_path,
            "toolchain.cpuinfo_path must be an absolute path without '..'",
        )?;

        if let Some(provision) = &self.config.provision {
            validate_plain_absolute(
                &provision.flatpak,
                "provision.flatpak must be an absolute path without '..'",
            )?;
            validate_non_symlink_dir(
                &provision.home,
                false,
                "provision.home must be an absolute non-symlink directory without '..'",
            )?;
            validate_non_symlink_dir(
                &provision.data_home,
                false,
                "provision.data_home must be an absolute non-symlink directory without '..'",
            )?;
            validate_non_symlink_dir(
                &provision.venv_dir,
                false,
                "provision.venv_dir must be an absolute non-symlink directory without '..'",
            )?;
            validate_non_symlink_dir(
                &provision.log_dir,
                false,
                "provision.log_dir must be an absolute non-symlink directory without '..'",
            )?;
            if let Some(runtime_dir) = &provision.runtime_dir {
                validate_plain_absolute(
                    runtime_dir,
                    "provision.runtime_dir must be an absolute path without '..'",
                )?;
            }
            if let Some(python) = &provision.python {
                validate_plain_absolute(
                    python,
                    "provision.python must be an absolute path without '..'",
                )?;
            }
            if let Some(wheel_dir) = &provision.wheel_dir {
                validate_non_symlink_dir(
                    wheel_dir,
                    false,
                    "provision.wheel_dir must be an absolute non-symlink directory without '..'",
                )?;
            }
            for dir in &provision.tool_path {
                validate_plain_absolute(
                    dir,
                    "provision.tool_path entries must be absolute paths without '..'",
                )?;
            }
        }

        if let Some(python) = &self.config.game_python {
            validate_plain_absolute(python, "game_python must be an absolute path without '..'")?;
        }
        for dir in &self.config.read_only_dirs {
            validate_plain_absolute(
                dir,
                "read_only_dirs entries must be absolute paths without '..'",
            )?;
        }
        for path in &self.config.rollback_generations {
            validate_non_symlink_dir(
                path,
                false,
                "rollback_generations entries must be absolute non-symlink paths without '..'",
            )?;
        }
        for path in &self.config.in_use_generations {
            validate_non_symlink_dir(
                path,
                false,
                "in_use_generations entries must be absolute non-symlink paths without '..'",
            )?;
        }
        if let GameSandbox::Flatpak {
            flatpak,
            home,
            data_home,
            runtime_dir,
            ..
        } = &self.config.sandbox
        {
            validate_plain_absolute(
                flatpak,
                "sandbox.flatpak must be an absolute path without '..'",
            )?;
            validate_non_symlink_dir(
                home,
                false,
                "sandbox.home must be an absolute non-symlink directory without '..'",
            )?;
            validate_non_symlink_dir(
                data_home,
                false,
                "sandbox.data_home must be an absolute non-symlink directory without '..'",
            )?;
            validate_plain_absolute(
                runtime_dir,
                "sandbox.runtime_dir must be an absolute path without '..'",
            )?;
        }

        Ok(nup_path.to_path_buf())
    }

    fn execute_pipeline(
        &mut self,
        request: &SetupRequest,
        nup_path: &Path,
        cancelled: &mut dyn FnMut() -> bool,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<ProductionSetupReport, SetupServiceError> {
        let attempt = request.attempt;
        let mut ctx = PipelineCtx::new(
            attempt,
            request.cancelled,
            Arc::clone(&self.cancel_flag),
            cancelled,
            on_update,
        );

        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::CopyVerify,
                SetupStage::CopyVerification,
                0,
                "Setup cancelled during copy verification.",
            );
            return Ok(ctx.report);
        }

        let Some(accepted) = self.run_copy_gate(nup_path, &mut ctx) else {
            return Ok(ctx.report);
        };

        let Some((effective_toolchain, toolchain_report, extra_ro_dirs)) =
            self.run_toolchain_stage(request.toolchain_consent, &mut ctx)?
        else {
            return Ok(ctx.report);
        };

        let Some(generation) = self.run_source_and_build_stage(
            &accepted,
            &effective_toolchain,
            &toolchain_report,
            extra_ro_dirs,
            &mut ctx,
        ) else {
            return Ok(ctx.report);
        };

        self.run_shader_prep_stage(generation, &mut ctx);
        Ok(ctx.report)
    }

    fn run_copy_gate(
        &self,
        nup_path: &Path,
        ctx: &mut PipelineCtx<'_>,
    ) -> Option<oot_copy::nup::AcceptedCopy> {
        let attempt = ctx.attempt;
        ctx.emit_progress(10, "Copy verification", "Verifying game copy...");

        let mut source = match FileSource::open(nup_path) {
            Ok(src) => src,
            Err(err) => {
                if matches!(err, NupMetadataError::Cancelled) || ctx.is_cancelled() {
                    ctx.record_cancelled(
                        ProductionSetupStage::CopyVerify,
                        SetupStage::CopyVerification,
                        0,
                        "Setup cancelled during copy verification.",
                    );
                } else {
                    let reason = err.refusal_reason();
                    ctx.record_copy_rejected(
                        ProductionSetupFailure::CopyRejected { reason },
                        reason,
                        0,
                    );
                }
                return None;
            }
        };

        let req_assets: Vec<&str> = self
            .config
            .required_assets
            .iter()
            .map(String::as_str)
            .collect();
        let copy_cancel = AtomicBool::new(false);
        let mut last_verify_pm = 10u16;
        let accepted = {
            let mut on_romfs = |prog: oot_copy::nup::RomFsVerifyProgress| {
                if ctx.is_cancelled() {
                    copy_cancel.store(true, Ordering::Relaxed);
                    return;
                }
                let total = prog.total_files.max(1);
                let pm = 10 + ((prog.files_verified.min(total) * 115) / total) as u16;
                if pm > last_verify_pm {
                    last_verify_pm = pm;
                    ctx.emit_progress(pm, "Copy verification", "Verifying game copy contents...");
                }
            };
            accept_nup_stable_with_options(
                &mut source,
                &req_assets,
                self.config.romfs_budget,
                &mut on_romfs,
                &copy_cancel,
            )
        };
        let accepted = match accepted {
            Ok(accepted) => accepted,
            Err(err) => {
                if matches!(err, NupMetadataError::Cancelled) || ctx.is_cancelled() {
                    ctx.record_cancelled(
                        ProductionSetupStage::CopyVerify,
                        SetupStage::CopyVerification,
                        last_verify_pm,
                        "Setup cancelled during copy verification.",
                    );
                } else {
                    let reason = err.refusal_reason();
                    ctx.record_copy_rejected(
                        ProductionSetupFailure::CopyRejected { reason },
                        reason,
                        last_verify_pm,
                    );
                }
                return None;
            }
        };
        ctx.report.accepted_digest = Some(accepted.accepted_digest());
        ctx.record_prod(ProductionSetupEvent::StageCompleted {
            attempt,
            stage: ProductionSetupStage::CopyVerify,
        });

        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::CopyExtract,
                SetupStage::CopyVerification,
                125,
                "Setup cancelled before copy extraction.",
            );
            return None;
        }

        if let Some(parent) = self
            .config
            .extracted_dir
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
        {
            if let Err(err) = ensure_real_dir_tree(parent) {
                let reason = map_io_refusal(&err);
                ctx.record_copy_rejected(ProductionSetupFailure::CopyExtractionFailed, reason, 125);
                return None;
            }
        }

        ctx.emit_progress(125, "Copy extraction", "Extracting verified game copy...");

        let extract_cancel = AtomicBool::new(false);
        let mut last_extract_pm = 125u16;
        let extract_res = {
            let mut on_extract = |prog: oot_copy::extract::ExtractProgress| {
                if ctx.is_cancelled() {
                    extract_cancel.store(true, Ordering::Relaxed);
                    return;
                }
                let total = prog.total_files.max(1);
                let pm = 125 + ((prog.files_completed.min(total) * 125) / total) as u16;
                if pm > last_extract_pm {
                    last_extract_pm = pm;
                    ctx.emit_progress(pm, "Copy extraction", "Extracting verified game files...");
                }
            };
            extract_nup(
                &accepted,
                &mut source,
                &self.config.extracted_dir,
                &mut on_extract,
                &extract_cancel,
            )
        };
        if let Err(err) = extract_res {
            if matches!(err, ExtractError::Cancelled) || ctx.is_cancelled() {
                ctx.record_cancelled(
                    ProductionSetupStage::CopyExtract,
                    SetupStage::CopyVerification,
                    last_extract_pm,
                    "Setup cancelled during copy extraction.",
                );
            } else {
                let reason = map_extract_error_reason(&err);
                ctx.record_copy_rejected(
                    ProductionSetupFailure::CopyExtractionFailed,
                    reason,
                    last_extract_pm,
                );
            }
            return None;
        }

        ctx.record_prod(ProductionSetupEvent::StageCompleted {
            attempt,
            stage: ProductionSetupStage::CopyExtract,
        });
        ctx.emit_setup_event(
            SetupEvent::StageCompleted {
                attempt,
                stage: SetupStage::CopyVerification,
            },
            250,
            "Toolchain",
            "Copy verified and extracted; checking build toolchain...",
        );
        Some(accepted)
    }

    fn run_toolchain_stage(
        &self,
        consent: ToolchainConsent,
        ctx: &mut PipelineCtx<'_>,
    ) -> Result<Option<(ToolchainSpec, ToolchainReport, Vec<PathBuf>)>, SetupServiceError> {
        let attempt = ctx.attempt;
        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::ToolchainCheck,
                SetupStage::SyntheticBuild,
                250,
                "Setup cancelled before toolchain check.",
            );
            return Ok(None);
        }

        let mut effective_toolchain = self.config.toolchain.clone();
        let mut extra_ro_dirs = self.config.read_only_dirs.clone();

        let toolchain_report = match probe_toolchain(&effective_toolchain) {
            Ok(tc_report) => {
                ctx.record_prod(ProductionSetupEvent::StageCompleted {
                    attempt,
                    stage: ProductionSetupStage::ToolchainCheck,
                });
                ctx.record_prod(ProductionSetupEvent::StageSkipped {
                    attempt,
                    stage: ProductionSetupStage::ToolchainProvision,
                });
                ctx.emit_progress(350, "Toolchain", "Build toolchain verified.");
                tc_report
            }
            Err(failure) => {
                // Fail closed when toolchain is missing/unsatisfied without explicit Granted consent.
                if consent != ToolchainConsent::Granted {
                    return Err(SetupServiceError::ToolchainConsentRequired);
                }

                ctx.record_prod(ProductionSetupEvent::StageCompleted {
                    attempt,
                    stage: ProductionSetupStage::ToolchainCheck,
                });

                let Some(provision_spec) = &self.config.provision else {
                    ctx.record_build_failed(
                        ProductionSetupFailure::ToolchainProvisionFailed,
                        260,
                        &redacted_toolchain_failure(&failure),
                    );
                    return Ok(None);
                };

                ctx.emit_progress(270, "Provisioning", "Planning toolchain provisioning...");

                let probe_err: Result<ToolchainReport, ToolchainFailure> = Err(failure);
                let plan = match plan_provisioning(provision_spec, Some(&probe_err)) {
                    Ok(plan) => plan,
                    Err(err) => {
                        ctx.record_build_failed(
                            ProductionSetupFailure::ToolchainProvisionFailed,
                            270,
                            &redacted_provision_error(&err),
                        );
                        return Ok(None);
                    }
                };

                let (tx, rx) = mpsc::channel::<ProvisionStepKind>();
                let observer: ProvisionObserver = Arc::new(move |step, _line| {
                    let _ = tx.send(step);
                });
                let mut seen_steps = BTreeSet::new();
                let prov_res = {
                    let mut drain_provision = || {
                        while let Ok(step) = rx.try_recv() {
                            if seen_steps.insert(step) {
                                let (pm, msg) = provision_step_progress(step);
                                ctx.emit_progress(pm, "Provisioning", msg);
                            }
                        }
                        ctx.is_cancelled()
                    };
                    run_provisioning(
                        provision_spec,
                        &plan,
                        ProvisionConsent::Granted,
                        Some(observer),
                        &mut drain_provision,
                    )
                };

                let prov_report = match prov_res {
                    Ok(rep) => rep,
                    Err(ProvisionError::Cancelled { .. }) => {
                        ctx.record_cancelled(
                            ProductionSetupStage::ToolchainProvision,
                            SetupStage::SyntheticBuild,
                            290,
                            "Setup cancelled during toolchain provisioning.",
                        );
                        return Ok(None);
                    }
                    Err(err) => {
                        ctx.record_build_failed(
                            ProductionSetupFailure::ToolchainProvisionFailed,
                            290,
                            &redacted_provision_error(&err),
                        );
                        return Ok(None);
                    }
                };

                if is_real_dir(&prov_report.venv_bin)
                    && !effective_toolchain
                        .search_dirs
                        .contains(&prov_report.venv_bin)
                {
                    effective_toolchain.prepend_search_dir(prov_report.venv_bin.clone());
                }
                if is_real_dir(&prov_report.venv_dir)
                    && !extra_ro_dirs.contains(&prov_report.venv_dir)
                {
                    extra_ro_dirs.push(prov_report.venv_dir.clone());
                }
                if let Some(fp_dirs) = ToolchainSpec::try_flatpak_user_dirs(
                    &provision_spec.data_home,
                    &provision_spec.arch,
                    &provision_spec.branch,
                ) {
                    for dir in fp_dirs {
                        if is_real_dir(&dir) && !effective_toolchain.search_dirs.contains(&dir) {
                            effective_toolchain.search_dirs.push(dir);
                        }
                    }
                }
                ctx.report.provision = Some(prov_report);

                ctx.emit_progress(340, "Toolchain", "Re-verifying provisioned toolchain...");

                match probe_toolchain(&effective_toolchain) {
                    Ok(tc_report) => {
                        ctx.record_prod(ProductionSetupEvent::StageCompleted {
                            attempt,
                            stage: ProductionSetupStage::ToolchainProvision,
                        });
                        ctx.emit_progress(350, "Toolchain", "Toolchain provisioned and verified.");
                        tc_report
                    }
                    Err(reprobe_err) => {
                        ctx.record_build_failed(
                            ProductionSetupFailure::ToolchainProvisionFailed,
                            340,
                            &redacted_toolchain_failure(&reprobe_err),
                        );
                        return Ok(None);
                    }
                }
            }
        };

        ctx.report.toolchain = Some(toolchain_report.clone());
        Ok(Some((effective_toolchain, toolchain_report, extra_ro_dirs)))
    }

    fn run_source_and_build_stage(
        &self,
        accepted: &oot_copy::nup::AcceptedCopy,
        effective_toolchain: &ToolchainSpec,
        toolchain_report: &ToolchainReport,
        extra_ro_dirs: Vec<PathBuf>,
        ctx: &mut PipelineCtx<'_>,
    ) -> Option<PathBuf> {
        let attempt = ctx.attempt;
        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::SourceStage,
                SetupStage::SyntheticBuild,
                350,
                "Setup cancelled before source staging.",
            );
            return None;
        }

        if ensure_real_dir_tree(&self.config.source_staging_root).is_err() {
            ctx.record_build_failed(
                ProductionSetupFailure::SourceStageFailed,
                355,
                "Failed to prepare source staging directory.",
            );
            return None;
        }

        ctx.emit_progress(360, "Source staging", "Staging pinned recompiler source...");

        let seq = NEXT_STAGE_SEQ.fetch_add(1, Ordering::Relaxed);
        let staged_source_dir = self.config.source_staging_root.join(format!(
            "source-attempt-{}-{}-{seq}",
            attempt.get(),
            std::process::id()
        ));
        let _source_guard = StagingDirGuard(staged_source_dir.clone());

        let provenance = match stage_relink_source(
            &self.config.git_dir,
            &self.config.patch_manifest,
            &self.config.patch_dir,
            &staged_source_dir,
        ) {
            Ok(prov) => prov,
            Err(_) => {
                ctx.record_build_failed(
                    ProductionSetupFailure::SourceStageFailed,
                    360,
                    "Failed to stage and verify recompiler source.",
                );
                return None;
            }
        };
        ctx.report.provenance = Some(provenance.clone());
        ctx.record_prod(ProductionSetupEvent::StageCompleted {
            attempt,
            stage: ProductionSetupStage::SourceStage,
        });
        ctx.record_prod(ProductionSetupEvent::StageSkipped {
            attempt,
            stage: ProductionSetupStage::RendererBuild,
        });

        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::GameBuild,
                SetupStage::SyntheticBuild,
                400,
                "Setup cancelled before game build.",
            );
            return None;
        }

        let option_refs: Vec<&str> = self
            .config
            .build_options
            .iter()
            .map(String::as_str)
            .collect();
        let cache_key = match compute_production_cache_key(&ProductionCacheKeyInputs {
            accepted_copy_digest: accepted.accepted_digest(),
            relink_pin: &provenance.pin,
            patch_series_digest: &provenance.series_digest,
            compiler: &toolchain_report.compiler,
            target: &toolchain_report.target,
            cpu_baseline: &self.config.cpu_baseline,
            build_options: &option_refs,
        }) {
            Ok(key) => key,
            Err(_) => {
                ctx.record_build_failed(
                    ProductionSetupFailure::GameBuildFailed,
                    400,
                    "Invalid build cache key inputs.",
                );
                return None;
            }
        };
        ctx.report.cache_key = Some(cache_key);

        let Some(python) = self
            .config
            .game_python
            .clone()
            .or_else(|| resolve_python_in_search_dirs(&effective_toolchain.search_dirs))
        else {
            ctx.record_build_failed(
                ProductionSetupFailure::GameBuildFailed,
                400,
                "Python executable not found in verified toolchain.",
            );
            return None;
        };

        let mut game_spec = GameBuildSpec::new(
            staged_source_dir,
            self.config.extracted_dir.clone(),
            effective_toolchain.rx_cpm.clone(),
            python,
            self.config.sandbox.clone(),
            provenance.series_digest.clone(),
            toolchain_report.compiler.clone(),
            toolchain_report.target.clone(),
        );
        game_spec.tool_path = effective_toolchain.search_dirs.clone();
        game_spec.pkg_config_path = effective_toolchain.pkg_config_path.clone();
        game_spec.read_only_dirs = extra_ro_dirs;
        game_spec.jobs = self.config.jobs;
        game_spec.deadline = self.config.build_deadline;
        game_spec.relink_pin = provenance.pin;
        game_spec.cpu_baseline = self.config.cpu_baseline.clone();
        game_spec.build_options = self.config.build_options.clone();

        ctx.emit_progress(400, "Build", "Building verified game runtime...");

        let mut progress_tracker = BuildProgressTracker::new();
        let build_result = {
            let on_update = &mut *ctx.on_update;
            let cancelled_cb = &mut *ctx.cancelled_cb;
            let request_cancelled = ctx.request_cancelled;
            let cancel_flag = &ctx.cancel_flag;
            build_relink_game(
                &game_spec,
                accepted,
                &self.config.output_root,
                |progress_event| {
                    if let Some((pm, stage_label, msg)) = progress_tracker.map(&progress_event) {
                        on_update(SetupUpdate {
                            event: None,
                            progress_per_mille: pm,
                            stage_label,
                            status_message: msg,
                        });
                    }
                },
                || request_cancelled || cancel_flag.load(Ordering::Relaxed) || cancelled_cb(),
            )
        };

        let generation = match build_result {
            Ok(gen_dir) => gen_dir,
            Err(BuildError::Cancelled) => {
                ctx.record_cancelled(
                    ProductionSetupStage::GameBuild,
                    SetupStage::SyntheticBuild,
                    progress_tracker.last_pm,
                    "Setup cancelled during game build.",
                );
                return None;
            }
            Err(_) => {
                ctx.record_build_failed(
                    ProductionSetupFailure::GameBuildFailed,
                    progress_tracker.last_pm,
                    "Game build failed; any prior verified generation was preserved.",
                );
                return None;
            }
        };
        ctx.record_prod(ProductionSetupEvent::StageCompleted {
            attempt,
            stage: ProductionSetupStage::GameBuild,
        });

        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::VerifyPublish,
                SetupStage::SyntheticBuild,
                900,
                "Setup cancelled before generation verification.",
            );
            return None;
        }

        if verify_keyed_relink_game_generation(&generation, cache_key, accepted.accepted_digest())
            .is_err()
        {
            ctx.record_build_failed(
                ProductionSetupFailure::VerificationFailed,
                905,
                "Published generation failed key verification.",
            );
            return None;
        }

        ctx.emit_progress(910, "Retention", "Pruning older build generations...");

        let retention_report = match prune_relink_game_generations(&GameRetentionRequest {
            output_root: &self.config.output_root,
            active: Some(&generation),
            rollback_order: &self.config.rollback_generations,
            in_use: &self.config.in_use_generations,
            policy: &self.config.retention_policy,
        }) {
            Ok(ret) => ret,
            Err(_) => {
                ctx.record_build_failed(
                    ProductionSetupFailure::VerificationFailed,
                    920,
                    "Generation retention pruning failed.",
                );
                return None;
            }
        };
        ctx.report.retention = Some(retention_report);
        ctx.report.generation = Some(generation.clone());
        Some(generation)
    }

    fn run_shader_prep_stage(&mut self, generation: PathBuf, ctx: &mut PipelineCtx<'_>) {
        if ctx.is_cancelled() {
            ctx.record_cancelled(
                ProductionSetupStage::VerifyPublish,
                SetupStage::SyntheticBuild,
                950,
                "Setup cancelled before shader preparation.",
            );
            return;
        }

        ctx.emit_progress(950, "Shader prep", "Preparing shader cache...");

        let attempt = ctx.attempt;
        let shader_ctx = ShaderPrepContext {
            attempt,
            generation_dir: generation,
        };
        let mut hook_updates = Vec::new();
        let hook_res = {
            let mut on_hook_progress = |hook_pm: u16, msg: &str| {
                let scaled = 950 + ((hook_pm.min(1000) as u32 * 45) / 1000) as u16;
                hook_updates.push((scaled.min(995), sanitize_status_message(msg)));
            };
            let mut check_cancel = || ctx.is_cancelled();
            self.shader_hook
                .prepare_shaders(&shader_ctx, &mut on_hook_progress, &mut check_cancel)
        };
        for (pm, msg) in hook_updates {
            ctx.emit_progress(pm, "Shader prep", &msg);
        }

        let shader_report = match hook_res {
            Ok(rep) => rep,
            Err(ShaderPrepError::Cancelled) => {
                ctx.record_cancelled(
                    ProductionSetupStage::VerifyPublish,
                    SetupStage::SyntheticBuild,
                    950,
                    "Setup cancelled during shader preparation.",
                );
                return;
            }
            Err(ShaderPrepError::Failed(_)) => {
                ctx.record_build_failed(
                    ProductionSetupFailure::VerificationFailed,
                    950,
                    "Post-build shader preparation failed.",
                );
                return;
            }
        };

        ctx.report.shader_prep = Some(shader_report);
        ctx.record_prod(ProductionSetupEvent::StageCompleted {
            attempt,
            stage: ProductionSetupStage::VerifyPublish,
        });
        ctx.report.outcome.generation_verified = true;
        ctx.emit_setup_event(
            SetupEvent::StageCompleted {
                attempt,
                stage: SetupStage::SyntheticBuild,
            },
            1000,
            "Ready",
            "Setup complete.",
        );
    }
}

struct PipelineCtx<'a> {
    attempt: AttemptId,
    request_cancelled: bool,
    cancel_flag: Arc<AtomicBool>,
    cancelled_cb: &'a mut dyn FnMut() -> bool,
    on_update: &'a mut dyn FnMut(SetupUpdate),
    prod_progress: ProductionSetupProgress,
    report: ProductionSetupReport,
}

impl<'a> PipelineCtx<'a> {
    fn new(
        attempt: AttemptId,
        request_cancelled: bool,
        cancel_flag: Arc<AtomicBool>,
        cancelled_cb: &'a mut dyn FnMut() -> bool,
        on_update: &'a mut dyn FnMut(SetupUpdate),
    ) -> Self {
        let mut prod_progress = ProductionSetupProgress::new();
        while prod_progress.attempt() != attempt {
            let cur = prod_progress.attempt();
            if cur.get() > attempt.get() {
                break;
            }
            prod_progress.apply(ProductionSetupEvent::Cancelled {
                attempt: cur,
                stage: ProductionSetupStage::CopyVerify,
            });
            if prod_progress.retry().is_err() {
                break;
            }
        }
        Self {
            attempt,
            request_cancelled,
            cancel_flag,
            cancelled_cb,
            on_update,
            prod_progress,
            report: ProductionSetupReport::empty(attempt),
        }
    }

    fn is_cancelled(&mut self) -> bool {
        self.request_cancelled || self.cancel_flag.load(Ordering::Relaxed) || (self.cancelled_cb)()
    }

    fn record_prod(&mut self, ev: ProductionSetupEvent) {
        self.prod_progress.apply(ev);
        self.report.production_events.push(ev);
    }

    fn emit_progress(&mut self, progress_per_mille: u16, stage_label: &'static str, msg: &str) {
        (self.on_update)(SetupUpdate {
            event: None,
            progress_per_mille,
            stage_label,
            status_message: sanitize_status_message(msg),
        });
    }

    fn emit_setup_event(
        &mut self,
        event: SetupEvent,
        progress_per_mille: u16,
        stage_label: &'static str,
        msg: &str,
    ) {
        self.report.outcome.events.push(event);
        (self.on_update)(SetupUpdate {
            event: Some(event),
            progress_per_mille,
            stage_label,
            status_message: sanitize_status_message(msg),
        });
    }

    fn record_cancelled(
        &mut self,
        prod_stage: ProductionSetupStage,
        stage: SetupStage,
        progress_per_mille: u16,
        msg: &str,
    ) {
        self.record_prod(ProductionSetupEvent::Cancelled {
            attempt: self.attempt,
            stage: prod_stage,
        });
        self.emit_setup_event(
            SetupEvent::Cancelled {
                attempt: self.attempt,
                stage,
            },
            progress_per_mille,
            "Cancelled",
            msg,
        );
    }

    fn record_copy_rejected(
        &mut self,
        prod_failure: ProductionSetupFailure,
        reason: CopyRefusalReason,
        progress_per_mille: u16,
    ) {
        self.record_prod(ProductionSetupEvent::Failed {
            attempt: self.attempt,
            failure: prod_failure,
        });
        let msg = copy_refusal_message(reason);
        self.report.error_summary = Some(msg.to_owned());
        self.emit_setup_event(
            SetupEvent::Failed {
                attempt: self.attempt,
                failure: SetupFailure::CopyRejected { reason },
            },
            progress_per_mille,
            "Failed",
            msg,
        );
    }

    fn record_build_failed(
        &mut self,
        prod_failure: ProductionSetupFailure,
        progress_per_mille: u16,
        msg: &str,
    ) {
        self.record_prod(ProductionSetupEvent::Failed {
            attempt: self.attempt,
            failure: prod_failure,
        });
        let clean = sanitize_status_message(msg);
        self.report.error_summary = Some(clean.clone());
        self.emit_setup_event(
            SetupEvent::Failed {
                attempt: self.attempt,
                failure: SetupFailure::BuildFailed,
            },
            progress_per_mille,
            "Failed",
            &clean,
        );
    }
}

impl SetupService for ProductionSetupService {
    fn run_setup(
        &mut self,
        request: &SetupRequest,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<SetupOutcome, SetupServiceError> {
        let report = self.run_production_setup(request, on_update)?;
        Ok(report.outcome)
    }
}

struct StagingDirGuard(PathBuf);

impl Drop for StagingDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct BuildProgressTracker {
    last_pm: u16,
    substage: RelinkStage,
    saw_step: bool,
}

impl BuildProgressTracker {
    fn new() -> Self {
        Self {
            last_pm: 400,
            substage: RelinkStage::Read,
            saw_step: false,
        }
    }

    fn substage_range(stage: RelinkStage) -> (u16, u16, &'static str) {
        match stage {
            RelinkStage::Read => (400, 500, "Build (read)"),
            RelinkStage::Lift => (500, 650, "Build (lift)"),
            RelinkStage::Compile => (650, 850, "Build (compile)"),
            RelinkStage::Finish => (850, 900, "Build (finish)"),
        }
    }

    fn map(&mut self, event: &ProgressEvent) -> Option<(u16, &'static str, String)> {
        match event {
            ProgressEvent::Stage { stage, text } => {
                self.substage = *stage;
                let (base, _, label) = Self::substage_range(*stage);
                self.last_pm = self.last_pm.max(base);
                let msg = sanitize_status_message(text);
                let msg = if msg.is_empty() {
                    "Building game runtime...".to_owned()
                } else {
                    msg
                };
                Some((self.last_pm, label, msg))
            }
            ProgressEvent::Progress { fraction } => {
                let (base, top, label) = Self::substage_range(self.substage);
                let span = (top - base) as f64;
                let candidate = base + (fraction.clamp(0.0, 1.0) * span).round() as u16;
                if !self.saw_step {
                    self.last_pm = self.last_pm.max(candidate).min(900);
                }
                Some((self.last_pm, label, "Building game runtime...".to_owned()))
            }
            ProgressEvent::Step { fraction, text } => {
                self.saw_step = true;
                let candidate = 400 + (fraction.clamp(0.0, 1.0) * 500.0).round() as u16;
                self.last_pm = self.last_pm.max(candidate).min(900);
                let msg = sanitize_status_message(text);
                let msg = if msg.is_empty() {
                    "Building game runtime...".to_owned()
                } else {
                    msg
                };
                Some((self.last_pm, "Build", msg))
            }
            ProgressEvent::Error { text } => {
                let msg = sanitize_status_message(text);
                let msg = if msg.is_empty() {
                    "Build error reported.".to_owned()
                } else {
                    msg
                };
                Some((self.last_pm, "Build", msg))
            }
            ProgressEvent::Done => {
                self.last_pm = 900;
                Some((900, "Build", "Game build artifacts produced.".to_owned()))
            }
            ProgressEvent::Times { .. } | ProgressEvent::Log { .. } => None,
        }
    }
}

fn sanitize_status_message(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let has_forbidden = trimmed
        .chars()
        .any(|c| matches!(c, '/' | '\\' | '~' | '\0' | '\r' | '\n'));
    if has_forbidden {
        return "<redacted>".to_owned();
    }
    let has_drive = trimmed.split_whitespace().any(|word| {
        let b = word.as_bytes();
        b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
    });
    if has_drive {
        return "<redacted>".to_owned();
    }
    trimmed.to_owned()
}

fn provision_step_progress(step: ProvisionStepKind) -> (u16, &'static str) {
    match step {
        ProvisionStepKind::InstallFlatpakSdk => (280, "Installing Flatpak SDK runtime..."),
        ProvisionStepKind::InstallFlatpakLlvmExtension => {
            (300, "Installing Flatpak LLVM toolchain extension...")
        }
        ProvisionStepKind::CreatePythonVenv => (320, "Creating isolated Python environment..."),
        ProvisionStepKind::InstallPythonPackages => {
            (335, "Installing required Python build modules...")
        }
    }
}

fn redacted_toolchain_failure(failure: &ToolchainFailure) -> String {
    sanitize_status_message(&failure.to_string())
}

fn redacted_provision_error(err: &ProvisionError) -> String {
    match err {
        ProvisionError::ConsentRequired => {
            "Explicit toolchain consent is required before provisioning.".to_owned()
        }
        ProvisionError::InvalidSpec(_) => {
            "Invalid toolchain provisioning configuration.".to_owned()
        }
        ProvisionError::UnsafePath(_) => "Unsafe toolchain provisioning path rejected.".to_owned(),
        ProvisionError::Cancelled { .. } => "Toolchain provisioning cancelled.".to_owned(),
        ProvisionError::Timeout { step } => format!("Provisioning step {step:?} timed out."),
        ProvisionError::StepFailed { step, status, .. } => {
            format!("Provisioning step {step:?} failed ({status:?}).")
        }
        ProvisionError::Launch { step, .. } => {
            format!("Failed to launch provisioning step {step:?}.")
        }
        ProvisionError::Drain { step, .. } => {
            format!("Failed to drain provisioning step {step:?}.")
        }
        ProvisionError::Diagnostics { step, .. } => {
            format!("Failed to read diagnostics for provisioning step {step:?}.")
        }
        ProvisionError::Io(_) => "Toolchain provisioning I/O error.".to_owned(),
    }
}

fn map_extract_error_reason(err: &ExtractError) -> CopyRefusalReason {
    match err {
        ExtractError::Nup(nup_err) => nup_err.refusal_reason(),
        ExtractError::SourceMismatch
        | ExtractError::UnsafePath(_)
        | ExtractError::SymlinkRefused(_) => CopyRefusalReason::FileChanged,
        ExtractError::Cancelled => CopyRefusalReason::Incomplete,
        ExtractError::SizeMismatch { .. }
        | ExtractError::DigestMismatch { .. }
        | ExtractError::InvalidManifest(_)
        | ExtractError::Io(_) => CopyRefusalReason::Damaged,
    }
}

fn map_io_refusal(err: &io::Error) -> CopyRefusalReason {
    match err.kind() {
        io::ErrorKind::NotFound => CopyRefusalReason::Incomplete,
        _ => CopyRefusalReason::FileChanged,
    }
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_dir())
}

fn resolve_python_in_search_dirs(search_dirs: &[PathBuf]) -> Option<PathBuf> {
    search_dirs
        .iter()
        .map(|dir| dir.join("python3"))
        .find(|candidate| {
            fs::symlink_metadata(candidate).is_ok_and(|meta| {
                !meta.file_type().is_symlink()
                    && meta.is_file()
                    && meta.permissions().mode() & 0o111 != 0
            })
        })
}

fn validate_plain_absolute(path: &Path, reason: &'static str) -> Result<(), SetupServiceError> {
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return Err(SetupServiceError::InvalidConfig(reason));
    }
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.contains(&0) || bytes.contains(&b'\n') || bytes.contains(&b'\r') {
        return Err(SetupServiceError::InvalidConfig(reason));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(SetupServiceError::InvalidConfig(reason));
    }
    Ok(())
}

fn validate_no_symlink_ancestors(
    path: &Path,
    reason: &'static str,
) -> Result<(), SetupServiceError> {
    let mut cursor = PathBuf::new();
    for component in path.components() {
        cursor.push(component.as_os_str());
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(SetupServiceError::InvalidConfig(reason));
                }
                if cursor != path && !meta.file_type().is_dir() {
                    return Err(SetupServiceError::InvalidConfig(reason));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => break,
            Err(_) => return Err(SetupServiceError::InvalidConfig(reason)),
        }
    }
    Ok(())
}

fn validate_non_symlink_dir(
    path: &Path,
    must_exist: bool,
    reason: &'static str,
) -> Result<(), SetupServiceError> {
    validate_plain_absolute(path, reason)?;
    validate_no_symlink_ancestors(path, reason)?;
    match fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                return Err(SetupServiceError::InvalidConfig(reason));
            }
            Ok(())
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound && !must_exist => Ok(()),
        Err(_) => Err(SetupServiceError::InvalidConfig(reason)),
    }
}

fn ensure_real_dir_tree(dir: &Path) -> io::Result<()> {
    let mut cursor = PathBuf::new();
    for component in dir.components() {
        cursor.push(component.as_os_str());
        match fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "directory component is not a real directory",
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&cursor)?;
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}
