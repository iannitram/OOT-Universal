//! Generic contained long-running worker runner (Unix and Windows).
//!
//! Runs one program in an isolated OS process container (a private process group on Linux,
//! a `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` Job Object on Windows, or a direct child fallback
//! on other Unix targets), feeds each stdout/stderr line to an observer, keeps diagnostics
//! in a bounded log file (never an unbounded in-memory buffer), and enforces a deadline and
//! cancellation. Both end by terminating and draining the worker container so descendants
//! cannot outlive the run or keep staging files locked.
//!
//! The runner knows nothing about what the worker builds; callers decide the program, the
//! arguments, the environment, the deadline and what a non-zero exit means.

use super::{BuildError, RunningChild, Stdio};
use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::{Command, ExitStatus};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Longest line handed to the observer; the rest of a longer line is dropped. The log keeps a
/// longer line up to the per-stream log budget.
pub(crate) const MAX_WORKER_LINE_BYTES: usize = 8192;

/// Which pipe a line came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WorkerStream {
    Stdout,
    Stderr,
}

/// Called from the reader threads, once per line, with the line cut at
/// [`MAX_WORKER_LINE_BYTES`] and without its line ending.
pub(crate) type LineObserver = Arc<dyn Fn(WorkerStream, &str) + Send + Sync>;

pub(crate) struct WorkerSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub current_dir: PathBuf,
    /// When true the worker starts with an empty environment and only `env`.
    pub clear_env: bool,
    pub env: Vec<(OsString, OsString)>,
    /// Longest the worker may run, counted from its start.
    pub deadline: Duration,
    /// New file (must not exist) that receives the worker's lines, bounded by `max_log_bytes`
    /// for each of stdout and stderr separately.
    pub log_path: PathBuf,
    pub max_log_bytes: u64,
    pub observer: Option<LineObserver>,
}

pub(crate) struct WorkerReport {
    pub status: ExitStatus,
    /// The retained log text, with a marker line when the log hit its bound.
    pub diagnostics: String,
}

/// Each stream has its own budget of `max` bytes, so a noisy stdout can never crowd out the
/// diagnostics on stderr.
struct LogState {
    file: File,
    written: [u64; 2],
    max: u64,
    truncated: [bool; 2],
    error: Option<io::Error>,
}

// Map a `WorkerStream` variant to its per-stream byte budget index (`0` = stdout, `1` = stderr).
fn slot(stream: WorkerStream) -> usize {
    match stream {
        WorkerStream::Stdout => 0,
        WorkerStream::Stderr => 1,
    }
}

struct Sink {
    log: Mutex<LogState>,
    observer: Option<LineObserver>,
}

impl Sink {
    // Strip trailing `\r`, write the line to the bounded log file, and forward a
    // capped UTF-8-lossy view to the optional line observer.
    fn line(&self, stream: WorkerStream, bytes: &[u8]) {
        let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
        self.write_log(stream, bytes);
        if let Some(observer) = &self.observer {
            let seen = &bytes[..bytes.len().min(MAX_WORKER_LINE_BYTES)];
            observer(stream, &String::from_utf8_lossy(seen));
        }
    }

    // Return the per-stream log byte budget under lock (tolerating poison).
    fn log_max(&self) -> u64 {
        self.log
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .max
    }

    // Append `bytes` + `\n` to the log file up to the stream's `max` byte cap,
    // recording truncation or the first write error without failing the worker.
    fn write_log(&self, stream: WorkerStream, bytes: &[u8]) {
        let mut log = self.log.lock().unwrap_or_else(|poison| poison.into_inner());
        let i = slot(stream);
        if log.error.is_some() || log.truncated[i] {
            return;
        }
        let room = log.max.saturating_sub(log.written[i]);
        let mut chunk = Vec::with_capacity(bytes.len() + 1);
        if (bytes.len() as u64) < room {
            chunk.extend_from_slice(bytes);
            chunk.push(b'\n');
        } else {
            chunk.extend_from_slice(&bytes[..room as usize]);
            log.truncated[i] = true;
        }
        match log.file.write_all(&chunk) {
            Ok(()) => log.written[i] += chunk.len() as u64,
            Err(error) => log.error = Some(error),
        }
    }
}

