//! Strict, bounded codec for one `save-relay --json` envelope plus the process exit code.
//!
//! The shapes mirror the pinned public `src/api.rs` (`SyncData` flattened into the sync report,
//! `StatusData`) at save-relay revision `1bb84b88`. See
//! `docs/validation/save-relay-launcher-contract.md`.
//!
//! Rules:
//! - Input is at most [`MAX_ENVELOPE_BYTES`]; a larger buffer is refused before any parsing.
//! - Unknown fields are tolerated (upstream is a release candidate). A missing required field is
//!   refused even when its type is nullable. Only the four upstream `#[serde(default)]` fields
//!   (`held`, `server_card`, `local_card`, `pending`) may be absent.
//! - The exit code and the report must agree: 0, 3 and 6 are outcomes (`ok: true`), 1, 2, 4 and
//!   5 are failures (`ok: false`). Conflict is 3, held is 6, every other action is 0, and
//!   `status` only exits 0.
//! - `data.game` must equal the effective game id the caller expects, including any
//!   `-slot-<n>` suffix, and `command` must equal the requested command.
//!
//! This module is pure: no process, file or network access.

use serde_json::{Map, Value};
use std::fmt;

/// Largest accepted envelope, in bytes.
pub const MAX_ENVELOPE_BYTES: usize = 64 * 1024;

/// Highest save slot the CLI accepts.
pub const MAX_SLOT: u8 = 10;

/// The commands this codec decodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Pull,
    Push,
    Status,
}

impl Command {
    /// Returns the CLI subcommand name (`"pull"`, `"push"`, or `"status"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pull => "pull",
            Self::Push => "push",
            Self::Status => "status",
        }
    }
}

/// What `pull` or `push` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Noop,
    Adopted,
    Pulled,
    Pushed,
    Offline,
    Deferred,
    Conflict,
    Held,
}

impl Action {
    /// Parses the upstream `action` string reported by `save-relay --json`.
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "noop" => Self::Noop,
            "adopted" => Self::Adopted,
            "pulled" => Self::Pulled,
            "pushed" => Self::Pushed,
            "offline" => Self::Offline,
            "deferred" => Self::Deferred,
            "conflict" => Self::Conflict,
            "held" => Self::Held,
            _ => return None,
        })
    }

    /// The exit code upstream pairs with this action.
    pub fn exit_code(self) -> i32 {
        match self {
            Self::Conflict => 3,
            Self::Held => 6,
            _ => 0,
        }
    }
}

/// What `pull` would do now (`status`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Noop,
    Adopt,
    Pull,
    Push,
    Conflict,
    Offline,
    Held,
}

impl Decision {
    /// Parses the upstream `would` decision string from `save-relay status --json`.
    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "noop" => Self::Noop,
            "adopt" => Self::Adopt,
            "pull" => Self::Pull,
            "push" => Self::Push,
            "conflict" => Self::Conflict,
            "offline" => Self::Offline,
            "held" => Self::Held,
            _ => return None,
        })
    }
}

/// One side of a sync.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Side {
    pub device: String,
    /// RFC 3339 UTC text as printed by the CLI.
    pub time: String,
    pub revision: Option<u64>,
}

/// Another machine's open-elsewhere mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    pub device: String,
    pub since: String,
}

/// What a transfer changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub uploaded: u32,
    pub downloaded: u32,
    pub deleted: u32,
}

/// Display metadata of a history entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Card {
    pub format: u32,
    pub device: String,
    pub time: String,
    pub playtime_secs: Option<u64>,
    pub place: Option<String>,
    pub picture: Option<String>,
}

/// `data` of `pull` and `push`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncReport {
    pub game: String,
    pub action: Action,
    pub revision: Option<u64>,
    pub server: Option<Side>,
    pub local: Option<Side>,
    pub backup: Option<String>,
    pub counts: Counts,
    pub message: String,
    pub held: Option<Held>,
    pub server_card: Option<Card>,
    pub local_card: Option<Card>,
}

/// `data` of `status`.
#[derive(Debug, Clone, PartialEq)]
pub struct StatusReport {
    pub game: String,
    pub service: String,
    pub reachable: bool,
    pub would: Decision,
    pub server: Option<Side>,
    pub local: Option<Side>,
    pub last_synced_revision: Option<u64>,
    pub local_changed: bool,
    pub message: String,
    pub held: Option<Held>,
    /// A choice waiting on this machine, kept as authored JSON; its shape is not interpreted.
    pub pending: Option<Value>,
}

