//! Read-only discovery of the native Steam root and its `userdata` accounts.
//!
//! Nothing here writes. Flatpak Steam is detected and refused, never used.
//!
//! ## Remaining / Implementation Guide (`U10`, `M14`, `M15`, `M16`)
//! - **Implemented today:** Read-only cross-platform Steam root discovery
//!   ([`locate_steam_for_platform`] for [`SteamPlatform::Linux`], [`SteamPlatform::Windows`],
//!   and [`SteamPlatform::Macos`]), Linux native discovery (`~/.steam/steam`,
//!   `~/.local/share/Steam`) with Flatpak refusal, `userdata` enumeration, non-symlink root
//!   validation, and bounded `loginusers.vdf` parsing.
//! - **Remaining Physical Device Gates (`M15`, `M16`):**
//!   1. Live Windows registry (`HKCU\Software\Valve\Steam\SteamPath`) and Steam client
//!      verification on physical Windows hardware (`M15`).
//!   2. Live macOS Steam client verification on physical Apple Silicon / Intel Macs (`M16`).
//! - **Invariants to preserve:** Pure read-only discovery, explicit `override_root`
//!   precedence for hermetic tests, symlink/reparse refusal, bounded reads
//!   (`MAX_LOGINUSERS_BYTES`, `MAX_USERDATA_ENTRIES`), and `M10` path hygiene.

use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
};

use crate::fs_util::{is_link_like, open_regular_file};

/// Upper bound on `loginusers.vdf` bytes read.
pub const MAX_LOGINUSERS_BYTES: usize = 64 * 1024;
/// Upper bound on `userdata` entries examined.
pub const MAX_USERDATA_ENTRIES: usize = 1024;
const MAX_LOGINUSERS_DEPTH: usize = 4;
const MAX_LOGINUSERS_ACCOUNTS: usize = 256;
const STEAM_ID64_BASE: u64 = 76_561_197_960_265_728;
const FLATPAK_APP_ID: &str = "com.valvesoftware.Steam";

/// Target desktop OS for cross-platform Steam installation discovery.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteamPlatform {
    /// Native Linux Steam (`~/.steam/steam`, `~/.local/share/Steam`; Flatpak refused).
    Linux,
    /// Native Windows Steam (`STEAM_PATH` or `Program Files (x86)\Steam`).
    Windows,
    /// Native macOS Steam (`~/Library/Application Support/Steam`).
    Macos,
}

impl SteamPlatform {
    /// Returns the compile-time host desktop platform.
    pub const fn current() -> Self {
        #[cfg(windows)]
        {
            Self::Windows
        }
        #[cfg(target_os = "macos")]
        {
            Self::Macos
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            Self::Linux
        }
    }
}

/// Inputs for root discovery; the caller reads the environment, so tests stay hermetic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamLocateInput {
    pub home: Option<PathBuf>,
    pub override_root: Option<PathBuf>,
}

impl SteamLocateInput {
    /// Creates root-discovery inputs from an optional home directory and explicit root override.
    pub fn new(home: Option<PathBuf>, override_root: Option<PathBuf>) -> Self {
        Self {
            home,
            override_root,
        }
    }
}

/// A located native Steam installation root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamInstall {
    pub root: PathBuf,
}

/// One numeric account directory under `userdata`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SteamUserdata {
    pub id: u32,
    pub config_dir: PathBuf,
}

/// One account from `loginusers.vdf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoginUser {
    pub account_id: u32,
    pub account_name: String,
    pub persona_name: String,
    pub most_recent: bool,
}

#[derive(Debug)]
pub enum LocateError {
    Io(io::Error),
    /// No candidate root exists.
    NotFound,
    /// The explicit override is not a Steam root.
    InvalidRoot(PathBuf),
    /// The root is a Flatpak Steam tree, which is refused.
    FlatpakSteam(PathBuf),
    /// `loginusers.vdf` is oversized or malformed.
    InvalidLoginUsers(&'static str),
}

impl fmt::Display for LocateError {
    /// Formats a human-readable Steam root or `loginusers.vdf` discovery error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "Steam discovery I/O error: {e}"),
            Self::NotFound => write!(f, "no native Steam installation found"),
            Self::InvalidRoot(p) => write!(f, "not a Steam root: {}", p.display()),
            Self::FlatpakSteam(p) => write!(
                f,
                "Flatpak Steam is not supported (found {}); use the native Steam install",
                p.display()
            ),
            Self::InvalidLoginUsers(why) => write!(f, "invalid loginusers.vdf: {why}"),
        }
    }
}

