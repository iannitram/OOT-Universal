//! Runnable synthetic setup flow joining authored copy acceptance, build, and
//! the toolkit-independent setup progress contract.

use crate::{
    build_synthetic_snapshot, build_synthetic_snapshot_keyed,
    relink_progress::{parse_progress_line, ProgressEvent, RelinkStage},
    BuildConfig, BuildError, CompilerIdentity, TargetTriple,
};
use oot_contracts::{
    setup_progress::{
        AttemptId, BuildSubstage, CopyRefusalReason, ProductionBuildProgress, ProductionSetupEvent,
        ProductionSetupFailure, ProductionSetupNotice, ProductionSetupProgress,
        ProductionSetupStage, ProductionSetupState, RetryError, SetupEvent, SetupFailure,
        SetupProgress, SetupStage, SetupState,
    },
    CopyIdentity,
};
use oot_copy::{
    nup::NupMetadataError,
    synthetic::{read_synthetic_fixture_directory, FixtureDirectoryError},
};
use std::path::{Path, PathBuf};

/// Result of a successful setup attempt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SetupResult {
    pub attempt: u64,
    pub generation: PathBuf,
}

/// Setup failure while preserving the typed failure state in progress.
#[derive(Debug)]
pub enum SetupError {
    NotInProgress,
    Copy(FixtureDirectoryError),
    Build(BuildError),
}

impl std::fmt::Display for SetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotInProgress => f.write_str("setup attempt is not in progress"),
            Self::Copy(error) => write!(f, "synthetic copy verification failed: {error}"),
            Self::Build(error) => write!(f, "synthetic build failed: {error}"),
        }
    }
}

impl std::error::Error for SetupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Copy(error) => Some(error),
            Self::Build(error) => Some(error),
            Self::NotInProgress => None,
        }
    }
}

/// Coordinates one or more ordered synthetic setup attempts.
#[derive(Debug, Default)]
pub struct SetupRunner {
    progress: SetupProgress,
}

impl SetupRunner {
    pub fn new() -> Self {
        Self {
            progress: SetupProgress::new(),
        }
    }

    pub const fn state(&self) -> SetupState {
        self.progress.state()
    }

    /// Starts the next attempt after a failure or cancellation.
    pub fn retry(&mut self) -> Result<u64, RetryError> {
        self.progress.retry().map(|attempt| attempt.get())
    }

    /// Validates the authored fixture directory before any build output is
    /// created, then builds the accepted bytes and reports each state change.
    pub fn run<F, O>(
        &mut self,
        identity: &CopyIdentity,
        fixture_root: &Path,
        build: &BuildConfig,
        cancelled: F,
        observe: O,
    ) -> Result<SetupResult, SetupError>
    where
        F: FnMut() -> bool,
        O: FnMut(SetupState),
    {
        self.run_with(
            identity,
            fixture_root,
            cancelled,
            observe,
            |accepted, cancelled| build_synthetic_snapshot(build, accepted, cancelled),
        )
    }

    /// Validates the authored fixture directory before any build output is
    /// created, then reuses a verified keyed generation or builds and verifies
    /// a new one while reporting each state change.
    #[allow(clippy::too_many_arguments)]
    pub fn run_keyed<F, O>(
        &mut self,
        identity: &CopyIdentity,
        fixture_root: &Path,
        build: &BuildConfig,
        target: &TargetTriple,
        compiler: &CompilerIdentity,
        abi_version: u32,
        cancelled: F,
        observe: O,
    ) -> Result<SetupResult, SetupError>
    where
        F: FnMut() -> bool,
        O: FnMut(SetupState),
    {
        self.run_with(
            identity,
            fixture_root,
            cancelled,
            observe,
            |accepted, cancelled| {
                build_synthetic_snapshot_keyed(
                    build,
                    accepted,
                    target,
                    compiler,
                    abi_version,
                    cancelled,
                )
            },
        )
    }

