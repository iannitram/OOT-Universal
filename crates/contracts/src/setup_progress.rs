//! Toolkit-independent setup progress probe driven by synthetic events.
//!
//! The probe accepts only an outcome for the active attempt and its current
//! stage. Completing a stage advances once; completing the final stage reaches
//! `Ready`. Failure and cancellation are terminal until an explicit retry.
//! Outcomes from an earlier attempt, or for a different stage, have no effect.
//! The probe emits no effects and performs no copy or build work.

/// Monotonically assigned identity for one attempt within a setup model.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct AttemptId(u64);

impl AttemptId {
    /// Returns the numeric identity for logging or event correlation.
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// The fixed, ordered stages in the synthetic setup flow.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupStage {
    CopyVerification,
    SyntheticBuild,
}

/// Plain refusal category for a rejected game copy.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum CopyRefusalReason {
    /// Not the expected base game / program ID or invalid container.
    WrongGame,
    /// Expected update version or update record is missing or duplicated.
    WrongUpdate,
    /// Build ID, NSO/ExeFS format, or resource-table version is unsupported.
    WrongBuild,
    /// Hash, size, framing, decompression, or structural integrity check failed.
    Damaged,
    /// Required files (main, NPDM, resource table, or required RomFS assets) are missing.
    Incomplete,
    /// Source file was not a regular file or changed while being verified.
    FileChanged,
}

/// A typed reason a setup attempt failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupFailure {
    CopyRejected { reason: CopyRefusalReason },
    BuildFailed,
}

impl SetupFailure {
    /// Returns the synthetic setup stage associated with this failure variant.
    const fn stage(self) -> SetupStage {
        match self {
            Self::CopyRejected { .. } => SetupStage::CopyVerification,
            Self::BuildFailed => SetupStage::SyntheticBuild,
        }
    }
}

/// Synthetic input to [`SetupProgress::apply`]. Each outcome identifies an
/// attempt and stage. For a failure, the reason identifies its stage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupEvent {
    StageCompleted {
        attempt: AttemptId,
        stage: SetupStage,
    },
    Failed {
        attempt: AttemptId,
        failure: SetupFailure,
    },
    Cancelled {
        attempt: AttemptId,
        stage: SetupStage,
    },
}

/// Current externally observable setup state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SetupState {
    InProgress {
        attempt: AttemptId,
        stage: SetupStage,
    },
    Ready {
        attempt: AttemptId,
    },
    Failed {
        attempt: AttemptId,
        stage: SetupStage,
        failure: SetupFailure,
    },
    Cancelled {
        attempt: AttemptId,
        stage: SetupStage,
    },
}

/// Why a retry could not start.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetryError {
    /// The current attempt has not failed or been cancelled.
    NotRetryable,
    /// The attempt identity space is exhausted; no ID can be reused.
    AttemptIdsExhausted,
}

/// Pure state machine for the fake setup probe.
#[derive(Debug, Eq, PartialEq)]
pub struct SetupProgress {
    state: SetupState,
}

impl SetupProgress {
    /// Starts the first attempt at copy verification.
    pub const fn new() -> Self {
        let attempt = AttemptId(1);
        Self {
            state: SetupState::InProgress {
                attempt,
                stage: SetupStage::CopyVerification,
            },
        }
    }

    /// Returns the current state.
    pub const fn state(&self) -> SetupState {
        self.state
    }

    /// Returns the identity of the current attempt, including terminal states.
    pub const fn attempt(&self) -> AttemptId {
        match self.state {
            SetupState::InProgress { attempt, .. }
            | SetupState::Ready { attempt }
            | SetupState::Failed { attempt, .. }
            | SetupState::Cancelled { attempt, .. } => attempt,
        }
    }