impl std::error::Error for LocateError {
    /// Returns the underlying I/O error for `LocateError::Io`.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for LocateError {
    /// Wraps a standard I/O error in `LocateError::Io`.
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// Returns `true` when `root` itself is a real non-symlink, non-reparse directory.
fn is_real_root_dir(root: &Path) -> bool {
    fs::symlink_metadata(root)
        .map(|m| m.is_dir() && !is_link_like(&m))
        .unwrap_or(false)
}

/// Returns `true` when `<root>/userdata` exists as a real non-symlink directory.
fn has_userdata(root: &Path) -> bool {
    fs::symlink_metadata(root.join("userdata"))
        .map(|m| m.is_dir() && !is_link_like(&m))
        .unwrap_or(false)
}

/// Detects whether `path` contains an `app/com.valvesoftware.Steam` Flatpak component pair.
fn is_flatpak_path(path: &Path) -> bool {
    let mut comps = path.components().map(|c| c.as_os_str());
    while let Some(c) = comps.next() {
        if c == "app" && comps.next().is_some_and(|n| n == FLATPAK_APP_ID) {
            return true;
        }
    }
    false
}

/// Checks both the raw path and its canonicalized target to catch symlinks into Flatpak Steam.
fn flatpak_root(path: &Path) -> bool {
    is_flatpak_path(path) || fs::canonicalize(path).is_ok_and(|c| is_flatpak_path(&c))
}

/// Resolve the native Steam root: override, `~/.steam/steam`, `~/.local/share/Steam`.
/// Flatpak Steam is refused. Read-only.
pub fn locate_steam_root(input: &SteamLocateInput) -> Result<SteamInstall, LocateError> {
    if let Some(root) = &input.override_root {
        if flatpak_root(root) {
            return Err(LocateError::FlatpakSteam(root.clone()));
        }
        if !has_userdata(root) {
            return Err(LocateError::InvalidRoot(root.clone()));
        }
        return Ok(SteamInstall { root: root.clone() });
    }
    let home = input.home.as_ref().ok_or(LocateError::NotFound)?;
    for rel in [".steam/steam", ".local/share/Steam"] {
        let candidate = home.join(rel);
        if flatpak_root(&candidate) {
            return Err(LocateError::FlatpakSteam(candidate));
        }
        if has_userdata(&candidate) {
            return Ok(SteamInstall { root: candidate });
        }
    }
    let flatpak = home
        .join(".var/app")
        .join(FLATPAK_APP_ID)
        .join(".local/share/Steam");
    if has_userdata(&flatpak) {
        return Err(LocateError::FlatpakSteam(flatpak));
    }
    Err(LocateError::NotFound)
}

/// Cross-platform native Steam root discovery for [`SteamPlatform::Linux`],
/// [`SteamPlatform::Windows`], and [`SteamPlatform::Macos`].
///
/// - **Linux:** Preserves exact native Linux discovery (override -> `env_steam_path` ->
///   `~/.steam/steam` -> `~/.local/share/Steam`) while refusing Flatpak Steam.
/// - **Windows:** Checks `override_root` -> `env_steam_path` (`STEAM_PATH`) ->
///   `<base>/Steam` and `<base>/Program Files (x86)/Steam`, requiring both a non-symlink
///   root directory and a real `userdata/` directory.
/// - **macOS:** Checks `override_root` -> `env_steam_path` ->
///   `<home>/Library/Application Support/Steam`, requiring both a non-symlink root
///   directory and a real `userdata/` directory.
pub fn locate_steam_for_platform(
    platform: SteamPlatform,
    override_root: Option<&Path>,
    home_or_program_files: Option<&Path>,
    env_steam_path: Option<&Path>,
) -> Result<SteamInstall, LocateError> {
    match platform {
        SteamPlatform::Linux => {
            if let Some(root) = override_root {
                let input = SteamLocateInput::new(
                    home_or_program_files.map(Path::to_path_buf),
                    Some(root.to_path_buf()),
                );
                return locate_steam_root(&input);
            }
            if let Some(env_root) = env_steam_path.filter(|p| !p.as_os_str().is_empty()) {
                if flatpak_root(env_root) {
                    return Err(LocateError::FlatpakSteam(env_root.to_path_buf()));
                }
                if is_real_root_dir(env_root) && has_userdata(env_root) {
                    return Ok(SteamInstall {
                        root: env_root.to_path_buf(),
                    });
                }
            }
            let input = SteamLocateInput::new(home_or_program_files.map(Path::to_path_buf), None);
            locate_steam_root(&input)
        }
        SteamPlatform::Windows => {
            if let Some(root) = override_root {
                if !is_real_root_dir(root) || !has_userdata(root) {
                    return Err(LocateError::InvalidRoot(root.to_path_buf()));
                }
                return Ok(SteamInstall {
                    root: root.to_path_buf(),
                });
            }
            if let Some(env_root) = env_steam_path.filter(|p| !p.as_os_str().is_empty()) {
                if is_real_root_dir(env_root) && has_userdata(env_root) {
                    return Ok(SteamInstall {
                        root: env_root.to_path_buf(),
                    });
                }
            }
            let base = home_or_program_files.ok_or(LocateError::NotFound)?;
            for candidate in [
                base.join("Steam"),
                base.join("Program Files (x86)").join("Steam"),
            ] {
                if is_real_root_dir(&candidate) && has_userdata(&candidate) {
                    return Ok(SteamInstall { root: candidate });
                }
            }
            Err(LocateError::NotFound)
        }
        SteamPlatform::Macos => {
            if let Some(root) = override_root {
                if !is_real_root_dir(root) || !has_userdata(root) {
                    return Err(LocateError::InvalidRoot(root.to_path_buf()));
                }
                return Ok(SteamInstall {
                    root: root.to_path_buf(),
                });
            }
            if let Some(env_root) = env_steam_path.filter(|p| !p.as_os_str().is_empty()) {
                if is_real_root_dir(env_root) && has_userdata(env_root) {
                    return Ok(SteamInstall {
                        root: env_root.to_path_buf(),
                    });
                }
            }
            let home = home_or_program_files.ok_or(LocateError::NotFound)?;
            let candidate = home
                .join("Library")
                .join("Application Support")
                .join("Steam");
            if is_real_root_dir(&candidate) && has_userdata(&candidate) {
                return Ok(SteamInstall { root: candidate });
            }
            Err(LocateError::NotFound)
        }
    }
}

/// List numeric `userdata/<id>/config` directories (id != 0), sorted by id.
/// Symlinked entries and non-directories are skipped.
pub fn enumerate_userdata(root: &Path) -> Result<Vec<SteamUserdata>, LocateError> {
    let dir = root.join("userdata");
    let meta = fs::symlink_metadata(&dir)?;
    if !meta.is_dir() || is_link_like(&meta) {
        return Err(LocateError::InvalidRoot(root.to_path_buf()));
    }
    let real_dir =
        |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir() && !is_link_like(&m));
    let mut out = Vec::new();
    for (seen, entry) in fs::read_dir(&dir)?.enumerate() {
        if seen >= MAX_USERDATA_ENTRIES {
            break;
        }
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.is_empty() || !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(id) = name.parse::<u32>() else {
            continue;
        };
        if id == 0 {
            continue;
        }
        let path = entry.path();
        let config_dir = path.join("config");
        if real_dir(&path) && real_dir(&config_dir) {
            out.push(SteamUserdata { id, config_dir });
        }
    }
    out.sort_by_key(|u| u.id);
    Ok(out)
}