    fn run_with<F, O, B>(
        &mut self,
        identity: &CopyIdentity,
        fixture_root: &Path,
        mut cancelled: F,
        mut observe: O,
        build_step: B,
    ) -> Result<SetupResult, SetupError>
    where
        F: FnMut() -> bool,
        O: FnMut(SetupState),
        B: FnOnce(
            &oot_copy::synthetic::OwnedSyntheticAcceptance,
            &mut F,
        ) -> Result<PathBuf, BuildError>,
    {
        let (attempt, stage) = match self.progress.state() {
            SetupState::InProgress { attempt, stage } => (attempt, stage),
            _ => return Err(SetupError::NotInProgress),
        };

        if cancelled() {
            self.progress
                .apply(SetupEvent::Cancelled { attempt, stage });
            observe(self.progress.state());
            return Err(SetupError::Build(BuildError::Cancelled));
        }

        let accepted = match read_synthetic_fixture_directory(identity, fixture_root) {
            Ok(accepted) => accepted,
            Err(error) => {
                self.progress.apply(SetupEvent::Failed {
                    attempt,
                    failure: SetupFailure::CopyRejected {
                        reason: error.refusal_reason(),
                    },
                });
                observe(self.progress.state());
                return Err(SetupError::Copy(error));
            }
        };
        self.progress
            .apply(SetupEvent::StageCompleted { attempt, stage });
        observe(self.progress.state());

        if cancelled() {
            self.progress.apply(SetupEvent::Cancelled {
                attempt,
                stage: SetupStage::SyntheticBuild,
            });
            observe(self.progress.state());
            return Err(SetupError::Build(BuildError::Cancelled));
        }

        let generation = match build_step(&accepted, &mut cancelled) {
            Ok(generation) => generation,
            Err(BuildError::Cancelled) => {
                self.progress.apply(SetupEvent::Cancelled {
                    attempt,
                    stage: SetupStage::SyntheticBuild,
                });
                observe(self.progress.state());
                return Err(SetupError::Build(BuildError::Cancelled));
            }
            Err(error) => {
                self.progress.apply(SetupEvent::Failed {
                    attempt,
                    failure: SetupFailure::BuildFailed,
                });
                observe(self.progress.state());
                return Err(SetupError::Build(error));
            }
        };
        self.progress.apply(SetupEvent::StageCompleted {
            attempt,
            stage: SetupStage::SyntheticBuild,
        });
        observe(self.progress.state());
        Ok(SetupResult {
            attempt: attempt.get(),
            generation,
        })
    }
}

/// Failure from a production copy verification or extraction gate, bridging B7
/// [`CopyRefusalReason`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyGateError {
    Rejected {
        reason: CopyRefusalReason,
        detail: String,
    },
    ExtractionFailed(String),
    Cancelled,
}

impl std::fmt::Display for CopyGateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rejected { reason, detail } => {
                write!(f, "copy rejected ({reason:?}): {detail}")
            }
            Self::ExtractionFailed(detail) => write!(f, "copy extraction failed: {detail}"),
            Self::Cancelled => f.write_str("copy gate cancelled"),
        }
    }
}

impl std::error::Error for CopyGateError {}

impl From<NupMetadataError> for CopyGateError {
    fn from(error: NupMetadataError) -> Self {
        match error {
            NupMetadataError::Cancelled => Self::Cancelled,
            other => Self::Rejected {
                reason: other.refusal_reason(),
                detail: other.to_string(),
            },
        }
    }
}

/// Failure from a production build, toolchain, source-staging, or publication step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildStepError {
    Failed(String),
    Cancelled,
}

impl std::fmt::Display for BuildStepError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed(detail) => write!(f, "build step failed: {detail}"),
            Self::Cancelled => f.write_str("build step cancelled"),
        }
    }
}

impl std::error::Error for BuildStepError {}

impl From<BuildError> for BuildStepError {
    fn from(error: BuildError) -> Self {
        match error {
            BuildError::Cancelled => Self::Cancelled,
            other => Self::Failed(other.to_string()),
        }
    }
}

