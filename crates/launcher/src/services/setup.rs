//! Setup service trait and synthetic implementation (E4).

use std::fmt;
use std::path::PathBuf;

use oot_contracts::setup_progress::{
    AttemptId, CopyRefusalReason, SetupEvent, SetupFailure, SetupStage,
};
use oot_contracts::{copy_refusal_message, CopyIdentity, ToolchainConsent};
use oot_copy::synthetic::read_synthetic_fixture_directory;

/// Request passed to [`SetupService::run_setup`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SetupRequest {
    pub attempt: AttemptId,
    pub copy_identity: Option<CopyIdentity>,
    pub fixture_dir: Option<PathBuf>,
    pub nup_path: Option<PathBuf>,
    pub toolchain_consent: ToolchainConsent,
    pub cancelled: bool,
}

impl SetupRequest {
    /// Creates a synthetic setup request with no external fixture directory.
    pub const fn synthetic(attempt: AttemptId, toolchain_consent: ToolchainConsent) -> Self {
        Self {
            attempt,
            copy_identity: None,
            fixture_dir: None,
            nup_path: None,
            toolchain_consent,
            cancelled: false,
        }
    }

    /// Creates a setup request that verifies an authored synthetic copy directory.
    pub fn with_fixture(
        attempt: AttemptId,
        copy_identity: CopyIdentity,
        fixture_dir: PathBuf,
        toolchain_consent: ToolchainConsent,
    ) -> Self {
        Self {
            attempt,
            copy_identity: Some(copy_identity),
            fixture_dir: Some(fixture_dir),
            nup_path: None,
            toolchain_consent,
            cancelled: false,
        }
    }

    /// Creates a setup request targeting a NUP package file for production setup.
    pub fn for_nup(
        attempt: AttemptId,
        nup_path: PathBuf,
        toolchain_consent: ToolchainConsent,
    ) -> Self {
        Self {
            attempt,
            copy_identity: None,
            fixture_dir: None,
            nup_path: Some(nup_path),
            toolchain_consent,
            cancelled: false,
        }
    }
}

/// Progress update emitted during a setup attempt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SetupUpdate {
    pub event: Option<SetupEvent>,
    pub progress_per_mille: u16,
    pub stage_label: &'static str,
    pub status_message: String,
}

/// Terminal outcome returned by [`SetupService::run_setup`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SetupOutcome {
    pub attempt: AttemptId,
    pub generation_verified: bool,
    pub events: Vec<SetupEvent>,
}

/// Errors returned before a setup attempt can run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupServiceError {
    ToolchainConsentRequired,
    InvalidConfig(&'static str),
    UnsupportedOnHost,
}

impl fmt::Display for SetupServiceError {
    /// Formats a user-facing description of the setup preflight error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ToolchainConsentRequired => {
                f.write_str("explicit toolchain consent is required before running setup")
            }
            Self::InvalidConfig(reason) => write!(f, "invalid setup configuration: {reason}"),
            Self::UnsupportedOnHost => {
                f.write_str("production setup service is only supported on Linux and Windows")
            }
        }
    }
}

impl std::error::Error for SetupServiceError {}

/// Context passed to [`ShaderPrepHook::prepare_shaders`] after a game
/// generation has been built and verified, and before rollback generations are pruned.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ShaderPrepContext {
    pub attempt: AttemptId,
    pub generation_dir: PathBuf,
}

/// Summary returned by [`ShaderPrepHook::prepare_shaders`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ShaderPrepReport {
    pub warmed_pipelines: usize,
    pub summary: String,
}

/// Failure returned by [`ShaderPrepHook::prepare_shaders`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ShaderPrepError {
    Cancelled,
    Failed(String),
}

impl fmt::Display for ShaderPrepError {
    /// Formats a user-facing description of the shader preparation failure.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("shader preparation cancelled"),
            Self::Failed(reason) => write!(f, "shader preparation failed: {reason}"),
        }
    }
}

impl std::error::Error for ShaderPrepError {}

/// Pluggable post-build hook for on-device shader cache warmup.
pub trait ShaderPrepHook: fmt::Debug {
    /// Warms shader caches for `context.generation_dir`, reporting progress and polling `cancelled`.
    fn prepare_shaders(
        &mut self,
        context: &ShaderPrepContext,
        on_progress: &mut dyn FnMut(u16, &str),
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<ShaderPrepReport, ShaderPrepError>;
}

/// Default no-op [`ShaderPrepHook`] used when on-device shader warmup is not wired.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct NoopShaderPrepHook;

impl ShaderPrepHook for NoopShaderPrepHook {
    /// Reports immediate completion (`1000` per-mille, `0` warmed pipelines) unless `cancelled()` is true.
    fn prepare_shaders(
        &mut self,
        _context: &ShaderPrepContext,
        on_progress: &mut dyn FnMut(u16, &str),
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<ShaderPrepReport, ShaderPrepError> {
        if cancelled() {
            return Err(ShaderPrepError::Cancelled);
        }
        on_progress(1000, "Shader preparation skipped (no-op hook).");
        Ok(ShaderPrepReport {
            warmed_pipelines: 0,
            summary: "Shader preparation skipped (no-op hook).".to_owned(),
        })
    }
}

/// Trait abstracting copy verification and build execution for the launcher.
pub trait SetupService {
    /// Runs one setup attempt for `request`, invoking `on_update` as stages
    /// progress and returning the ordered [`SetupEvent`] sequence.
    fn run_setup(
        &mut self,
        request: &SetupRequest,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<SetupOutcome, SetupServiceError>;
}

/// Deterministic outcome scenarios for [`SyntheticSetupService`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyntheticScenario {
    Succeed,
    CopyRejected(CopyRefusalReason),
    BuildFailed,
    Cancelled(SetupStage),
}

/// Synthetic [`SetupService`] implementation for controller and headless tests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SyntheticSetupService {
    scenario: SyntheticScenario,
}

impl SyntheticSetupService {
    /// Creates a synthetic setup service defaulting to [`SyntheticScenario::Succeed`].
    pub const fn new() -> Self {
        Self {
            scenario: SyntheticScenario::Succeed,
        }
    }