/// A decoded outcome (`ok: true`, exit 0, 3 or 6).
#[derive(Debug, Clone, PartialEq)]
pub enum Decoded {
    Sync(Box<SyncReport>),
    Status(Box<StatusReport>),
}

/// The class of a command failure, from its exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureClass {
    /// Exit 1: local failure.
    Local,
    /// Exit 2: usage, manifest or game error.
    Usage,
    /// Exit 4: authentication or setup.
    Auth,
    /// Exit 5: server or state error.
    Server,
}

impl FailureClass {
    /// Maps an upstream failure exit code (1, 2, 4, or 5) to its [`FailureClass`].
    fn from_exit(exit: i32) -> Option<Self> {
        match exit {
            1 => Some(Self::Local),
            2 => Some(Self::Usage),
            4 => Some(Self::Auth),
            5 => Some(Self::Server),
            _ => None,
        }
    }
}

/// Why an envelope was refused, or the failure it reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvelopeError {
    TooLarge {
        len: usize,
        max: usize,
    },
    Malformed(String),
    UnknownExitCode(i32),
    MissingField {
        path: String,
    },
    InvalidField {
        path: String,
        reason: String,
    },
    CommandMismatch {
        expected: &'static str,
        actual: String,
    },
    GameMismatch {
        expected: String,
        actual: String,
    },
    ExitMismatch {
        exit_code: i32,
        reason: String,
    },
    /// A well-formed failure envelope (`ok: false`) whose exit code agrees with its error.
    Failed {
        exit_code: i32,
        class: FailureClass,
        code: String,
        message: String,
    },
}

impl fmt::Display for EnvelopeError {
    /// Formats a human-readable envelope validation error or upstream CLI failure.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { len, max } => write!(f, "envelope is {len} bytes, limit {max}"),
            Self::Malformed(why) => write!(f, "malformed envelope: {why}"),
            Self::UnknownExitCode(code) => write!(f, "unexpected exit code {code}"),
            Self::MissingField { path } => write!(f, "missing field `{path}`"),
            Self::InvalidField { path, reason } => write!(f, "invalid field `{path}`: {reason}"),
            Self::CommandMismatch { expected, actual } => {
                write!(f, "envelope command {actual:?}, expected {expected:?}")
            }
            Self::GameMismatch { expected, actual } => {
                write!(f, "envelope game {actual:?}, expected {expected:?}")
            }
            Self::ExitMismatch { exit_code, reason } => {
                write!(f, "exit code {exit_code} disagrees with envelope: {reason}")
            }
            Self::Failed {
                exit_code,
                code,
                message,
                ..
            } => write!(f, "save-relay failed (exit {exit_code}, {code}): {message}"),
        }
    }
}

impl std::error::Error for EnvelopeError {}

/// Validate a manifest game id and add the `-slot-<n>` suffix for a slot (1 through 10).
/// The result is the identity the CLI echoes in `data.game`.
pub fn effective_game(id: &str, slot: Option<u8>) -> Result<String, EnvelopeError> {
    validate_id(id)?;
    match slot {
        None => Ok(id.to_owned()),
        Some(n) if (1..=MAX_SLOT).contains(&n) => Ok(format!("{id}-slot-{n}")),
        Some(n) => Err(EnvelopeError::InvalidField {
            path: "slot".into(),
            reason: format!("{n} is outside 1..={MAX_SLOT}"),
        }),
    }
}

/// Validates a base game identifier (lowercase ASCII/digits/hyphens, 1..=64 bytes, not a
/// Windows reserved device name).
fn validate_id(id: &str) -> Result<(), EnvelopeError> {
    let bad = |reason: &str| EnvelopeError::InvalidField {
        path: "game".into(),
        reason: reason.into(),
    };
    if id.is_empty() || id.len() > 64 {
        return Err(bad("length must be 1 to 64"));
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(bad("only lowercase ASCII letters, digits and hyphens"));
    }
    if id.starts_with('-') {
        return Err(bad("must start with a letter or digit"));
    }
    const DEVICES: [&str; 4] = ["con", "prn", "aux", "nul"];
    let numbered = |prefix: &str| {
        id.strip_prefix(prefix)
            .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
    };
    if DEVICES.contains(&id) || numbered("com") || numbered("lpt") {
        return Err(bad("reserved device name"));
    }
    Ok(())
}

