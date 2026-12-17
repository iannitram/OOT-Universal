//! Live adapter: [`SaveRelayCli`] implements [`RelayBackend`] by spawning the pinned
//! `save-relay` command line.
//!
//! Each call runs `<exe> status|pull|push <game> --manifest <file> --saves-dir <dir> --json`
//! (plus `--resolve` / `--anyway` for an explicit [`TransferMode`]) and decodes the single
//! envelope with [`super::envelope::decode`].
//!
//! Process rules:
//! - the executable and the manifest and save paths must be absolute and are used as given; the
//!   caller supplies a trusted binary (the launcher verifies its checksum elsewhere);
//! - the child gets a cleared environment plus [`SaveRelayCli::ENV_ALLOWLIST`] and any variables
//!   added with [`SaveRelayCli::with_env`], null stdin and null stderr;
//! - stdout is read through a bound of [`MAX_ENVELOPE_BYTES`]; more than that kills the child;
//! - a call that outlives the timeout (default [`DEFAULT_TIMEOUT`]) is killed and reaped.
//!
//! Observation model: `status` is one call. [`RelayBackend::observe_local`] and
//! [`RelayBackend::observe_remote`] share it (the first of a pair asks, the second reuses the
//! answer), so a session never sees two different moments. The CLI keeps its own table of
//! what to do (upstream `plan.rs`); the launcher's `decide` works on opaque revisions, so the
//! adapter maps one onto the other:
//!
//! - remote token: the server revision as decimal text, `None` for an empty server;
//! - local token: `None` for no local save. When `would` is `noop` or `adopt` the local side
//!   matches the server, so its token is the server token. When the local files changed
//!   (`local_changed`, or `would` is `push`) the token is synthetic (`local-changed-...`) and can
//!   never equal a revision, so `decide` never reports `AlreadyAgreed` while the CLI would push.
//!   Otherwise it is the last synced revision (or the local side's own revision);
//! - when the CLI says `conflict` the remote token is `conflict-<revision>`, so `decide` asks
//!   for resolution whatever the session baseline is (an adopt moves the baseline without
//!   running the CLI, whose own last-synced record then lags);
//! - offline is `online: false`; another device's mark is carried as `held`.
//!
//! `decide` is stricter than the CLI in two places: it asks for explicit resolution when a side
//! that was part of the agreed history is missing, and when the session baseline lags the CLI's
//! own last-synced record. Both are the safe direction.
//!
//! Transfers return a typed error for anything that is not a completed sync: offline, deferred,
//! conflict and held reports never yield a [`TransferResult`], so the session baseline cannot
//! advance. Exit 4 becomes [`RelayCliError::NotSetUp`].
//!
//! ## Remaining / Implementation Guide (`D12`, `D13`, `U08`, `M2`, `M17`, `M18`)
//! - **Implemented today:** `SaveRelayCli` (`RelayBackend` adapter) spawning a caller-supplied
//!   `save-relay` executable with cleared environment (`ENV_ALLOWLIST`), bounded stdout
//!   (`MAX_ENVELOPE_BYTES`), timeouts, and JSON envelope decoding (verified against fake CLIs).
//! - **Missing:**
//!   1. **Live `save-relay` binary provisioning & sign-in (`D12`, `D13`, `U08`):** Provision
//!      the pinned `save-relay` binary per desktop platform, verify its SHA-256 digest before
//!      first spawn, and wire an interactive sign-in / setup flow when `SaveRelayCli` returns
//!      `RelayCliError::NotSetUp` (exit 4).
//!   2. **Mobile in-process transport (`U08`, `M2`, `M17`, `M18`):** iOS forbids spawning
//!      external binaries and Android API 29+ restricts `exec` from writable app storage.
//!      Implement an in-process HTTPS `RelayBackend` (speaking the same `save-relay` format-2
//!      manifest & conflict/held contract) for iOS/iPadOS and Android.
//!   3. **Six-device round-trip acceptance (`M2`, `O7`, `O8`):** Prove live pull/push round
//!      trips across all six owner devices against the provisioned relay server.
//! - **Invariants to preserve:** `R28`/`M10` (sync strictly the launcher-owned save folder
//!   via `strict_scope`, never leaking caches/keys/game libraries/tokens or raw host paths),
//!   and never advance the session baseline on `Offline`, `Deferred`, `Conflict`, or `Held`.