/// Read and parse `<root>/config/loginusers.vdf` (bounded). `Ok(None)` if absent.
pub fn read_loginusers(root: &Path) -> Result<Option<Vec<LoginUser>>, LocateError> {
    use io::Read;
    let path = root.join("config").join("loginusers.vdf");
    let mut file = match open_regular_file(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    // Bound the read at `MAX_LOGINUSERS_BYTES + 1` so `parse_loginusers` rejects oversized files.
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_LOGINUSERS_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    parse_loginusers(&bytes).map(Some)
}

#[derive(Debug)]
enum Node {
    Str(String),
    Map(Vec<(String, Node)>),
}

#[derive(Debug, PartialEq)]
enum Tok {
    Str(String),
    Open,
    Close,
}

/// Tokenizes Valve KeyValues (text VDF) into quoted strings, `{`, and `}`, skipping `//` comments.
fn tokenize(text: &str) -> Result<Vec<Tok>, LocateError> {
    let bad = LocateError::InvalidLoginUsers;
    let mut toks = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {}
            '{' => toks.push(Tok::Open),
            '}' => toks.push(Tok::Close),
            '/' if chars.peek() == Some(&'/') => {
                for n in chars.by_ref() {
                    if n == '\n' {
                        break;
                    }
                }
            }
            '"' => {
                let mut s = String::new();
                loop {
                    match chars.next() {
                        None => return Err(bad("unterminated string")),
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some('n') => s.push('\n'),
                            Some('t') => s.push('\t'),
                            Some(o @ ('\\' | '"')) => s.push(o),
                            _ => return Err(bad("bad escape")),
                        },
                        Some(o) => s.push(o),
                    }
                }
                toks.push(Tok::Str(s));
            }
            _ => return Err(bad("unexpected character")),
        }
    }
    Ok(toks)
}