/// Decode one envelope with its exit code.
///
/// `expected_game` is the effective id from [`effective_game`]. A reported command failure
/// whose exit code agrees with its error is returned as [`EnvelopeError::Failed`].
pub fn decode(
    stdout: &[u8],
    exit_code: i32,
    command: Command,
    expected_game: &str,
) -> Result<Decoded, EnvelopeError> {
    if stdout.len() > MAX_ENVELOPE_BYTES {
        return Err(EnvelopeError::TooLarge {
            len: stdout.len(),
            max: MAX_ENVELOPE_BYTES,
        });
    }
    if !(0..=6).contains(&exit_code) {
        return Err(EnvelopeError::UnknownExitCode(exit_code));
    }
    let root: Value =
        serde_json::from_slice(stdout).map_err(|e| EnvelopeError::Malformed(e.to_string()))?;
    let root = Obj::new(&root, "")?;

    let ok = match root.req("ok")? {
        Value::Bool(b) => *b,
        _ => return Err(root.invalid("ok", "expected a boolean")),
    };
    let actual_command = root.string("command")?;
    if actual_command != command.as_str() {
        return Err(EnvelopeError::CommandMismatch {
            expected: command.as_str(),
            actual: actual_command,
        });
    }

    let outcome_exit = matches!(exit_code, 0 | 3 | 6);
    if ok != outcome_exit {
        return Err(mismatch(
            exit_code,
            if ok {
                "ok:true needs exit 0, 3 or 6"
            } else {
                "ok:false needs exit 1, 2, 4 or 5"
            },
        ));
    }

    if !ok {
        if root.map.contains_key("data") {
            return Err(root.invalid("data", "present beside error"));
        }
        return Err(failure(&root, exit_code)?);
    }
    if root.map.contains_key("error") {
        return Err(root.invalid("error", "present beside data"));
    }
    let data = Obj::new(root.req("data")?, "data")?;
    match command {
        Command::Status => {
            if exit_code != 0 {
                return Err(mismatch(exit_code, "status only exits 0"));
            }
            status_report(&data, expected_game).map(|r| Decoded::Status(Box::new(r)))
        }
        Command::Pull | Command::Push => {
            let report = sync_report(&data, command, expected_game)?;
            if report.action.exit_code() != exit_code {
                return Err(mismatch(
                    exit_code,
                    &format!(
                        "action {:?} needs exit {}",
                        report.action,
                        report.action.exit_code()
                    ),
                ));
            }
            Ok(Decoded::Sync(Box::new(report)))
        }
    }
}

/// Constructs [`EnvelopeError::ExitMismatch`] when the JSON envelope disagrees with `exit_code`.
fn mismatch(exit_code: i32, reason: &str) -> EnvelopeError {
    EnvelopeError::ExitMismatch {
        exit_code,
        reason: reason.into(),
    }
}

/// The exit code upstream pairs with a known error `code`.
fn expected_exit_for(code: &str) -> Option<i32> {
    Some(match code {
        "usage"
        | "manifest_invalid"
        | "game_unknown"
        | "no_such_entry"
        | "save_location_unclear"
        | "steam_not_found"
        | "steam_running"
        | "no_pending_choice" => 2,
        "not_set_up" | "auth_failed" | "credentials" | "reauth_needed" | "sign_in_failed" => 4,
        "server_unreachable" | "server_error" | "state_invalid" | "changed_on_server"
        | "not_found" | "range_unsupported" | "remote_changed" | "not_yet_uploaded" => 5,
        "io" | "integrity_failed" | "destination_conflict" | "busy" => 1,
        _ => return None,
    })
}

/// Decodes an `ok: false` failure envelope and confirms `error.code` agrees with `exit_code`.
fn failure(root: &Obj, exit_code: i32) -> Result<EnvelopeError, EnvelopeError> {
    let error = Obj::new(root.req("error")?, "error")?;
    let code = error.string("code")?;
    if code.is_empty() {
        return Err(error.invalid("code", "empty"));
    }
    let message = error.string("message")?;
    if let Some(class) = error.map.get("class") {
        if !class.is_string() {
            return Err(error.invalid("class", "expected a string"));
        }
    }
    if let Some(expected) = expected_exit_for(&code) {
        if expected != exit_code {
            return Err(mismatch(
                exit_code,
                &format!("error code {code:?} needs exit {expected}"),
            ));
        }
    }
    let class =
        FailureClass::from_exit(exit_code).ok_or(EnvelopeError::UnknownExitCode(exit_code))?;
    Ok(EnvelopeError::Failed {
        exit_code,
        class,
        code,
        message,
    })
}

