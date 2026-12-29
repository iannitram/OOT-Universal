// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Binary Steam `shortcuts.vdf` compatibility helpers, fail-closed running-Steam
//! detection with `ETXTBSY` retry, Game Mode checks, and atomic shortcut writers.
//!
//! Adapted from `iannitram/universal-libs` `v0.4.0`
//! (`b9766eba18fad132cf24f34225b66f62abd141dc`, MIT), commits
//! `bc0287ef8c9f5ac38e7cd844535ff87a765fc2fc`,
//! `1ad006f557906f487e50123c3a70ebd37a303926`,
//! `333e784f9264737c218d94039145a8b768e63454`, and
//! `b401725558ac4a5838c09a358ccab9a16c5b270b`
//! (`crates/universal-core/src/{vdf,steam}.rs`,
//! `crates/{linux,windows,macos}/src/lib.rs`).
//!
//! Lineage: `iannitram/ACNH-Universal` (`b7cc8f74405e32454a227ebd36d80239091b688a`),
//! `iannitram/Uncharted-Universal` (`52e8ea74fdbd`),
//! `iannitram/Wipeout-Universal` (`dc920054b88f`), and
//! `iannitram/totk-universal` (`62aa12dc499d`).
//!
//! Pure `std`, zero `unsafe`, 4-platform 1.0 scope.

use crate::shortcut::{compute_shortcut_appid, compute_shortcut_game_id};
use std::error::Error;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Active 1.0 operating systems for Steam compatibility helpers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompatOs {
    /// Linux / SteamOS (`x86_64`).
    Linux,
    /// Windows 11 (`x86_64`).
    Windows,
    /// macOS Apple Silicon (`arm64`).
    Macos,
    /// Android (`arm64-v8a`).
    Android,
}

impl CompatOs {
    /// All four supported 1.0 operating systems.
    pub const ALL: [CompatOs; 4] = [
        CompatOs::Linux,
        CompatOs::Windows,
        CompatOs::Macos,
        CompatOs::Android,
    ];

    /// Returns the compile-time target OS if inside the 4-platform 1.0 scope.
    pub fn current() -> Option<CompatOs> {
        if cfg!(target_os = "android") {
            Some(CompatOs::Android)
        } else if cfg!(target_os = "linux") {
            Some(CompatOs::Linux)
        } else if cfg!(target_os = "windows") {
            Some(CompatOs::Windows)
        } else if cfg!(target_os = "macos") {
            Some(CompatOs::Macos)
        } else {
            None
        }
    }
}

/// Maximum nesting depth allowed when reading or writing binary VDF maps.
pub const MAX_DEPTH: usize = 64;

/// Windows `tasklist` executable name.
pub const TASKLIST: &str = "tasklist.exe";

/// Arguments passed to `tasklist.exe` to probe `steam.exe`.
pub const TASKLIST_ARGS: &[&str] = &["/FI", "IMAGENAME eq steam.exe", "/NH"];

/// Unix process names checked via `pgrep -x` to detect a running Steam client.
pub const STEAM_PROCESS_NAMES: [&str; 3] = ["steam", "steam_osx", "Steam"];

/// Environment variable identifying the active desktop environment.
pub const XDG_CURRENT_DESKTOP: &str = "XDG_CURRENT_DESKTOP";

/// Environment variable set by Steam Gaming Mode (`SteamGamepadUI`).
pub const STEAM_GAMEPAD_UI: &str = "SteamGamepadUI";

/// Desktop identifier used by Gamescope / SteamOS Game Mode.
pub const GAMESCOPE_DESKTOP: &str = "gamescope";

/// User-facing guidance message when Steam is running during shortcut writes.
pub const CLOSE_STEAM: &str = "Close Steam before adding or updating shortcuts.";

/// Default shortcut icon filename stored in the Steam assets directory.
pub const ICON_FILE: &str = "icon.png";

const TAG_MAP: u8 = 0x00;
const TAG_STRING: u8 = 0x01;
const TAG_INT32: u8 = 0x02;
const TAG_END_MAP: u8 = 0x08;

