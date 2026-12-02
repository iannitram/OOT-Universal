use oot_build_probe::{
    setup::{SetupError, SetupRunner},
    BuildConfig,
};
use oot_contracts::{
    setup_progress::{SetupFailure, SetupStage, SetupState},
    CopyIdentity,
};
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
            failure: SetupFailure::CopyRejected,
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
