//! Runnable synthetic setup flow joining authored copy acceptance, build, and
//! the toolkit-independent setup progress contract.

use crate::{build_synthetic_snapshot, BuildConfig, BuildError};
use oot_contracts::{
    setup_progress::{RetryError, SetupEvent, SetupFailure, SetupProgress, SetupStage, SetupState},
    CopyIdentity,
};
use oot_copy::synthetic::{read_synthetic_fixture_directory, FixtureDirectoryError};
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
        mut cancelled: F,
        mut observe: O,
    ) -> Result<SetupResult, SetupError>
    where
        F: FnMut() -> bool,
        O: FnMut(SetupState),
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
                    failure: SetupFailure::CopyRejected,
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

        let generation = match build_synthetic_snapshot(build, &accepted, &mut cancelled) {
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