/// Dynamic value stored in a binary Steam `shortcuts.vdf` map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompatValue {
    /// Ordered nested key/value map.
    Map(Vec<(String, CompatValue)>),
    /// NUL-terminated UTF-8 string value.
    Str(String),
    /// Little-endian 32-bit unsigned integer value.
    Int(u32),
}

/// Errors produced by `vdf_compat` helpers (`M10`-safe `Display`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VdfCompatError {
    /// Key or string contained an interior NUL byte.
    ContainsNul,
    /// Map nesting exceeded [`MAX_DEPTH`].
    DepthExceeded,
    /// Binary VDF stream was truncated or malformed.
    Malformed(&'static str),
    /// Steam appears to be running (fail-closed guard).
    SteamRunning,
    /// Underlying I/O failure represented by neutral op and `io::ErrorKind`.
    Io {
        /// Short operation label without raw paths.
        op: &'static str,
        /// Standard I/O error kind.
        kind: io::ErrorKind,
    },
}

impl fmt::Display for VdfCompatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ContainsNul => write!(f, "shortcuts.vdf text can't hold a NUL"),
            Self::DepthExceeded => write!(f, "shortcuts.vdf nesting exceeds maximum depth"),
            Self::Malformed(msg) => write!(f, "malformed shortcuts.vdf: {msg}"),
            Self::SteamRunning => write!(f, "{CLOSE_STEAM}"),
            Self::Io { op, kind } => write!(f, "shortcuts.vdf I/O error during {op}: {kind:?}"),
        }
    }
}

impl Error for VdfCompatError {}

fn io_err(op: &'static str, err: io::Error) -> VdfCompatError {
    VdfCompatError::Io {
        op,
        kind: err.kind(),
    }
}

fn read_cstr(data: &[u8], pos: &mut usize) -> Result<String, VdfCompatError> {
    let start = *pos;
    let rel_end = data[start..]
        .iter()
        .position(|&b| b == 0)
        .ok_or(VdfCompatError::Malformed("unterminated string"))?;
    let s = std::str::from_utf8(&data[start..start + rel_end])
        .map_err(|_| VdfCompatError::Malformed("invalid UTF-8 string"))?
        .to_string();
    *pos = start + rel_end + 1;
    Ok(s)
}

fn read_map(
    data: &[u8],
    pos: &mut usize,
    depth: usize,
) -> Result<Vec<(String, CompatValue)>, VdfCompatError> {
    if depth > MAX_DEPTH {
        return Err(VdfCompatError::DepthExceeded);
    }
    let mut entries = Vec::new();
    while *pos < data.len() {
        let tag = data[*pos];
        *pos += 1;
        if tag == TAG_END_MAP {
            return Ok(entries);
        }
        let key = read_cstr(data, pos)?;
        let val = match tag {
            TAG_MAP => CompatValue::Map(read_map(data, pos, depth + 1)?),
            TAG_STRING => CompatValue::Str(read_cstr(data, pos)?),
            TAG_INT32 => {
                if *pos + 4 > data.len() {
                    return Err(VdfCompatError::Malformed("truncated int32"));
                }
                let raw = [data[*pos], data[*pos + 1], data[*pos + 2], data[*pos + 3]];
                *pos += 4;
                CompatValue::Int(u32::from_le_bytes(raw))
            }
            _ => return Err(VdfCompatError::Malformed("unknown value tag")),
        };
        entries.push((key, val));
    }
    Err(VdfCompatError::Malformed("missing map terminator"))
}

/// Parses binary `shortcuts.vdf` bytes into top-level `(key, value)` entries.
///
/// An empty slice (`0` bytes) returns `Ok(Vec::new())`.
pub fn vdf_read(data: &[u8]) -> Result<Vec<(String, CompatValue)>, VdfCompatError> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let mut pos = 0usize;
    let map = read_map(data, &mut pos, 0)?;
    if pos != data.len() {
        return Err(VdfCompatError::Malformed("trailing bytes after root map"));
    }
    Ok(map)
}