use super::envelope::{
    decode, effective_game, Action, Command, Decision, Decoded, EnvelopeError, FailureClass,
    StatusReport, SyncReport, MAX_ENVELOPE_BYTES,
};
use super::manifest::Manifest;
use crate::session::{HeldBy, RelayBackend, RemoteState, TransferMode, TransferResult};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

/// How long one CLI call may run before it is killed.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

/// How long a status answer may be shared between the two observations of one pair.
pub const DEFAULT_CACHE_TTL: Duration = Duration::from_secs(2);

/// How long to wait for the output pipe to close after the child has exited.
const DRAIN_GRACE: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(10);

/// Why a CLI call did not give the session what it asked for.
#[derive(Debug)]
pub enum RelayCliError {
    /// A path given at construction is not usable.
    InvalidPath(&'static str),
    /// The session asked about a save folder other than the one this adapter was built for.
    WrongSaveDir,
    /// The executable could not be started.
    Spawn(io::Error),
    /// Waiting for or killing the child failed.
    Process(io::Error),
    /// The child ended without an exit code (a signal).
    NoExitCode,
    /// The call outlived the timeout and was killed.
    Timeout,
    /// More than [`MAX_ENVELOPE_BYTES`] on stdout; the child was killed.
    OutputTooLarge,
    /// Exit 4: the relay is not set up or needs signing in again.
    NotSetUp { code: String, message: String },
    /// The relay was unreachable; nothing was transferred.
    Offline,
    /// The upload was deferred (offline); nothing was transferred.
    Deferred,
    /// Both sides changed; an explicit resolution is needed.
    Conflict,
    /// Another device holds the save.
    Held { device: String, since: String },
    /// A completed sync reported no revision.
    MissingRevision,
    /// The envelope was refused or reported another failure.
    Envelope(EnvelopeError),
}

impl fmt::Display for RelayCliError {
    /// Formats a human-readable `save-relay` CLI invocation or envelope error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPath(why) => write!(f, "invalid path: {why}"),
            Self::WrongSaveDir => f.write_str("save folder is not the one this adapter serves"),
            Self::Spawn(e) => write!(f, "could not start save-relay: {e}"),
            Self::Process(e) => write!(f, "save-relay process error: {e}"),
            Self::NoExitCode => f.write_str("save-relay ended without an exit code"),
            Self::Timeout => f.write_str("save-relay timed out"),
            Self::OutputTooLarge => f.write_str("save-relay output is too large"),
            Self::NotSetUp { code, message } => {
                write!(f, "save-relay is not set up ({code}): {message}")
            }
            Self::Offline => f.write_str("save-relay is offline"),
            Self::Deferred => f.write_str("save-relay deferred the transfer"),
            Self::Conflict => f.write_str("save-relay reports a conflict"),
            Self::Held { device, since } => write!(f, "save is held by {device} since {since}"),
            Self::MissingRevision => f.write_str("save-relay reported no revision"),
            Self::Envelope(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RelayCliError {}

struct CachedStatus {
    report: StatusReport,
    local_used: bool,
    remote_used: bool,
    taken: Instant,
}

/// The pinned save-relay command line as a [`RelayBackend`] for one launcher-owned save folder.
pub struct SaveRelayCli {
    exe: PathBuf,
    manifest_path: PathBuf,
    saves_dir: PathBuf,
    game: String,
    timeout: Duration,
    cache_ttl: Duration,
    extra_env: Vec<(OsString, OsString)>,
    cache: Option<CachedStatus>,
}

impl Clone for SaveRelayCli {
    /// A clone starts without a cached status.
    fn clone(&self) -> Self {
        Self {
            exe: self.exe.clone(),
            manifest_path: self.manifest_path.clone(),
            saves_dir: self.saves_dir.clone(),
            game: self.game.clone(),
            timeout: self.timeout,
            cache_ttl: self.cache_ttl,
            extra_env: self.extra_env.clone(),
            cache: None,
        }
    }
}

impl SaveRelayCli {
    /// Environment variables copied from the launcher to the child. Everything else is dropped.
    pub const ENV_ALLOWLIST: [&'static str; 19] = [
        "PATH",
        "HOME",
        "USER",
        "LOGNAME",
        "LANG",
        "LC_ALL",
        "TMPDIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "SYSTEMROOT",
        "APPDATA",
        "LOCALAPPDATA",
        "USERPROFILE",
        "TEMP",
        "TMP",
    ];

    /// Build an adapter. All three paths must be absolute. `manifest_path` must hold
    /// `manifest`, written by the caller (see [`Manifest::write_atomic`]).
    pub fn new(
        exe: impl AsRef<Path>,
        manifest_path: impl AsRef<Path>,
        saves_dir: impl AsRef<Path>,
        manifest: &Manifest,
    ) -> Result<Self, RelayCliError> {
        let (exe, manifest_path, saves_dir) = (
            exe.as_ref().to_path_buf(),
            manifest_path.as_ref().to_path_buf(),
            saves_dir.as_ref().to_path_buf(),
        );
        if !exe.is_absolute() {
            return Err(RelayCliError::InvalidPath("executable must be absolute"));
        }
        if !manifest_path.is_absolute() {
            return Err(RelayCliError::InvalidPath("manifest must be absolute"));
        }
        if !saves_dir.is_absolute() {
            return Err(RelayCliError::InvalidPath("save folder must be absolute"));
        }
        let game = effective_game(manifest.id(), None).map_err(RelayCliError::Envelope)?;
        Ok(Self {
            exe,
            manifest_path,
            saves_dir,
            game,
            timeout: DEFAULT_TIMEOUT,
            cache_ttl: DEFAULT_CACHE_TTL,
            extra_env: Vec::new(),
            cache: None,
        })
    }

    /// Change the per-call timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Change how long one status answer may be shared between `observe_local` and
    /// `observe_remote`. An answer older than this is never reused, so a lone observation
    /// cannot leak a stale answer into a later pair.
    pub fn with_cache_ttl(mut self, ttl: Duration) -> Self {
        self.cache_ttl = ttl;
        self
    }

    /// Pass one extra environment variable to the child (for example a service selector).
    pub fn with_env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.extra_env
            .push((key.as_ref().to_owned(), value.as_ref().to_owned()));
        self
    }

    /// Verifies `save_dir` matches the single directory this adapter was constructed for.
    fn check_dir(&self, save_dir: &Path) -> Result<(), RelayCliError> {
        if save_dir == self.saves_dir {
            Ok(())
        } else {
            Err(RelayCliError::WrongSaveDir)
        }
    }

    /// Spawns `<exe>` with a cleared environment (allowing only `ENV_ALLOWLIST` + `extra_env`),
    /// collects bounded stdout within `self.timeout`, and decodes the JSON envelope.
    fn run(
        &self,
        command: Command,
        resolve: Option<&str>,
        anyway: bool,
    ) -> Result<Decoded, RelayCliError> {
        let mut process = Process::new(&self.exe);
        process
            .arg(command.as_str())
            .arg(&self.game)
            .arg("--manifest")
            .arg(&self.manifest_path)
            .arg("--saves-dir")
            .arg(&self.saves_dir)
            .arg("--json");
        if let Some(choice) = resolve {
            process.arg("--resolve").arg(choice);
        }
        if anyway {
            process.arg("--anyway");
        }
        // Clear inherited environment variables, copying only the explicit allowlist + overrides.
        process
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for name in Self::ENV_ALLOWLIST {
            if let Some(value) = std::env::var_os(name) {
                process.env(name, value);
            }
        }
        for (key, value) in &self.extra_env {
            process.env(key, value);
        }
        let mut child = process.spawn().map_err(RelayCliError::Spawn)?;
        let (stdout, code) = collect(&mut child, self.timeout)?;
        decode(&stdout, code, command, &self.game).map_err(|error| match error {
            EnvelopeError::Failed {
                class: FailureClass::Auth,
                code,
                message,
                ..
            } => RelayCliError::NotSetUp { code, message },
            other => RelayCliError::Envelope(other),
        })
    }

    /// Executes `save-relay status --json` and validates that a status report is returned.
    fn fetch_status(&self) -> Result<StatusReport, RelayCliError> {
        match self.run(Command::Status, None, false)? {
            Decoded::Status(report) => Ok(*report),
            Decoded::Sync(_) => Err(RelayCliError::Envelope(EnvelopeError::Malformed(
                "status returned a sync report".into(),
            ))),
        }
    }

    /// Take one side of the shared status call, asking again only when that side has already
    /// been served from the current answer.
    fn status_for(&mut self, local_side: bool) -> Result<StatusReport, RelayCliError> {
        if let Some(cached) = &mut self.cache {
            if cached.taken.elapsed() > self.cache_ttl {
                self.cache = None;
            }
        }
        if let Some(cached) = &mut self.cache {
            let used = if local_side {
                &mut cached.local_used
            } else {
                &mut cached.remote_used
            };
            if !*used {
                *used = true;
                let report = cached.report.clone();
                if cached.local_used && cached.remote_used {
                    self.cache = None;
                }
                return Ok(report);
            }
        }
        self.cache = None;
        let report = self.fetch_status()?;
        self.cache = Some(CachedStatus {
            report: report.clone(),
            local_used: local_side,
            remote_used: !local_side,
            taken: Instant::now(),
        });
        Ok(report)
    }

    /// Invalidates any cached status, checks `save_dir`, and executes a `pull` or `push`.
    fn transfer(
        &mut self,
        command: Command,
        save_dir: &Path,
        resolve: Option<&str>,
        anyway: bool,
    ) -> Result<TransferResult, RelayCliError> {
        self.check_dir(save_dir)?;
        self.cache = None;
        match self.run(command, resolve, anyway)? {
            Decoded::Sync(report) => transfer_result(*report),
            Decoded::Status(_) => Err(RelayCliError::Envelope(EnvelopeError::Malformed(
                "transfer returned a status report".into(),
            ))),
        }
    }
}

impl RelayBackend for SaveRelayCli {
    type Error = RelayCliError;

