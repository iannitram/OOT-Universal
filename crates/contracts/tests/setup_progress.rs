use oot_contracts::setup_progress::{
    BuildSubstage, CopyRefusalReason, ProductionBuildProgress, ProductionSetupEvent,
    ProductionSetupFailure, ProductionSetupProgress, ProductionSetupStage, ProductionSetupState,
    RetryError, SetupEvent, SetupFailure, SetupProgress, SetupStage, SetupState,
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

#[test]
fn production_stages_advance_in_order_to_ready() {
    let mut progress = ProductionSetupProgress::new();
    let attempt = progress.attempt();
    assert_eq!(progress.retry(), Err(RetryError::NotRetryable));
    assert_eq!(
        progress.state(),
        ProductionSetupState::InProgress {
            attempt,
            stage: ProductionSetupStage::CopyVerify,
        }
    );
    assert_eq!(
        ProductionSetupStage::ALL,
        [
            ProductionSetupStage::CopyVerify,
            ProductionSetupStage::CopyExtract,
            ProductionSetupStage::ToolchainCheck,
            ProductionSetupStage::ToolchainProvision,
            ProductionSetupStage::SourceStage,
            ProductionSetupStage::RendererBuild,
            ProductionSetupStage::GameBuild,
            ProductionSetupStage::VerifyPublish,
        ]
    );
    for (idx, &stage) in ProductionSetupStage::ALL.iter().enumerate() {
        assert_eq!(stage.index(), idx);
        assert_eq!(
            progress.state(),
            ProductionSetupState::InProgress { attempt, stage }
        );
        assert!(progress.apply(ProductionSetupEvent::StageCompleted { attempt, stage }));
    }
    assert_eq!(progress.state(), ProductionSetupState::Ready { attempt });
    assert_eq!(progress.retry(), Err(RetryError::NotRetryable));
    assert!(!progress.apply(ProductionSetupEvent::Failed {
        attempt,
        failure: ProductionSetupFailure::GameBuildFailed,
    }));
}

#[test]
fn production_skippable_stages_skip_when_allowed_and_reject_otherwise() {
    let mut progress = ProductionSetupProgress::new();
    let attempt = progress.attempt();

    // Non-skippable stages reject StageSkipped.
    assert!(!progress.apply(ProductionSetupEvent::StageSkipped {
        attempt,
        stage: ProductionSetupStage::CopyVerify,
    }));
    assert!(progress.apply(ProductionSetupEvent::StageCompleted {
        attempt,
        stage: ProductionSetupStage::CopyVerify,
    }));
    assert!(!progress.apply(ProductionSetupEvent::StageSkipped {
        attempt,
        stage: ProductionSetupStage::CopyExtract,
    }));
    assert!(progress.apply(ProductionSetupEvent::StageCompleted {
        attempt,
        stage: ProductionSetupStage::CopyExtract,
    }));
    assert!(!progress.apply(ProductionSetupEvent::StageSkipped {
        attempt,
        stage: ProductionSetupStage::ToolchainCheck,
    }));
    assert!(progress.apply(ProductionSetupEvent::StageCompleted {
        attempt,
        stage: ProductionSetupStage::ToolchainCheck,
    }));

    // ToolchainProvision is skippable.
    assert!(progress.apply(ProductionSetupEvent::StageSkipped {
        attempt,
        stage: ProductionSetupStage::ToolchainProvision,
    }));
    assert_eq!(
        progress.state(),
        ProductionSetupState::InProgress {
            attempt,
            stage: ProductionSetupStage::SourceStage,
        }
    );
    assert!(!progress.apply(ProductionSetupEvent::StageSkipped {
        attempt,
        stage: ProductionSetupStage::SourceStage,
    }));
    assert!(progress.apply(ProductionSetupEvent::StageCompleted {
        attempt,
        stage: ProductionSetupStage::SourceStage,
    }));

    // RendererBuild is skippable (cached renderer generation).
    assert!(progress.apply(ProductionSetupEvent::StageSkipped {
        attempt,
        stage: ProductionSetupStage::RendererBuild,
    }));
    assert_eq!(
        progress.state(),
        ProductionSetupState::InProgress {
            attempt,
            stage: ProductionSetupStage::GameBuild,
        }
    );
    assert!(!progress.apply(ProductionSetupEvent::StageSkipped {
        attempt,
        stage: ProductionSetupStage::GameBuild,
    }));
    assert!(progress.apply(ProductionSetupEvent::StageCompleted {
        attempt,
        stage: ProductionSetupStage::GameBuild,
    }));
    assert!(!progress.apply(ProductionSetupEvent::StageSkipped {
        attempt,
        stage: ProductionSetupStage::VerifyPublish,
    }));
    assert!(progress.apply(ProductionSetupEvent::StageCompleted {
        attempt,
        stage: ProductionSetupStage::VerifyPublish,
    }));
    assert_eq!(progress.state(), ProductionSetupState::Ready { attempt });
}

#[test]
fn production_out_of_order_and_stale_attempt_events_are_inert() {
    let mut progress = ProductionSetupProgress::new();
    let first = progress.attempt();
    assert!(!progress.apply(ProductionSetupEvent::StageCompleted {
        attempt: first,
        stage: ProductionSetupStage::GameBuild,
    }));
    assert!(!progress.apply(ProductionSetupEvent::Failed {
        attempt: first,
        failure: ProductionSetupFailure::SourceStageFailed,
    }));
    assert!(progress.apply(ProductionSetupEvent::Failed {
        attempt: first,
        failure: ProductionSetupFailure::CopyRejected {
            reason: CopyRefusalReason::WrongBuild,
        },
    }));
    assert_eq!(
        progress.state(),
        ProductionSetupState::Failed {
            attempt: first,
            stage: ProductionSetupStage::CopyVerify,
            failure: ProductionSetupFailure::CopyRejected {
                reason: CopyRefusalReason::WrongBuild,
            },
        }
    );

    let second = progress.retry().unwrap();
    assert_eq!(second.get(), 2);
    assert!(!progress.apply(ProductionSetupEvent::StageCompleted {
        attempt: first,
        stage: ProductionSetupStage::CopyVerify,
    }));
    assert!(!progress.apply(ProductionSetupEvent::Cancelled {
        attempt: first,
        stage: ProductionSetupStage::CopyVerify,
    }));
    assert_eq!(
        progress.state(),
        ProductionSetupState::InProgress {
            attempt: second,
            stage: ProductionSetupStage::CopyVerify,
        }
    );
}

#[test]
fn production_failure_variants_map_to_expected_stages() {
    let cases = [
        (
            ProductionSetupFailure::CopyRejected {
                reason: CopyRefusalReason::WrongGame,
            },
            ProductionSetupStage::CopyVerify,
        ),
        (
            ProductionSetupFailure::CopyExtractionFailed,
            ProductionSetupStage::CopyExtract,
        ),
        (
            ProductionSetupFailure::ToolchainCheckFailed,
            ProductionSetupStage::ToolchainCheck,
        ),
        (
            ProductionSetupFailure::ToolchainProvisionFailed,
            ProductionSetupStage::ToolchainProvision,
        ),
        (
            ProductionSetupFailure::SourceStageFailed,
            ProductionSetupStage::SourceStage,
        ),
        (
            ProductionSetupFailure::RendererBuildFailed,
            ProductionSetupStage::RendererBuild,
        ),
        (
            ProductionSetupFailure::GameBuildFailed,
            ProductionSetupStage::GameBuild,
        ),
        (
            ProductionSetupFailure::VerificationFailed,
            ProductionSetupStage::VerifyPublish,
        ),
    ];
    for (failure, stage) in cases {
        assert_eq!(failure.stage(), stage);
    }

    let progress_sample = ProductionBuildProgress::Stage {
        substage: BuildSubstage::Compile,
        text: "compiling".to_owned(),
    };
    assert!(matches!(
        progress_sample,
        ProductionBuildProgress::Stage {
            substage: BuildSubstage::Compile,
            ..
        }
    ));
}