fn write_cstr(out: &mut Vec<u8>, s: &str) -> Result<(), VdfCompatError> {
    if s.contains('\0') {
        return Err(VdfCompatError::ContainsNul);
    }
    out.extend_from_slice(s.as_bytes());
    out.push(0);
    Ok(())
}

fn write_map(
    out: &mut Vec<u8>,
    entries: &[(String, CompatValue)],
    depth: usize,
) -> Result<(), VdfCompatError> {
    if depth > MAX_DEPTH {
        return Err(VdfCompatError::DepthExceeded);
    }
    for (key, value) in entries {
        match value {
            CompatValue::Map(nested) => {
                out.push(TAG_MAP);
                write_cstr(out, key)?;
                write_map(out, nested, depth + 1)?;
            }
            CompatValue::Str(s) => {
                out.push(TAG_STRING);
                write_cstr(out, key)?;
                write_cstr(out, s)?;
            }
            CompatValue::Int(n) => {
                out.push(TAG_INT32);
                write_cstr(out, key)?;
                out.extend_from_slice(&n.to_le_bytes());
            }
        }
    }
    out.push(TAG_END_MAP);
    Ok(())
}

/// Serializes top-level `(key, value)` entries into binary `shortcuts.vdf` bytes.
///
/// Refuses interior `'\0'` bytes in any key or string value with
/// [`VdfCompatError::ContainsNul`].
pub fn vdf_write(entries: &[(String, CompatValue)]) -> Result<Vec<u8>, VdfCompatError> {
    let mut out = Vec::new();
    write_map(&mut out, entries, 0)?;
    Ok(out)
}

/// Computes the deterministic 32-bit non-Steam shortcut AppID.
pub fn shortcut_app_id(exe: &str, name: &str) -> u32 {
    compute_shortcut_appid(exe, name)
}

/// Computes the 64-bit `steam://rungameid/<id>` value for a shortcut AppID.
pub fn rungameid(app_id: u32) -> u64 {
    compute_shortcut_game_id(app_id)
}

/// Returns `true` when `tasklist.exe` stdout reports `steam.exe` as running.
pub fn tasklist_shows_steam(stdout: &str) -> bool {
    stdout
        .lines()
        .any(|line| line.to_ascii_lowercase().contains("steam.exe"))
}

/// Runs `pgrep -x <name>` on Unix with up to 5×10 ms retries on `ETXTBSY` (errno 26).
#[cfg(unix)]
fn pgrep_running(name: &str, path: Option<&OsStr>) -> bool {
    use std::time::Duration;
    for attempt in 0..5 {
        let mut cmd = Command::new("pgrep");
        cmd.arg("-x")
            .arg(name)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(p) = path {
            cmd.env("PATH", p);
        }
        match cmd.status() {
            Ok(status) => match status.code() {
                // Exit 0: process found (Steam running).
                Some(0) => return true,
                // Exit 1: process not found.
                Some(1) => return false,
                // Any other status (e.g. exit 2 syntax/error): fail closed!
                _ => return true,
            },
            Err(err) if err.raw_os_error() == Some(26) && attempt < 4 => {
                std::thread::sleep(Duration::from_millis(10));
                continue;
            }
            // Missing pgrep or unexpected error: fail closed!
            Err(_) => return true,
        }
    }
    true
}

/// Fail-closed check whether Steam is running on `os` using an optional `PATH`.
///
/// - On [`CompatOs::Android`], returns `true` (fail-closed; no Steam client).
/// - On Unix (`Linux` / `Macos`), checks [`STEAM_PROCESS_NAMES`] via `pgrep -x`
///   with 5×10 ms `ETXTBSY` (errno 26) retry; missing `pgrep` or unexpected exit
///   codes fail closed (`true`).
/// - On `Windows`, runs `tasklist.exe` and checks [`tasklist_shows_steam`]; any
///   launch or exit error fails closed (`true`).
pub fn steam_running_on(os: CompatOs, path: Option<&OsStr>) -> bool {
    match os {
        CompatOs::Android => true,
        #[cfg(unix)]
        CompatOs::Linux | CompatOs::Macos => STEAM_PROCESS_NAMES
            .iter()
            .any(|name| pgrep_running(name, path)),
        #[cfg(not(unix))]
        CompatOs::Linux | CompatOs::Macos => {
            let _ = path;
            true
        }
        CompatOs::Windows => {
            let mut cmd = Command::new(TASKLIST);
            cmd.args(TASKLIST_ARGS).stdin(Stdio::null());
            if let Some(p) = path {
                cmd.env("PATH", p);
            }
            match cmd.output() {
                Ok(out) if out.status.success() => {
                    tasklist_shows_steam(&String::from_utf8_lossy(&out.stdout))
                }
                _ => true,
            }
        }
    }
}