/// Outcome of the toolchain preflight stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolchainCheckOutcome {
    Ready,
    NeedsProvision,
}

/// Outcome of the renderer build stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RendererBuildOutcome<R> {
    Built(R),
    Cached(R),
}

/// Copy verification and extraction boundary for [`ProductionSetupRunner`].
pub trait CopyGate {
    type VerifiedCopy;
    type ExtractedCopy;

    fn verify_copy(
        &mut self,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Self::VerifiedCopy, CopyGateError>;

    fn extract_copy(
        &mut self,
        verified: &Self::VerifiedCopy,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Self::ExtractedCopy, CopyGateError>;
}

/// Toolchain, source staging, build, and publication boundary for [`ProductionSetupRunner`].
pub trait ProductionBuildRunner<Extracted> {
    type StagedSource;
    type RendererArtifact;
    type GameArtifact;

    fn check_toolchain(
        &mut self,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<ToolchainCheckOutcome, BuildStepError>;

    fn provision_toolchain(
        &mut self,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<(), BuildStepError>;

    fn stage_source(
        &mut self,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Self::StagedSource, BuildStepError>;

    fn build_renderer(
        &mut self,
        source: &Self::StagedSource,
        progress: &mut dyn FnMut(ProgressEvent),
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<RendererBuildOutcome<Self::RendererArtifact>, BuildStepError>;

    fn build_game(
        &mut self,
        extracted: &Extracted,
        source: &Self::StagedSource,
        renderer: &Self::RendererArtifact,
        progress: &mut dyn FnMut(ProgressEvent),
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Self::GameArtifact, BuildStepError>;

    fn verify_and_publish(
        &mut self,
        game: &Self::GameArtifact,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<PathBuf, BuildStepError>;
}

/// Bridge C2 [`RelinkStage`] into the contract-level [`BuildSubstage`].
pub fn bridge_relink_stage(stage: RelinkStage) -> BuildSubstage {
    match stage {
        RelinkStage::Read => BuildSubstage::Read,
        RelinkStage::Lift => BuildSubstage::Lift,
        RelinkStage::Compile => BuildSubstage::Compile,
        RelinkStage::Finish => BuildSubstage::Finish,
    }
}

/// Bridge a parsed C2 [`ProgressEvent`] into the contract-level [`ProductionBuildProgress`].
pub fn bridge_progress_event(event: ProgressEvent) -> ProductionBuildProgress {
    match event {
        ProgressEvent::Stage { stage, text } => ProductionBuildProgress::Stage {
            substage: bridge_relink_stage(stage),
            text,
        },
        ProgressEvent::Progress { fraction } => ProductionBuildProgress::Progress { fraction },
        ProgressEvent::Step { fraction, text } => ProductionBuildProgress::Step { fraction, text },
        ProgressEvent::Error { text } => ProductionBuildProgress::Error { text },
        ProgressEvent::Times {
            total_secs,
            compile_secs,
            previous_secs,
        } => ProductionBuildProgress::Times {
            total_secs,
            compile_secs,
            previous_secs,
        },
        ProgressEvent::Done => ProductionBuildProgress::Done,
        ProgressEvent::Log { text } => ProductionBuildProgress::Log { text },
    }
}

/// Parse one raw emitter line via C2 [`parse_progress_line`] and bridge it.
pub fn parse_and_bridge_progress_line(line: &str) -> ProductionBuildProgress {
    bridge_progress_event(parse_progress_line(line))
}

/// Result of a completed production setup attempt.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProductionSetupResult {
    pub attempt: u64,
    pub generation: PathBuf,
}

/// Error returned by [`ProductionSetupRunner::run`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProductionSetupError {
    NotInProgress,
    Cancelled {
        stage: ProductionSetupStage,
    },
    Copy(CopyGateError),
    Build {
        stage: ProductionSetupStage,
        error: BuildStepError,
    },
}

impl std::fmt::Display for ProductionSetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotInProgress => f.write_str("production setup attempt is not in progress"),
            Self::Cancelled { stage } => write!(f, "production setup cancelled at {stage:?}"),
            Self::Copy(error) => write!(f, "production copy gate failed: {error}"),
            Self::Build { stage, error } => {
                write!(f, "production setup failed at {stage:?}: {error}")
            }
        }
    }
}

impl std::error::Error for ProductionSetupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Copy(error) => Some(error),
            Self::Build { error, .. } => Some(error),
            Self::NotInProgress | Self::Cancelled { .. } => None,
        }
    }
}

