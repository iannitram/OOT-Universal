use super::{
    check_cancelled, cleanup_stale_staging_dirs, create_staging_dir, fs, io,
    verify_relink_so_generation_inner, BuildConfig, BuildError, SharedLibraryArtifactRecord, Stdio,
};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Build and atomically publish the pinned ProjectReLink emitted synthetic SO.
/// Inputs must be absolute trusted paths; only the SO and its strict manifest are published.
pub fn build_relink_so<F>(
    config: &BuildConfig,
    repository: &Path,
    mut cancelled: F,
) -> Result<PathBuf, BuildError>
where
    F: FnMut() -> bool,
{
    check_cancelled(&mut cancelled)?;
    if !config.compiler.is_absolute()
        || !repository.is_absolute()
        || !config.output_root.is_absolute()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "compiler, repository, and output root must be absolute paths",
        )
        .into());
    }
    let compiler = config.compiler.canonicalize()?;
    if !compiler.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "compiler must be a regular file",
        )
        .into());
    }
    fs::create_dir_all(&config.output_root)?;
    let root = config.output_root.canonicalize()?;
    cleanup_stale_staging_dirs(&root)?;
    let repository = repository.canonicalize()?;
    let worker = repository.join("tools/probes/shared-library/run-linux.sh");
    let (staging, generation) = create_staging_dir(&root)?;
    let outcome = (|| {
        let stdout_path = staging.path().join("so-worker-stdout");
        let stderr_path = staging.path().join("so-worker-stderr");
        let mut command = Command::new("bash");
        command
            .arg(worker)
            .arg("--worker")
            .arg(&compiler)
            .arg(&repository)
            .arg(staging.path())
            .current_dir(&repository)
            .stdin(Stdio::null())
            .stdout(Stdio::from(fs::File::create(&stdout_path)?))
            .stderr(Stdio::from(fs::File::create(&stderr_path)?));
        let mut child = super::spawn_linux_worker_contained(command)
            .map_err(BuildError::SharedLibraryWorkerLaunch)?;
        let status = super::wait_cancellable(&mut child, &mut cancelled)?;
        let stdout = fs::read_to_string(&stdout_path)?;
        let stderr = fs::read_to_string(&stderr_path)?;
        fs::remove_file(stdout_path)?;
        fs::remove_file(stderr_path)?;
        if !status.success() {
            return Err(BuildError::SharedLibraryWorkerFailed {
                status: status.code(),
                stderr: format!("{stdout}{stderr}"),
            });
        }
        verify_relink_so_generation(staging.path())
            .map_err(BuildError::SharedLibraryVerification)?;
        check_cancelled(&mut cancelled)?;
        fs::rename(staging.path(), &generation).map_err(BuildError::Publication)?;
        Ok(())
    })();
    if outcome.is_err() {
        let _ = fs::remove_dir_all(staging.path());
    }
    outcome.map(|()| generation)
}

/// Verify an immutable published (or staged) SO generation.
pub fn verify_relink_so_generation(
    generation: &Path,
) -> Result<SharedLibraryArtifactRecord, super::VerifyError> {
    verify_relink_so_generation_inner(generation)
}