/// Fail-closed check whether Steam is currently running on the host OS.
pub fn steam_running() -> bool {
    match CompatOs::current() {
        Some(os) => steam_running_on(os, None),
        None => true,
    }
}

/// Returns `true` when `lookup` indicates SteamOS / Gamescope Gaming Mode.
pub fn game_mode<F: Fn(&str) -> Option<String>>(lookup: F) -> bool {
    if lookup(STEAM_GAMEPAD_UI)
        .as_deref()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    {
        return true;
    }
    lookup(XDG_CURRENT_DESKTOP)
        .as_deref()
        .is_some_and(|v| v.to_ascii_lowercase().contains(GAMESCOPE_DESKTOP))
}

/// Returns `true` when Gaming Mode is active on `os`.
pub fn game_mode_for<F: Fn(&str) -> Option<String>>(os: CompatOs, lookup: F) -> bool {
    os == CompatOs::Linux && game_mode(lookup)
}

/// Returns `true` if the current host process is running inside Steam Gaming Mode.
pub fn in_game_mode() -> bool {
    CompatOs::current().is_some_and(|os| game_mode_for(os, |k| std::env::var(k).ok()))
}

/// Returns the user-facing instruction string to close Steam before editing shortcuts.
pub fn close_steam() -> &'static str {
    CLOSE_STEAM
}

/// Returns ordered user-facing steps to close Steam safely.
pub fn close_steam_steps(os: CompatOs) -> &'static [&'static str] {
    match os {
        CompatOs::Linux => &[
            "If in Gaming Mode, switch to Desktop Mode.",
            "Right-click the Steam tray icon and choose Exit Steam.",
            "Retry adding the shortcut once Steam has closed.",
        ],
        CompatOs::Windows => &[
            "Right-click the Steam icon in the notification area.",
            "Choose Exit Steam and wait for it to close.",
            "Retry adding the shortcut.",
        ],
        CompatOs::Macos => &[
            "Focus Steam and press Command+Q to quit.",
            "Retry adding the shortcut once Steam has closed.",
        ],
        CompatOs::Android => &["Steam desktop shortcuts are not available on Android."],
    }
}

/// Simplified representation of a non-Steam shortcut entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompatShortcut {
    /// Display name shown in the Steam library.
    pub app_name: String,
    /// Executable path (quoted as needed for Steam).
    pub exe: String,
    /// Working directory (`StartDir`).
    pub start_dir: String,
    /// Optional icon path.
    pub icon: String,
    /// Optional Steam launch options string.
    pub launch_options: String,
    /// Optional library tags.
    pub tags: Vec<String>,
}

impl CompatShortcut {
    /// Converts this shortcut into a binary VDF map entry.
    pub fn to_vdf_map(&self) -> Vec<(String, CompatValue)> {
        let app_id = shortcut_app_id(&self.exe, &self.app_name);
        let tags_map: Vec<(String, CompatValue)> = self
            .tags
            .iter()
            .enumerate()
            .map(|(i, t)| (i.to_string(), CompatValue::Str(t.clone())))
            .collect();
        vec![
            ("appid".to_string(), CompatValue::Int(app_id)),
            (
                "AppName".to_string(),
                CompatValue::Str(self.app_name.clone()),
            ),
            ("Exe".to_string(), CompatValue::Str(self.exe.clone())),
            (
                "StartDir".to_string(),
                CompatValue::Str(self.start_dir.clone()),
            ),
            ("icon".to_string(), CompatValue::Str(self.icon.clone())),
            (
                "LaunchOptions".to_string(),
                CompatValue::Str(self.launch_options.clone()),
            ),
            ("tags".to_string(), CompatValue::Map(tags_map)),
        ]
    }
}

