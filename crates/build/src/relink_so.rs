use super::{
    check_cancelled, create_staging_dir, fs, io, verify_relink_so_generation_inner, BuildConfig,
    BuildError, SharedLibraryArtifactRecord, Stdio,
};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread::{self, JoinHandle};
use std::time::Duration;

const WORKER_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_WORKER_DIAGNOSTICS_BYTES: usize = 64 * 1024;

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

fn build_relink_so_with_timeout<F>(
    config: &BuildConfig,
    repository: &Path,
    timeout: Duration,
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
    let repository = repository.canonicalize()?;
    let worker = repository.join("tools/probes/shared-library/run-linux.sh");
    let (staging, generation) = create_staging_dir(&root)?;
    let worker_tmp = staging.path().join("worker-tmp");
    let mut worker_drained = true;
    let outcome = (|| {
        fs::create_dir(&worker_tmp)?;
        let mut command = Command::new("bash");
        command
            .arg(worker)
            .arg("--worker")
            .arg(&compiler)
            .arg(&repository)
            .arg(staging.path())
            .current_dir(&repository)
            .env("TMPDIR", &worker_tmp)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = super::spawn_linux_worker_contained(command)
            .map_err(BuildError::SharedLibraryWorkerLaunch)?;
        worker_drained = false;
        let stdout = child
            .child
            .stdout
            .take()
            .expect("piped worker stdout is present");
        let stderr = child
            .child
            .stderr
            .take()
            .expect("piped worker stderr is present");
        let stdout_capture = match spawn_bounded_capture(stdout) {
            Ok(capture) => capture,
            Err(error) => {
                return match child.terminate() {
                    Ok(()) => {
                        worker_drained = true;
                        Err(error)
                    }
                    Err(drain_error) => Err(BuildError::SharedLibraryWorkerDrain(drain_error)),
                };
            }
        };
        let stderr_capture = match spawn_bounded_capture(stderr) {
            Ok(capture) => capture,
            Err(error) => {
                return match child.terminate() {
                    Ok(()) => {
                        worker_drained = true;
                        Err(error)
                    }
                    Err(drain_error) => Err(BuildError::SharedLibraryWorkerDrain(drain_error)),
                };
            }
        };
        let wait_result = super::wait_cancellable_with_timeout(&mut child, &mut cancelled, timeout);
        if matches!(&wait_result, Err(BuildError::SharedLibraryWorkerDrain(_))) {
            // Do not remove scratch beneath a worker whose process group could
            // not be confirmed dead. The owned stage remains for safe recovery.
            return wait_result.map(|_| unreachable!());
        }
        worker_drained = true;
        let stdout = join_capture(stdout_capture)?;
        let stderr = join_capture(stderr_capture)?;
        let status = match wait_result {
            Ok(status) => status,
            Err(error) => return Err(error),
        };
        if !status.success() {
            return Err(BuildError::SharedLibraryWorkerFailed {
                status: status.code(),
                stderr: format!("{}{}", stdout.into_diagnostic(), stderr.into_diagnostic()),
            });
        }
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

struct CapturedDiagnostics {
    bytes: Vec<u8>,
    truncated: bool,
}

impl CapturedDiagnostics {
    fn into_diagnostic(self) -> String {
        let mut text = String::from_utf8_lossy(&self.bytes).into_owned();
        if self.truncated {
            text.push_str("\n[diagnostics truncated at 64 KiB]\n");
        }
        text
    }
}

fn spawn_bounded_capture<R: Read + Send + 'static>(
    reader: R,
) -> Result<JoinHandle<io::Result<CapturedDiagnostics>>, BuildError> {
    thread::Builder::new()
        .name("relink-so-diagnostics".to_owned())
        .spawn(move || {
            let mut reader = reader;
            let mut retained = Vec::with_capacity(MAX_WORKER_DIAGNOSTICS_BYTES);
            let mut buffer = [0_u8; 8192];
            let mut truncated = false;
            loop {
                let count = reader.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                let available = MAX_WORKER_DIAGNOSTICS_BYTES.saturating_sub(retained.len());
                let keep = count.min(available);
                retained.extend_from_slice(&buffer[..keep]);
                truncated |= keep != count;
            }
            Ok(CapturedDiagnostics {
                bytes: retained,
                truncated,
            })
        })
        .map_err(BuildError::SharedLibraryDiagnostics)
}

fn join_capture(
    handle: JoinHandle<io::Result<CapturedDiagnostics>>,
) -> Result<CapturedDiagnostics, BuildError> {
    handle
        .join()
        .map_err(|_| {
            BuildError::SharedLibraryDiagnostics(io::Error::other("diagnostic reader panicked"))
        })?
        .map_err(BuildError::SharedLibraryDiagnostics)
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
    fn diagnostic_capture_is_memory_bounded_and_marks_truncation() {
        let input = std::io::Cursor::new(vec![b'x'; MAX_WORKER_DIAGNOSTICS_BYTES * 3]);
        let capture = join_capture(spawn_bounded_capture(input).unwrap()).unwrap();
        assert_eq!(capture.bytes.len(), MAX_WORKER_DIAGNOSTICS_BYTES);
        assert!(capture.truncated);
        assert!(capture
            .into_diagnostic()
            .contains("diagnostics truncated at 64 KiB"));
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
