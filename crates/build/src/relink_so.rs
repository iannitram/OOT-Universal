use super::worker::{run_worker, WorkerSpec};
use super::{
    check_cancelled, create_staging_dir, fs, io, verify_relink_so_generation_inner, BuildConfig,
    BuildError, SharedLibraryArtifactRecord,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

const WORKER_TIMEOUT: Duration = Duration::from_secs(120);
/// 64 KiB of diagnostics per stream, as before, now bounded on disk.
const MAX_WORKER_LOG_BYTES: u64 = 64 * 1024;
const WORKER_SCRIPT: &str = "tools/probes/shared-library/run-linux.sh";

/// Build and atomically publish the pinned ProjectReLink emitted synthetic SO.
/// Inputs must be absolute trusted paths; only the SO and its strict manifest are published.
pub fn build_relink_so<F>(
    config: &BuildConfig,
    repository: &Path,
    cancelled: F,
) -> Result<PathBuf, BuildError>
where
    F: FnMut() -> bool,
{
    build_relink_so_with_timeout(config, repository, WORKER_TIMEOUT, cancelled)
}

// Launch the Linux shared-library worker script with `timeout`, verify the
// staged SO and manifest before renaming into the published generation directory,
// and clean up staging on failure unless process-group drain failed.
fn build_relink_so_with_timeout<F>(
    config: &BuildConfig,
    repository: &Path,
    timeout: Duration,
    mut cancelled: F,
) -> Result<PathBuf, BuildError>
where
    F: FnMut() -> bool,
{
    // 1. Validate and canonicalize trusted inputs, then allocate a private staging directory.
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
    let repository = repository.canonicalize()?;
    let worker = repository.join(WORKER_SCRIPT);
    let (staging, generation) = create_staging_dir(&root)?;
    let worker_tmp = staging.path().join("worker-tmp");
    let mut worker_drained = true;
    // 2. Run the contained bash worker with an isolated `TMPDIR` and bounded diagnostic log.
    let outcome = (|| {
        fs::create_dir(&worker_tmp)?;
        let spec = WorkerSpec {
            program: PathBuf::from("bash"),
            args: vec![
                worker.into(),
                "--worker".into(),
                compiler.into(),
                repository.clone().into(),
                staging.path().into(),
            ],
            current_dir: repository.clone(),
            clear_env: false,
            env: vec![("TMPDIR".into(), worker_tmp.clone().into_os_string())],
            deadline: timeout,
            log_path: worker_tmp.join("worker.log"),
            max_log_bytes: MAX_WORKER_LOG_BYTES,
            observer: None,
        };
        let report = match run_worker(&spec, &mut cancelled) {
            Ok(report) => report,
            Err(error) => {
                // Do not remove scratch beneath a worker whose process group could
                // not be confirmed dead. The owned stage remains for safe recovery.
                worker_drained = !matches!(error, BuildError::SharedLibraryWorkerDrain(_));
                return Err(error);
            }
        };
        if !report.status.success() {
            return Err(BuildError::SharedLibraryWorkerFailed {
                status: report.status.code(),
                stderr: report.diagnostics,
            });
        }
        // 3. Remove worker scratch, verify staged artifacts, then atomically publish.
        fs::remove_dir_all(&worker_tmp)?;
        verify_relink_so_generation_inner(staging.path())
            .map_err(BuildError::SharedLibraryVerification)?;
        check_cancelled(&mut cancelled)?;
        fs::rename(staging.path(), &generation).map_err(BuildError::Publication)?;
        Ok(())
    })();
    if outcome.is_err() && worker_drained {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "oot-relink-so-unit-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn stalled_worker_times_out_kills_descendant_and_preserves_last_good() {
        let temp = TempDir::new();
        let repository = temp.0.join("repo");
        let worker_dir = repository.join("tools/probes/shared-library");
        fs::create_dir_all(&worker_dir).unwrap();
        let pid_file = temp.0.join("descendant.pid");
        fs::write(
            worker_dir.join("run-linux.sh"),
            format!(
                "#!/bin/sh\nsleep 60 &\necho $! > '{}'\nwait\n",
                pid_file.display()
            ),
        )
        .unwrap();
        let root = temp.0.join("out");
        fs::create_dir(&root).unwrap();
        let prior = root.join("generation-last-good");
        fs::create_dir(&prior).unwrap();
        fs::write(prior.join("keep"), b"good").unwrap();
        let config = BuildConfig {
            compiler: PathBuf::from("/bin/true"),
            output_root: root.clone(),
        };
        let started = std::time::Instant::now();
        let error =
            build_relink_so_with_timeout(&config, &repository, Duration::from_millis(150), || {
                false
            })
            .unwrap_err();
        assert!(matches!(error, BuildError::SharedLibraryWorkerTimeout));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(fs::read(prior.join("keep")).unwrap(), b"good");
        assert_eq!(
            fs::read_dir(&root).unwrap().count(),
            1,
            "owned staging is removed after group drain"
        );
        let pid = fs::read_to_string(pid_file).unwrap();
        let stat = fs::read_to_string(format!("/proc/{}/stat", pid.trim())).ok();
        assert!(stat.as_deref().is_none_or(|stat| matches!(
            stat.rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next()),
            Some("Z" | "X")
        )));
    }
}
