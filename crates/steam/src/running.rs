//! Detect a running Steam client before any `shortcuts.vdf` write.
//!
//! Steam rewrites its VDF files on exit, so a write made while it runs is lost.
//! Detection reads `~/.steam/steam.pid` and confirms the process name through
//! `/proc/<pid>/comm`, behind [`SteamProbe`] so tests never depend on the host.
//!
//! ## Remaining / Implementation Guide (`U10`, `M14`, `M15`, `M16`)
//! - **Implemented today:** Trait-backed running-Steam guard ([`SteamProbe`], [`guard_vdf_write`]),
//!   Linux filesystem probe ([`FsSteamProbe`]: `~/.steam/steam.pid` + `/proc/<pid>/comm`),
//!   cross-platform process-name matching ([`steam_process_names_for_platform`],
//!   [`is_steam_running_in_process_list`], [`ProcessListSteamProbe`]), and bounded native
//!   Windows (`tasklist`) / macOS (`pgrep`) probes with `env_clear()`.
//! - **Remaining Physical Device Gates (`M15`, `M16`):**
//!   1. Live Windows Steam client detection on physical Windows hardware (`M15`).
//!   2. Live macOS Steam client detection on physical macOS hardware (`M16`).
//! - **Invariants to preserve:** Never write `shortcuts.vdf` while Steam is running unless
//!   `RunningPolicy::Override` is explicitly chosen, and keep `SteamProbe` injectable for
//!   hermetic tests.

use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
};

use crate::locate::SteamPlatform;

/// Process name Steam's client reports in `/proc/<pid>/comm`.
const STEAM_COMM: &str = "steam";
/// Upper bound on bytes read from the pid file or a `comm` file.
const MAX_PROBE_BYTES: u64 = 64;

/// Source of the two facts needed to decide whether Steam runs.
pub trait SteamProbe {
    /// Contents of the Steam pid file, or `None` when it does not exist.
    fn read_pid_file(&self) -> io::Result<Option<String>>;
    /// Contents of `/proc/<pid>/comm`, or `None` when the process does not exist.
    fn read_comm(&self, pid: u32) -> io::Result<Option<String>>;
}

/// Probe backed by the real filesystem. Both roots are explicit so tests can fake them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsSteamProbe {
    pid_file: PathBuf,
    proc_root: PathBuf,
}

impl FsSteamProbe {
    /// Creates a filesystem probe with explicit paths for `steam.pid` and `/proc`.
    pub fn new(pid_file: impl Into<PathBuf>, proc_root: impl Into<PathBuf>) -> Self {
        Self {
            pid_file: pid_file.into(),
            proc_root: proc_root.into(),
        }
    }

    /// `<home>/.steam/steam.pid` and `/proc`.
    pub fn for_home(home: impl AsRef<Path>) -> Self {
        Self::new(home.as_ref().join(".steam").join("steam.pid"), "/proc")
    }
}

/// Reads up to `MAX_PROBE_BYTES` from `path`, returning `Ok(None)` if the file is absent.
fn read_small(path: &Path) -> io::Result<Option<String>> {
    use std::io::Read;
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut buf = Vec::new();
    file.take(MAX_PROBE_BYTES).read_to_end(&mut buf)?;
    Ok(Some(String::from_utf8_lossy(&buf).into_owned()))
}

impl SteamProbe for FsSteamProbe {
    /// Reads the configured `pid_file` if present (bounded to `MAX_PROBE_BYTES`).
    fn read_pid_file(&self) -> io::Result<Option<String>> {
        read_small(&self.pid_file)
    }

    /// Reads `<proc_root>/<pid>/comm` if the process still exists.
    fn read_comm(&self, pid: u32) -> io::Result<Option<String>> {
        read_small(&self.proc_root.join(pid.to_string()).join("comm"))
    }
}

#[derive(Debug)]
pub enum RunningError {
    /// Steam is running and the caller did not override the guard.
    SteamRunning,
    /// The probe could not be read.
    Io(io::Error),
}

impl fmt::Display for RunningError {
    /// Formats a human-readable running-Steam guard error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::SteamRunning => write!(
                f,
                "Steam is running; close it before changing shortcuts, or override the guard"
            ),
            Self::Io(e) => write!(f, "Steam process check failed: {e}"),
        }
    }
}

impl std::error::Error for RunningError {
    /// Returns the underlying I/O error for `RunningError::Io`.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::SteamRunning => None,
        }
    }
}