/// Decodes `data` for `pull` or `push`, enforcing action/command and revision invariants.
fn sync_report(
    data: &Obj,
    command: Command,
    expected_game: &str,
) -> Result<SyncReport, EnvelopeError> {
    let game = data.game(expected_game)?;
    let action_text = data.string("action")?;
    let action = Action::parse(&action_text)
        .ok_or_else(|| data.invalid("action", &format!("unknown action {action_text:?}")))?;
    // Pulled and pushed are valid for both commands: a launch uploads local-only
    // changes and an exit downloads when the local set is empty or on keep-server.
    let allowed = match command {
        Command::Pull => action != Action::Deferred,
        _ => !matches!(action, Action::Offline | Action::Held),
    };
    if !allowed {
        return Err(data.invalid(
            "action",
            &format!("{action:?} cannot result from {}", command.as_str()),
        ));
    }
    let revision = data.opt_u64("revision")?;
    match action {
        Action::Pulled | Action::Pushed if revision.is_none() => {
            return Err(data.invalid("revision", "required after a pull or push"));
        }
        Action::Offline | Action::Deferred | Action::Conflict if revision.is_some() => {
            return Err(data.invalid("revision", "must be null when the sync did not complete"));
        }
        _ => {}
    }
    let server = data.opt_side("server")?;
    let local = data.opt_side("local")?;
    let backup = data.opt_string("backup")?;
    let counts = counts(&Obj::new(data.req("counts")?, "data.counts")?)?;
    let message = data.string("message")?;
    let held = data.opt_held("held")?;
    if action == Action::Held && held.is_none() {
        return Err(data.invalid("held", "required for action held"));
    }
    Ok(SyncReport {
        game,
        action,
        revision,
        server,
        local,
        backup,
        counts,
        message,
        held,
        server_card: data.opt_card("server_card")?,
        local_card: data.opt_card("local_card")?,
    })
}

/// Decodes `data` for `status`, preserving any opaque `pending` choice object verbatim.
fn status_report(data: &Obj, expected_game: &str) -> Result<StatusReport, EnvelopeError> {
    let game = data.game(expected_game)?;
    let service = data.string("service")?;
    let reachable = data.boolean("reachable")?;
    let would_text = data.string("would")?;
    let would = Decision::parse(&would_text)
        .ok_or_else(|| data.invalid("would", &format!("unknown decision {would_text:?}")))?;
    Ok(StatusReport {
        game,
        service,
        reachable,
        would,
        server: data.opt_side("server")?,
        local: data.opt_side("local")?,
        last_synced_revision: data.opt_u64("last_synced_revision")?,
        local_changed: data.boolean("local_changed")?,
        message: data.string("message")?,
        held: data.opt_held("held")?,
        pending: match data.map.get("pending") {
            None | Some(Value::Null) => None,
            Some(v @ Value::Object(_)) => Some(v.clone()),
            Some(_) => return Err(data.invalid("pending", "expected an object or null")),
        },
    })
}

/// Decodes `data.counts` (`uploaded`, `downloaded`, `deleted`), checking `u32` bounds.
fn counts(obj: &Obj) -> Result<Counts, EnvelopeError> {
    let field = |key: &str| -> Result<u32, EnvelopeError> {
        let n = obj.u64(key)?;
        u32::try_from(n).map_err(|_| obj.invalid(key, "exceeds u32"))
    };
    Ok(Counts {
        uploaded: field("uploaded")?,
        downloaded: field("downloaded")?,
        deleted: field("deleted")?,
    })
}

/// A JSON object with its dotted path, for error messages.
struct Obj<'a> {
    map: &'a Map<String, Value>,
    path: String,
}

impl<'a> Obj<'a> {
    /// Wraps a JSON value as an [`Obj`] at `path`, failing if `value` is not a JSON object.
    fn new(value: &'a Value, path: &str) -> Result<Self, EnvelopeError> {
        match value {
            Value::Object(map) => Ok(Self {
                map,
                path: path.to_owned(),
            }),
            _ => Err(EnvelopeError::InvalidField {
                path: if path.is_empty() {
                    "$".into()
                } else {
                    path.into()
                },
                reason: "expected an object".into(),
            }),
        }
    }

    /// Formats the dotted JSON path for `key` under this object for error reporting.
    fn at(&self, key: &str) -> String {
        if self.path.is_empty() {
            key.to_owned()
        } else {
            format!("{}.{key}", self.path)
        }
    }

    /// Builds [`EnvelopeError::InvalidField`] anchored at `self.at(key)`.
    fn invalid(&self, key: &str, reason: &str) -> EnvelopeError {
        EnvelopeError::InvalidField {
            path: self.at(key),
            reason: reason.into(),
        }
    }

