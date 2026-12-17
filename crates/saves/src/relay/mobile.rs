//! Transport-injected in-process HTTPS [`RelayBackend`] seam for mobile targets (`U08`, `M2`,
//! `M17`, `M18`).
//!
//! iOS forbids spawning external binaries and Android API 29+ restricts `exec` from writable
//! app storage. [`MobileRelayBackend`] speaks the same `save-relay` JSON envelope contract as
//! [`super::cli::SaveRelayCli`] over an injected [`MobileHttpsRelayTransport`], enforcing:
//! - `https://`-only endpoint validation (no embedded credentials, whitespace, control bytes,
//!   or `..` traversal);
//! - bounded response payloads ([`MAX_MOBILE_RESPONSE_BYTES`], 64 KiB);
//! - offline, deferred, conflict, held, and unauthorized classification;
//! - path-free [`MobileRelayError`] display formatting (`M10`).

use super::envelope::{
    decode, effective_game, Action, Command, Decision, Decoded, EnvelopeError, FailureClass,
    StatusReport, SyncReport, MAX_ENVELOPE_BYTES,
};
use crate::session::{HeldBy, RelayBackend, RemoteState, TransferMode, TransferResult};
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Maximum permitted HTTP response body size for mobile relay envelopes (64 KiB).
pub const MAX_MOBILE_RESPONSE_BYTES: usize = MAX_ENVELOPE_BYTES;

/// Default request timeout for mobile HTTPS relay operations.
pub const DEFAULT_MOBILE_TIMEOUT: Duration = Duration::from_secs(30);

/// Default TTL for sharing one `status` probe between `observe_local` and `observe_remote`.
pub const DEFAULT_MOBILE_CACHE_TTL: Duration = Duration::from_secs(2);

/// Validated configuration for [`MobileRelayBackend`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MobileRelayConfig {
    endpoint_url: String,
    game_id: String,
    timeout: Duration,
}

impl MobileRelayConfig {
    /// Validates an `https://` endpoint URL and manifest game identifier.
    pub fn new(
        endpoint_url: impl AsRef<str>,
        game_id: impl AsRef<str>,
    ) -> Result<Self, MobileRelayError> {
        let url = endpoint_url.as_ref().trim();
        validate_https_endpoint(url)?;
        let game =
            effective_game(game_id.as_ref(), None).map_err(|_| MobileRelayError::InvalidGameId)?;
        Ok(Self {
            endpoint_url: url.trim_end_matches('/').to_owned(),
            game_id: game,
            timeout: DEFAULT_MOBILE_TIMEOUT,
        })
    }

    /// Overrides the per-request timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Returns the validated `https://` base endpoint URL (without trailing `/`).
    pub fn endpoint_url(&self) -> &str {
        &self.endpoint_url
    }

    /// Returns the validated effective game identifier.
    pub fn game_id(&self) -> &str {
        &self.game_id
    }

    /// Returns the configured per-request timeout.
    pub fn timeout(&self) -> Duration {
        self.timeout
    }
}

/// Raw HTTP response returned by a [`MobileHttpsRelayTransport`] implementation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MobileHttpResponse {
    pub status_code: u16,
    pub body: Vec<u8>,
}

/// Path-free errors produced by [`MobileRelayBackend`] (`M10`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MobileRelayError {
    /// Endpoint URL failed `https://` validation.
    InvalidEndpoint(&'static str),
    /// Game identifier failed manifest ID validation.
    InvalidGameId,
    /// Save directory passed at construction was not absolute.
    InvalidSaveDir,
    /// Session requested a save directory other than the one this backend serves.
    WrongSaveDir,
    /// Relay server was unreachable or returned 503/504 / offline status.
    Offline,
    /// Request timed out.
    Timeout,
    /// Transfer was deferred while offline.
    Deferred,
    /// Relay rejected credentials (HTTP 401/403 or `FailureClass::Auth`).
    Unauthorized,
    /// Both local and remote saves changed; explicit conflict resolution is required.
    Conflict,
    /// Another device holds the save lock.
    Held { device: String, since: String },
    /// Response body exceeded [`MAX_MOBILE_RESPONSE_BYTES`].
    ResponseTooLarge { actual: usize, max: usize },
    /// Unexpected non-2xx HTTP status code.
    HttpStatus(u16),
    /// Transport-layer failure (caller-provided path-free diagnostic).
    Transport(String),
    /// A completed sync response omitted the resulting revision.
    MissingRevision,
    /// JSON envelope failed strict validation or reported a command failure.
    Envelope(EnvelopeError),
}