impl From<io::Error> for RunningError {
    /// Wraps an I/O probe error in `RunningError::Io`.
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Whether a write may go ahead while Steam runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunningPolicy {
    /// Refuse with [`RunningError::SteamRunning`].
    Refuse,
    /// Write anyway; the caller is told a Steam restart is required.
    Override,
}

/// Permission to write, with what the caller must tell the user afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteClearance {
    /// True when Steam was running, so it must restart to pick up the change.
    pub restart_required: bool,
}

/// True when the pid file names a live process called `steam`.
///
/// A missing, empty, malformed or stale pid file and a process with another
/// name all mean Steam is not running.
pub fn steam_running(probe: &dyn SteamProbe) -> io::Result<bool> {
    let Some(raw) = probe.read_pid_file()? else {
        return Ok(false);
    };
    let Ok(pid) = raw.trim().parse::<u32>() else {
        return Ok(false);
    };
    if pid == 0 {
        return Ok(false);
    }
    Ok(probe
        .read_comm(pid)?
        .is_some_and(|comm| comm.trim() == STEAM_COMM))
}

/// Gate for every VDF write: refuses while Steam runs unless overridden.
pub fn guard_vdf_write(
    probe: &dyn SteamProbe,
    policy: RunningPolicy,
) -> Result<WriteClearance, RunningError> {
    if !steam_running(probe)? {
        return Ok(WriteClearance {
            restart_required: false,
        });
    }
    match policy {
        RunningPolicy::Refuse => Err(RunningError::SteamRunning),
        RunningPolicy::Override => Ok(WriteClearance {
            restart_required: true,
        }),
    }
}

/// Returns the expected Steam client process names for `platform`.
pub const fn steam_process_names_for_platform(platform: SteamPlatform) -> &'static [&'static str] {
    match platform {
        SteamPlatform::Linux => &["steam", "steamwebhelper"],
        SteamPlatform::Windows => &["steam.exe", "steamwebhelper.exe"],
        SteamPlatform::Macos => &["steam_osx", "Steam Helper"],
    }
}

/// Returns `true` when any process name in `names` matches a Steam process for `platform`.
///
/// Matching is ASCII case-insensitive on Windows (`steam.exe` / `Steam.exe`) and exact
/// after whitespace trimming on Linux and macOS.
pub fn is_steam_running_in_process_list<S: AsRef<str>>(
    platform: SteamPlatform,
    names: &[S],
) -> bool {
    let expected = steam_process_names_for_platform(platform);
    names.iter().any(|raw| {
        let trimmed = raw.as_ref().trim();
        if trimmed.is_empty() {
            return false;
        }
        expected.iter().any(|target| match platform {
            SteamPlatform::Windows => trimmed.eq_ignore_ascii_case(target),
            SteamPlatform::Linux | SteamPlatform::Macos => trimmed == *target,
        })
    })
}

/// Injectable [`SteamProbe`] backed by a snapshot list of running process names for `platform`.
///
/// Allows cross-platform callers and hermetic tests to pass a process-list probe directly
/// into [`guard_vdf_write`], [`crate::register`], [`crate::unregister`], and [`crate::status`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessListSteamProbe {
    platform: SteamPlatform,
    process_names: Vec<String>,
}

impl ProcessListSteamProbe {
    /// Creates a process-list probe for `platform` from `process_names`.
    pub fn new(
        platform: SteamPlatform,
        process_names: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        Self {
            platform,
            process_names: process_names.into_iter().map(Into::into).collect(),
        }
    }
}

impl SteamProbe for ProcessListSteamProbe {
    /// Returns a synthetic PID `"1"` when any Steam process for `self.platform` is present.
    fn read_pid_file(&self) -> io::Result<Option<String>> {
        if is_steam_running_in_process_list(self.platform, &self.process_names) {
            Ok(Some("1".to_owned()))
        } else {
            Ok(None)
        }
    }

    /// Confirms `"steam"` for the synthetic running marker PID `"1"`.
    fn read_comm(&self, pid: u32) -> io::Result<Option<String>> {
        if pid == 1 && is_steam_running_in_process_list(self.platform, &self.process_names) {
            Ok(Some(STEAM_COMM.to_owned()))
        } else {
            Ok(None)
        }
    }
}

/// Parses CSV image names from `tasklist /FO CSV /NH` output into bounded process names.
#[cfg(any(windows, test))]
fn parse_windows_tasklist_csv(raw: &str) -> Vec<String> {
    const MAX_PROCESS_LINES: usize = 4096;
    raw.lines()
        .take(MAX_PROCESS_LINES)
        .filter_map(|line| {
            let trimmed = line.trim();
            if !trimmed.starts_with('"') {
                return None;
            }
            let rest = &trimmed[1..];
            let end = rest.find('"')?;
            let image = rest[..end].trim();
            if image.is_empty() {
                None
            } else {
                Some(image.to_owned())
            }
        })
        .collect()
}

