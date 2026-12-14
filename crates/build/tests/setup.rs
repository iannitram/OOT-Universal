use oot_build_probe::{
    relink_progress::{parse_progress_line, ProgressEvent},
    setup::{
        parse_and_bridge_progress_line, BuildStepError, CopyGate, CopyGateError,
        ProductionBuildRunner, ProductionSetupError, ProductionSetupResult, ProductionSetupRunner,
        RendererBuildOutcome, SetupError, SetupRunner, ToolchainCheckOutcome,
    },
    BuildConfig,
};
use oot_contracts::{
    setup_progress::{
        BuildSubstage, CopyRefusalReason, ProductionBuildProgress, ProductionSetupFailure,
        ProductionSetupNotice, ProductionSetupStage, ProductionSetupState, SetupFailure,
        SetupStage, SetupState,
    },
    CopyIdentity,
};
use oot_copy::nup::NupMetadataError;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

static NEXT: AtomicU64 = AtomicU64::new(0);
const MANIFEST: &[u8] = b"oot-synthetic-fixture-v1\n";
const PAYLOAD: &[u8] = &[0x4f, 0x4f, 0x54, 0x00, 0x01, 0x7f, 0x80, 0xff];

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "oot-setup-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn fixture(&self) -> PathBuf {
        let root = self.0.join("authored-fixture");
        fs::create_dir_all(root.join("fixture")).unwrap();
        fs::write(root.join("fixture/manifest.bin"), MANIFEST).unwrap();
        fs::write(root.join("fixture/payload.bin"), PAYLOAD).unwrap();
        root
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn identity() -> CopyIdentity {
    CopyIdentity::new("0400486024DEC000", "v131072", "e0f3ccfa").unwrap()
}

fn config(root: &Path) -> BuildConfig {
    BuildConfig {
        compiler: root.join("compiler-that-does-not-exist"),
        output_root: root.join("build-output"),
    }
}

#[test]
fn invalid_copy_is_rejected_before_any_build_output_and_can_retry() {
    let temp = Temp::new();
    let absent = temp.0.join("missing-fixture");
    let mut runner = SetupRunner::new();
    let mut states = Vec::new();
    assert!(matches!(
        runner.run(
            &identity(),
            &absent,
            &config(&temp.0),
            || false,
            |s| states.push(s)
        ),
        Err(SetupError::Copy(_))
    ));
    assert!(!temp.0.join("build-output").exists());
    assert!(matches!(
        runner.state(),
        SetupState::Failed {
            stage: SetupStage::CopyVerification,
            failure: SetupFailure::CopyRejected {
                reason: oot_contracts::setup_progress::CopyRefusalReason::Incomplete,
            },
            ..
        }
    ));
    assert_eq!(states, vec![runner.state()]);

    let attempt = runner.retry().unwrap();
    assert_eq!(attempt, 2);
    let fixture = temp.fixture();
    states.clear();
    assert!(matches!(
        runner.run(
            &identity(),
            &fixture,
            &config(&temp.0),
            || false,
            |s| states.push(s)
        ),
        Err(SetupError::Build(_))
    ));
    assert!(
        matches!(runner.state(), SetupState::Failed { attempt: id, stage: SetupStage::SyntheticBuild, failure: SetupFailure::BuildFailed } if id.get() == attempt)
    );
    assert_eq!(states.len(), 2);
    assert!(matches!(
        states[0],
        SetupState::InProgress {
            stage: SetupStage::SyntheticBuild,
            ..
        }
    ));
    assert_eq!(states[1], runner.state());
}

#[test]
fn cancellation_is_observable_and_retry_starts_a_new_attempt() {
    let temp = Temp::new();
    let fixture = temp.fixture();
    let mut runner = SetupRunner::new();
    let mut checks = 0;
    let mut states = Vec::new();
    let result = runner.run(
        &identity(),
        &fixture,
        &config(&temp.0),
        || {
            checks += 1;
            checks == 2
        },
        |s| states.push(s),
    );
    assert!(matches!(
        result,
        Err(SetupError::Build(oot_build_probe::BuildError::Cancelled))
    ));
    assert!(matches!(
        states.as_slice(),
        [
            SetupState::InProgress {
                stage: SetupStage::SyntheticBuild,
                ..
            },
            SetupState::Cancelled {
                stage: SetupStage::SyntheticBuild,
                ..
            }
        ]
    ));
    assert!(!temp.0.join("build-output").exists());
    assert_eq!(runner.retry().unwrap(), 2);
    assert!(
        matches!(runner.state(), SetupState::InProgress { attempt, stage: SetupStage::CopyVerification } if attempt.get() == 2)
    );
}