    /// Looks up a required key (present even if JSON `null`), failing with `MissingField` if
    /// absent.
    fn req(&self, key: &str) -> Result<&'a Value, EnvelopeError> {
        self.map
            .get(key)
            .ok_or_else(|| EnvelopeError::MissingField { path: self.at(key) })
    }

    /// Reads a required JSON string field.
    fn string(&self, key: &str) -> Result<String, EnvelopeError> {
        match self.req(key)? {
            Value::String(s) => Ok(s.clone()),
            _ => Err(self.invalid(key, "expected a string")),
        }
    }

    /// Reads a required non-empty JSON string field.
    fn nonempty(&self, key: &str) -> Result<String, EnvelopeError> {
        let s = self.string(key)?;
        if s.is_empty() {
            return Err(self.invalid(key, "empty"));
        }
        Ok(s)
    }

    /// Reads a required JSON boolean field.
    fn boolean(&self, key: &str) -> Result<bool, EnvelopeError> {
        match self.req(key)? {
            Value::Bool(b) => Ok(*b),
            _ => Err(self.invalid(key, "expected a boolean")),
        }
    }

    /// Reads a required unsigned integer (`u64`) field.
    fn u64(&self, key: &str) -> Result<u64, EnvelopeError> {
        self.req(key)?
            .as_u64()
            .ok_or_else(|| self.invalid(key, "expected an unsigned integer"))
    }

    /// Required key whose value may be `null`.
    fn opt_u64(&self, key: &str) -> Result<Option<u64>, EnvelopeError> {
        match self.req(key)? {
            Value::Null => Ok(None),
            v => v
                .as_u64()
                .map(Some)
                .ok_or_else(|| self.invalid(key, "expected an unsigned integer or null")),
        }
    }

    /// Reads a required key whose value is either `null` or a JSON string.
    fn opt_string(&self, key: &str) -> Result<Option<String>, EnvelopeError> {
        match self.req(key)? {
            Value::Null => Ok(None),
            Value::String(s) => Ok(Some(s.clone())),
            _ => Err(self.invalid(key, "expected a string or null")),
        }
    }

    /// Optional key (upstream `serde(default)`) holding an object or `null`.
    fn optional_obj(&self, key: &str) -> Result<Option<Obj<'a>>, EnvelopeError> {
        match self.map.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) => Obj::new(v, &self.at(key)).map(Some),
        }
    }

    /// Reads a required key holding `null` or a [`Side`] object (`device`, `time`, `revision`).
    fn opt_side(&self, key: &str) -> Result<Option<Side>, EnvelopeError> {
        match self.req(key)? {
            Value::Null => Ok(None),
            v => {
                let side = Obj::new(v, &self.at(key))?;
                Ok(Some(Side {
                    device: side.nonempty("device")?,
                    time: side.nonempty("time")?,
                    revision: side.opt_u64("revision")?,
                }))
            }
        }
    }

    /// Reads an optional `#[serde(default)]` [`Held`] object (`device`, `since`).
    fn opt_held(&self, key: &str) -> Result<Option<Held>, EnvelopeError> {
        Ok(match self.optional_obj(key)? {
            None => None,
            Some(h) => Some(Held {
                device: h.nonempty("device")?,
                since: h.nonempty("since")?,
            }),
        })
    }

    /// Reads an optional `#[serde(default)]` history [`Card`] object.
    fn opt_card(&self, key: &str) -> Result<Option<Card>, EnvelopeError> {
        let Some(card) = self.optional_obj(key)? else {
            return Ok(None);
        };
        let format = u32::try_from(card.u64("format")?)
            .map_err(|_| card.invalid("format", "exceeds u32"))?;
        let optional = |name: &str| -> Result<Option<String>, EnvelopeError> {
            match card.map.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) => Ok(Some(s.clone())),
                Some(_) => Err(card.invalid(name, "expected a string or null")),
            }
        };
        let playtime_secs = match card.map.get("playtime_secs") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_u64()
                    .ok_or_else(|| card.invalid("playtime_secs", "expected an unsigned integer"))?,
            ),
        };
        Ok(Some(Card {
            format,
            device: card.nonempty("device")?,
            time: card.nonempty("time")?,
            playtime_secs,
            place: optional("place")?,
            picture: optional("picture")?,
        }))
    }

    /// Reads `data.game` and verifies it matches `expected` (including any `-slot-<n>` suffix).
    fn game(&self, expected: &str) -> Result<String, EnvelopeError> {
        let actual = self.string("game")?;
        if actual != expected {
            return Err(EnvelopeError::GameMismatch {
                expected: expected.to_owned(),
                actual,
            });
        }
        Ok(actual)
    }
}