// Read `reader` into bounded lines and dispatch each complete line (plus trailing
// non-empty bytes on EOF) to `sink`.
fn capture_lines<R: Read>(mut reader: R, stream: WorkerStream, sink: &Sink) -> io::Result<()> {
    // The log may keep a line longer than the observer sees, up to one stream's budget.
    let line_cap = sink.log_max().max(MAX_WORKER_LINE_BYTES as u64);
    let mut line = Vec::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        for &byte in &buffer[..count] {
            if byte == b'\n' {
                sink.line(stream, &line);
                line.clear();
            } else if (line.len() as u64) < line_cap {
                line.push(byte);
            }
        }
    }
    if !line.is_empty() {
        sink.line(stream, &line);
    }
    Ok(())
}

// Spawn a background reader thread draining one worker pipe (`stdout` or `stderr`).
fn spawn_capture<R: Read + Send + 'static>(
    reader: R,
    stream: WorkerStream,
    sink: Arc<Sink>,
) -> Result<JoinHandle<io::Result<()>>, BuildError> {
    thread::Builder::new()
        .name("worker-lines".to_owned())
        .spawn(move || capture_lines(reader, stream, &sink))
        .map_err(BuildError::SharedLibraryDiagnostics)
}

// Join a pipe-reader thread and map panics or read failures to `BuildError`.
fn join_capture(handle: JoinHandle<io::Result<()>>) -> Result<(), BuildError> {
    handle
        .join()
        .map_err(|_| {
            BuildError::SharedLibraryDiagnostics(io::Error::other("diagnostic reader panicked"))
        })?
        .map_err(BuildError::SharedLibraryDiagnostics)
}

// Rewind and read back only the bytes written by this runner, appending a
// truncation notice if either stream hit its byte cap.
fn read_back(sink: &Sink) -> Result<String, BuildError> {
    let mut log = sink.log.lock().unwrap_or_else(|poison| poison.into_inner());
    if let Some(error) = log.error.take() {
        return Err(BuildError::SharedLibraryDiagnostics(error));
    }
    // Read back only what the runner itself wrote: the worker (or a descendant) may have grown
    // the file by path, and that must never become an unbounded in-memory buffer.
    let written = log.written[0] + log.written[1];
    let mut bytes = Vec::new();
    log.file
        .seek(SeekFrom::Start(0))
        .and_then(|_| (&log.file).take(written).read_to_end(&mut bytes))
        .map_err(BuildError::SharedLibraryDiagnostics)?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if log.truncated.iter().any(|&cut| cut) {
        text.push_str(&format!(
            "\n[diagnostics truncated at {} KiB]\n",
            log.max / 1024
        ));
    }
    Ok(text)
}

// Terminate and drain `child`'s process group or Job Object after a setup error,
// escalating to `SharedLibraryWorkerDrain` if the container cannot be confirmed dead.
fn terminate_then(child: &mut RunningChild, error: BuildError) -> BuildError {
    match child.terminate() {
        Ok(()) => error,
        Err(drain_error) => BuildError::SharedLibraryWorkerDrain(drain_error),
    }
}

