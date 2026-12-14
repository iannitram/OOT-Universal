// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted from RedTunic 46978c757c500b62a690ab05d2485915472bc27a,
// builder/linux/hookshot_builder.py: read_cgroup, own_scope, wait_scope,
// start_scoped. Credit: RedTunic, Longshot and Hookshot contributors.
//! Linux launcher handoff out of a desktop launcher's systemd service.
//!
//! A new process session does not leave a systemd control group. When a desktop
//! runs a launcher in a service, closing that launcher can therefore kill its
//! launched application. This adapter can use a caller-selected, trusted
//! systemd-run to leave that service before permitting the target to execute.
//! It never probes or changes the actual systemd session in authored tests.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const MAX_CGROUP_BYTES: usize = 64 * 1024;
const MAX_ARGUMENTS: usize = 128;
const MAX_REQUEST_BYTES: usize = 64 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(5);
const GATE_SCRIPT: &str =
    "IFS= read -r ready || exit 125\n[ \"$ready\" = go ] || exit 125\nexec </dev/null\nexec \"$@\"";

/// An explicit, trusted executable request. Paths must be absolute.
///
/// The caller owns executable, runner and working-directory provenance and
/// stability. Standard streams are null. The current environment is inherited,
/// with any explicit overrides applied to both direct and scoped launches.
#[derive(Clone, Debug)]
pub struct LaunchSpec {
    executable: PathBuf,
    arguments: Vec<OsString>,
    directory: PathBuf,
    environment: Vec<(OsString, OsString)>,
    environment_removed: Vec<OsString>,
    inherited_fds: Vec<RawFd>,
}

impl LaunchSpec {
    /// Creates a validated launch specification from an absolute `executable`,
    /// bounded `arguments`, and an absolute working `directory`.
    pub fn new(
        executable: impl Into<PathBuf>,
        arguments: impl IntoIterator<Item = OsString>,
        directory: impl Into<PathBuf>,
    ) -> Result<Self, LaunchError> {
        let spec = Self {
            executable: executable.into(),
            arguments: collect_limited(arguments)?,
            directory: directory.into(),
            environment: Vec::new(),
            environment_removed: Vec::new(),
            inherited_fds: Vec::new(),
        };
        spec.validate()?;
        Ok(spec)
    }