    /// Applies an outcome if its attempt and stage match the active stage.
    /// Returns whether the event changed the state.
    pub fn apply(&mut self, event: SetupEvent) -> bool {
        let (attempt, stage) = match self.state {
            SetupState::InProgress { attempt, stage } => (attempt, stage),
            SetupState::Ready { .. } | SetupState::Failed { .. } | SetupState::Cancelled { .. } => {
                return false;
            }
        };

        let (event_attempt, event_stage) = match event {
            SetupEvent::StageCompleted { attempt, stage }
            | SetupEvent::Cancelled { attempt, stage } => (attempt, stage),
            SetupEvent::Failed { attempt, failure } => (attempt, failure.stage()),
        };
        // Reject events belonging to another attempt or stage without mutating state.
        if event_attempt != attempt || event_stage != stage {
            return false;
        }

        self.state = match event {
            SetupEvent::StageCompleted { .. } => match stage {
                SetupStage::CopyVerification => SetupState::InProgress {
                    attempt,
                    stage: SetupStage::SyntheticBuild,
                },
                SetupStage::SyntheticBuild => SetupState::Ready { attempt },
            },
            SetupEvent::Failed { failure, .. } => SetupState::Failed {
                attempt,
                stage,
                failure,
            },
            SetupEvent::Cancelled { .. } => SetupState::Cancelled { attempt, stage },
        };
        true
    }

    /// Starts a fresh attempt after failure or cancellation.
    ///
    /// Attempt IDs are never reused. Once the numeric ID space is exhausted,
    /// retry returns an error and preserves the terminal state.
    pub fn retry(&mut self) -> Result<AttemptId, RetryError> {
        if !matches!(
            self.state,
            SetupState::Failed { .. } | SetupState::Cancelled { .. }
        ) {
            return Err(RetryError::NotRetryable);
        }
        let next = next_attempt_id(self.attempt())?;
        self.state = SetupState::InProgress {
            attempt: next,
            stage: SetupStage::CopyVerification,
        };
        Ok(next)
    }
}

/// Increments `current` by 1 without wrapping, returning `AttemptIdsExhausted` at `u64::MAX`.
fn next_attempt_id(current: AttemptId) -> Result<AttemptId, RetryError> {
    current
        .get()
        .checked_add(1)
        .map(AttemptId)
        .ok_or(RetryError::AttemptIdsExhausted)
}

impl Default for SetupProgress {
    // Starts at attempt 1 in `SetupStage::CopyVerification`.
    fn default() -> Self {
        Self::new()
    }
}

/// Ordered stages of the production setup flow.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum ProductionSetupStage {
    CopyVerify,
    CopyExtract,
    ToolchainCheck,
    ToolchainProvision,
    SourceStage,
    RendererBuild,
    GameBuild,
    VerifyPublish,
}

impl ProductionSetupStage {
    /// All production setup stages in strict execution order.
    pub const ALL: [Self; 8] = [
        Self::CopyVerify,
        Self::CopyExtract,
        Self::ToolchainCheck,
        Self::ToolchainProvision,
        Self::SourceStage,
        Self::RendererBuild,
        Self::GameBuild,
        Self::VerifyPublish,
    ];

    /// Zero-based index in [`Self::ALL`].
    pub const fn index(self) -> usize {
        match self {
            Self::CopyVerify => 0,
            Self::CopyExtract => 1,
            Self::ToolchainCheck => 2,
            Self::ToolchainProvision => 3,
            Self::SourceStage => 4,
            Self::RendererBuild => 5,
            Self::GameBuild => 6,
            Self::VerifyPublish => 7,
        }
    }

    /// The stage that follows `self`, or `None` after the final stage.
    pub const fn next(self) -> Option<Self> {
        match self {
            Self::CopyVerify => Some(Self::CopyExtract),
            Self::CopyExtract => Some(Self::ToolchainCheck),
            Self::ToolchainCheck => Some(Self::ToolchainProvision),
            Self::ToolchainProvision => Some(Self::SourceStage),
            Self::SourceStage => Some(Self::RendererBuild),
            Self::RendererBuild => Some(Self::GameBuild),
            Self::GameBuild => Some(Self::VerifyPublish),
            Self::VerifyPublish => None,
        }
    }

    /// Whether this stage may be skipped when a prior check or cache already
    /// satisfies it (`ToolchainProvision` and `RendererBuild`).
    pub const fn is_skippable(self) -> bool {
        matches!(self, Self::ToolchainProvision | Self::RendererBuild)
    }
}