#[test]
#[ignore = "requires OOT_BUILD_TEST_COMPILER to name an absolute native compiler executable"]
fn native_setup_reaches_ready_after_ordered_verification_and_build() {
    let temp = Temp::new();
    let fixture = temp.fixture();
    let compiler =
        PathBuf::from(std::env::var_os("OOT_BUILD_TEST_COMPILER").expect("native compiler"));
    assert!(compiler.is_absolute());
    let mut runner = SetupRunner::new();
    let mut states = Vec::new();
    let result = runner
        .run(
            &identity(),
            &fixture,
            &BuildConfig {
                compiler,
                output_root: temp.0.join("build-output"),
            },
            || false,
            |state| states.push(state),
        )
        .unwrap();
    let attempt = match runner.state() {
        SetupState::Ready { attempt } => attempt,
        state => panic!("expected ready state, got {state:?}"),
    };
    assert_eq!(
        states,
        vec![
            SetupState::InProgress {
                attempt,
                stage: SetupStage::SyntheticBuild
            },
            SetupState::Ready { attempt },
        ]
    );
    assert_eq!(runner.state(), states[1]);
    assert!(result.generation.is_dir());
}

#[cfg(unix)]
#[test]
fn setup_runner_keyed_reuses_verified_generation_and_recovers_from_corruption() {
    use oot_build_probe::{CompilerIdentity, TargetTriple};
    use std::os::unix::fs::PermissionsExt;

    let temp = Temp::new();
    let fixture = temp.fixture();
    let out_root = temp.0.join("build-output");
    let count_file = temp.0.join("invocations");
    let mock_cc = temp.0.join("mock-cc.sh");
    fs::write(
        &mock_cc,
        format!(
            "#!/bin/sh\nset -eu\nprintf x >> '{}'\ncat > probe <<'EOF'\n#!/bin/sh\nprintf 'synthetic-snapshot-ok\\n'\nEOF\nchmod 0755 probe\n",
            count_file.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&mock_cc, fs::Permissions::from_mode(0o755)).unwrap();

    let target = TargetTriple::new("x86_64-unknown-linux-gnu").unwrap();
    let compiler = CompilerIdentity::new("test-cc 1.0.0").unwrap();
    let build_cfg = BuildConfig {
        compiler: mock_cc,
        output_root: out_root.clone(),
    };

    let mut runner1 = SetupRunner::new();
    let res1 = runner1
        .run_keyed(
            &identity(),
            &fixture,
            &build_cfg,
            &target,
            &compiler,
            1,
            || false,
            |_| {},
        )
        .unwrap();
    assert_eq!(fs::read(&count_file).unwrap().len(), 1);

    // Second run with a nonexistent compiler reuses the verified generation.
    let mut runner2 = SetupRunner::new();
    let res2 = runner2
        .run_keyed(
            &identity(),
            &fixture,
            &BuildConfig {
                compiler: temp.0.join("must-not-run"),
                output_root: out_root.clone(),
            },
            &target,
            &compiler,
            1,
            || false,
            |_| {},
        )
        .unwrap();
    assert_eq!(res2.generation, res1.generation);
    assert_eq!(fs::read(&count_file).unwrap().len(), 1);

    // Corrupt the cached generation and add stale staging; recovery rebuilds cleanly.
    fs::write(res1.generation.join("probe"), b"tampered").unwrap();
    let stale = out_root.join("staging-stale");
    fs::create_dir(&stale).unwrap();
    let mut runner3 = SetupRunner::new();
    let res3 = runner3
        .run_keyed(
            &identity(),
            &fixture,
            &build_cfg,
            &target,
            &compiler,
            1,
            || false,
            |_| {},
        )
        .unwrap();
    assert_ne!(res3.generation, res1.generation);
    assert_eq!(fs::read(&count_file).unwrap().len(), 2);
    assert!(!stale.exists());

    // Failure on a new ABI version preserves the last good generation.
    let mut runner4 = SetupRunner::new();
    let err = runner4.run_keyed(
        &identity(),
        &fixture,
        &BuildConfig {
            compiler: temp.0.join("missing-compiler"),
            output_root: out_root.clone(),
        },
        &target,
        &compiler,
        2,
        || false,
        |_| {},
    );
    assert!(matches!(err, Err(SetupError::Build(_))));
    assert!(res3.generation.is_dir());
}

#[derive(Default)]
struct FakeCopyGate {
    calls: Vec<&'static str>,
    verify_error: Option<CopyGateError>,
    extract_error: Option<CopyGateError>,
    cancel_on_extract: bool,
}

impl CopyGate for FakeCopyGate {
    type VerifiedCopy = &'static str;
    type ExtractedCopy = PathBuf;

    fn verify_copy(
        &mut self,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Self::VerifiedCopy, CopyGateError> {
        self.calls.push("verify_copy");
        if cancelled() {
            return Err(CopyGateError::Cancelled);
        }
        if let Some(error) = self.verify_error.take() {
            return Err(error);
        }
        Ok("accepted-token")
    }

    fn extract_copy(
        &mut self,
        verified: &Self::VerifiedCopy,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Self::ExtractedCopy, CopyGateError> {
        assert_eq!(*verified, "accepted-token");
        self.calls.push("extract_copy");
        if self.cancel_on_extract || cancelled() {
            return Err(CopyGateError::Cancelled);
        }
        if let Some(error) = self.extract_error.take() {
            return Err(error);
        }
        Ok(PathBuf::from("extracted-romfs"))
    }
}

struct FakeBuildRunner {
    calls: Vec<&'static str>,
    toolchain_outcome: ToolchainCheckOutcome,
    renderer_cached: bool,
    fail_at: Option<ProductionSetupStage>,
    cancel_at: Option<ProductionSetupStage>,
    progress_lines: Vec<String>,
    published_path: PathBuf,
}

impl Default for FakeBuildRunner {
    fn default() -> Self {
        Self {
            calls: Vec::new(),
            toolchain_outcome: ToolchainCheckOutcome::NeedsProvision,
            renderer_cached: false,
            fail_at: None,
            cancel_at: None,
            progress_lines: Vec::new(),
            published_path: PathBuf::from("generation-0001"),
        }
    }
}

impl FakeBuildRunner {
    fn step_outcome(&mut self, stage: ProductionSetupStage) -> Result<(), BuildStepError> {
        if self.cancel_at == Some(stage) {
            return Err(BuildStepError::Cancelled);
        }
        if self.fail_at == Some(stage) {
            return Err(BuildStepError::Failed(format!("failed at {stage:?}")));
        }
        Ok(())
    }
}

impl ProductionBuildRunner<PathBuf> for FakeBuildRunner {
    type StagedSource = &'static str;
    type RendererArtifact = &'static str;
    type GameArtifact = &'static str;

    fn check_toolchain(
        &mut self,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<ToolchainCheckOutcome, BuildStepError> {
        self.calls.push("check_toolchain");
        if cancelled() {
            return Err(BuildStepError::Cancelled);
        }
        self.step_outcome(ProductionSetupStage::ToolchainCheck)?;
        Ok(self.toolchain_outcome)
    }

    fn provision_toolchain(
        &mut self,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<(), BuildStepError> {
        self.calls.push("provision_toolchain");
        if cancelled() {
            return Err(BuildStepError::Cancelled);
        }
        self.step_outcome(ProductionSetupStage::ToolchainProvision)
    }

    fn stage_source(
        &mut self,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Self::StagedSource, BuildStepError> {
        self.calls.push("stage_source");
        if cancelled() {
            return Err(BuildStepError::Cancelled);
        }
        self.step_outcome(ProductionSetupStage::SourceStage)?;
        Ok("staged-source")
    }

    fn build_renderer(
        &mut self,
        source: &Self::StagedSource,
        progress: &mut dyn FnMut(ProgressEvent),
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<RendererBuildOutcome<Self::RendererArtifact>, BuildStepError> {
        assert_eq!(*source, "staged-source");
        self.calls.push("build_renderer");
        if cancelled() {
            return Err(BuildStepError::Cancelled);
        }
        if self.renderer_cached {
            return Ok(RendererBuildOutcome::Cached("cached-renderer"));
        }
        progress(parse_progress_line("@@stage compile building renderer"));
        self.step_outcome(ProductionSetupStage::RendererBuild)?;
        Ok(RendererBuildOutcome::Built("built-renderer"))
    }

    fn build_game(
        &mut self,
        extracted: &PathBuf,
        source: &Self::StagedSource,
        renderer: &Self::RendererArtifact,
        progress: &mut dyn FnMut(ProgressEvent),
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Self::GameArtifact, BuildStepError> {
        assert_eq!(extracted, Path::new("extracted-romfs"));
        assert_eq!(*source, "staged-source");
        assert!(matches!(*renderer, "built-renderer" | "cached-renderer"));
        self.calls.push("build_game");
        for line in &self.progress_lines {
            progress(parse_progress_line(line));
        }
        if cancelled() {
            return Err(BuildStepError::Cancelled);
        }
        self.step_outcome(ProductionSetupStage::GameBuild)?;
        Ok("built-game")
    }

    fn verify_and_publish(
        &mut self,
        game: &Self::GameArtifact,
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<PathBuf, BuildStepError> {
        assert_eq!(*game, "built-game");
        self.calls.push("verify_and_publish");
        if cancelled() {
            return Err(BuildStepError::Cancelled);
        }
        self.step_outcome(ProductionSetupStage::VerifyPublish)?;
        Ok(self.published_path.clone())
    }
}

#[test]
fn production_setup_happy_path_runs_all_stages_and_bridges_relink_progress() {
    let copy_gate = FakeCopyGate::default();
    let build_runner = FakeBuildRunner {
        progress_lines: vec![
            "@@stage read Reading /private/owner/copy.nup".to_owned(),
            "@@stage lift Lifting guest blocks".to_owned(),
            "@@stage compile Compiling C units".to_owned(),
            "@@progress 0.50".to_owned(),
            "progress 0.75 Compiling unit 4".to_owned(),
            "@@times 12.5 9.0 -1".to_owned(),
            "@@done /private/install/output".to_owned(),
        ],
        ..Default::default()
    };
    let mut runner = ProductionSetupRunner::new(copy_gate, build_runner);
    let mut notices = Vec::new();
    let result = runner.run(|| false, |notice| notices.push(notice)).unwrap();

    assert_eq!(
        result,
        ProductionSetupResult {
            attempt: 1,
            generation: PathBuf::from("generation-0001"),
        }
    );
    assert_eq!(
        runner.copy_gate().calls,
        vec!["verify_copy", "extract_copy"]
    );
    assert_eq!(
        runner.build_runner().calls,
        vec![
            "check_toolchain",
            "provision_toolchain",
            "stage_source",
            "build_renderer",
            "build_game",
            "verify_and_publish",
        ]
    );

    let state_stages: Vec<ProductionSetupState> = notices
        .iter()
        .filter_map(|n| match n {
            ProductionSetupNotice::State(state) => Some(*state),
            ProductionSetupNotice::BuildProgress { .. } => None,
        })
        .collect();
    assert_eq!(state_stages.len(), 8);
    assert!(matches!(
        state_stages.last(),
        Some(ProductionSetupState::Ready { attempt }) if attempt.get() == 1
    ));

    let game_progress: Vec<&ProductionBuildProgress> = notices
        .iter()
        .filter_map(|n| match n {
            ProductionSetupNotice::BuildProgress {
                stage: ProductionSetupStage::GameBuild,
                progress,
                ..
            } => Some(progress),
            _ => None,
        })
        .collect();
    assert_eq!(
        game_progress,
        vec![
            &ProductionBuildProgress::Stage {
                substage: BuildSubstage::Read,
                text: "Reading <path>".to_owned(),
            },
            &ProductionBuildProgress::Stage {
                substage: BuildSubstage::Lift,
                text: "Lifting guest blocks".to_owned(),
            },
            &ProductionBuildProgress::Stage {
                substage: BuildSubstage::Compile,
                text: "Compiling C units".to_owned(),
            },
            &ProductionBuildProgress::Progress { fraction: 0.5 },
            &ProductionBuildProgress::Step {
                fraction: 0.75,
                text: "Compiling unit 4".to_owned(),
            },
            &ProductionBuildProgress::Times {
                total_secs: 12.5,
                compile_secs: 9.0,
                previous_secs: None,
            },
            &ProductionBuildProgress::Done,
        ]
    );
}

#[test]
fn production_setup_skips_provision_and_cached_renderer() {
    let copy_gate = FakeCopyGate::default();
    let build_runner = FakeBuildRunner {
        toolchain_outcome: ToolchainCheckOutcome::Ready,
        renderer_cached: true,
        ..Default::default()
    };
    let mut runner = ProductionSetupRunner::new(copy_gate, build_runner);
    let mut states = Vec::new();
    runner
        .run(
            || false,
            |notice| {
                if let ProductionSetupNotice::State(state) = notice {
                    states.push(state);
                }
            },
        )
        .unwrap();

    assert_eq!(
        runner.build_runner().calls,
        vec![
            "check_toolchain",
            "stage_source",
            "build_renderer",
            "build_game",
            "verify_and_publish",
        ]
    );
    assert!(matches!(
        states.as_slice(),
        [
            ProductionSetupState::InProgress {
                stage: ProductionSetupStage::CopyExtract,
                ..
            },
            ProductionSetupState::InProgress {
                stage: ProductionSetupStage::ToolchainCheck,
                ..
            },
            ProductionSetupState::InProgress {
                stage: ProductionSetupStage::ToolchainProvision,
                ..
            },
            ProductionSetupState::InProgress {
                stage: ProductionSetupStage::SourceStage,
                ..
            },
            ProductionSetupState::InProgress {
                stage: ProductionSetupStage::RendererBuild,
                ..
            },
            ProductionSetupState::InProgress {
                stage: ProductionSetupStage::GameBuild,
                ..
            },
            ProductionSetupState::InProgress {
                stage: ProductionSetupStage::VerifyPublish,
                ..
            },
            ProductionSetupState::Ready { .. },
        ]
    ));
}

#[test]
fn production_setup_bridges_b7_copy_refusal_reasons_and_retries() {
    let cases = [
        (
            NupMetadataError::Invalid("expected a NUP v1 header"),
            CopyRefusalReason::WrongGame,
        ),
        (
            NupMetadataError::MissingUpdate,
            CopyRefusalReason::WrongUpdate,
        ),
        (
            NupMetadataError::UnsupportedBuildId([0; 4]),
            CopyRefusalReason::WrongBuild,
        ),
        (NupMetadataError::DigestMismatch, CopyRefusalReason::Damaged),
        (NupMetadataError::MissingNpdm, CopyRefusalReason::Incomplete),
        (
            NupMetadataError::SourceChanged,
            CopyRefusalReason::FileChanged,
        ),
    ];
    for (nup_err, expected_reason) in cases {
        let gate_err = CopyGateError::from(nup_err);
        let copy_gate = FakeCopyGate {
            verify_error: Some(gate_err),
            ..Default::default()
        };
        let build_runner = FakeBuildRunner::default();
        let mut runner = ProductionSetupRunner::new(copy_gate, build_runner);
        let err = runner.run(|| false, |_| {}).unwrap_err();
        assert!(matches!(err, ProductionSetupError::Copy(_)));
        assert_eq!(runner.copy_gate().calls, vec!["verify_copy"]);
        assert!(runner.build_runner().calls.is_empty());
        assert!(matches!(
            runner.state(),
            ProductionSetupState::Failed {
                stage: ProductionSetupStage::CopyVerify,
                failure: ProductionSetupFailure::CopyRejected { reason },
                ..
            } if reason == expected_reason
        ));

        // Running again without retry fails with NotInProgress.
        assert!(matches!(
            runner.run(|| false, |_| {}),
            Err(ProductionSetupError::NotInProgress)
        ));

        // Retry succeeds on attempt 2.
        assert_eq!(runner.retry().unwrap(), 2);
        let ok = runner.run(|| false, |_| {}).unwrap();
        assert_eq!(ok.attempt, 2);
    }
}

#[test]
fn production_setup_failures_and_cancellations_record_exact_stage() {
    let fail_cases = [
        (
            ProductionSetupStage::ToolchainCheck,
            ProductionSetupFailure::ToolchainCheckFailed,
        ),
        (
            ProductionSetupStage::ToolchainProvision,
            ProductionSetupFailure::ToolchainProvisionFailed,
        ),
        (
            ProductionSetupStage::SourceStage,
            ProductionSetupFailure::SourceStageFailed,
        ),
        (
            ProductionSetupStage::RendererBuild,
            ProductionSetupFailure::RendererBuildFailed,
        ),
        (
            ProductionSetupStage::GameBuild,
            ProductionSetupFailure::GameBuildFailed,
        ),
        (
            ProductionSetupStage::VerifyPublish,
            ProductionSetupFailure::VerificationFailed,
        ),
    ];
    for (stage, expected_failure) in fail_cases {
        let mut runner = ProductionSetupRunner::new(
            FakeCopyGate::default(),
            FakeBuildRunner {
                fail_at: Some(stage),
                ..Default::default()
            },
        );
        let err = runner.run(|| false, |_| {}).unwrap_err();
        assert!(matches!(
            err,
            ProductionSetupError::Build { stage: s, .. } if s == stage
        ));
        assert!(matches!(
            runner.state(),
            ProductionSetupState::Failed {
                stage: s,
                failure,
                ..
            } if s == stage && failure == expected_failure
        ));
    }

    // Extraction failure.
    let mut extract_fail_runner = ProductionSetupRunner::new(
        FakeCopyGate {
            extract_error: Some(CopyGateError::ExtractionFailed("disk full".to_owned())),
            ..Default::default()
        },
        FakeBuildRunner::default(),
    );
    assert!(matches!(
        extract_fail_runner.run(|| false, |_| {}),
        Err(ProductionSetupError::Copy(CopyGateError::ExtractionFailed(
            _
        )))
    ));
    assert!(matches!(
        extract_fail_runner.state(),
        ProductionSetupState::Failed {
            stage: ProductionSetupStage::CopyExtract,
            failure: ProductionSetupFailure::CopyExtractionFailed,
            ..
        }
    ));

    // Cancellation during GameBuild, followed by retry.
    let mut cancel_runner = ProductionSetupRunner::new(
        FakeCopyGate::default(),
        FakeBuildRunner {
            cancel_at: Some(ProductionSetupStage::GameBuild),
            ..Default::default()
        },
    );
    assert!(matches!(
        cancel_runner.run(|| false, |_| {}),
        Err(ProductionSetupError::Cancelled {
            stage: ProductionSetupStage::GameBuild
        })
    ));
    assert!(matches!(
        cancel_runner.state(),
        ProductionSetupState::Cancelled {
            stage: ProductionSetupStage::GameBuild,
            ..
        }
    ));
    cancel_runner.build_runner_mut().cancel_at = None;
    assert_eq!(cancel_runner.retry().unwrap(), 2);
    let recovered = cancel_runner.run(|| false, |_| {}).unwrap();
    assert_eq!(recovered.attempt, 2);
}

#[test]
fn production_setup_pre_start_cancellation_and_progress_redaction() {
    let mut runner =
        ProductionSetupRunner::new(FakeCopyGate::default(), FakeBuildRunner::default());
    let mut states = Vec::new();
    let err = runner
        .run(|| true, |notice| states.push(notice))
        .unwrap_err();
    assert_eq!(
        err,
        ProductionSetupError::Cancelled {
            stage: ProductionSetupStage::CopyVerify
        }
    );
    assert!(runner.copy_gate().calls.is_empty());
    assert!(runner.build_runner().calls.is_empty());
    assert!(matches!(
        states.as_slice(),
        [ProductionSetupNotice::State(
            ProductionSetupState::Cancelled {
                stage: ProductionSetupStage::CopyVerify,
                ..
            }
        )]
    ));

    assert_eq!(
        parse_and_bridge_progress_line("@@error failed reading C:\\owner\\copy.nup"),
        ProductionBuildProgress::Error {
            text: "failed reading <path>".to_owned(),
        }
    );
    assert_eq!(
        parse_and_bridge_progress_line("plain log /var/private/dir"),
        ProductionBuildProgress::Log {
            text: "plain log <path>".to_owned(),
        }
    );
}