    /// Maps the local side of a shared `save-relay status` probe to an opaque revision token.
    fn observe_local(&mut self, save_dir: &Path) -> Result<Option<String>, RelayCliError> {
        self.check_dir(save_dir)?;
        Ok(local_token(&self.status_for(true)?))
    }

    /// Maps the remote side of a shared `save-relay status` probe to [`RemoteState`].
    fn observe_remote(&mut self) -> Result<RemoteState, RelayCliError> {
        Ok(remote_state(&self.status_for(false)?))
    }

    /// Runs `save-relay pull` with optional `--resolve` / `--anyway` flags for `mode`.
    fn pull(
        &mut self,
        save_dir: &Path,
        mode: TransferMode,
    ) -> Result<TransferResult, RelayCliError> {
        let (resolve, anyway) = match mode {
            TransferMode::Auto => (None, false),
            TransferMode::KeepLocal => (Some("keep-local"), false),
            TransferMode::KeepServer => (Some("keep-server"), false),
            TransferMode::Anyway => (None, true),
            TransferMode::KeepServerAnyway => (Some("keep-server"), true),
        };
        self.transfer(Command::Pull, save_dir, resolve, anyway)
    }

    /// Runs `save-relay push` with optional `--resolve` flags for `mode` (never `--anyway`).
    fn push(
        &mut self,
        save_dir: &Path,
        mode: TransferMode,
    ) -> Result<TransferResult, RelayCliError> {
        // The pinned CLI only reports Held for a pull, so a push never carries `--anyway`.
        let resolve = match mode {
            TransferMode::KeepLocal => Some("keep-local"),
            TransferMode::KeepServer | TransferMode::KeepServerAnyway => Some("keep-server"),
            TransferMode::Auto | TransferMode::Anyway => None,
        };
        self.transfer(Command::Push, save_dir, resolve, false)
    }
}

/// Formats a numeric relay revision as canonical decimal text.
fn revision_text(revision: u64) -> String {
    revision.to_string()
}

/// Extracts the decimal server revision token from a [`StatusReport`], if present.
fn server_token(report: &StatusReport) -> Option<String> {
    report
        .server
        .as_ref()
        .and_then(|side| side.revision)
        .map(revision_text)
}

/// The opaque local revision `decide` sees for a status answer. See the module notes.
fn local_token(report: &StatusReport) -> Option<String> {
    let local = report.local.as_ref()?;
    if matches!(report.would, Decision::Noop | Decision::Adopt) {
        if let Some(token) = server_token(report) {
            return Some(token);
        }
    }
    if report.local_changed || report.would == Decision::Push {
        return Some(match report.last_synced_revision {
            Some(last) => format!("local-changed-{last}"),
            None => "local-changed".to_owned(),
        });
    }
    report
        .last_synced_revision
        .or(local.revision)
        .map(revision_text)
}

/// The opaque remote revision `decide` sees. When the CLI says `conflict` (or `held` with a
/// conflicting push pending) the token is
/// synthetic, so it can equal neither the session baseline nor the local token. The session
/// baseline can sit at the server revision while the CLI's own last-synced record lags (after
/// an adopt, which never runs the CLI); a plain token would then look like a clean push and
/// the CLI would refuse it, hiding the conflict.
fn remote_token(report: &StatusReport) -> Option<String> {
    let token = server_token(report)?;
    // A held status hides the CLI's own plan, but a push with local changes and a server
    // revision past the last-synced record is the CLI's conflict case.
    let hidden_conflict = report.would == Decision::Held
        && report.local_changed
        && report.server.as_ref().and_then(|side| side.revision) != report.last_synced_revision;
    Some(if report.would == Decision::Conflict || hidden_conflict {
        format!("conflict-{token}")
    } else {
        token
    })
}

/// Converts a [`StatusReport`] into the [`RemoteState`] consumed by `SaveRelaySession`.
fn remote_state(report: &StatusReport) -> RemoteState {
    let online = report.reachable && report.would != Decision::Offline;
    RemoteState {
        online,
        revision: remote_token(report),
        held: report.held.as_ref().filter(|_| online).map(|held| HeldBy {
            device: held.device.clone(),
            since: held.since.clone(),
        }),
    }
}

/// Converts a decoded [`SyncReport`] into [`TransferResult`] or a typed error (`Offline`,
/// `Deferred`, `Conflict`, `Held`), ensuring uncompleted syncs never advance the session baseline.
fn transfer_result(report: SyncReport) -> Result<TransferResult, RelayCliError> {
    match report.action {
        Action::Noop | Action::Adopted | Action::Pulled | Action::Pushed => {
            let revision = report
                .revision
                .or_else(|| report.server.as_ref().and_then(|side| side.revision))
                .ok_or(RelayCliError::MissingRevision)?;
            Ok(TransferResult {
                revision: revision_text(revision),
                backup: report.backup,
            })
        }
        Action::Offline => Err(RelayCliError::Offline),
        Action::Deferred => Err(RelayCliError::Deferred),
        Action::Conflict => Err(RelayCliError::Conflict),
        Action::Held => {
            let held = report.held.ok_or(RelayCliError::MissingRevision)?;
            Err(RelayCliError::Held {
                device: held.device,
                since: held.since,
            })
        }
    }
}

/// Read the child's stdout (bounded) and exit code, killing it on timeout or overflow.
fn collect(child: &mut Child, timeout: Duration) -> Result<(Vec<u8>, i32), RelayCliError> {
    let mut pipe = child
        .stdout
        .take()
        .ok_or(RelayCliError::Process(io::Error::other("no stdout pipe")))?;
    let (sender, receiver) = mpsc::channel::<Vec<u8>>();
    // The reader stops once it has passed the bound, so a flood cannot grow without limit.
    thread::spawn(move || {
        let mut total = 0usize;
        let mut chunk = [0u8; 8192];
        while total <= MAX_ENVELOPE_BYTES {
            match pipe.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    total += n;
                    if sender.send(chunk[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let deadline = Instant::now() + timeout;
    let mut buffer = Vec::new();
    let mut exit = None;
    let mut closed_at: Option<Instant> = None;
    loop {
        #[cfg(test)]
        LOOP_PASSES.with(|n| n.set(n.get() + 1));
        if exit.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    exit = Some(status);
                    closed_at = Some(Instant::now() + DRAIN_GRACE);
                }
                Ok(None) => {}
                Err(e) => {
                    kill(child);
                    return Err(RelayCliError::Process(e));
                }
            }
        }
        match receiver.recv_timeout(POLL) {
            Ok(bytes) => {
                buffer.extend_from_slice(&bytes);
                if buffer.len() > MAX_ENVELOPE_BYTES {
                    kill(child);
                    return Err(RelayCliError::OutputTooLarge);
                }
                // Fall through: output arriving must not skip the deadline check.
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => {
                // EOF: no more output. Wait for the exit if it has not happened yet. A
                // disconnected channel returns at once, so sleep instead of spinning.
                if exit.is_some() {
                    break;
                }
                thread::sleep(POLL);
            }
        }
        match closed_at {
            Some(limit) if Instant::now() >= limit => break,
            None if Instant::now() >= deadline => {
                kill(child);
                return Err(RelayCliError::Timeout);
            }
            _ => {}
        }
    }
    // Pick up anything still queued.
    while let Ok(bytes) = receiver.try_recv() {
        buffer.extend_from_slice(&bytes);
        if buffer.len() > MAX_ENVELOPE_BYTES {
            kill(child);
            return Err(RelayCliError::OutputTooLarge);
        }
    }
    let status = exit.ok_or(RelayCliError::Timeout)?;
    let code = status.code().ok_or(RelayCliError::NoExitCode)?;
    Ok((buffer, code))
}

#[cfg(test)]
thread_local! {
    /// Passes through the wait loop on this thread, so a test can see a busy spin.
    static LOOP_PASSES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Terminates and reaps a timed-out or flooding child process to avoid leaving zombies.
fn kill(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::super::envelope::Side as EnvSide;
    use super::*;
    use crate::relay_decision::{decide, RelayAction, Side};

    fn side(revision: Option<u64>) -> Option<EnvSide> {
        Some(EnvSide {
            device: "d".into(),
            time: "2026-12-01T10:00:00Z".into(),
            revision,
        })
    }

    struct Row {
        name: &'static str,
        would: Decision,
        server: Option<u64>,
        local: Option<u64>,
        local_present: bool,
        last: Option<u64>,
        local_changed: bool,
        baseline: Option<&'static str>,
        expect: RelayAction,
    }

    fn report(row: &Row) -> StatusReport {
        StatusReport {
            game: "g".into(),
            service: "s".into(),
            reachable: row.would != Decision::Offline,
            would: row.would,
            server: row.server.map(|r| side(Some(r)).unwrap()),
            local: if row.local_present {
                side(row.local)
            } else {
                None
            },
            last_synced_revision: row.last,
            local_changed: row.local_changed,
            message: String::new(),
            held: None,
            pending: None,
        }
    }

    /// One row per line of the upstream `plan.rs` decision table (pinned revision `1bb84b88`).
    /// `expect` is what the launcher's `decide` does with the adapter's observation; it
    /// matches the CLI's direction, or is more cautious where noted.
    #[test]
    fn every_upstream_decision_row() {
        use Decision as D;
        use RelayAction as A;
        let rows = [
            Row {
                name: "unreachable",
                would: D::Offline,
                server: None,
                local: Some(4),
                local_present: true,
                last: Some(4),
                local_changed: false,
                baseline: Some("4"),
                expect: A::DeferOffline,
            },
            Row {
                name: "empty server, local empty",
                would: D::Noop,
                server: None,
                local: None,
                local_present: false,
                last: None,
                local_changed: false,
                baseline: None,
                expect: A::NothingToSync,
            },
            Row {
                name: "empty server, local not empty",
                would: D::Push,
                server: None,
                local: Some(1),
                local_present: true,
                last: None,
                local_changed: true,
                baseline: None,
                expect: A::SuggestTransfer { from: Side::Local },
            },
            Row {
                // Cautious: the CLI pushes; `decide` asks because a side of the agreed
                // history is missing.
                name: "empty server after agreement, local not empty",
                would: D::Push,
                server: None,
                local: Some(4),
                local_present: true,
                last: Some(4),
                local_changed: true,
                baseline: Some("4"),
                expect: A::ResolveMissingSide {
                    missing: Side::Remote,
                },
            },
            Row {
                name: "at, never synced, same content",
                would: D::Adopt,
                server: Some(5),
                local: None,
                local_present: true,
                last: None,
                local_changed: false,
                baseline: None,
                expect: A::AlreadyAgreed,
            },
            Row {
                name: "at, never synced, local empty",
                would: D::Pull,
                server: Some(5),
                local: None,
                local_present: false,
                last: None,
                local_changed: false,
                baseline: None,
                expect: A::SuggestTransfer { from: Side::Remote },
            },
            Row {
                name: "at, never synced, otherwise",
                would: D::Conflict,
                server: Some(5),
                local: None,
                local_present: true,
                last: None,
                local_changed: true,
                baseline: None,
                expect: A::ResolveConflict,
            },
            Row {
                // Cautious: the CLI pulls on launch; `decide` asks before overwriting.
                name: "at, synced, local empty and server not",
                would: D::Pull,
                server: Some(5),
                local: None,
                local_present: false,
                last: Some(4),
                local_changed: false,
                baseline: Some("4"),
                expect: A::ResolveMissingSide {
                    missing: Side::Local,
                },
            },
            Row {
                name: "at, synced, neither changed",
                would: D::Noop,
                server: Some(4),
                local: Some(4),
                local_present: true,
                last: Some(4),
                local_changed: false,
                baseline: Some("4"),
                expect: A::AlreadyAgreed,
            },
            Row {
                name: "at, synced, only local changed",
                would: D::Push,
                server: Some(4),
                local: Some(4),
                local_present: true,
                last: Some(4),
                local_changed: true,
                baseline: Some("4"),
                expect: A::SuggestTransfer { from: Side::Local },
            },
            Row {
                name: "at, synced, only server changed",
                would: D::Pull,
                server: Some(5),
                local: Some(4),
                local_present: true,
                last: Some(4),
                local_changed: false,
                baseline: Some("4"),
                expect: A::SuggestTransfer { from: Side::Remote },
            },
            Row {
                name: "at, synced, both changed, local same as server",
                would: D::Adopt,
                server: Some(5),
                local: Some(4),
                local_present: true,
                last: Some(4),
                local_changed: true,
                baseline: Some("4"),
                expect: A::AlreadyAgreed,
            },
            Row {
                name: "at, synced, both changed, otherwise",
                would: D::Conflict,
                server: Some(5),
                local: Some(4),
                local_present: true,
                last: Some(4),
                local_changed: true,
                baseline: Some("4"),
                expect: A::ResolveConflict,
            },
        ];
        for row in &rows {
            let report = report(row);
            let local = local_token(&report);
            let remote = remote_state(&report);
            let got = decide(
                local.as_deref(),
                remote.revision.as_deref(),
                row.baseline,
                remote.online,
            );
            assert_eq!(got.action, row.expect, "{}", row.name);
            if row.would == Decision::Push {
                assert_ne!(
                    got.action,
                    A::AlreadyAgreed,
                    "{}: push looked agreed",
                    row.name
                );
            }
        }
    }

    /// After an adopt the session baseline equals the server revision while the CLI's own
    /// last-synced record lags. A later `conflict` from the CLI must still reach the user and
    /// never turn into a push that the CLI will refuse.
    #[test]
    fn conflict_surfaces_even_when_baseline_equals_server() {
        for last in [None, Some(4)] {
            let row = Row {
                name: "conflict after adopt",
                would: Decision::Conflict,
                server: Some(5),
                local: None,
                local_present: true,
                last,
                local_changed: true,
                baseline: Some("5"),
                expect: RelayAction::ResolveConflict,
            };
            let report = report(&row);
            let local = local_token(&report);
            let remote = remote_state(&report);
            let got = decide(
                local.as_deref(),
                remote.revision.as_deref(),
                row.baseline,
                remote.online,
            );
            assert_eq!(got.action, row.expect, "last synced {last:?}");
        }
    }

    /// A held status hides the CLI's underlying plan. With local changes and a server
    /// revision past the CLI's last-synced record, the push the session would try is a
    /// conflict, so it must surface as one rather than as a deferred push.
    #[test]
    fn held_status_with_both_sides_changed_still_surfaces_the_conflict() {
        for last in [None, Some(4)] {
            let row = Row {
                name: "held after adopt",
                would: Decision::Held,
                server: Some(5),
                local: None,
                local_present: true,
                last,
                local_changed: true,
                baseline: Some("5"),
                expect: RelayAction::ResolveConflict,
            };
            let report = report(&row);
            let local = local_token(&report);
            let remote = remote_state(&report);
            let got = decide(
                local.as_deref(),
                remote.revision.as_deref(),
                row.baseline,
                remote.online,
            );
            assert_eq!(got.action, row.expect, "last synced {last:?}");
        }
    }

    #[test]
    fn held_mark_is_carried_only_while_online() {
        let mut row = Row {
            name: "held",
            would: Decision::Held,
            server: Some(5),
            local: Some(4),
            local_present: true,
            last: Some(4),
            local_changed: false,
            baseline: Some("4"),
            expect: RelayAction::SuggestTransfer { from: Side::Remote },
        };
        let mut r = report(&row);
        r.held = Some(super::super::envelope::Held {
            device: "other".into(),
            since: "t".into(),
        });
        assert_eq!(remote_state(&r).held.unwrap().device, "other");
        row.would = Decision::Offline;
        r.would = row.would;
        r.reachable = false;
        assert!(remote_state(&r).held.is_none());
    }

    #[cfg(unix)]
    fn shell(script: &str) -> Child {
        Process::new("/bin/sh")
            .arg("-c")
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn closed_stdout_with_a_live_child_does_not_spin() {
        let mut child = shell("exec >&-; exec sleep 30");
        let before = LOOP_PASSES.with(|n| n.get());
        let result = collect(&mut child, Duration::from_millis(400));
        let passes = LOOP_PASSES.with(|n| n.get()) - before;
        assert!(matches!(result, Err(RelayCliError::Timeout)));
        // 400 ms at one pass per 10 ms is about 40; a spin would be in the millions.
        assert!(passes < 400, "{passes} passes");
    }

    #[cfg(unix)]
    #[test]
    fn steady_trickle_is_still_bound_by_the_timeout() {
        let mut child = shell("while :; do printf x; sleep 0.005; done");
        let started = Instant::now();
        let result = collect(&mut child, Duration::from_millis(300));
        assert!(matches!(result, Err(RelayCliError::Timeout)), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