/// Typed failure reason for the production setup flow, each bound to one stage.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProductionSetupFailure {
    CopyRejected { reason: CopyRefusalReason },
    CopyExtractionFailed,
    ToolchainCheckFailed,
    ToolchainProvisionFailed,
    SourceStageFailed,
    RendererBuildFailed,
    GameBuildFailed,
    VerificationFailed,
}

impl ProductionSetupFailure {
    /// Returns the stage in which this failure occurs.
    pub const fn stage(self) -> ProductionSetupStage {
        match self {
            Self::CopyRejected { .. } => ProductionSetupStage::CopyVerify,
            Self::CopyExtractionFailed => ProductionSetupStage::CopyExtract,
            Self::ToolchainCheckFailed => ProductionSetupStage::ToolchainCheck,
            Self::ToolchainProvisionFailed => ProductionSetupStage::ToolchainProvision,
            Self::SourceStageFailed => ProductionSetupStage::SourceStage,
            Self::RendererBuildFailed => ProductionSetupStage::RendererBuild,
            Self::GameBuildFailed => ProductionSetupStage::GameBuild,
            Self::VerificationFailed => ProductionSetupStage::VerifyPublish,
        }
    }
}

/// Ordered input to [`ProductionSetupProgress::apply`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProductionSetupEvent {
    StageCompleted {
        attempt: AttemptId,
        stage: ProductionSetupStage,
    },
    StageSkipped {
        attempt: AttemptId,
        stage: ProductionSetupStage,
    },
    Failed {
        attempt: AttemptId,
        failure: ProductionSetupFailure,
    },
    Cancelled {
        attempt: AttemptId,
        stage: ProductionSetupStage,
    },
}

/// Externally observable production setup state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProductionSetupState {
    InProgress {
        attempt: AttemptId,
        stage: ProductionSetupStage,
    },
    Ready {
        attempt: AttemptId,
    },
    Failed {
        attempt: AttemptId,
        stage: ProductionSetupStage,
        failure: ProductionSetupFailure,
    },
    Cancelled {
        attempt: AttemptId,
        stage: ProductionSetupStage,
    },
}

/// Build sub-stage reported by the ProjectReLink build emitter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BuildSubstage {
    Read,
    Lift,
    Compile,
    Finish,
}

/// Redacted, toolkit-independent progress payload emitted during build stages.
#[derive(Clone, Debug, PartialEq)]
pub enum ProductionBuildProgress {
    Stage {
        substage: BuildSubstage,
        text: String,
    },
    Progress {
        fraction: f64,
    },
    Step {
        fraction: f64,
        text: String,
    },
    Error {
        text: String,
    },
    Times {
        total_secs: f64,
        compile_secs: f64,
        previous_secs: Option<f64>,
    },
    Done,
    Log {
        text: String,
    },
}

/// Combined state and build-progress observation emitted by the production runner.
#[derive(Clone, Debug, PartialEq)]
pub enum ProductionSetupNotice {
    State(ProductionSetupState),
    BuildProgress {
        attempt: AttemptId,
        stage: ProductionSetupStage,
        progress: ProductionBuildProgress,
    },
}

/// Pure state machine for the production setup flow.
#[derive(Debug, Eq, PartialEq)]
pub struct ProductionSetupProgress {
    state: ProductionSetupState,
}

impl ProductionSetupProgress {
    /// Starts the first attempt at copy verification.
    pub const fn new() -> Self {
        Self {
            state: ProductionSetupState::InProgress {
                attempt: AttemptId(1),
                stage: ProductionSetupStage::CopyVerify,
            },
        }
    }

    /// Returns the current state.
    pub const fn state(&self) -> ProductionSetupState {
        self.state
    }

    /// Returns the identity of the current attempt, including terminal states.
    pub const fn attempt(&self) -> AttemptId {
        match self.state {
            ProductionSetupState::InProgress { attempt, .. }
            | ProductionSetupState::Ready { attempt }
            | ProductionSetupState::Failed { attempt, .. }
            | ProductionSetupState::Cancelled { attempt, .. } => attempt,
        }
    }