/// Resolves the Steam assets directory for `app_dir` on `os`.
pub fn assets_dir_for(os: CompatOs, app_dir: &Path) -> PathBuf {
    match os {
        CompatOs::Macos => app_dir.join("Contents").join("Resources").join("assets"),
        CompatOs::Linux | CompatOs::Windows | CompatOs::Android => app_dir.join("assets"),
    }
}

/// Resolves the Steam assets directory for `app_dir` on the current host OS.
pub fn assets_dir(app_dir: &Path) -> PathBuf {
    assets_dir_for(CompatOs::current().unwrap_or(CompatOs::Linux), app_dir)
}

/// Builds a default [`CompatShortcut`] pointing at `launcher_exe` on `os`.
pub fn launcher_shortcut_for(
    os: CompatOs,
    app_name: &str,
    launcher_exe: &Path,
    icon_path: Option<&Path>,
) -> CompatShortcut {
    let exe = format!("\"{}\"", launcher_exe.display());
    let start_dir = launcher_exe
        .parent()
        .map(|p| format!("\"{}\"", p.display()))
        .unwrap_or_else(|| "\"\"".to_string());
    let icon = icon_path
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let launch_options = match os {
        CompatOs::Linux | CompatOs::Macos | CompatOs::Windows | CompatOs::Android => String::new(),
    };
    CompatShortcut {
        app_name: app_name.to_string(),
        exe,
        start_dir,
        icon,
        launch_options,
        tags: Vec::new(),
    }
}

/// Extracts the `"shortcuts"` map list from a parsed root VDF map.
fn get_shortcuts_list(entries: &[(String, CompatValue)]) -> Vec<(String, CompatValue)> {
    for (k, v) in entries {
        if k.eq_ignore_ascii_case("shortcuts") {
            if let CompatValue::Map(list) = v {
                return list.clone();
            }
        }
    }
    Vec::new()
}

/// Returns `true` if a shortcut entry map matches `app_name` or `exe`.
fn entry_matches(entry: &[(String, CompatValue)], app_name: &str, exe: &str) -> bool {
    let mut name_match = false;
    let mut exe_match = false;
    for (k, v) in entry {
        if let CompatValue::Str(s) = v {
            if k.eq_ignore_ascii_case("AppName") && s == app_name {
                name_match = true;
            }
            if k.eq_ignore_ascii_case("Exe") && s == exe {
                exe_match = true;
            }
        }
    }
    name_match || exe_match
}

/// Replaces any matching shortcut entry in `entries` with `shortcut`, or appends it.
pub fn upsert_replacing(
    entries: &[(String, CompatValue)],
    shortcut: &CompatShortcut,
) -> Vec<(String, CompatValue)> {
    let existing = get_shortcuts_list(entries);
    let mut kept: Vec<CompatValue> = Vec::new();
    for (_, val) in existing {
        if let CompatValue::Map(map) = val {
            if entry_matches(&map, &shortcut.app_name, &shortcut.exe) {
                continue;
            }
            kept.push(CompatValue::Map(map));
        }
    }
    kept.push(CompatValue::Map(shortcut.to_vdf_map()));
    let reindexed: Vec<(String, CompatValue)> = kept
        .into_iter()
        .enumerate()
        .map(|(i, v)| (i.to_string(), v))
        .collect();
    vec![("shortcuts".to_string(), CompatValue::Map(reindexed))]
}