/// Bounded native macOS running-Steam check using `/usr/bin/pgrep` with `env_clear()`.
///
/// Never panics; returns `Ok(false)` when `pgrep` reports no matching process.
#[cfg(target_os = "macos")]
pub fn probe_native_steam_running() -> io::Result<bool> {
    use std::process::Command;

    for target in steam_process_names_for_platform(SteamPlatform::Macos) {
        let status = match Command::new("/usr/bin/pgrep")
            .env_clear()
            .args(["-x", target])
            .status()
        {
            Ok(s) => s,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e),
        };
        if status.success() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Bounded native Windows running-Steam check using `tasklist /FO CSV /NH` with `env_clear()`.
///
/// Never panics; caps captured output and returns `Ok(false)` when no Steam process matches.
#[cfg(windows)]
pub fn probe_native_steam_running() -> io::Result<bool> {
    use std::process::Command;

    const MAX_TASKLIST_BYTES: usize = 512 * 1024;
    let system_root = std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("SYSTEMROOT"))
        .unwrap_or_else(|| std::ffi::OsString::from(r"C:\Windows"));
    let tasklist_exe = PathBuf::from(&system_root)
        .join("System32")
        .join("tasklist.exe");

    let output = match Command::new(&tasklist_exe)
        .env_clear()
        .env("SystemRoot", &system_root)
        .args(["/FO", "CSV", "/NH"])
        .output()
    {
        Ok(o) => o,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if !output.status.success() {
        return Ok(false);
    }
    let slice = &output.stdout[..output.stdout.len().min(MAX_TASKLIST_BYTES)];
    let text = String::from_utf8_lossy(slice);
    let names = parse_windows_tasklist_csv(&text);
    Ok(is_steam_running_in_process_list(
        SteamPlatform::Windows,
        &names,
    ))
}

/// Native OS [`SteamProbe`] for Windows and macOS delegating to [`probe_native_steam_running`].
#[cfg(any(target_os = "macos", windows))]
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeProcessSteamProbe;

#[cfg(any(target_os = "macos", windows))]
impl SteamProbe for NativeProcessSteamProbe {
    /// Checks native OS processes for a running Steam client.
    fn read_pid_file(&self) -> io::Result<Option<String>> {
        if probe_native_steam_running()? {
            Ok(Some("1".to_owned()))
        } else {
            Ok(None)
        }
    }

    /// Confirms `"steam"` for the synthetic running marker PID `"1"`.
    fn read_comm(&self, pid: u32) -> io::Result<Option<String>> {
        if pid == 1 {
            Ok(Some(STEAM_COMM.to_owned()))
        } else {
            Ok(None)
        }
    }
}

/// Returns the user-facing remediation message when Steam is running (`vdf_compat::close_steam`).
pub fn close_steam_remediation() -> &'static str {
    crate::vdf_compat::close_steam()
}

/// Returns ordered platform-specific steps to close Steam safely.
pub fn close_steam_steps_for_platform(platform: SteamPlatform) -> &'static [&'static str] {
    let os = match platform {
        SteamPlatform::Linux => crate::vdf_compat::CompatOs::Linux,
        SteamPlatform::Windows => crate::vdf_compat::CompatOs::Windows,
        SteamPlatform::Macos => crate::vdf_compat::CompatOs::Macos,
    };
    crate::vdf_compat::close_steam_steps(os)
}

/// Fail-closed check whether Steam is currently running on the host via `vdf_compat`.
pub fn host_steam_running_compat() -> bool {
    crate::vdf_compat::steam_running()
}

/// Fail-closed [`SteamProbe`] delegating to [`crate::vdf_compat::steam_running_on`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompatSteamProbe {
    os: crate::vdf_compat::CompatOs,
}

impl CompatSteamProbe {
    /// Creates a probe targeting `os`.
    pub const fn new(os: crate::vdf_compat::CompatOs) -> Self {
        Self { os }
    }

    /// Creates a probe targeting the current compile-time OS (fail-closed on unknown targets).
    pub fn for_host() -> Self {
        Self {
            os: crate::vdf_compat::CompatOs::current()
                .unwrap_or(crate::vdf_compat::CompatOs::Android),
        }
    }
}

