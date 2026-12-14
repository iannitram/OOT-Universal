use oot_contracts::setup_progress::{
    CopyRefusalReason, RetryError, SetupEvent, SetupFailure, SetupProgress, SetupStage, SetupState,
};

#[test]
fn ordered_stages_reach_ready_and_out_of_order_input_is_inert() {
    let mut progress = SetupProgress::new();
    let attempt = progress.attempt();
    assert_eq!(progress.retry(), Err(RetryError::NotRetryable));
    assert_eq!(
        progress.state(),
        SetupState::InProgress {
            attempt,
            stage: SetupStage::CopyVerification,
        }
    );
    assert!(!progress.apply(SetupEvent::Failed {
        attempt,
        failure: SetupFailure::BuildFailed,
    }));
    assert!(!progress.apply(SetupEvent::StageCompleted {
        attempt,
        stage: SetupStage::SyntheticBuild,
    }));
    assert_eq!(
        progress.state(),
        SetupState::InProgress {
            attempt,
            stage: SetupStage::CopyVerification,
        }
    );
    assert!(progress.apply(SetupEvent::StageCompleted {
        attempt,
        stage: SetupStage::CopyVerification,
    }));
    assert!(progress.apply(SetupEvent::StageCompleted {
        attempt,
        stage: SetupStage::SyntheticBuild,
    }));
    assert_eq!(progress.state(), SetupState::Ready { attempt });
    assert_eq!(progress.retry(), Err(RetryError::NotRetryable));
    assert!(!progress.apply(SetupEvent::Failed {
        attempt,
        failure: SetupFailure::BuildFailed,
    }));
}

#[test]
fn failure_requires_explicit_retry_and_old_attempt_is_stale() {
    let mut progress = SetupProgress::new();
    let first = progress.attempt();
    assert!(progress.apply(SetupEvent::Failed {
        attempt: first,
        failure: SetupFailure::CopyRejected {
            reason: CopyRefusalReason::Damaged,
        },
    }));
    assert_eq!(
        progress.state(),
        SetupState::Failed {
            attempt: first,
            stage: SetupStage::CopyVerification,
            failure: SetupFailure::CopyRejected {
                reason: CopyRefusalReason::Damaged,
            },
        }
    );
    let second = progress.retry().unwrap();
    assert_eq!(second.get(), 2);
    assert!(!progress.apply(SetupEvent::StageCompleted {
        attempt: first,
        stage: SetupStage::CopyVerification,
    }));
    assert_eq!(
        progress.state(),
        SetupState::InProgress {
            attempt: second,
            stage: SetupStage::CopyVerification,
        }
    );
}

#[test]
fn cancellation_requires_explicit_retry_and_old_stage_is_inert() {
    let mut progress = SetupProgress::new();
    let first = progress.attempt();
    assert!(progress.apply(SetupEvent::Cancelled {
        attempt: first,
        stage: SetupStage::CopyVerification,
    }));
    let second = progress.retry().unwrap();
    assert_eq!(second.get(), 2);
    assert!(!progress.apply(SetupEvent::Cancelled {
        attempt: first,
        stage: SetupStage::CopyVerification,
    }));
    assert_eq!(
        progress.state(),
        SetupState::InProgress {
            attempt: second,
            stage: SetupStage::CopyVerification,
        }
    );
}