    /// Creates a synthetic setup service fixed to `scenario`.
    pub const fn with_scenario(scenario: SyntheticScenario) -> Self {
        Self { scenario }
    }

    /// Updates the deterministic scenario used by subsequent `run_setup` calls.
    pub fn set_scenario(&mut self, scenario: SyntheticScenario) {
        self.scenario = scenario;
    }
}

impl Default for SyntheticSetupService {
    /// Returns [`SyntheticSetupService::new()`].
    fn default() -> Self {
        Self::new()
    }
}

impl SetupService for SyntheticSetupService {
    /// Simulates copy verification and synthetic build stages according to `self.scenario` and `request`.
    fn run_setup(
        &mut self,
        request: &SetupRequest,
        on_update: &mut dyn FnMut(SetupUpdate),
    ) -> Result<SetupOutcome, SetupServiceError> {
        if !request.toolchain_consent.allows_build() {
            return Err(SetupServiceError::ToolchainConsentRequired);
        }

        let attempt = request.attempt;
        let mut events = Vec::new();
        let mut emit = |event: SetupEvent,
                        progress_per_mille: u16,
                        stage_label: &'static str,
                        status_message: String| {
            events.push(event);
            on_update(SetupUpdate {
                event: Some(event),
                progress_per_mille,
                stage_label,
                status_message,
            });
        };

        if request.cancelled
            || matches!(
                self.scenario,
                SyntheticScenario::Cancelled(SetupStage::CopyVerification)
            )
        {
            emit(
                SetupEvent::Cancelled {
                    attempt,
                    stage: SetupStage::CopyVerification,
                },
                0,
                "Cancelled",
                "Setup cancelled during copy verification.".to_owned(),
            );
            return Ok(SetupOutcome {
                attempt,
                generation_verified: false,
                events,
            });
        }

        if let (Some(identity), Some(fixture_dir)) = (&request.copy_identity, &request.fixture_dir)
        {
            if let Err(err) = read_synthetic_fixture_directory(identity, fixture_dir) {
                let reason = err.refusal_reason();
                emit(
                    SetupEvent::Failed {
                        attempt,
                        failure: SetupFailure::CopyRejected { reason },
                    },
                    0,
                    "Failed",
                    copy_refusal_message(reason).to_owned(),
                );
                return Ok(SetupOutcome {
                    attempt,
                    generation_verified: false,
                    events,
                });
            }
        } else if let SyntheticScenario::CopyRejected(reason) = self.scenario {
            emit(
                SetupEvent::Failed {
                    attempt,
                    failure: SetupFailure::CopyRejected { reason },
                },
                0,
                "Failed",
                copy_refusal_message(reason).to_owned(),
            );
            return Ok(SetupOutcome {
                attempt,
                generation_verified: false,
                events,
            });
        }

        emit(
            SetupEvent::StageCompleted {
                attempt,
                stage: SetupStage::CopyVerification,
            },
            500,
            "Build",
            "Copy verified; building verified runtime...".to_owned(),
        );

        if matches!(
            self.scenario,
            SyntheticScenario::Cancelled(SetupStage::SyntheticBuild)
        ) {
            emit(
                SetupEvent::Cancelled {
                    attempt,
                    stage: SetupStage::SyntheticBuild,
                },
                500,
                "Cancelled",
                "Setup cancelled during build.".to_owned(),
            );
            return Ok(SetupOutcome {
                attempt,
                generation_verified: false,
                events,
            });
        }

        if matches!(self.scenario, SyntheticScenario::BuildFailed) {
            emit(
                SetupEvent::Failed {
                    attempt,
                    failure: SetupFailure::BuildFailed,
                },
                500,
                "Failed",
                "Local build failed.".to_owned(),
            );
            return Ok(SetupOutcome {
                attempt,
                generation_verified: false,
                events,
            });
        }

        emit(
            SetupEvent::StageCompleted {
                attempt,
                stage: SetupStage::SyntheticBuild,
            },
            1000,
            "Ready",
            "Setup complete.".to_owned(),
        );

        Ok(SetupOutcome {
            attempt,
            generation_verified: true,
            events,
        })
    }
}