impl fmt::Display for MobileRelayError {
    /// Formats a path-free mobile relay diagnostic (`M10`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidEndpoint(why) => write!(f, "invalid mobile relay endpoint: {why}"),
            Self::InvalidGameId => f.write_str("invalid mobile relay game identifier"),
            Self::InvalidSaveDir => f.write_str("mobile relay save directory must be absolute"),
            Self::WrongSaveDir => f.write_str("save directory does not match mobile relay backend"),
            Self::Offline => f.write_str("mobile relay is offline"),
            Self::Timeout => f.write_str("mobile relay request timed out"),
            Self::Deferred => f.write_str("mobile relay deferred the transfer"),
            Self::Unauthorized => f.write_str("mobile relay requires sign-in"),
            Self::Conflict => f.write_str("mobile relay reports a conflict"),
            Self::Held { device, since } => write!(f, "save is held by {device} since {since}"),
            Self::ResponseTooLarge { actual, max } => {
                write!(
                    f,
                    "mobile relay response too large ({actual} > {max} bytes)"
                )
            }
            Self::HttpStatus(code) => write!(f, "mobile relay returned HTTP {code}"),
            Self::Transport(msg) => write!(f, "mobile relay transport error: {msg}"),
            Self::MissingRevision => f.write_str("mobile relay reported no revision"),
            Self::Envelope(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for MobileRelayError {}

/// Injected HTTPS transport seam for mobile platforms (iOS `URLSession`, Android `HttpURLConnection`/OkHttp,
/// or deterministic test doubles).
pub trait MobileHttpsRelayTransport {
    /// Performs a `status` request for the configured game and save directory.
    fn status(
        &mut self,
        config: &MobileRelayConfig,
        save_dir: &Path,
    ) -> Result<MobileHttpResponse, MobileRelayError>;

    /// Performs a `pull` request with the given [`TransferMode`].
    fn pull(
        &mut self,
        config: &MobileRelayConfig,
        save_dir: &Path,
        mode: TransferMode,
    ) -> Result<MobileHttpResponse, MobileRelayError>;

    /// Performs a `push` request with the given [`TransferMode`].
    fn push(
        &mut self,
        config: &MobileRelayConfig,
        save_dir: &Path,
        mode: TransferMode,
    ) -> Result<MobileHttpResponse, MobileRelayError>;
}

struct CachedMobileStatus {
    report: StatusReport,
    local_used: bool,
    remote_used: bool,
    taken: Instant,
}

/// In-process mobile HTTPS [`RelayBackend`] backed by an injected [`MobileHttpsRelayTransport`].
pub struct MobileRelayBackend<T: MobileHttpsRelayTransport> {
    config: MobileRelayConfig,
    saves_dir: PathBuf,
    transport: T,
    cache_ttl: Duration,
    cache: Option<CachedMobileStatus>,
}

impl<T: MobileHttpsRelayTransport> MobileRelayBackend<T> {
    /// Builds a mobile relay backend bound to a single absolute `saves_dir`.
    pub fn new(
        config: MobileRelayConfig,
        saves_dir: impl Into<PathBuf>,
        transport: T,
    ) -> Result<Self, MobileRelayError> {
        let saves_dir = saves_dir.into();
        if !saves_dir.is_absolute() {
            return Err(MobileRelayError::InvalidSaveDir);
        }
        Ok(Self {
            config,
            saves_dir,
            transport,
            cache_ttl: DEFAULT_MOBILE_CACHE_TTL,
            cache: None,
        })
    }

    /// Overrides how long a single `status` response is shared between `observe_local` and
    /// `observe_remote`.
    pub fn with_cache_ttl(mut self, ttl: Duration) -> Self {
        self.cache_ttl = ttl;
        self
    }

    /// Returns a reference to the validated [`MobileRelayConfig`].
    pub fn config(&self) -> &MobileRelayConfig {
        &self.config
    }

    /// Returns a shared reference to the underlying transport.
    pub fn transport(&self) -> &T {
        &self.transport
    }

    fn check_dir(&self, save_dir: &Path) -> Result<(), MobileRelayError> {
        if save_dir == self.saves_dir {
            Ok(())
        } else {
            Err(MobileRelayError::WrongSaveDir)
        }
    }

    fn decode_response(
        &self,
        command: Command,
        response: MobileHttpResponse,
    ) -> Result<Decoded, MobileRelayError> {
        if response.body.len() > MAX_MOBILE_RESPONSE_BYTES {
            return Err(MobileRelayError::ResponseTooLarge {
                actual: response.body.len(),
                max: MAX_MOBILE_RESPONSE_BYTES,
            });
        }
        let exit_code = match response.status_code {
            200..=299 => 0,
            401 | 403 => return Err(MobileRelayError::Unauthorized),
            408 => return Err(MobileRelayError::Timeout),
            409 => 3,
            423 => 6,
            503 | 504 => return Err(MobileRelayError::Offline),
            other => return Err(MobileRelayError::HttpStatus(other)),
        };
        decode(&response.body, exit_code, command, self.config.game_id()).map_err(|err| match err {
            EnvelopeError::Failed {
                class: FailureClass::Auth,
                ..
            } => MobileRelayError::Unauthorized,
            other => MobileRelayError::Envelope(other),
        })
    }

    fn fetch_status(&mut self) -> Result<StatusReport, MobileRelayError> {
        let resp = self.transport.status(&self.config, &self.saves_dir)?;
        match self.decode_response(Command::Status, resp)? {
            Decoded::Status(report) => Ok(*report),
            Decoded::Sync(_) => Err(MobileRelayError::Envelope(EnvelopeError::Malformed(
                "status returned a sync report".into(),
            ))),
        }
    }

    fn status_for(&mut self, local_side: bool) -> Result<StatusReport, MobileRelayError> {
        if let Some(cached) = &self.cache {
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
        self.cache = Some(CachedMobileStatus {
            report: report.clone(),
            local_used: local_side,
            remote_used: !local_side,
            taken: Instant::now(),
        });
        Ok(report)
    }

    fn transfer(
        &mut self,
        command: Command,
        save_dir: &Path,
        mode: TransferMode,
    ) -> Result<TransferResult, MobileRelayError> {
        self.check_dir(save_dir)?;
        self.cache = None;
        let resp = match command {
            Command::Pull => self.transport.pull(&self.config, save_dir, mode)?,
            Command::Push => self.transport.push(&self.config, save_dir, mode)?,
            Command::Status => unreachable!("transfer only handles pull and push"),
        };
        match self.decode_response(command, resp)? {
            Decoded::Sync(report) => sync_to_transfer_result(*report),
            Decoded::Status(_) => Err(MobileRelayError::Envelope(EnvelopeError::Malformed(
                "transfer returned a status report".into(),
            ))),
        }
    }
}

impl<T: MobileHttpsRelayTransport> RelayBackend for MobileRelayBackend<T> {
    type Error = MobileRelayError;

    fn observe_local(&mut self, save_dir: &Path) -> Result<Option<String>, Self::Error> {
        self.check_dir(save_dir)?;
        Ok(local_token(&self.status_for(true)?))
    }

    fn observe_remote(&mut self) -> Result<RemoteState, Self::Error> {
        Ok(remote_state(&self.status_for(false)?))
    }

    fn pull(&mut self, save_dir: &Path, mode: TransferMode) -> Result<TransferResult, Self::Error> {
        self.transfer(Command::Pull, save_dir, mode)
    }

    fn push(&mut self, save_dir: &Path, mode: TransferMode) -> Result<TransferResult, Self::Error> {
        self.transfer(Command::Push, save_dir, mode)
    }
}

/// Validates that `url` is a clean `https://` endpoint URL without credentials, whitespace,
/// control characters, or `..` path traversal.
fn validate_https_endpoint(url: &str) -> Result<(), MobileRelayError> {
    if url.is_empty() {
        return Err(MobileRelayError::InvalidEndpoint("endpoint URL is empty"));
    }
    if url
        .bytes()
        .any(|b| b == 0 || b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(MobileRelayError::InvalidEndpoint(
            "endpoint URL contains whitespace or control characters",
        ));
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(MobileRelayError::InvalidEndpoint(
            "endpoint URL must use https://",
        ));
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() {
        return Err(MobileRelayError::InvalidEndpoint(
            "endpoint URL is missing a host",
        ));
    }
    if authority.contains('@') {
        return Err(MobileRelayError::InvalidEndpoint(
            "endpoint URL must not embed credentials",
        ));
    }
    if rest.split('/').any(|seg| seg == "..") {
        return Err(MobileRelayError::InvalidEndpoint(
            "endpoint URL must not contain `..` segments",
        ));
    }
    Ok(())
}

fn server_token(report: &StatusReport) -> Option<String> {
    report
        .server
        .as_ref()
        .and_then(|side| side.revision)
        .map(|r| r.to_string())
}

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
        .map(|r| r.to_string())
}

fn remote_token(report: &StatusReport) -> Option<String> {
    let token = server_token(report)?;
    let hidden_conflict = report.would == Decision::Held
        && report.local_changed
        && report.server.as_ref().and_then(|side| side.revision) != report.last_synced_revision;
    Some(if report.would == Decision::Conflict || hidden_conflict {
        format!("conflict-{token}")
    } else {
        token
    })
}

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

fn sync_to_transfer_result(report: SyncReport) -> Result<TransferResult, MobileRelayError> {
    match report.action {
        Action::Noop | Action::Adopted | Action::Pulled | Action::Pushed => {
            let revision = report
                .revision
                .or_else(|| report.server.as_ref().and_then(|side| side.revision))
                .ok_or(MobileRelayError::MissingRevision)?;
            Ok(TransferResult {
                revision: revision.to_string(),
                backup: report.backup,
            })
        }
        Action::Offline => Err(MobileRelayError::Offline),
        Action::Deferred => Err(MobileRelayError::Deferred),
        Action::Conflict => Err(MobileRelayError::Conflict),
        Action::Held => {
            let held = report.held.ok_or(MobileRelayError::MissingRevision)?;
            Err(MobileRelayError::Held {
                device: held.device,
                since: held.since,
            })
        }
    }
}