/// Run `spec` to completion, deadline or cancellation.
///
/// `Err(BuildError::SharedLibraryWorkerDrain)` means the process group or Windows Job Object
/// could not be confirmed dead: the caller must not remove anything the worker may still be
/// using. Every other error is returned only after the container is gone. A non-zero exit is
/// not an error here.
pub(crate) fn run_worker<F>(
    spec: &WorkerSpec,
    cancelled: &mut F,
) -> Result<WorkerReport, BuildError>
where
    F: FnMut() -> bool,
{
    // 1. Exclusively create the bounded diagnostic log file before spawning.
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&spec.log_path)
        .map_err(BuildError::SharedLibraryDiagnostics)?;
    let sink = Arc::new(Sink {
        log: Mutex::new(LogState {
            file,
            written: [0; 2],
            max: spec.max_log_bytes,
            truncated: [false; 2],
            error: None,
        }),
        observer: spec.observer.clone(),
    });
    // 2. Launch the worker in an isolated process group / Job Object with piped stdout/stderr.
    let mut command = Command::new(&spec.program);
    command.args(&spec.args).current_dir(&spec.current_dir);
    if spec.clear_env {
        command.env_clear();
    }
    command
        .envs(spec.env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child =
        super::spawn_worker_contained(command).map_err(BuildError::SharedLibraryWorkerLaunch)?;
    let stdout = child
        .child_mut()
        .stdout
        .take()
        .expect("piped worker stdout is present");
    let stderr = child
        .child_mut()
        .stderr
        .take()
        .expect("piped worker stderr is present");
    // 3. Start bounded pipe reader threads, killing the worker if thread spawn fails.
    let stdout_capture = match spawn_capture(stdout, WorkerStream::Stdout, sink.clone()) {
        Ok(capture) => capture,
        Err(error) => return Err(terminate_then(&mut child, error)),
    };
    let stderr_capture = match spawn_capture(stderr, WorkerStream::Stderr, sink.clone()) {
        Ok(capture) => capture,
        Err(error) => return Err(terminate_then(&mut child, error)),
    };
    // 4. Wait with deadline/cancellation; only join reader threads once the container is dead.
    let wait_result = super::wait_cancellable_with_timeout(&mut child, cancelled, spec.deadline);
    if matches!(&wait_result, Err(BuildError::SharedLibraryWorkerDrain(_))) {
        // Readers may still be blocked on a pipe a live descendant holds: do not join them.
        return wait_result.map(|_| unreachable!());
    }
    join_capture(stdout_capture)?;
    join_capture(stderr_capture)?;
    let status = wait_result?;
    Ok(WorkerReport {
        status,
        diagnostics: read_back(&sink)?,
    })
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "oot-worker-unit-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sh(temp: &TempDir, script: &str) -> WorkerSpec {
        WorkerSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), script.into()],
            current_dir: temp.0.clone(),
            clear_env: false,
            env: Vec::new(),
            deadline: Duration::from_secs(20),
            log_path: temp.0.join("worker.log"),
            max_log_bytes: 64 * 1024,
            observer: None,
        }
    }

    type Seen = Arc<Mutex<Vec<(WorkerStream, String)>>>;

    fn collecting() -> (LineObserver, Seen) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let observer: LineObserver = Arc::new(move |stream, line| {
            sink.lock().unwrap().push((stream, line.to_owned()));
        });
        (observer, seen)
    }

    fn assert_gone(pid_file: &std::path::Path) {
        let pid = std::fs::read_to_string(pid_file).unwrap();
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", pid.trim())).ok();
        assert!(stat.as_deref().is_none_or(|stat| matches!(
            stat.rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next()),
            Some("Z" | "X")
        )));
    }

    #[test]
    fn diagnostic_capture_is_memory_bounded_and_marks_truncation() {
        let temp = TempDir::new();
        let mut spec = sh(&temp, "yes xxxxxxxxxxxxxxxxxxxxxxxxxxxxxx | head -c 196608");
        spec.max_log_bytes = 64 * 1024;
        let report = run_worker(&spec, &mut || false).unwrap();
        assert!(report.status.success());
        assert_eq!(
            std::fs::metadata(&spec.log_path).unwrap().len(),
            64 * 1024,
            "the log file stops at its bound"
        );
        assert!(report
            .diagnostics
            .contains("diagnostics truncated at 64 KiB"));
        assert!(report.diagnostics.len() < 64 * 1024 + 64);
    }

    #[test]
    fn diagnostics_read_back_is_bounded_even_if_the_worker_grows_the_log_file() {
        let temp = TempDir::new();
        let log = temp.0.join("worker.log");
        let mut spec = sh(
            &temp,
            &format!(
                "echo before; head -c 1048576 /dev/zero | tr '\\0' z >> '{}'; echo after >&2",
                log.display()
            ),
        );
        spec.max_log_bytes = 64 * 1024;
        let report = run_worker(&spec, &mut || false).unwrap();
        assert!(report.status.success());
        assert!(
            report.diagnostics.len() < 64 * 1024 + 64,
            "read-back is capped at what the runner wrote, got {} bytes",
            report.diagnostics.len()
        );
    }

    #[test]
    fn observer_sees_every_line_from_both_streams_and_the_log_keeps_them() {
        let temp = TempDir::new();
        let mut spec = sh(
            &temp,
            "echo out-one; echo err-one >&2; printf 'out-two\\r\\nlast-without-newline'",
        );
        let (observer, seen) = collecting();
        spec.observer = Some(observer);
        let report = run_worker(&spec, &mut || false).unwrap();
        assert!(report.status.success());
        let seen = seen.lock().unwrap();
        let on = |stream| -> Vec<&str> {
            seen.iter()
                .filter(|(s, _)| *s == stream)
                .map(|(_, line)| line.as_str())
                .collect()
        };
        assert_eq!(
            on(WorkerStream::Stdout),
            ["out-one", "out-two", "last-without-newline"]
        );
        assert_eq!(on(WorkerStream::Stderr), ["err-one"]);
        for line in ["out-one", "err-one", "out-two", "last-without-newline"] {
            assert!(report.diagnostics.contains(line), "{line} in the log");
        }
        assert_eq!(
            std::fs::read_to_string(&spec.log_path)
                .unwrap()
                .lines()
                .count(),
            4
        );
    }

    #[test]
    fn overlong_line_is_cut_for_observer_and_log() {
        let temp = TempDir::new();
        let mut spec = sh(
            &temp,
            "head -c 100000 /dev/zero | tr '\\0' y; echo; echo next",
        );
        let (observer, seen) = collecting();
        spec.observer = Some(observer);
        run_worker(&spec, &mut || false).unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0].1.len(), MAX_WORKER_LINE_BYTES);
        assert_eq!(seen[1].1, "next");
    }

    #[test]
    fn a_full_stdout_does_not_starve_stderr_of_its_own_log_budget() {
        let temp = TempDir::new();
        let mut spec = sh(
            &temp,
            "yes xxxxxxxxxxxxxxxxxxxxxxxxxxxxxx | head -c 300000; echo clang-error-here >&2; exit 1",
        );
        spec.max_log_bytes = 64 * 1024;
        let report = run_worker(&spec, &mut || false).unwrap();
        assert!(
            report.diagnostics.contains("clang-error-here"),
            "stderr keeps its own budget after stdout filled up"
        );
    }

    #[test]
    fn a_long_stderr_line_is_kept_in_the_log_up_to_the_stream_budget() {
        let temp = TempDir::new();
        let mut spec = sh(
            &temp,
            "head -c 40000 /dev/zero | tr '\\0' e >&2; echo >&2; echo tail >&2",
        );
        spec.max_log_bytes = 64 * 1024;
        let (observer, seen) = collecting();
        spec.observer = Some(observer);
        let report = run_worker(&spec, &mut || false).unwrap();
        assert!(report.diagnostics.contains(&"e".repeat(40000)));
        assert!(report.diagnostics.contains("tail"));
        assert_eq!(seen.lock().unwrap()[0].1.len(), MAX_WORKER_LINE_BYTES);
    }

    #[test]
    fn non_zero_exit_is_reported_with_its_diagnostics() {
        let temp = TempDir::new();
        let spec = sh(&temp, "echo boom >&2; exit 7");
        let report = run_worker(&spec, &mut || false).unwrap();
        assert_eq!(report.status.code(), Some(7));
        assert!(report.diagnostics.contains("boom"));
    }

    #[test]
    fn scrubbed_environment_keeps_only_what_the_caller_passes() {
        let temp = TempDir::new();
        let mut spec = sh(&temp, "echo \"v=${WORKER_TEST_VAR-unset} h=${HOME-unset}\"");
        spec.clear_env = true;
        spec.env = vec![("WORKER_TEST_VAR".into(), "set".into())];
        let report = run_worker(&spec, &mut || false).unwrap();
        assert_eq!(report.diagnostics, "v=set h=unset\n");
        spec.clear_env = false;
        spec.log_path = temp.0.join("second.log");
        let report = run_worker(&spec, &mut || false).unwrap();
        assert!(report.diagnostics.starts_with("v=set h="));
    }

    #[test]
    fn existing_log_file_is_never_overwritten() {
        let temp = TempDir::new();
        let spec = sh(&temp, "true");
        std::fs::write(&spec.log_path, b"keep").unwrap();
        let error = run_worker(&spec, &mut || false).err().unwrap();
        assert!(matches!(error, BuildError::SharedLibraryDiagnostics(_)));
        assert_eq!(std::fs::read(&spec.log_path).unwrap(), b"keep");
    }

    #[test]
    fn missing_program_is_a_launch_error() {
        let temp = TempDir::new();
        let mut spec = sh(&temp, "true");
        spec.program = temp.0.join("no-such-program");
        let error = run_worker(&spec, &mut || false).err().unwrap();
        assert!(matches!(error, BuildError::SharedLibraryWorkerLaunch(_)));
    }

    #[test]
    fn deadline_kills_the_group_including_descendants() {
        let temp = TempDir::new();
        let pid_file = temp.0.join("descendant.pid");
        let mut spec = sh(
            &temp,
            &format!("sleep 60 &\necho $! > '{}'\nwait\n", pid_file.display()),
        );
        spec.deadline = Duration::from_millis(150);
        let started = Instant::now();
        let error = run_worker(&spec, &mut || false).err().unwrap();
        assert!(matches!(error, BuildError::SharedLibraryWorkerTimeout));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_gone(&pid_file);
    }

    #[test]
    fn cancellation_kills_the_group_including_descendants() {
        let temp = TempDir::new();
        let pid_file = temp.0.join("descendant.pid");
        let spec = sh(
            &temp,
            &format!("sleep 60 &\necho $! > '{}'\nwait\n", pid_file.display()),
        );
        let flag = AtomicBool::new(false);
        let started = Instant::now();
        let error = run_worker(&spec, &mut || {
            if started.elapsed() > Duration::from_millis(300) {
                flag.store(true, Ordering::SeqCst);
            }
            flag.load(Ordering::SeqCst)
        })
        .err()
        .unwrap();
        assert!(matches!(error, BuildError::Cancelled));
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_gone(&pid_file);
    }

    #[test]
    fn descendant_left_after_the_direct_child_exits_is_killed() {
        let temp = TempDir::new();
        let pid_file = temp.0.join("descendant.pid");
        let spec = sh(
            &temp,
            &format!(
                "sleep 60 >/dev/null 2>&1 &\necho $! > '{}'\nexit 0\n",
                pid_file.display()
            ),
        );
        let report = run_worker(&spec, &mut || false).unwrap();
        assert!(report.status.success());
        assert_gone(&pid_file);
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "oot-worker-win-unit-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&path).unwrap();
            let canon = std::fs::canonicalize(&path).unwrap_or(path);
            let clean = if let Some(s) = canon.to_str() {
                if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
                    PathBuf::from(format!(r"\\{rest}"))
                } else if let Some(rest) = s.strip_prefix(r"\\?\") {
                    PathBuf::from(rest)
                } else {
                    canon
                }
            } else {
                canon
            };
            Self(clean)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn cmd_spec(temp: &TempDir, script_name: &str, body: &str) -> WorkerSpec {
        let script = temp.0.join(script_name);
        std::fs::write(&script, body).unwrap();
        let comspec = std::env::var_os("COMSPEC").unwrap_or_else(|| OsString::from("cmd.exe"));
        let mut env = vec![("COMSPEC".into(), comspec.clone())];
        if let Some(sysroot) =
            std::env::var_os("SystemRoot").or_else(|| std::env::var_os("SYSTEMROOT"))
        {
            env.push(("SystemRoot".into(), sysroot.clone()));
            env.push(("SYSTEMROOT".into(), sysroot));
        }
        WorkerSpec {
            program: PathBuf::from(comspec),
            args: vec!["/D".into(), "/C".into(), script.into_os_string()],
            current_dir: temp.0.clone(),
            clear_env: true,
            env,
            deadline: Duration::from_secs(20),
            log_path: temp.0.join(format!("{script_name}.log")),
            max_log_bytes: 64 * 1024,
            observer: None,
        }
    }

    #[test]
    fn windows_worker_captures_streams_and_enforces_timeout_and_cancellation() {
        let temp = TempDir::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let mut ok_spec = cmd_spec(
            &temp,
            "ok.cmd",
            "@echo off\r\necho out-line\r\necho err-line 1>&2\r\nexit /b 0\r\n",
        );
        ok_spec.observer = Some(Arc::new(move |stream, line| {
            sink.lock().unwrap().push((stream, line.trim().to_owned()));
        }));
        let report = run_worker(&ok_spec, &mut || false).unwrap();
        assert!(report.status.success());
        assert!(report.diagnostics.contains("out-line"));
        assert!(report.diagnostics.contains("err-line"));

        let mut hang_spec = cmd_spec(&temp, "hang.cmd", "@echo off\r\n:hang\r\ngoto hang\r\n");
        hang_spec.deadline = Duration::from_millis(200);
        let err = run_worker(&hang_spec, &mut || false).err().unwrap();
        assert!(matches!(err, BuildError::SharedLibraryWorkerTimeout));

        let cancel_spec = cmd_spec(&temp, "cancel.cmd", "@echo off\r\n:hang\r\ngoto hang\r\n");
        let flag = AtomicBool::new(false);
        let started = Instant::now();
        let err = run_worker(&cancel_spec, &mut || {
            if started.elapsed() > Duration::from_millis(200) {
                flag.store(true, Ordering::SeqCst);
            }
            flag.load(Ordering::SeqCst)
        })
        .err()
        .unwrap();
        assert!(matches!(err, BuildError::Cancelled));
    }
}