impl SteamProbe for CompatSteamProbe {
    /// Returns a synthetic marker PID `"1"` when Steam is running or the probe fails closed.
    fn read_pid_file(&self) -> io::Result<Option<String>> {
        if crate::vdf_compat::steam_running_on(self.os, None) {
            Ok(Some("1".to_owned()))
        } else {
            Ok(None)
        }
    }

    /// Confirms `"steam"` for the synthetic running marker PID `"1"`.
    fn read_comm(&self, pid: u32) -> io::Result<Option<String>> {
        if pid == 1 {
            Ok(Some(STEAM_COMM.to_owned()))
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        pid_file: Option<&'static str>,
        comm: Option<&'static str>,
        fail_comm: bool,
    }

    impl Fake {
        fn running() -> Self {
            Self {
                pid_file: Some("4242\n"),
                comm: Some("steam\n"),
                fail_comm: false,
            }
        }
    }

    impl SteamProbe for Fake {
        fn read_pid_file(&self) -> io::Result<Option<String>> {
            Ok(self.pid_file.map(str::to_owned))
        }
        fn read_comm(&self, pid: u32) -> io::Result<Option<String>> {
            assert_eq!(pid, 4242);
            if self.fail_comm {
                return Err(io::Error::from(io::ErrorKind::PermissionDenied));
            }
            Ok(self.comm.map(str::to_owned))
        }
    }

    #[test]
    fn running_steam_is_refused_by_default() {
        let err = guard_vdf_write(&Fake::running(), RunningPolicy::Refuse).unwrap_err();
        assert!(matches!(err, RunningError::SteamRunning));
    }

    #[test]
    fn override_allows_write_and_requires_restart() {
        let c = guard_vdf_write(&Fake::running(), RunningPolicy::Override).unwrap();
        assert!(c.restart_required);
    }

    #[test]
    fn stopped_steam_allows_write_without_restart() {
        for policy in [RunningPolicy::Refuse, RunningPolicy::Override] {
            for fake in [
                Fake {
                    pid_file: None,
                    ..Fake::running()
                },
                Fake {
                    pid_file: Some("garbage"),
                    ..Fake::running()
                },
                Fake {
                    pid_file: Some("0"),
                    ..Fake::running()
                },
                Fake {
                    pid_file: Some(""),
                    ..Fake::running()
                },
                Fake {
                    comm: None,
                    ..Fake::running()
                },
                Fake {
                    comm: Some("bash\n"),
                    ..Fake::running()
                },
                Fake {
                    comm: Some("steamwebhelper\n"),
                    ..Fake::running()
                },
            ] {
                // A malformed pid never reaches read_comm; pid 4242 is asserted there.
                let c = guard_vdf_write(&fake, policy).unwrap();
                assert!(!c.restart_required);
            }
        }
    }

    #[test]
    fn probe_errors_fail_closed() {
        let fake = Fake {
            fail_comm: true,
            ..Fake::running()
        };
        let err = guard_vdf_write(&fake, RunningPolicy::Override).unwrap_err();
        assert!(matches!(err, RunningError::Io(_)));
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let p =
            std::env::temp_dir().join(format!("oot-steam-running-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn fs_probe_reads_fake_pid_file_and_proc_tree() {
        let dir = temp_dir("fs");
        let pid_file = dir.join("steam.pid");
        let proc_root = dir.join("proc");
        fs::create_dir_all(proc_root.join("77")).unwrap();
        fs::write(proc_root.join("77").join("comm"), "steam\n").unwrap();
        let probe = FsSteamProbe::new(&pid_file, &proc_root);

        assert!(!steam_running(&probe).unwrap(), "no pid file");
        fs::write(&pid_file, "77\n").unwrap();
        assert!(steam_running(&probe).unwrap());
        fs::write(&pid_file, "78\n").unwrap();
        assert!(!steam_running(&probe).unwrap(), "stale pid");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn for_home_points_at_steam_pid_file() {
        let home = std::env::temp_dir();
        let probe = FsSteamProbe::for_home(&home);
        assert_eq!(probe.pid_file, home.join(".steam").join("steam.pid"));
        assert_eq!(probe.proc_root, PathBuf::from("/proc"));
    }

    #[test]
    fn windows_tasklist_csv_parser_extracts_process_names() {
        let sample = concat!(
            r#""System Idle Process","0","Services","0","8 K""#,
            "\r\n",
            r#""Steam.exe","4242","Console","1","120,000 K""#,
            "\r\n",
        );
        let names = parse_windows_tasklist_csv(sample);
        assert_eq!(names, vec!["System Idle Process", "Steam.exe"]);
        assert!(is_steam_running_in_process_list(
            SteamPlatform::Windows,
            &names
        ));
    }
}