/// Recursively parses a KeyValues map up to `MAX_LOGINUSERS_DEPTH` nesting levels.
fn parse_map(
    toks: &[Tok],
    pos: &mut usize,
    depth: usize,
    top: bool,
) -> Result<Vec<(String, Node)>, LocateError> {
    let bad = LocateError::InvalidLoginUsers;
    if depth > MAX_LOGINUSERS_DEPTH {
        return Err(bad("nesting too deep"));
    }
    let mut out = Vec::new();
    loop {
        match toks.get(*pos) {
            None if top => return Ok(out),
            None => return Err(bad("unexpected end")),
            Some(Tok::Close) if !top => {
                *pos += 1;
                return Ok(out);
            }
            Some(Tok::Str(key)) => {
                *pos += 1;
                match toks.get(*pos) {
                    Some(Tok::Str(v)) => {
                        *pos += 1;
                        out.push((key.clone(), Node::Str(v.clone())));
                    }
                    Some(Tok::Open) => {
                        *pos += 1;
                        let m = parse_map(toks, pos, depth + 1, false)?;
                        out.push((key.clone(), Node::Map(m)));
                    }
                    _ => return Err(bad("expected value")),
                }
            }
            _ => return Err(bad("unexpected token")),
        }
    }
}

/// Parse `loginusers.vdf` bytes. Entries whose key is not a valid 64-bit SteamID are skipped.
pub fn parse_loginusers(bytes: &[u8]) -> Result<Vec<LoginUser>, LocateError> {
    if bytes.len() > MAX_LOGINUSERS_BYTES {
        return Err(LocateError::InvalidLoginUsers("file too large"));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| LocateError::InvalidLoginUsers("not valid UTF-8"))?;
    let toks = tokenize(text)?;
    let mut pos = 0;
    let top = parse_map(&toks, &mut pos, 0, true)?;
    let Some((_, Node::Map(users))) = top.iter().find(|(k, _)| k.eq_ignore_ascii_case("users"))
    else {
        return Err(LocateError::InvalidLoginUsers("missing users block"));
    };
    let mut out = Vec::new();
    for (key, node) in users {
        let Node::Map(fields) = node else { continue };
        let Ok(id64) = key.parse::<u64>() else {
            continue;
        };
        // SteamID64 = STEAM_ID64_BASE + 32-bit account ID; skip non-individual or zero IDs.
        let Some(account) = id64
            .checked_sub(STEAM_ID64_BASE)
            .and_then(|a| u32::try_from(a).ok())
            .filter(|a| *a != 0)
        else {
            continue;
        };
        if out.len() >= MAX_LOGINUSERS_ACCOUNTS {
            return Err(LocateError::InvalidLoginUsers("too many accounts"));
        }
        let get = |name: &str| {
            fields
                .iter()
                .find_map(|(k, v)| match v {
                    Node::Str(s) if k.eq_ignore_ascii_case(name) => Some(s.clone()),
                    _ => None,
                })
                .unwrap_or_default()
        };
        out.push(LoginUser {
            account_id: account,
            account_name: get("AccountName"),
            persona_name: get("PersonaName"),
            most_recent: get("MostRecent") == "1",
        });
    }
    Ok(out)
}