/// Enumerates numeric, non-`"0"` Steam userdata directories inside `userdata_dir`.
fn numeric_user_dirs(userdata_dir: &Path) -> Result<Vec<PathBuf>, VdfCompatError> {
    let mut out = Vec::new();
    let entries = fs::read_dir(userdata_dir).map_err(|e| io_err("read_userdata", e))?;
    for entry in entries {
        let entry = entry.map_err(|e| io_err("userdata_entry", e))?;
        let ft = entry.file_type().map_err(|e| io_err("userdata_ft", e))?;
        if !ft.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let Some(s) = name.to_str() else {
            continue;
        };
        if s == "0" || s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        out.push(entry.path());
    }
    out.sort();
    Ok(out)
}

/// Writes `shortcut` into every numeric non-`"0"` user's `config/shortcuts.vdf`.
///
/// Validates all existing files and serializes every updated payload **before**
/// writing any file (rollback-safe on NUL or parse errors). Omits `.bak` when a
/// prior `shortcuts.vdf` existed with `0` bytes. Writes atomically via `.tmp`.
pub fn write_shortcut_compat(
    userdata_dir: &Path,
    shortcut: &CompatShortcut,
    check_running: bool,
) -> Result<usize, VdfCompatError> {
    if check_running && steam_running() {
        return Err(VdfCompatError::SteamRunning);
    }

    let users = numeric_user_dirs(userdata_dir)?;
    let mut staged: Vec<(PathBuf, Vec<u8>, Vec<u8>)> = Vec::with_capacity(users.len());

    // Phase 1: read, merge, and serialize ALL users before modifying disk.
    const MAX_VDF_BYTES: usize = 16 * 1024 * 1024;
    for user_dir in &users {
        let vdf_path = user_dir.join("config").join("shortcuts.vdf");
        let existing_bytes = match crate::fs_util::open_regular_file(&vdf_path) {
            Ok(file) => {
                use std::io::Read;
                let mut buf = Vec::new();
                file.take(MAX_VDF_BYTES as u64 + 1)
                    .read_to_end(&mut buf)
                    .map_err(|e| io_err("read_shortcuts", e))?;
                if buf.len() > MAX_VDF_BYTES {
                    return Err(VdfCompatError::Malformed("shortcuts.vdf exceeds 16 MiB"));
                }
                buf
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(io_err("read_shortcuts", e)),
        };
        let parsed = vdf_read(&existing_bytes)?;
        let updated = upsert_replacing(&parsed, shortcut);
        let serialized = vdf_write(&updated)?;
        staged.push((vdf_path, existing_bytes, serialized));
    }

    // Phase 2: write backups (only for non-empty priors) and atomic staged commits.
    for (vdf_path, prior_bytes, bytes) in &staged {
        if let Some(parent) = vdf_path.parent() {
            crate::fs_util::ensure_real_dir(parent).map_err(|e| io_err("create_config_dir", e))?;
        }
        if !prior_bytes.is_empty() {
            let bak = PathBuf::from(format!("{}.bak", vdf_path.to_string_lossy()));
            crate::fs_util::stage_and_commit(&bak, "shortcuts-bak", |f| f.write_all(prior_bytes))
                .map_err(|e| io_err("backup_shortcuts", e))?;
        }
        crate::fs_util::stage_and_commit(vdf_path, "shortcuts-vdf", |f| f.write_all(bytes))
            .map_err(|e| io_err("write_shortcuts", e))?;
    }

    Ok(staged.len())
}

/// Returns `true` if any numeric non-`"0"` user under `userdata_dir` already has
/// a shortcut matching `app_name` or `exe`.
pub fn steam_has_shortcut(userdata_dir: &Path, app_name: &str, exe: &str) -> bool {
    let Ok(users) = numeric_user_dirs(userdata_dir) else {
        return false;
    };
    for user_dir in users {
        let vdf_path = user_dir.join("config").join("shortcuts.vdf");
        let Ok(bytes) = fs::read(&vdf_path) else {
            continue;
        };
        let Ok(parsed) = vdf_read(&bytes) else {
            continue;
        };
        for (_, val) in get_shortcuts_list(&parsed) {
            if let CompatValue::Map(map) = val {
                if entry_matches(&map, app_name, exe) {
                    return true;
                }
            }
        }
    }
    false
}