    /// Sets explicit environment variable overrides applied in both direct and
    /// scoped launches, validating count, key syntax, and byte budget.
    pub fn with_environment(
        mut self,
        environment: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> Result<Self, LaunchError> {
        self.environment = collect_limited(environment)?;
        self.validate()?;
        Ok(self)
    }

    /// Variables to clear from the inherited environment, in both direct and
    /// scoped launches. Applied before `with_environment` overrides.
    pub fn with_removed_environment(
        mut self,
        names: impl IntoIterator<Item = OsString>,
    ) -> Result<Self, LaunchError> {
        self.environment_removed = collect_limited(names)?;
        self.validate()?;
        Ok(self)
    }

    /// Descriptors the target keeps open across exec (above stderr). The
    /// caller keeps them open until the spawn returns. This is how a file lock
    /// follows the target: the lock belongs to the open file description, so
    /// it lasts until the target and every copy of the descriptor are gone.
    pub fn with_inherited_fds(
        mut self,
        fds: impl IntoIterator<Item = RawFd>,
    ) -> Result<Self, LaunchError> {
        self.inherited_fds = collect_limited(fds)?;
        self.validate()?;
        Ok(self)
    }

    /// Validates absolute paths, item counts, NUL-free bytes, 64 KiB total
    /// payload budget, environment keys, and inherited descriptor bounds (`> 2`).
    fn validate(&self) -> Result<(), LaunchError> {
        if !self.executable.is_absolute() || !self.directory.is_absolute() {
            return Err(LaunchError::InvalidRequest(
                "absolute executable and cwd required",
            ));
        }
        if self.arguments.len() > MAX_ARGUMENTS
            || self.environment.len() > MAX_ARGUMENTS
            || self.environment_removed.len() > MAX_ARGUMENTS
        {
            return Err(LaunchError::InvalidRequest(
                "too many arguments or environment overrides",
            ));
        }
        // Account for NUL terminators across all strings to enforce the 64 KiB request cap.
        let mut total = 0usize;
        for value in std::iter::once(self.executable.as_os_str())
            .chain(std::iter::once(self.directory.as_os_str()))
            .chain(self.arguments.iter().map(OsString::as_os_str))
            .chain(
                self.environment
                    .iter()
                    .flat_map(|(key, value)| [key.as_os_str(), value.as_os_str()]),
            )
            .chain(self.environment_removed.iter().map(OsString::as_os_str))
        {
            if value.as_encoded_bytes().contains(&0) {
                return Err(LaunchError::InvalidRequest("NUL in launch request"));
            }
            total = total
                .checked_add(value.as_encoded_bytes().len() + 1)
                .filter(|bytes| *bytes <= MAX_REQUEST_BYTES)
                .ok_or(LaunchError::InvalidRequest("launch request exceeds 64 KiB"))?;
        }
        if self
            .environment
            .iter()
            .any(|(key, _)| key.is_empty() || key.as_encoded_bytes().contains(&b'='))
        {
            return Err(LaunchError::InvalidRequest("invalid environment key"));
        }
        if self
            .environment_removed
            .iter()
            .any(|key| key.is_empty() || key.as_encoded_bytes().contains(&b'='))
        {
            return Err(LaunchError::InvalidRequest(
                "invalid removed environment key",
            ));
        }
        // Reject stdin/stdout/stderr (0, 1, 2) so standard null redirection is never overridden.
        if self.inherited_fds.iter().any(|fd| *fd <= 2) {
            return Err(LaunchError::InvalidRequest(
                "inherited descriptors must be above stderr",
            ));
        }
        Ok(())
    }

    /// Builds a `Command` for `program` with null stdio, environment removals
    /// and overrides, working directory, and `pre_exec` FD inheritance.
    fn command(&self, program: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(program);
        for key in &self.environment_removed {
            command.env_remove(key);
        }
        command
            .current_dir(&self.directory)
            .envs(self.environment.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for fd in self.inherited_fds.iter().copied() {
            // SAFETY: runs between fork and exec and only calls fcntl, which is
            // async-signal-safe. Clearing close-on-exec affects the child only.
            unsafe {
                command.pre_exec(move || clear_close_on_exec(fd));
            }
        }
        command
    }
}

/// Clears `FD_CLOEXEC` on `fd` via `fcntl(F_SETFD, 0)` so an inherited lock
/// descriptor remains open in the exec'd child process.
fn clear_close_on_exec(fd: RawFd) -> io::Result<()> {
    unsafe extern "C" {
        // POSIX fcntl(2) used here only with F_SETFD to clear FD_CLOEXEC between fork and exec.
        fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    }
    const F_SETFD: i32 = 2;
    // SAFETY: plain syscall on an integer descriptor; a bad one reports EBADF.
    if unsafe { fcntl(fd, F_SETFD, 0) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Collects an iterator into a `Vec`, failing with `InvalidRequest` if it
/// exceeds `MAX_ARGUMENTS`.
fn collect_limited<T>(items: impl IntoIterator<Item = T>) -> Result<Vec<T>, LaunchError> {
    let mut values = Vec::new();
    for item in items {
        if values.len() == MAX_ARGUMENTS {
            return Err(LaunchError::InvalidRequest("too many launch request items"));
        }
        values.push(item);
    }
    Ok(values)
}

/// Optional scope runner and bounded handoff/cleanup deadlines.
///
/// No PATH discovery is performed. The supplied runner must be a trusted
/// systemd-run executable. A missing/unusable runner falls back exactly once.
#[derive(Clone, Debug)]
pub struct ScopeOptions {
    pub systemd_run: Option<PathBuf>,
    pub handoff_timeout: Duration,
    pub cleanup_timeout: Duration,
}

impl Default for ScopeOptions {
    // Defaults to no systemd-run runner with 2s handoff and 1s cleanup deadlines.
    fn default() -> Self {
        Self {
            systemd_run: None,
            handoff_timeout: Duration::from_secs(2),
            cleanup_timeout: Duration::from_secs(1),
        }
    }
}

/// Why a request used the direct route.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DirectReason {
    NoRunner,
    OutsideService,
    CgroupUnavailable,
    RunnerSpawnFailed,
    RunnerExited,
    HandoffTimeout,
    GateClosed,
    CgroupReadFailed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LaunchRoute {
    Direct(DirectReason),
    Scoped,
}

/// The caller owns the returned live process and its eventual wait/shutdown.
#[derive(Debug)]
pub struct Launched {
    pub child: Child,
    pub route: LaunchRoute,
}

#[derive(Debug)]
pub enum LaunchError {
    InvalidRequest(&'static str),
    Cancelled,
    Io(io::Error),
    /// Cleanup was not proved. No direct fallback was launched.
    /// The caller retains the runner handle for recovery/reaping.
    RunnerCleanup {
        source: io::Error,
        runner: Child,
    },
}

impl fmt::Display for LaunchError {
    // Formats a plain-language launch or scope-handoff failure.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequest(message) => formatter.write_str(message),
            Self::Cancelled => formatter.write_str("launch cancelled before target permission"),
            Self::Io(error) => write!(formatter, "launch failed: {error}"),
            Self::RunnerCleanup { source, .. } => {
                write!(
                    formatter,
                    "scope runner cleanup unproved; no fallback: {source}"
                )
            }
        }
    }
}

impl std::error::Error for LaunchError {
    // Exposes the underlying `io::Error` for `Io` and `RunnerCleanup` variants.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) | Self::RunnerCleanup { source: error, .. } => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for LaunchError {
    // Wraps a spawn or OS I/O error into `LaunchError::Io`.
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Launch with an acknowledged scope handoff where needed.
///
/// Cancellation is checked before spawning and while awaiting handoff. Once
/// target permission is sent, ownership transfers through the returned handle;
/// later cancellation belongs to the caller. No target is launched twice.
///
/// The host process must ignore SIGPIPE (Rust binaries do by default). A
/// closed gate then surfaces as `DirectReason::GateClosed` instead of killing
/// the host when the permission write fails.
pub fn spawn_cancellable(
    spec: &LaunchSpec,
    options: &ScopeOptions,
    mut cancelled: impl FnMut() -> bool,
) -> Result<Launched, LaunchError> {
    spawn_with(spec, options, &mut cancelled, &mut |pid| {
        let path = match pid {
            None => PathBuf::from("/proc/self/cgroup"),
            Some(pid) => PathBuf::from(format!("/proc/{pid}/cgroup")),
        };
        read_cgroup(&path)
    })
}

/// Testable entry point wrapping [`spawn_controlled`] with the real [`stop_runner`] cleanup.
fn spawn_with(
    spec: &LaunchSpec,
    options: &ScopeOptions,
    cancelled: &mut impl FnMut() -> bool,
    cgroup: &mut impl FnMut(Option<u32>) -> io::Result<Option<String>>,
) -> Result<Launched, LaunchError> {
    spawn_controlled(spec, options, cancelled, cgroup, &mut stop_runner)
}

/// Validates request/runner bounds, probes whether the caller is inside a `.service`
/// cgroup, attempts a gated `systemd-run --scope` handoff, and falls back at most
/// once to direct execution after proved runner cleanup.
fn spawn_controlled(
    spec: &LaunchSpec,
    options: &ScopeOptions,
    cancelled: &mut impl FnMut() -> bool,
    cgroup: &mut impl FnMut(Option<u32>) -> io::Result<Option<String>>,
    cleanup: &mut impl FnMut(Child, Duration) -> Result<(), LaunchError>,
) -> Result<Launched, LaunchError> {
    spec.validate()?;
    // Enforce bounded timeouts and NUL-free absolute runner path before spawning anything.
    if options.handoff_timeout.is_zero()
        || options.handoff_timeout > Duration::from_secs(30)
        || options.cleanup_timeout.is_zero()
        || options.cleanup_timeout > Duration::from_secs(5)
        || options.systemd_run.as_ref().is_some_and(|runner| {
            !runner.is_absolute() || runner.as_os_str().as_encoded_bytes().contains(&0)
        })
    {
        return Err(LaunchError::InvalidRequest(
            "invalid runner or launch deadline",
        ));
    }
    if cancelled() {
        return Err(LaunchError::Cancelled);
    }
    let Some(runner) = &options.systemd_run else {
        return direct(spec, DirectReason::NoRunner, cancelled);
    };
    let parent = match cgroup(None) {
        Ok(Some(path)) => path,
        _ => return direct(spec, DirectReason::CgroupUnavailable, cancelled),
    };
    // Only escape via systemd-run when our own cgroup leaf is a `.service` unit.
    if !parent
        .rsplit('/')
        .next()
        .is_some_and(|unit| unit.ends_with(".service"))
    {
        return direct(spec, DirectReason::OutsideService, cancelled);
    }

    // Create a socketpair gate: the scoped shell blocks on `read` until we observe
    // its cgroup transition and write `"go\n"`.
    let (gate, mut permission) = UnixStream::pair()?;
    permission.set_write_timeout(Some(
        options.handoff_timeout.min(Duration::from_millis(100)),
    ))?;
    let input: OwnedFd = gate.into();
    let mut command = spec.command(runner);
    command
        .args([
            "--user",
            "--scope",
            "--collect",
            "--quiet",
            "--",
            "/bin/sh",
            "-c",
            GATE_SCRIPT,
            "oot-scope",
        ])
        .arg(&spec.executable)
        .args(&spec.arguments)
        .stdin(Stdio::from(input))
        .process_group(0);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(_) => return direct(spec, DirectReason::RunnerSpawnFailed, cancelled),
    };
    // Command owns a copy of the gate descriptor after spawn; close it here so
    // every unsuccessful attempt gives the gated shell EOF before fallback.
    drop(command);
    let deadline = Instant::now() + options.handoff_timeout;
    let mut was_cancelled = false;
    let reason = loop {
        if cancelled() {
            was_cancelled = true;
            break DirectReason::HandoffTimeout;
        }
        match child.try_wait() {
            Ok(Some(_)) => break DirectReason::RunnerExited,
            Ok(None) => {}
            Err(_) => break DirectReason::RunnerExited,
        }
        match cgroup(Some(child.id())) {
            // Confirm the child has moved to a sibling/outside cgroup, not our service or a sub-cgroup.
            Ok(Some(path)) if path != parent && !path.starts_with(&(parent.clone() + "/")) => {
                if cancelled() {
                    was_cancelled = true;
                    break DirectReason::HandoffTimeout;
                }
                if permission.write_all(b"go\n").is_ok() {
                    return Ok(Launched {
                        child,
                        route: LaunchRoute::Scoped,
                    });
                }
                break DirectReason::GateClosed;
            }
            Err(_) => break DirectReason::CgroupReadFailed,
            _ => {}
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break DirectReason::HandoffTimeout;
        }
        std::thread::sleep(POLL_INTERVAL.min(remaining));
    };
    // Close the permission socket and wait for runner termination before any fallback launch.
    drop(permission);
    cleanup(child, options.cleanup_timeout)?;
    if was_cancelled {
        return Err(LaunchError::Cancelled);
    }
    direct(spec, reason, cancelled)
}

/// Spawns the target executable directly in the current cgroup after a final cancellation check.
fn direct(
    spec: &LaunchSpec,
    reason: DirectReason,
    cancelled: &mut impl FnMut() -> bool,
) -> Result<Launched, LaunchError> {
    if cancelled() {
        return Err(LaunchError::Cancelled);
    }
    let child = spec
        .command(&spec.executable)
        .args(&spec.arguments)
        .spawn()?;
    Ok(Launched {
        child,
        route: LaunchRoute::Direct(reason),
    })
}

/// Terminates and reaps an abandoned scope runner process group within `timeout`.
fn stop_runner(child: Child, timeout: Duration) -> Result<(), LaunchError> {
    stop_runner_with(child, timeout, kill_group)
}

/// Sends `SIGKILL` to the process group `-pgid` via libc `kill(2)`.
fn kill_group(pgid: i32) -> i32 {
    unsafe extern "C" {
        // POSIX kill(2) used with a negated pgid to terminate the entire runner process group.
        fn kill(pid: i32, signal: i32) -> i32;
    }
    const SIGKILL: i32 = 9;
    unsafe { kill(-pgid, SIGKILL) }
}

/// Signals and reaps `child`'s process group, returning `RunnerCleanup` if
/// termination cannot be proved within `timeout` so no duplicate launch occurs.
fn stop_runner_with(
    mut child: Child,
    timeout: Duration,
    signal_group: impl FnOnce(i32) -> i32,
) -> Result<(), LaunchError> {
    // A runner that already exited has been reaped by try_wait, so its pid (and
    // process group id) may belong to an unrelated process by now; never signal
    // it. This mirrors the donor, which only killpg()s while poll() is None.
    match child.try_wait() {
        Ok(Some(_)) => return Ok(()),
        Ok(None) => {}
        Err(source) => {
            return Err(LaunchError::RunnerCleanup {
                source,
                runner: child,
            })
        }
    }
    // The runner was put in its own process group, never the launcher's group.
    let result = signal_group(child.id() as i32);
    if result != 0 {
        let source = io::Error::last_os_error();
        // `3` is `ESRCH` (process group already exited before SIGKILL); any other error is fatal.
        if source.raw_os_error() != Some(3) {
            return Err(LaunchError::RunnerCleanup {
                source,
                runner: child,
            });
        }
    }
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Ok(()),
            Err(source) => {
                return Err(LaunchError::RunnerCleanup {
                    source,
                    runner: child,
                })
            }
            Ok(None) if Instant::now() >= deadline => {
                return Err(LaunchError::RunnerCleanup {
                    source: io::Error::new(io::ErrorKind::TimedOut, "scope runner did not exit"),
                    runner: child,
                });
            }
            _ => std::thread::sleep(POLL_INTERVAL),
        }
    }
}

/// Reads up to `MAX_CGROUP_BYTES + 1` bytes from a procfs cgroup file to detect
/// and reject oversized inputs with `InvalidData`, returning `Ok(None)` when
/// the file is absent or lacks a `0::` entry.
fn read_cgroup(path: &Path) -> io::Result<Option<String>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    // Bound reads to 64 KiB + 1 to reject unexpectedly huge procfs/test inputs.
    file.take((MAX_CGROUP_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_CGROUP_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "cgroup input exceeds 64 KiB",
        ));
    }
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "non-UTF-8 cgroup input"))?;
    unified_cgroup(text)
}

/// Parses the single `0::<path>` cgroup v2 entry from `/proc/<pid>/cgroup` text,
/// rejecting duplicate entries, relative paths, NULs, or `.`/`..` segments.
fn unified_cgroup(text: &str) -> io::Result<Option<String>> {
    let mut found = None;
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("0::") {
            if found.is_some()
                || !path.starts_with('/')
                || path.as_bytes().contains(&0)
                || path
                    .split('/')
                    .any(|component| component == "." || component == "..")
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid unified cgroup",
                ));
            }
            found = Some(path.to_owned());
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests;