    /// Applies an event if its attempt and stage match the active stage.
    /// Returns whether the event changed the state.
    pub fn apply(&mut self, event: ProductionSetupEvent) -> bool {
        let (attempt, stage) = match self.state {
            ProductionSetupState::InProgress { attempt, stage } => (attempt, stage),
            ProductionSetupState::Ready { .. }
            | ProductionSetupState::Failed { .. }
            | ProductionSetupState::Cancelled { .. } => return false,
        };

        let (event_attempt, event_stage) = match event {
            ProductionSetupEvent::StageCompleted { attempt, stage }
            | ProductionSetupEvent::StageSkipped { attempt, stage }
            | ProductionSetupEvent::Cancelled { attempt, stage } => (attempt, stage),
            ProductionSetupEvent::Failed { attempt, failure } => (attempt, failure.stage()),
        };
        // Reject stale/mismatched events and disallow skipping non-skippable stages.
        if event_attempt != attempt || event_stage != stage {
            return false;
        }
        if matches!(event, ProductionSetupEvent::StageSkipped { .. }) && !stage.is_skippable() {
            return false;
        }

        self.state = match event {
            ProductionSetupEvent::StageCompleted { .. }
            | ProductionSetupEvent::StageSkipped { .. } => match stage.next() {
                Some(next_stage) => ProductionSetupState::InProgress {
                    attempt,
                    stage: next_stage,
                },
                None => ProductionSetupState::Ready { attempt },
            },
            ProductionSetupEvent::Failed { failure, .. } => ProductionSetupState::Failed {
                attempt,
                stage,
                failure,
            },
            ProductionSetupEvent::Cancelled { .. } => {
                ProductionSetupState::Cancelled { attempt, stage }
            }
        };
        true
    }

    /// Starts a fresh attempt after failure or cancellation.
    pub fn retry(&mut self) -> Result<AttemptId, RetryError> {
        if !matches!(
            self.state,
            ProductionSetupState::Failed { .. } | ProductionSetupState::Cancelled { .. }
        ) {
            return Err(RetryError::NotRetryable);
        }
        let next = next_attempt_id(self.attempt())?;
        self.state = ProductionSetupState::InProgress {
            attempt: next,
            stage: ProductionSetupStage::CopyVerify,
        };
        Ok(next)
    }
}

impl Default for ProductionSetupProgress {
    // Starts at attempt 1 in `ProductionSetupStage::CopyVerify`.
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exhausted_attempt_counter_preserves_terminal_state() {
        let attempt = AttemptId(u64::MAX - 1);
        let state = SetupState::Cancelled {
            attempt,
            stage: SetupStage::CopyVerification,
        };
        let mut progress = SetupProgress { state };
        let final_attempt = progress.retry().unwrap();
        assert_eq!(final_attempt.get(), u64::MAX);
        assert!(progress.apply(SetupEvent::Cancelled {
            attempt: final_attempt,
            stage: SetupStage::CopyVerification,
        }));
        let terminal = progress.state();
        assert_eq!(progress.retry(), Err(RetryError::AttemptIdsExhausted));
        assert_eq!(progress.state(), terminal);
    }

    #[test]
    fn production_exhausted_attempt_counter_preserves_terminal_state() {
        let attempt = AttemptId(u64::MAX - 1);
        let state = ProductionSetupState::Cancelled {
            attempt,
            stage: ProductionSetupStage::CopyVerify,
        };
        let mut progress = ProductionSetupProgress { state };
        let final_attempt = progress.retry().unwrap();
        assert_eq!(final_attempt.get(), u64::MAX);
        assert!(progress.apply(ProductionSetupEvent::Cancelled {
            attempt: final_attempt,
            stage: ProductionSetupStage::CopyVerify,
        }));
        let terminal = progress.state();
        assert_eq!(progress.retry(), Err(RetryError::AttemptIdsExhausted));
        assert_eq!(progress.state(), terminal);
    }
}