/// Coordinates ordered production setup attempts over generic [`CopyGate`] and
/// [`ProductionBuildRunner`] implementations.
#[derive(Debug)]
pub struct ProductionSetupRunner<C, B> {
    progress: ProductionSetupProgress,
    copy_gate: C,
    build_runner: B,
}

impl<C, B> ProductionSetupRunner<C, B>
where
    C: CopyGate,
    B: ProductionBuildRunner<C::ExtractedCopy>,
{
    pub fn new(copy_gate: C, build_runner: B) -> Self {
        Self {
            progress: ProductionSetupProgress::new(),
            copy_gate,
            build_runner,
        }
    }

    pub const fn state(&self) -> ProductionSetupState {
        self.progress.state()
    }

    pub fn retry(&mut self) -> Result<u64, RetryError> {
        self.progress.retry().map(|attempt| attempt.get())
    }

    pub fn copy_gate(&self) -> &C {
        &self.copy_gate
    }

    pub fn copy_gate_mut(&mut self) -> &mut C {
        &mut self.copy_gate
    }

    pub fn build_runner(&self) -> &B {
        &self.build_runner
    }

    pub fn build_runner_mut(&mut self) -> &mut B {
        &mut self.build_runner
    }

    /// Execute the ordered production setup pipeline, observing every state
    /// transition and bridged C2 build progress update.
    pub fn run<F, O>(
        &mut self,
        mut cancelled: F,
        mut observe: O,
    ) -> Result<ProductionSetupResult, ProductionSetupError>
    where
        F: FnMut() -> bool,
        O: FnMut(ProductionSetupNotice),
    {
        let attempt = match self.progress.state() {
            ProductionSetupState::InProgress {
                attempt,
                stage: ProductionSetupStage::CopyVerify,
            } => attempt,
            _ => return Err(ProductionSetupError::NotInProgress),
        };

        self.check_cancel(
            attempt,
            ProductionSetupStage::CopyVerify,
            &mut cancelled,
            &mut observe,
        )?;
        let verified = match self.copy_gate.verify_copy(&mut cancelled) {
            Ok(verified) => verified,
            Err(CopyGateError::Cancelled) => {
                return Err(self.record_cancel(
                    attempt,
                    ProductionSetupStage::CopyVerify,
                    &mut observe,
                ));
            }
            Err(error) => {
                let reason = match &error {
                    CopyGateError::Rejected { reason, .. } => *reason,
                    CopyGateError::ExtractionFailed(_) => CopyRefusalReason::Damaged,
                    CopyGateError::Cancelled => unreachable!(),
                };
                self.record_fail(
                    attempt,
                    ProductionSetupFailure::CopyRejected { reason },
                    &mut observe,
                );
                return Err(ProductionSetupError::Copy(error));
            }
        };
        self.record_complete(attempt, ProductionSetupStage::CopyVerify, &mut observe);

        self.check_cancel(
            attempt,
            ProductionSetupStage::CopyExtract,
            &mut cancelled,
            &mut observe,
        )?;
        let extracted = match self.copy_gate.extract_copy(&verified, &mut cancelled) {
            Ok(extracted) => extracted,
            Err(CopyGateError::Cancelled) => {
                return Err(self.record_cancel(
                    attempt,
                    ProductionSetupStage::CopyExtract,
                    &mut observe,
                ));
            }
            Err(error) => {
                self.record_fail(
                    attempt,
                    ProductionSetupFailure::CopyExtractionFailed,
                    &mut observe,
                );
                return Err(ProductionSetupError::Copy(error));
            }
        };
        self.record_complete(attempt, ProductionSetupStage::CopyExtract, &mut observe);

        self.check_cancel(
            attempt,
            ProductionSetupStage::ToolchainCheck,
            &mut cancelled,
            &mut observe,
        )?;
        let toolchain_outcome = self.run_build_step(
            attempt,
            ProductionSetupStage::ToolchainCheck,
            ProductionSetupFailure::ToolchainCheckFailed,
            &mut observe,
            |runner| runner.check_toolchain(&mut cancelled),
        )?;
        self.record_complete(attempt, ProductionSetupStage::ToolchainCheck, &mut observe);

        self.check_cancel(
            attempt,
            ProductionSetupStage::ToolchainProvision,
            &mut cancelled,
            &mut observe,
        )?;
        match toolchain_outcome {
            ToolchainCheckOutcome::Ready => {
                self.record_skip(
                    attempt,
                    ProductionSetupStage::ToolchainProvision,
                    &mut observe,
                );
            }
            ToolchainCheckOutcome::NeedsProvision => {
                self.run_build_step(
                    attempt,
                    ProductionSetupStage::ToolchainProvision,
                    ProductionSetupFailure::ToolchainProvisionFailed,
                    &mut observe,
                    |runner| runner.provision_toolchain(&mut cancelled),
                )?;
                self.record_complete(
                    attempt,
                    ProductionSetupStage::ToolchainProvision,
                    &mut observe,
                );
            }
        }

        self.check_cancel(
            attempt,
            ProductionSetupStage::SourceStage,
            &mut cancelled,
            &mut observe,
        )?;
        let staged_source = self.run_build_step(
            attempt,
            ProductionSetupStage::SourceStage,
            ProductionSetupFailure::SourceStageFailed,
            &mut observe,
            |runner| runner.stage_source(&mut cancelled),
        )?;
        self.record_complete(attempt, ProductionSetupStage::SourceStage, &mut observe);

        self.check_cancel(
            attempt,
            ProductionSetupStage::RendererBuild,
            &mut cancelled,
            &mut observe,
        )?;
        let renderer = match self.build_runner.build_renderer(
            &staged_source,
            &mut |event| {
                observe(ProductionSetupNotice::BuildProgress {
                    attempt,
                    stage: ProductionSetupStage::RendererBuild,
                    progress: bridge_progress_event(event),
                });
            },
            &mut cancelled,
        ) {
            Ok(outcome) => outcome,
            Err(BuildStepError::Cancelled) => {
                return Err(self.record_cancel(
                    attempt,
                    ProductionSetupStage::RendererBuild,
                    &mut observe,
                ));
            }
            Err(error) => {
                self.record_fail(
                    attempt,
                    ProductionSetupFailure::RendererBuildFailed,
                    &mut observe,
                );
                return Err(ProductionSetupError::Build {
                    stage: ProductionSetupStage::RendererBuild,
                    error,
                });
            }
        };
        let renderer = match renderer {
            RendererBuildOutcome::Built(artifact) => {
                self.record_complete(attempt, ProductionSetupStage::RendererBuild, &mut observe);
                artifact
            }
            RendererBuildOutcome::Cached(artifact) => {
                self.record_skip(attempt, ProductionSetupStage::RendererBuild, &mut observe);
                artifact
            }
        };

        self.check_cancel(
            attempt,
            ProductionSetupStage::GameBuild,
            &mut cancelled,
            &mut observe,
        )?;
        let game = match self.build_runner.build_game(
            &extracted,
            &staged_source,
            &renderer,
            &mut |event| {
                observe(ProductionSetupNotice::BuildProgress {
                    attempt,
                    stage: ProductionSetupStage::GameBuild,
                    progress: bridge_progress_event(event),
                });
            },
            &mut cancelled,
        ) {
            Ok(game) => game,
            Err(BuildStepError::Cancelled) => {
                return Err(self.record_cancel(
                    attempt,
                    ProductionSetupStage::GameBuild,
                    &mut observe,
                ));
            }
            Err(error) => {
                self.record_fail(
                    attempt,
                    ProductionSetupFailure::GameBuildFailed,
                    &mut observe,
                );
                return Err(ProductionSetupError::Build {
                    stage: ProductionSetupStage::GameBuild,
                    error,
                });
            }
        };
        self.record_complete(attempt, ProductionSetupStage::GameBuild, &mut observe);

        self.check_cancel(
            attempt,
            ProductionSetupStage::VerifyPublish,
            &mut cancelled,
            &mut observe,
        )?;
        let generation = self.run_build_step(
            attempt,
            ProductionSetupStage::VerifyPublish,
            ProductionSetupFailure::VerificationFailed,
            &mut observe,
            |runner| runner.verify_and_publish(&game, &mut cancelled),
        )?;
        self.record_complete(attempt, ProductionSetupStage::VerifyPublish, &mut observe);

        Ok(ProductionSetupResult {
            attempt: attempt.get(),
            generation,
        })
    }

    fn run_build_step<T, S, O>(
        &mut self,
        attempt: AttemptId,
        stage: ProductionSetupStage,
        failure: ProductionSetupFailure,
        observe: &mut O,
        step: S,
    ) -> Result<T, ProductionSetupError>
    where
        S: FnOnce(&mut B) -> Result<T, BuildStepError>,
        O: FnMut(ProductionSetupNotice),
    {
        match step(&mut self.build_runner) {
            Ok(value) => Ok(value),
            Err(BuildStepError::Cancelled) => Err(self.record_cancel(attempt, stage, observe)),
            Err(error) => {
                self.record_fail(attempt, failure, observe);
                Err(ProductionSetupError::Build { stage, error })
            }
        }
    }

    fn check_cancel<F, O>(
        &mut self,
        attempt: AttemptId,
        stage: ProductionSetupStage,
        cancelled: &mut F,
        observe: &mut O,
    ) -> Result<(), ProductionSetupError>
    where
        F: FnMut() -> bool,
        O: FnMut(ProductionSetupNotice),
    {
        if cancelled() {
            Err(self.record_cancel(attempt, stage, observe))
        } else {
            Ok(())
        }
    }

    fn record_cancel<O>(
        &mut self,
        attempt: AttemptId,
        stage: ProductionSetupStage,
        observe: &mut O,
    ) -> ProductionSetupError
    where
        O: FnMut(ProductionSetupNotice),
    {
        self.progress
            .apply(ProductionSetupEvent::Cancelled { attempt, stage });
        observe(ProductionSetupNotice::State(self.progress.state()));
        ProductionSetupError::Cancelled { stage }
    }

    fn record_fail<O>(
        &mut self,
        attempt: AttemptId,
        failure: ProductionSetupFailure,
        observe: &mut O,
    ) where
        O: FnMut(ProductionSetupNotice),
    {
        self.progress
            .apply(ProductionSetupEvent::Failed { attempt, failure });
        observe(ProductionSetupNotice::State(self.progress.state()));
    }

    fn record_complete<O>(
        &mut self,
        attempt: AttemptId,
        stage: ProductionSetupStage,
        observe: &mut O,
    ) where
        O: FnMut(ProductionSetupNotice),
    {
        self.progress
            .apply(ProductionSetupEvent::StageCompleted { attempt, stage });
        observe(ProductionSetupNotice::State(self.progress.state()));
    }

    fn record_skip<O>(&mut self, attempt: AttemptId, stage: ProductionSetupStage, observe: &mut O)
    where
        O: FnMut(ProductionSetupNotice),
    {
        self.progress
            .apply(ProductionSetupEvent::StageSkipped { attempt, stage });
        observe(ProductionSetupNotice::State(self.progress.state()));
    }
}
