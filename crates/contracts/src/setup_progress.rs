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
        let next = self
            .attempt()
            .get()
            .checked_add(1)
            .ok_or(RetryError::AttemptIdsExhausted)?;
        let attempt = AttemptId(next);
        self.state = SetupState::InProgress {
            attempt,
            stage: SetupStage::CopyVerification,
        };
        Ok(attempt)
    }
}

impl Default for SetupProgress {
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
}
