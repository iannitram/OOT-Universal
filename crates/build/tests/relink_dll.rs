#[cfg(windows)]
use std::fs;
#[cfg(windows)]
use std::path::{Path, PathBuf};

#[cfg(windows)]
#[test]
#[ignore = "requires OOT_BUILD_TEST_COMPILER and the pinned local ProjectReLink Git objects"]
fn native_relink_dll_failure_and_cancellation_preserve_previous_generation() {
    use oot_build_probe::{
        build_relink_dll, verify_relink_dll_generation, BuildConfig, BuildError, VerifyError,
    };
    use std::time::{SystemTime, UNIX_EPOCH};

    let compiler = PathBuf::from(
        std::env::var_os("OOT_BUILD_TEST_COMPILER")
            .expect("set OOT_BUILD_TEST_COMPILER to an absolute native compiler path"),
    );
    assert!(compiler.is_absolute() && compiler.is_file());
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temp = std::env::temp_dir().join(format!("oot-relink-dll-test-{nonce}"));
    fs::create_dir(&temp).expect("create temporary test directory");
    let output_root = temp.join("output");
    let repository = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("repository root")
        .canonicalize()
        .expect("canonical repository root");
    let config = BuildConfig {
        compiler,
        output_root: output_root.clone(),
    };
    let previous = build_relink_dll(&config, &repository, || false)
        .expect("publish verified ProjectReLink generation");
    let record = verify_relink_dll_generation(&previous).expect("verify published DLL");
    assert_eq!(record.artifact_id, "oot-build-probe.relink-dll.v1");
    assert_eq!(
        record.dll_size,
        fs::metadata(previous.join("oot-bridge.dll")).unwrap().len()
    );

    let failed = build_relink_dll(
        &BuildConfig {
            compiler: temp.join("missing-clang.exe"),
            output_root: output_root.clone(),
        },
        &repository,
        || false,
    );
    assert!(matches!(failed, Err(BuildError::DllWorkerFailed { .. })));
    assert_prior_generation(&output_root, &previous);

    let fake_repository = temp.join("fake-repository");
    let worker_dir = fake_repository.join("tools/probes/shared-library");
    fs::create_dir_all(&worker_dir).expect("create controlled worker path");
    fs::write(
        worker_dir.join("run-windows.ps1"),
        r#"
param([string]$Emitter, [string]$StagingPath, [string]$ClangPath)
[IO.File]::WriteAllBytes((Join-Path $StagingPath 'oot-bridge.dll'), [byte[]](1, 2, 3))
Set-Content -LiteralPath (Join-Path $StagingPath 'artifact.manifest') -NoNewline -Encoding ascii `
    -Value "format_version=1`nartifact_id=oot-build-probe.relink-dll.v1`ndll_size=3`nsha256=$('0' * 64)`n"
"#,
    )
    .expect("write controlled successful worker");
    let rejected = build_relink_dll(&config, &fake_repository, || false);
    assert!(matches!(
        rejected,
        Err(BuildError::DllVerification(VerifyError::DigestMismatch))
    ));
    assert_prior_generation(&output_root, &previous);

    let started = std::time::Instant::now();
    let mut observed_worker = false;
    let result = build_relink_dll(&config, &repository, || {
        observed_worker = fs::read_dir(&output_root)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .any(|entry| {
                entry.file_name().to_string_lossy().starts_with("staging-")
                    && entry.path().join("worker").is_dir()
            });
        observed_worker
    });
    assert!(observed_worker, "PowerShell worker did not start");
    assert!(started.elapsed() < std::time::Duration::from_secs(20));
    assert!(matches!(result, Err(BuildError::Cancelled)));
    assert_prior_generation(&output_root, &previous);
    assert!(verify_relink_dll_generation(&previous).is_ok());
    fs::remove_dir_all(temp).expect("remove temporary test directory");
}

#[cfg(windows)]
fn generation_entries(root: &Path) -> Vec<PathBuf> {
    let mut entries = fs::read_dir(root)
        .expect("read output root")
        .map(|entry| entry.expect("read entry").path())
        .collect::<Vec<_>>();
    entries.sort();
    entries
}

#[cfg(windows)]
fn assert_prior_generation(root: &Path, previous: &Path) {
    let entries = generation_entries(root);
    assert_eq!(entries.len(), 1, "staging must be removed");
    assert_eq!(
        entries[0].file_name(),
        previous.file_name(),
        "the prior generation must remain published"
    );
}
