//! Bounded binary Steam `shortcuts.vdf` parsing, serialization, and idempotent upsert.

use crate::fs_util::{
    ensure_real_dir, open_regular_file, reject_parent_traversal, stage_and_commit_synced, sync_dir,
};
use std::{
    collections::{BTreeMap, HashSet},
    fmt, io,
    io::{Read, Write},
    path::{Path, PathBuf},
};

/// Maximum accepted binary `shortcuts.vdf` size in bytes (4 MiB).
pub const MAX_VDF_BYTES: usize = 4 * 1024 * 1024;
/// Maximum number of shortcut entries in a `shortcuts.vdf` file.
pub const MAX_SHORTCUT_ENTRIES: usize = 4096;
/// Maximum number of fields inside any single VDF map.
pub const MAX_MAP_FIELDS: usize = 1024;
/// Maximum nested map depth allowed when parsing binary VDF.
pub const MAX_VDF_DEPTH: usize = 16;
/// Number of newest numbered `shortcuts.vdf` backups kept beside the file;
/// older ones are pruned when a new backup is made.
pub const MAX_BACKUPS: usize = 32;
/// Maximum byte length of a single VDF key or string value.
pub const MAX_STRING_BYTES: usize = 16 * 1024;
/// Maximum byte length of formatted `LaunchOptions`.
pub const MAX_LAUNCH_OPTIONS_BYTES: usize = 8192;
/// High bit forced on non-Steam shortcut 32-bit AppIDs.
pub const SHORTCUT_APPID_HIGH_BIT: u32 = 0x8000_0000;
/// Lower 32-bit shortcut type marker in 64-bit Steam Game IDs.
pub const GAME_ID_NON_STEAM_TYPE: u64 = 0x0200_0000;

const TAG_MAP: u8 = 0x00;
const TAG_STRING: u8 = 0x01;
const TAG_INT32: u8 = 0x02;
const TAG_FLOAT32: u8 = 0x03;
const TAG_POINTER: u8 = 0x04;
const TAG_WIDE_STRING: u8 = 0x05;
const TAG_COLOR: u8 = 0x06;
const TAG_UINT64: u8 = 0x07;
const TAG_END_MAP: u8 = 0x08;
const TAG_INT64: u8 = 0x0A;

const ROOT_KEY: &str = "shortcuts";

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut index = 0usize;
    while index < 256 {
        let mut crc = index as u32;
        let mut bit = 0;
        while bit < 8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[index] = crc;
        index += 1;
    }
    table
};

/// Failure while parsing, validating, serializing, or updating `shortcuts.vdf`.
#[derive(Debug)]
pub enum ShortcutError {
    Io(io::Error),
    TooLarge { what: &'static str, limit: usize },
    Malformed(&'static str),
    UnexpectedEof(&'static str),
    InvalidInput(&'static str),
    DepthExceeded { max_depth: usize },
}

impl fmt::Display for ShortcutError {
    /// Formats a human-readable `shortcuts.vdf` parsing, validation, or I/O error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "shortcuts.vdf I/O error: {error}"),
            Self::TooLarge { what, limit } => {
                write!(f, "shortcuts.vdf {what} exceeds limit of {limit}")
            }
            Self::Malformed(reason) => write!(f, "malformed shortcuts.vdf: {reason}"),
            Self::UnexpectedEof(what) => write!(f, "truncated shortcuts.vdf while reading {what}"),
            Self::InvalidInput(reason) => write!(f, "invalid shortcut input: {reason}"),
            Self::DepthExceeded { max_depth } => {
                write!(f, "shortcuts.vdf nesting exceeds depth {max_depth}")
            }
        }
    }
}

impl std::error::Error for ShortcutError {
    /// Returns the underlying I/O error for `ShortcutError::Io`.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ShortcutError {
    /// Wraps a standard I/O error in `ShortcutError::Io`.
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Computes the standard IEEE CRC-32 checksum used for Steam shortcut AppIDs.
pub fn crc32(bytes: &[u8]) -> u32 {
    update_crc32(0xFFFF_FFFF, bytes) ^ 0xFFFF_FFFF
}

/// Accumulates an unfinalized reflected IEEE 802.3 CRC-32 state over `bytes`.
fn update_crc32(mut crc: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        let index = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[index];
    }
    crc
}

/// Computes Steam's deterministic 32-bit shortcut AppID from the stored `Exe`
/// string and `AppName`.
///
/// Steam hashes the concatenation `Exe + AppName` with IEEE CRC-32 and forces
/// bit 31 (`0x8000_0000`) to place the ID in the non-Steam shortcut space.
pub fn compute_shortcut_appid(exe: &str, app_name: &str) -> u32 {
    let mut crc = 0xFFFF_FFFF;
    crc = update_crc32(crc, exe.as_bytes());
    crc = update_crc32(crc, app_name.as_bytes());
    (crc ^ 0xFFFF_FFFF) | SHORTCUT_APPID_HIGH_BIT
}

/// Computes the 64-bit Steam Game ID (`steam://rungameid/<id>`) from a 32-bit
/// shortcut AppID.
pub fn compute_shortcut_game_id(app_id: u32) -> u64 {
    (u64::from(app_id) << 32) | GAME_ID_NON_STEAM_TYPE
}

/// Structured Game Mode launch configuration formatted safely for `/bin/sh`
/// evaluation by Steam's launch wrapper.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameModeLaunchOptions {
    pub env: BTreeMap<String, String>,
    pub args: Vec<String>,
}

impl GameModeLaunchOptions {
    /// Creates an empty launch-options builder with no environment overrides or CLI arguments.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces an environment variable exported before `%command%`.
    pub fn with_env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    /// Appends a single CLI argument passed to the launched executable.
    pub fn with_arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Formats validated environment variables and CLI arguments into a
    /// Steam `LaunchOptions` string using POSIX single-quoting so shell
    /// metacharacters cannot inject commands.
    pub fn format(&self) -> Result<String, ShortcutError> {
        let mut parts = Vec::new();
        for (key, value) in &self.env {
            validate_env_key(key)?;
            validate_no_controls(
                value,
                "environment value contains control or NUL characters",
            )?;
            parts.push(format!("{key}={}", shell_quote_posix(value)));
        }
        if !self.env.is_empty() {
            parts.push(String::from("%command%"));
        }
        for arg in &self.args {
            validate_no_controls(arg, "launch argument contains control or NUL characters")?;
            parts.push(shell_quote_posix(arg));
        }
        let formatted = parts.join(" ");
        if formatted.len() > MAX_LAUNCH_OPTIONS_BYTES {
            return Err(ShortcutError::TooLarge {
                what: "launch options",
                limit: MAX_LAUNCH_OPTIONS_BYTES,
            });
        }
        Ok(formatted)
    }
}

/// Validates a POSIX environment variable name (`[A-Za-z_][A-Za-z0-9_]*`).
fn validate_env_key(key: &str) -> Result<(), ShortcutError> {
    let mut bytes = key.bytes();
    let Some(first) = bytes.next() else {
        return Err(ShortcutError::InvalidInput(
            "environment variable name must not be empty",
        ));
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return Err(ShortcutError::InvalidInput(
            "environment variable name must start with an ASCII letter or '_'",
        ));
    }
    if !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_') {
        return Err(ShortcutError::InvalidInput(
            "environment variable name must contain only ASCII alphanumerics or '_'",
        ));
    }
    Ok(())
}

/// Rejects NUL bytes and ASCII control characters in launch option values or arguments.
fn validate_no_controls(value: &str, error_message: &'static str) -> Result<(), ShortcutError> {
    if value.bytes().any(|b| b == 0 || b.is_ascii_control()) {
        return Err(ShortcutError::InvalidInput(error_message));
    }
    Ok(())
}

/// Quotes `value` safely for `/bin/sh` using POSIX single-quoting when non-safe bytes appear.
fn shell_quote_posix(value: &str) -> String {
    if !value.is_empty()
        && value.bytes().all(|b| {
            matches!(
                b,
                b'A'..=b'Z'
                    | b'a'..=b'z'
                    | b'0'..=b'9'
                    | b'_'
                    | b'-'
                    | b'.'
                    | b'/'
                    | b':'
                    | b'+'
                    | b','
                    | b'@'
            )
        })
    {
        return value.to_owned();
    }
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            quoted.push_str("'\\''");
        } else {
            quoted.push(ch);
        }
    }
    quoted.push('\'');
    quoted
}

/// Desired non-Steam shortcut entry to register or update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutSpec {
    pub app_name: String,
    pub exe: PathBuf,
    pub start_dir: PathBuf,
    pub icon: Option<PathBuf>,
    pub launch_options: GameModeLaunchOptions,
    pub is_hidden: bool,
    pub allow_desktop_config: bool,
    pub allow_overlay: bool,
    pub open_vr: bool,
    pub tags: Vec<String>,
}

impl ShortcutSpec {
    /// Builds a shortcut specification with Game Mode defaults enabled
    /// (`allow_desktop_config = true`, `allow_overlay = true`).
    pub fn new(
        app_name: impl Into<String>,
        exe: impl Into<PathBuf>,
        start_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            app_name: app_name.into(),
            exe: exe.into(),
            start_dir: start_dir.into(),
            icon: None,
            launch_options: GameModeLaunchOptions::default(),
            is_hidden: false,
            allow_desktop_config: true,
            allow_overlay: true,
            open_vr: false,
            tags: Vec::new(),
        }
    }

    /// Builds a shortcut specification whose `start_dir` defaults to `exe`'s
    /// parent directory.
    pub fn for_executable(app_name: impl Into<String>, exe: impl Into<PathBuf>) -> Self {
        let exe = exe.into();
        let start_dir = exe
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("/"))
            .to_path_buf();
        Self::new(app_name, exe, start_dir)
    }

    /// Computes the deterministic 32-bit Steam AppID this specification produces
    /// after validating `app_name` and `exe`.
    pub fn app_id(&self) -> Result<u32, ShortcutError> {
        validate_vdf_string(&self.app_name, "app name")?;
        if self.app_name.is_empty() {
            return Err(ShortcutError::InvalidInput("app name must not be empty"));
        }
        let quoted_exe = format_quoted_steam_path(&self.exe, "exe")?;
        Ok(compute_shortcut_appid(&quoted_exe, &self.app_name))
    }
}

struct PreparedShortcut {
    app_id: u32,
    app_name: String,
    quoted_exe: String,
    quoted_start_dir: String,
    icon: String,
    launch_options: String,
    is_hidden: u32,
    allow_desktop_config: u32,
    allow_overlay: u32,
    open_vr: u32,
    tags: Vec<String>,
}

impl PreparedShortcut {
    /// Validates every field in `spec` and computes canonical quoted paths and deterministic AppID.
    fn from_spec(spec: &ShortcutSpec) -> Result<Self, ShortcutError> {
        validate_vdf_string(&spec.app_name, "app name")?;
        if spec.app_name.is_empty() {
            return Err(ShortcutError::InvalidInput("app name must not be empty"));
        }
        let quoted_exe = format_quoted_steam_path(&spec.exe, "exe")?;
        let quoted_start_dir = format_quoted_steam_path(&spec.start_dir, "start_dir")?;
        let icon = match &spec.icon {
            Some(path) => validate_steam_path(path, "icon")?.to_owned(),
            None => String::new(),
        };
        let launch_options = spec.launch_options.format()?;
        if spec.tags.len() > MAX_MAP_FIELDS {
            return Err(ShortcutError::TooLarge {
                what: "tags count",
                limit: MAX_MAP_FIELDS,
            });
        }
        for tag in &spec.tags {
            validate_vdf_string(tag, "tag")?;
            if tag.is_empty() {
                return Err(ShortcutError::InvalidInput("tag must not be empty"));
            }
        }
        let app_id = compute_shortcut_appid(&quoted_exe, &spec.app_name);
        Ok(Self {
            app_id,
            app_name: spec.app_name.clone(),
            quoted_exe,
            quoted_start_dir,
            icon,
            launch_options,
            is_hidden: u32::from(spec.is_hidden),
            allow_desktop_config: u32::from(spec.allow_desktop_config),
            allow_overlay: u32::from(spec.allow_overlay),
            open_vr: u32::from(spec.open_vr),
            tags: spec.tags.clone(),
        })
    }

    /// Serializes `self.tags` into the binary VDF `"tags"` map (`"0"`, `"1"`, ...).
    fn tags_value(&self) -> VdfValue {
        let fields = self
            .tags
            .iter()
            .enumerate()
            .map(|(index, tag)| VdfField {
                key: index.to_string(),
                value: VdfValue::String(tag.clone()),
            })
            .collect();
        VdfValue::Map(fields)
    }

    /// Builds the full canonical `ShortcutEntry` field list for a newly inserted shortcut.
    fn to_new_fields(&self) -> Vec<VdfField> {
        vec![
            VdfField::int32("appid", self.app_id),
            VdfField::string("AppName", &self.app_name),
            VdfField::string("Exe", &self.quoted_exe),
            VdfField::string("StartDir", &self.quoted_start_dir),
            VdfField::string("icon", &self.icon),
            VdfField::string("ShortcutPath", ""),
            VdfField::string("LaunchOptions", &self.launch_options),
            VdfField::int32("IsHidden", self.is_hidden),
            VdfField::int32("AllowDesktopConfig", self.allow_desktop_config),
            VdfField::int32("AllowOverlay", self.allow_overlay),
            VdfField::int32("OpenVR", self.open_vr),
            VdfField::int32("Devkit", 0),
            VdfField::string("DevkitGameID", ""),
            VdfField::int32("DevkitOverrideAppID", 0),
            VdfField::int32("LastPlayTime", 0),
            VdfField::string("FlatpakAppID", ""),
            VdfField {
                key: String::from("tags"),
                value: self.tags_value(),
            },
        ]
    }
}

/// Validates that a VDF string value is within `MAX_STRING_BYTES` and free of NUL/control bytes.
fn validate_vdf_string(value: &str, label: &'static str) -> Result<(), ShortcutError> {
    if value.len() > MAX_STRING_BYTES {
        return Err(ShortcutError::TooLarge {
            what: label,
            limit: MAX_STRING_BYTES,
        });
    }
    if value.bytes().any(|b| b == 0 || b.is_ascii_control()) {
        return Err(ShortcutError::InvalidInput(
            "VDF string must not contain NUL or control characters",
        ));
    }
    Ok(())
}

/// Returns `true` when `text` is a Windows drive-letter absolute path (`C:\...` or `C:/...`).
fn is_windows_drive_absolute(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
}

/// Validates an absolute UTF-8 filesystem path for Steam VDF fields, rejecting `..`,
/// NUL/control characters, quotes, and shell expansion characters.
/// Accepts Unix (`/path`) and Windows drive-letter (`C:\path`) absolute paths.
fn validate_steam_path<'a>(path: &'a Path, label: &'static str) -> Result<&'a str, ShortcutError> {
    reject_parent_traversal(path)
        .map_err(|_| ShortcutError::InvalidInput("path must be non-empty and without `..`"))?;
    let text = path
        .to_str()
        .ok_or(ShortcutError::InvalidInput("path must be valid UTF-8"))?;
    let is_unix_abs = text.starts_with('/');
    let is_win_abs = is_windows_drive_absolute(text);
    if !is_unix_abs && !is_win_abs {
        return Err(ShortcutError::InvalidInput("path must be absolute"));
    }
    if text.len() > MAX_STRING_BYTES {
        return Err(ShortcutError::TooLarge {
            what: label,
            limit: MAX_STRING_BYTES,
        });
    }
    if text.bytes().any(|b| {
        b == 0
            || b.is_ascii_control()
            || matches!(b, b'"' | b'$' | b'`' | b'%')
            || (!is_win_abs && b == b'\\')
    }) {
        return Err(ShortcutError::InvalidInput(
            "path contains disallowed control, quote, or shell characters",
        ));
    }
    Ok(text)
}

/// Validates `path` and wraps it in double quotes as expected by Steam `Exe` and `StartDir`.
fn format_quoted_steam_path(path: &Path, label: &'static str) -> Result<String, ShortcutError> {
    let clean = validate_steam_path(path, label)?;
    Ok(format!("\"{clean}\""))
}

/// Lossless representation of a binary VDF value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VdfValue {
    Map(Vec<VdfField>),
    String(String),
    Int32(u32),
    Float32([u8; 4]),
    Pointer([u8; 4]),
    WideString(Vec<u8>),
    Color([u8; 4]),
    Uint64([u8; 8]),
    Int64([u8; 8]),
}

/// Single key/value pair inside a binary VDF map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VdfField {
    pub key: String,
    pub value: VdfValue,
}

impl VdfField {
    /// Constructs a string-typed `VdfField`.
    fn string(key: &str, value: &str) -> Self {
        Self {
            key: key.to_owned(),
            value: VdfValue::String(value.to_owned()),
        }
    }

    /// Constructs a 32-bit integer `VdfField`.
    fn int32(key: &str, value: u32) -> Self {
        Self {
            key: key.to_owned(),
            value: VdfValue::Int32(value),
        }
    }
}

/// One shortcut record inside the `"shortcuts"` map.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutEntry {
    pub index: String,
    pub fields: Vec<VdfField>,
}

impl ShortcutEntry {
    /// Finds the index of `key` using ASCII case-insensitive matching as Steam VDF does.
    fn find_field_index(&self, key: &str) -> Option<usize> {
        self.fields
            .iter()
            .position(|field| field.key.eq_ignore_ascii_case(key))
    }

    /// Returns the string value for `key` if present and typed as `VdfValue::String`.
    fn get_str(&self, key: &str) -> Option<&str> {
        self.find_field_index(key)
            .and_then(|idx| match &self.fields[idx].value {
                VdfValue::String(s) => Some(s.as_str()),
                _ => None,
            })
    }

    /// Returns the `u32` value for `key` if present and typed as `VdfValue::Int32`.
    fn get_u32(&self, key: &str) -> Option<u32> {
        self.find_field_index(key)
            .and_then(|idx| match &self.fields[idx].value {
                VdfValue::Int32(v) => Some(*v),
                _ => None,
            })
    }

    /// Matches an existing entry either by computed 32-bit `appid` or by `(AppName, Exe)`.
    fn matches(&self, prepared: &PreparedShortcut) -> bool {
        if self.get_u32("appid") == Some(prepared.app_id) {
            return true;
        }
        self.get_str("AppName") == Some(prepared.app_name.as_str())
            && self.get_str("Exe") == Some(prepared.quoted_exe.as_str())
    }

    /// Updates an existing field in place or inserts it before `"tags"` to preserve layout.
    fn set_or_insert(&mut self, canonical_key: &str, value: VdfValue) {
        if let Some(idx) = self.find_field_index(canonical_key) {
            self.fields[idx].value = value;
        } else {
            let insert_at = self.find_field_index("tags").unwrap_or(self.fields.len());
            self.fields.insert(
                insert_at,
                VdfField {
                    key: canonical_key.to_owned(),
                    value,
                },
            );
        }
    }

    /// Inserts `canonical_key` with `value` only if the entry does not already carry that key.
    fn ensure_default(&mut self, canonical_key: &str, value: VdfValue) {
        if self.find_field_index(canonical_key).is_none() {
            self.set_or_insert(canonical_key, value);
        }
    }

    /// Applies `prepared` fields onto this entry while preserving unknown/custom fields.
    fn apply(&mut self, prepared: &PreparedShortcut) {
        self.set_or_insert("appid", VdfValue::Int32(prepared.app_id));
        self.set_or_insert("AppName", VdfValue::String(prepared.app_name.clone()));
        self.set_or_insert("Exe", VdfValue::String(prepared.quoted_exe.clone()));
        self.set_or_insert(
            "StartDir",
            VdfValue::String(prepared.quoted_start_dir.clone()),
        );
        self.set_or_insert("icon", VdfValue::String(prepared.icon.clone()));
        self.ensure_default("ShortcutPath", VdfValue::String(String::new()));
        self.set_or_insert(
            "LaunchOptions",
            VdfValue::String(prepared.launch_options.clone()),
        );
        self.set_or_insert("IsHidden", VdfValue::Int32(prepared.is_hidden));
        self.set_or_insert(
            "AllowDesktopConfig",
            VdfValue::Int32(prepared.allow_desktop_config),
        );
        self.set_or_insert("AllowOverlay", VdfValue::Int32(prepared.allow_overlay));
        self.set_or_insert("OpenVR", VdfValue::Int32(prepared.open_vr));
        self.ensure_default("Devkit", VdfValue::Int32(0));
        self.ensure_default("DevkitGameID", VdfValue::String(String::new()));
        self.ensure_default("DevkitOverrideAppID", VdfValue::Int32(0));
        self.ensure_default("LastPlayTime", VdfValue::Int32(0));
        self.ensure_default("FlatpakAppID", VdfValue::String(String::new()));
        self.set_or_insert("tags", prepared.tags_value());
    }
}

/// Parsed binary `shortcuts.vdf` document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutsVdf {
    pub entries: Vec<ShortcutEntry>,
}

/// Outcome of an idempotent shortcut registration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpsertAction {
    Inserted,
    Updated,
    Unchanged,
}

/// Result returned by [`upsert_shortcut`] and [`ShortcutsVdf::upsert`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpsertOutcome {
    pub app_id: u32,
    pub game_id: u64,
    pub index: String,
    pub action: UpsertAction,
    /// Pre-write backup of `shortcuts.vdf`, set when an existing file was replaced.
    pub backup: Option<PathBuf>,
    /// True when the file was replaced but the directory fsync afterwards failed.
    pub sync_failed: bool,
}

/// Result returned by [`remove_shortcut`] and [`ShortcutsVdf::remove`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoveOutcome {
    pub app_id: u32,
    pub game_id: u64,
    /// Number of entries removed; zero means nothing matched and nothing was written.
    pub removed: usize,
    /// Pre-write backup of `shortcuts.vdf`, set when the file was replaced.
    pub backup: Option<PathBuf>,
    /// True when the file was replaced but the directory fsync afterwards failed.
    pub sync_failed: bool,
}

impl ShortcutsVdf {
    /// Creates an empty `shortcuts.vdf` document (`\x00shortcuts\x00\x08\x08`).
    pub fn empty() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Parses and strictly validates a binary `shortcuts.vdf` byte slice.
    pub fn parse(bytes: &[u8]) -> Result<Self, ShortcutError> {
        if bytes.len() > MAX_VDF_BYTES {
            return Err(ShortcutError::TooLarge {
                what: "input",
                limit: MAX_VDF_BYTES,
            });
        }
        if bytes.is_empty() {
            return Err(ShortcutError::UnexpectedEof("root header"));
        }
        let mut cursor = VdfReader::new(bytes);
        let root_tag = cursor.read_byte("root map tag")?;
        if root_tag != TAG_MAP {
            return Err(ShortcutError::Malformed("root entry must be a map"));
        }
        let root_key = cursor.read_cstr("root map key")?;
        if root_key != ROOT_KEY {
            return Err(ShortcutError::Malformed("root key must be 'shortcuts'"));
        }

        let entries = cursor.read_shortcuts_map()?;
        let root_end = cursor.read_byte("root end marker")?;
        if root_end != TAG_END_MAP {
            return Err(ShortcutError::Malformed(
                "expected end-of-map marker after shortcuts",
            ));
        }
        if !cursor.is_eof() {
            return Err(ShortcutError::Malformed("trailing bytes after VDF root"));
        }
        Ok(Self { entries })
    }

    /// Serializes this document back into Steam binary VDF bytes, preserving all
    /// entry order, field order, and field types verbatim.
    pub fn to_bytes(&self) -> Result<Vec<u8>, ShortcutError> {
        if self.entries.len() > MAX_SHORTCUT_ENTRIES {
            return Err(ShortcutError::TooLarge {
                what: "shortcut entries",
                limit: MAX_SHORTCUT_ENTRIES,
            });
        }
        let mut out = Vec::with_capacity(256);
        out.push(TAG_MAP);
        write_cstr(&mut out, ROOT_KEY)?;

        let mut seen_indices = HashSet::with_capacity(self.entries.len());
        for entry in &self.entries {
            if !seen_indices.insert(entry.index.as_str()) {
                return Err(ShortcutError::Malformed("duplicate shortcut index key"));
            }
            out.push(TAG_MAP);
            write_cstr(&mut out, &entry.index)?;
            write_map_fields(&mut out, &entry.fields, 2)?;
            out.push(TAG_END_MAP);
        }

        out.push(TAG_END_MAP);
        out.push(TAG_END_MAP);

        if out.len() > MAX_VDF_BYTES {
            return Err(ShortcutError::TooLarge {
                what: "serialized output",
                limit: MAX_VDF_BYTES,
            });
        }
        Ok(out)
    }

    /// Reads and parses a `shortcuts.vdf` file with regular-file and size guards.
    pub fn read_file(path: impl AsRef<Path>) -> Result<Self, ShortcutError> {
        let path = path.as_ref();
        reject_parent_traversal(path)
            .map_err(|_| ShortcutError::InvalidInput("shortcuts.vdf path must not use `..`"))?;
        let file = open_regular_file(path)?;
        let mut bytes = Vec::new();
        file.take((MAX_VDF_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        Self::parse(&bytes)
    }

    /// Atomically writes this document to `path` via a sibling staging file and rename.
    ///
    /// An existing file is backed up first (see [`backup_shortcuts_vdf`]); use
    /// [`upsert_shortcut`] or [`remove_shortcut`] to also get the backup path.
    pub fn write_atomic(&self, path: impl AsRef<Path>) -> Result<(), ShortcutError> {
        // A failed directory fsync after the rename is not an error here: the
        // file was replaced. `upsert_shortcut` and `remove_shortcut` report it.
        let path = path.as_ref();
        reject_parent_traversal(path)
            .map_err(|_| ShortcutError::InvalidInput("shortcuts.vdf path must not use `..`"))?;
        // Encode before backing up so a document that cannot be written leaves
        // the backup set alone; prune only once the write has committed.
        self.to_bytes()?;
        let backup = make_backup(path)?;
        let _ = self.write_atomic_with(path, sync_dir)?;
        prune_after(path, backup.as_deref());
        Ok(())
    }

    /// Like [`Self::write_atomic`], but a failed directory fsync after the rename
    /// is returned separately: the outer error means the file was not replaced.
    /// Does not back anything up: callers that replace an existing file do that.
    fn write_atomic_with(
        &self,
        path: &Path,
        sync: fn(&Path) -> io::Result<()>,
    ) -> Result<io::Result<()>, ShortcutError> {
        reject_parent_traversal(path)
            .map_err(|_| ShortcutError::InvalidInput("shortcuts.vdf path must not use `..`"))?;
        let encoded = self.to_bytes()?;
        Ok(stage_and_commit_synced(
            path,
            "oot-shortcuts",
            |file| file.write_all(&encoded),
            sync,
        )?)
    }

    /// Removes every shortcut matching `spec` (by AppID, or by name and
    /// executable), leaving all other entries and their index keys untouched.
    pub fn remove(&mut self, spec: &ShortcutSpec) -> Result<RemoveOutcome, ShortcutError> {
        let prepared = PreparedShortcut::from_spec(spec)?;
        let before = self.entries.len();
        self.entries.retain(|entry| !entry.matches(&prepared));
        Ok(RemoveOutcome {
            app_id: prepared.app_id,
            game_id: compute_shortcut_game_id(prepared.app_id),
            removed: before - self.entries.len(),
            backup: None,
            sync_failed: false,
        })
    }

    /// Inserts or updates the shortcut matching `spec`, leaving all unrelated
    /// entries untouched.
    pub fn upsert(&mut self, spec: &ShortcutSpec) -> Result<UpsertOutcome, ShortcutError> {
        let prepared = PreparedShortcut::from_spec(spec)?;
        let app_id = prepared.app_id;
        let game_id = compute_shortcut_game_id(app_id);

        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|entry| entry.matches(&prepared))
        {
            let before = existing.clone();
            existing.apply(&prepared);
            let action = if *existing == before {
                UpsertAction::Unchanged
            } else {
                UpsertAction::Updated
            };
            return Ok(UpsertOutcome {
                app_id,
                game_id,
                index: existing.index.clone(),
                action,
                backup: None,
                sync_failed: false,
            });
        }

        if self.entries.len() >= MAX_SHORTCUT_ENTRIES {
            return Err(ShortcutError::TooLarge {
                what: "shortcut entries",
                limit: MAX_SHORTCUT_ENTRIES,
            });
        }

        let index = self.next_index();
        self.entries.push(ShortcutEntry {
            index: index.clone(),
            fields: prepared.to_new_fields(),
        });

        Ok(UpsertOutcome {
            app_id,
            game_id,
            index,
            action: UpsertAction::Inserted,
            backup: None,
            sync_failed: false,
        })
    }

    /// Picks the next unused numeric string index (`"0"`, `"1"`, ...) above existing indices.
    fn next_index(&self) -> String {
        let max_numeric = self
            .entries
            .iter()
            .filter_map(|entry| entry.index.parse::<usize>().ok())
            .max();
        let mut candidate = match max_numeric {
            Some(max_idx) => max_idx.saturating_add(1).max(self.entries.len()),
            None => self.entries.len(),
        };
        while self
            .entries
            .iter()
            .any(|entry| entry.index == candidate.to_string())
        {
            candidate = candidate.saturating_add(1);
        }
        candidate.to_string()
    }
}

/// Idempotently registers or updates a non-Steam shortcut in `vdf_path`.
///
/// Missing files are initialized as an empty `shortcuts.vdf`. Existing unrelated
/// entries are preserved verbatim, and updates are staged and renamed atomically.
///
/// An existing file is backed up first and the backup path is returned in
/// [`UpsertOutcome::backup`] so the caller can roll back with
/// [`restore_shortcuts_vdf`].
pub fn upsert_shortcut(
    vdf_path: impl AsRef<Path>,
    spec: &ShortcutSpec,
) -> Result<UpsertOutcome, ShortcutError> {
    upsert_shortcut_with(vdf_path.as_ref(), spec, sync_dir)
}

/// Inner [`upsert_shortcut`] implementation with injectable directory sync for testing.
fn upsert_shortcut_with(
    vdf_path: &Path,
    spec: &ShortcutSpec,
    sync: fn(&Path) -> io::Result<()>,
) -> Result<UpsertOutcome, ShortcutError> {
    reject_parent_traversal(vdf_path)
        .map_err(|_| ShortcutError::InvalidInput("shortcuts.vdf path must not use `..`"))?;
    let _ = PreparedShortcut::from_spec(spec)?;

    let mut vdf = match ShortcutsVdf::read_file(vdf_path) {
        Ok(vdf) => vdf,
        Err(ShortcutError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            ShortcutsVdf::empty()
        }
        Err(error) => return Err(error),
    };

    let mut outcome = vdf.upsert(spec)?;
    if outcome.action != UpsertAction::Unchanged || !vdf_path.exists() {
        outcome.backup = make_backup(vdf_path)?;
        outcome.sync_failed = vdf.write_atomic_with(vdf_path, sync)?.is_err();
        prune_after(vdf_path, outcome.backup.as_deref());
    }
    Ok(outcome)
}

/// Removes the shortcut matching `spec` from `vdf_path`, preserving every other
/// entry.
///
/// A missing file or a spec that matches nothing is a no-op: nothing is created,
/// rewritten or backed up. Otherwise the current file is backed up first (see
/// [`backup_shortcuts_vdf`]) and the result replaces it atomically.
pub fn remove_shortcut(
    vdf_path: impl AsRef<Path>,
    spec: &ShortcutSpec,
) -> Result<RemoveOutcome, ShortcutError> {
    remove_shortcut_with(vdf_path.as_ref(), spec, sync_dir)
}

/// Inner [`remove_shortcut`] implementation with injectable directory sync for testing.
fn remove_shortcut_with(
    vdf_path: &Path,
    spec: &ShortcutSpec,
    sync: fn(&Path) -> io::Result<()>,
) -> Result<RemoveOutcome, ShortcutError> {
    reject_parent_traversal(vdf_path)
        .map_err(|_| ShortcutError::InvalidInput("shortcuts.vdf path must not use `..`"))?;
    let mut vdf = match ShortcutsVdf::read_file(vdf_path) {
        Ok(vdf) => vdf,
        Err(ShortcutError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            ShortcutsVdf::empty()
        }
        Err(error) => return Err(error),
    };
    let mut outcome = vdf.remove(spec)?;
    if outcome.removed > 0 {
        outcome.backup = make_backup(vdf_path)?;
        outcome.sync_failed = vdf.write_atomic_with(vdf_path, sync)?.is_err();
        prune_after(vdf_path, outcome.backup.as_deref());
    }
    Ok(outcome)
}

/// Opens a regular file, retrying up to 5 times (10 ms apart) on Unix `ETXTBSY` (errno 26).
fn open_regular_file_with_retry(path: &Path) -> Result<std::fs::File, ShortcutError> {
    #[cfg(unix)]
    {
        use std::time::Duration;
        for attempt in 0..5 {
            match open_regular_file(path) {
                Ok(file) => return Ok(file),
                Err(err) if err.raw_os_error() == Some(26) && attempt < 4 => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(err) => return Err(err.into()),
            }
        }
    }
    Ok(open_regular_file(path)?)
}

/// Reads a regular VDF file up to `MAX_VDF_BYTES`, rejecting symlinks and oversized files.
fn read_vdf_bytes(path: &Path) -> Result<Vec<u8>, ShortcutError> {
    let file = open_regular_file_with_retry(path)?;
    let mut bytes = Vec::new();
    file.take((MAX_VDF_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_VDF_BYTES {
        return Err(ShortcutError::TooLarge {
            what: "input",
            limit: MAX_VDF_BYTES,
        });
    }
    Ok(bytes)
}

/// Copies an existing `shortcuts.vdf` to a new sibling `<name>.oot-backup.<n>`.
///
/// Returns `None` when the file does not exist or is empty (`0` bytes). Each call claims a number above
/// every existing backup with an exclusive create, so a backup is never
/// overwritten or reused, even by a concurrent run. The copy keeps the
/// original's mode. Only the newest [`MAX_BACKUPS`] backups are kept; older
/// ones are pruned after the new one is safely on disk. If the numbers run out
/// (a file named with the highest `u32` already exists) the call fails with
/// [`ShortcutError::TooLarge`] rather than reusing a slot.
pub fn backup_shortcuts_vdf(path: impl AsRef<Path>) -> Result<Option<PathBuf>, ShortcutError> {
    let path = path.as_ref();
    let made = make_backup(path)?;
    prune_after(path, made.as_deref());
    Ok(made)
}

/// Prunes old backups of `path`; does nothing when no backup was made.
fn prune_after(path: &Path, made: Option<&Path>) {
    let (Some(made), Some(name)) = (made, path.file_name()) else {
        return;
    };
    if let Some(parent) = made.parent() {
        prune_backups(parent, &name.to_string_lossy(), made);
    }
}

/// Makes the numbered backup without pruning, so callers prune only once their
/// own write has committed and no backup they might still need is lost.
fn make_backup(path: &Path) -> Result<Option<PathBuf>, ShortcutError> {
    reject_parent_traversal(path)
        .map_err(|_| ShortcutError::InvalidInput("shortcuts.vdf path must not use `..`"))?;
    let bytes = match read_vdf_bytes(path) {
        Ok(bytes) => bytes,
        Err(ShortcutError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(None)
        }
        Err(error) => return Err(error),
    };
    if bytes.is_empty() {
        return Ok(None);
    }
    let name = path
        .file_name()
        .ok_or(ShortcutError::InvalidInput(
            "shortcuts.vdf path has no file name",
        ))?
        .to_string_lossy()
        .into_owned();
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    ensure_real_dir(parent)?;
    let permissions = std::fs::metadata(path)?.permissions();

    let mut number = existing_backups(parent, &name)
        .last()
        .map_or(Some(0), |(last, _)| last.checked_add(1));
    for _ in 0..BACKUP_CLAIM_ATTEMPTS {
        // Numbers only ever grow: wrapping would reuse slots that earlier
        // callers were handed as rollback targets.
        let Some(candidate) = number else { break };
        let backup = parent.join(format!("{name}.oot-backup.{candidate}"));
        match write_new_backup(&backup, &bytes, &permissions) {
            Ok(()) => {
                sync_dir(parent)?;
                return Ok(Some(backup));
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                number = candidate.checked_add(1);
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err(ShortcutError::TooLarge {
        what: "backup number",
        limit: u32::MAX as usize,
    })
}

const BACKUP_CLAIM_ATTEMPTS: usize = 64;

/// Creates `backup` exclusively (never replacing or following anything there).
fn write_new_backup(
    backup: &Path,
    bytes: &[u8],
    permissions: &std::fs::Permissions,
) -> io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(backup)?;
    let result = file
        .write_all(bytes)
        .and_then(|()| file.set_permissions(permissions.clone()))
        .and_then(|()| file.sync_all());
    if let Err(error) = result {
        drop(file);
        let _ = std::fs::remove_file(backup);
        return Err(error);
    }
    Ok(())
}

/// Regular-file backups of `name` in `dir`, sorted by number ascending.
fn existing_backups(dir: &Path, name: &str) -> Vec<(u32, PathBuf)> {
    let prefix = format!("{name}.oot-backup.");
    let mut found = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let file_name = entry.file_name();
            let Some(suffix) = file_name.to_str().and_then(|n| n.strip_prefix(&prefix)) else {
                continue;
            };
            if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let Ok(number) = suffix.parse::<u32>() else {
                continue;
            };
            if entry.file_type().is_ok_and(|kind| kind.is_file()) {
                found.push((number, entry.path()));
            }
        }
    }
    found.sort();
    found
}

/// Best-effort removal of the lowest-numbered backups beyond [`MAX_BACKUPS`].
/// `keep` (the backup just made) is never removed.
fn prune_backups(dir: &Path, name: &str, keep: &Path) {
    let backups = existing_backups(dir, name);
    let excess = backups.len().saturating_sub(MAX_BACKUPS);
    for (_, old) in backups.into_iter().filter(|(_, p)| p != keep).take(excess) {
        let _ = std::fs::remove_file(old);
    }
}

/// Result returned by [`restore_shortcuts_vdf`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreOutcome {
    /// Backup of the file the restore replaced, `None` when there was none.
    pub previous: Option<PathBuf>,
    /// True when the file was replaced but the directory fsync afterwards failed.
    pub sync_failed: bool,
}

/// Restores `path` from a backup made by [`backup_shortcuts_vdf`].
///
/// The backup must parse as a valid `shortcuts.vdf`; otherwise `path` is left
/// untouched. A restore is a replace, so the current file is backed up first
/// (`previous`, `None` when there was no current file); then the backup bytes
/// are written back verbatim and replace the file atomically. A failed
/// directory fsync after the rename is reported as `sync_failed` so `previous`
/// is not lost.
pub fn restore_shortcuts_vdf(
    path: impl AsRef<Path>,
    backup: impl AsRef<Path>,
) -> Result<RestoreOutcome, ShortcutError> {
    restore_shortcuts_vdf_with(path.as_ref(), backup.as_ref(), sync_dir, commit_bytes)
}

type Commit = fn(&Path, &[u8], fn(&Path) -> io::Result<()>) -> io::Result<io::Result<()>>;

/// Stages and atomically commits raw VDF `bytes` to `path` via `stage_and_commit_synced`.
fn commit_bytes(
    path: &Path,
    bytes: &[u8],
    sync: fn(&Path) -> io::Result<()>,
) -> io::Result<io::Result<()>> {
    stage_and_commit_synced(path, "oot-shortcuts", |file| file.write_all(bytes), sync)
}

/// Inner [`restore_shortcuts_vdf`] implementation with injectable sync and commit hooks.
fn restore_shortcuts_vdf_with(
    path: &Path,
    backup: &Path,
    sync: fn(&Path) -> io::Result<()>,
    commit: Commit,
) -> Result<RestoreOutcome, ShortcutError> {
    reject_parent_traversal(path)
        .map_err(|_| ShortcutError::InvalidInput("shortcuts.vdf path must not use `..`"))?;
    reject_parent_traversal(backup)
        .map_err(|_| ShortcutError::InvalidInput("backup path must not use `..`"))?;
    let bytes = read_vdf_bytes(backup)?;
    ShortcutsVdf::parse(&bytes)?;
    // Prune only after the commit: the backup being restored from must survive
    // a restore that fails.
    let previous = make_backup(path)?;
    let synced = commit(path, &bytes, sync)?;
    prune_after(path, previous.as_deref());
    Ok(RestoreOutcome {
        previous,
        sync_failed: synced.is_err(),
    })
}

struct VdfReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> VdfReader<'a> {
    /// Creates a binary VDF reader positioned at the start of `bytes`.
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    /// Returns `true` when all input bytes have been consumed.
    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    /// Reads one byte or returns `UnexpectedEof(what)`.
    fn read_byte(&mut self, what: &'static str) -> Result<u8, ShortcutError> {
        let byte = *self
            .bytes
            .get(self.pos)
            .ok_or(ShortcutError::UnexpectedEof(what))?;
        self.pos += 1;
        Ok(byte)
    }

    /// Reads `N` bytes into a fixed array without overflowing `pos`.
    fn read_exact<const N: usize>(&mut self, what: &'static str) -> Result<[u8; N], ShortcutError> {
        let end = self
            .pos
            .checked_add(N)
            .filter(|&end| end <= self.bytes.len())
            .ok_or(ShortcutError::UnexpectedEof(what))?;
        let mut out = [0u8; N];
        out.copy_from_slice(&self.bytes[self.pos..end]);
        self.pos = end;
        Ok(out)
    }

    /// Reads a NUL-terminated UTF-8 string bounded by `MAX_STRING_BYTES`.
    fn read_cstr(&mut self, what: &'static str) -> Result<String, ShortcutError> {
        let rest = &self.bytes[self.pos..];
        let search_len = rest.len().min(MAX_STRING_BYTES + 1);
        let Some(nul_offset) = rest[..search_len].iter().position(|&b| b == 0) else {
            if rest.len() > MAX_STRING_BYTES {
                return Err(ShortcutError::TooLarge {
                    what: "VDF string",
                    limit: MAX_STRING_BYTES,
                });
            }
            return Err(ShortcutError::UnexpectedEof(what));
        };
        if nul_offset > MAX_STRING_BYTES {
            return Err(ShortcutError::TooLarge {
                what: "VDF string",
                limit: MAX_STRING_BYTES,
            });
        }
        let raw = &rest[..nul_offset];
        let text = std::str::from_utf8(raw)
            .map_err(|_| ShortcutError::Malformed("invalid UTF-8 in VDF string"))?
            .to_owned();
        self.pos += nul_offset + 1;
        Ok(text)
    }

    /// Reads a NUL-terminated little-endian UTF-16 wide string and validates code units.
    fn read_wide_string(&mut self) -> Result<Vec<u8>, ShortcutError> {
        let max_bytes = MAX_STRING_BYTES * 2;
        let mut raw = Vec::new();
        loop {
            let pair = self.read_exact::<2>("wide string code unit")?;
            if pair == [0, 0] {
                break;
            }
            if raw.len() + 2 > max_bytes {
                return Err(ShortcutError::TooLarge {
                    what: "wide string",
                    limit: max_bytes,
                });
            }
            raw.extend_from_slice(&pair);
        }
        let units = raw
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&chunk| u16::from_le_bytes(chunk));
        for decoded in std::char::decode_utf16(units) {
            if decoded.is_err() {
                return Err(ShortcutError::Malformed("invalid UTF-16 in wide string"));
            }
        }
        Ok(raw)
    }

    /// Reads the top-level `"shortcuts"` map entries, enforcing unique indices and
    /// `MAX_SHORTCUT_ENTRIES`.
    fn read_shortcuts_map(&mut self) -> Result<Vec<ShortcutEntry>, ShortcutError> {
        let mut entries = Vec::new();
        let mut seen_indices = HashSet::new();
        loop {
            let tag = self.read_byte("shortcut entry tag")?;
            if tag == TAG_END_MAP {
                break;
            }
            if tag != TAG_MAP {
                return Err(ShortcutError::Malformed("shortcut entry must be a map"));
            }
            if entries.len() >= MAX_SHORTCUT_ENTRIES {
                return Err(ShortcutError::TooLarge {
                    what: "shortcut entries",
                    limit: MAX_SHORTCUT_ENTRIES,
                });
            }
            let index = self.read_cstr("shortcut entry index")?;
            if !seen_indices.insert(index.clone()) {
                return Err(ShortcutError::Malformed("duplicate shortcut index key"));
            }
            let fields = self.read_map_fields(2)?;
            entries.push(ShortcutEntry { index, fields });
        }
        Ok(entries)
    }

    /// Recursively parses fields inside a binary VDF map up to `MAX_VDF_DEPTH` and `MAX_MAP_FIELDS`.
    fn read_map_fields(&mut self, depth: usize) -> Result<Vec<VdfField>, ShortcutError> {
        if depth > MAX_VDF_DEPTH {
            return Err(ShortcutError::DepthExceeded {
                max_depth: MAX_VDF_DEPTH,
            });
        }
        let mut fields = Vec::new();
        loop {
            let tag = self.read_byte("field tag")?;
            if tag == TAG_END_MAP {
                break;
            }
            if fields.len() >= MAX_MAP_FIELDS {
                return Err(ShortcutError::TooLarge {
                    what: "map fields",
                    limit: MAX_MAP_FIELDS,
                });
            }
            let key = self.read_cstr("field key")?;
            let value = match tag {
                TAG_MAP => VdfValue::Map(self.read_map_fields(depth + 1)?),
                TAG_STRING => VdfValue::String(self.read_cstr("string value")?),
                TAG_INT32 => VdfValue::Int32(u32::from_le_bytes(self.read_exact::<4>("int32")?)),
                TAG_FLOAT32 => VdfValue::Float32(self.read_exact::<4>("float32")?),
                TAG_POINTER => VdfValue::Pointer(self.read_exact::<4>("pointer")?),
                TAG_WIDE_STRING => VdfValue::WideString(self.read_wide_string()?),
                TAG_COLOR => VdfValue::Color(self.read_exact::<4>("color")?),
                TAG_UINT64 => VdfValue::Uint64(self.read_exact::<8>("uint64")?),
                TAG_INT64 => VdfValue::Int64(self.read_exact::<8>("int64")?),
                _ => return Err(ShortcutError::Malformed("unknown VDF value type tag")),
            };
            fields.push(VdfField { key, value });
        }
        Ok(fields)
    }
}

/// Appends a NUL-terminated string `value` to `out`, rejecting embedded NULs or oversized strings.
fn write_cstr(out: &mut Vec<u8>, value: &str) -> Result<(), ShortcutError> {
    if value.len() > MAX_STRING_BYTES {
        return Err(ShortcutError::TooLarge {
            what: "VDF string",
            limit: MAX_STRING_BYTES,
        });
    }
    if value.as_bytes().contains(&0) {
        return Err(ShortcutError::InvalidInput(
            "VDF string must not contain NUL bytes",
        ));
    }
    out.extend_from_slice(value.as_bytes());
    out.push(0);
    Ok(())
}

/// Recursively serializes `fields` into binary VDF, enforcing `MAX_VDF_DEPTH` and `MAX_MAP_FIELDS`.
fn write_map_fields(
    out: &mut Vec<u8>,
    fields: &[VdfField],
    depth: usize,
) -> Result<(), ShortcutError> {
    if depth > MAX_VDF_DEPTH {
        return Err(ShortcutError::DepthExceeded {
            max_depth: MAX_VDF_DEPTH,
        });
    }
    if fields.len() > MAX_MAP_FIELDS {
        return Err(ShortcutError::TooLarge {
            what: "map fields",
            limit: MAX_MAP_FIELDS,
        });
    }
    for field in fields {
        match &field.value {
            VdfValue::Map(nested) => {
                out.push(TAG_MAP);
                write_cstr(out, &field.key)?;
                write_map_fields(out, nested, depth + 1)?;
                out.push(TAG_END_MAP);
            }
            VdfValue::String(s) => {
                out.push(TAG_STRING);
                write_cstr(out, &field.key)?;
                write_cstr(out, s)?;
            }
            VdfValue::Int32(v) => {
                out.push(TAG_INT32);
                write_cstr(out, &field.key)?;
                out.extend_from_slice(&v.to_le_bytes());
            }
            VdfValue::Float32(bytes) => {
                out.push(TAG_FLOAT32);
                write_cstr(out, &field.key)?;
                out.extend_from_slice(bytes);
            }
            VdfValue::Pointer(bytes) => {
                out.push(TAG_POINTER);
                write_cstr(out, &field.key)?;
                out.extend_from_slice(bytes);
            }
            VdfValue::WideString(raw) => {
                if !raw.len().is_multiple_of(2) || raw.as_chunks::<2>().0.contains(&[0, 0]) {
                    return Err(ShortcutError::InvalidInput(
                        "wide string bytes must be even and free of embedded NUL code units",
                    ));
                }
                out.push(TAG_WIDE_STRING);
                write_cstr(out, &field.key)?;
                out.extend_from_slice(raw);
                out.extend_from_slice(&[0, 0]);
            }
            VdfValue::Color(bytes) => {
                out.push(TAG_COLOR);
                write_cstr(out, &field.key)?;
                out.extend_from_slice(bytes);
            }
            VdfValue::Uint64(bytes) => {
                out.push(TAG_UINT64);
                write_cstr(out, &field.key)?;
                out.extend_from_slice(bytes);
            }
            VdfValue::Int64(bytes) => {
                out.push(TAG_INT64);
                write_cstr(out, &field.key)?;
                out.extend_from_slice(bytes);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static TEST_SEQ: AtomicUsize = AtomicUsize::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "oot-steam-shortcut-test-{}-{seq}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn make_unrelated_entry(index: &str, name: &str, exe: &str) -> ShortcutEntry {
        let app_id = compute_shortcut_appid(exe, name);
        ShortcutEntry {
            index: index.to_owned(),
            fields: vec![
                VdfField::int32("appid", app_id),
                VdfField::string("AppName", name),
                VdfField::string("Exe", exe),
                VdfField::string("StartDir", "\"/opt/other\""),
                VdfField::string("LaunchOptions", "DXVK_HUD=fps %command% --windowed"),
                VdfField {
                    key: String::from("CustomColor"),
                    value: VdfValue::Color([10, 20, 30, 255]),
                },
                VdfField {
                    key: String::from("SteamMeta64"),
                    value: VdfValue::Uint64([1, 2, 3, 4, 5, 6, 7, 8]),
                },
                VdfField {
                    key: String::from("tags"),
                    value: VdfValue::Map(vec![
                        VdfField::string("0", "Action"),
                        VdfField::string("1", "Deck Verified"),
                    ]),
                },
            ],
        }
    }

    #[test]
    fn crc32_matches_ieee_standard_vector() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn deterministic_shortcut_appid_sets_high_bit_and_game_id() {
        let exe = "\"/opt/oot/oot-launcher\"";
        let name = "Ocarina of Time";
        let app_id = compute_shortcut_appid(exe, name);
        assert_ne!(app_id & SHORTCUT_APPID_HIGH_BIT, 0);
        assert_eq!(app_id, compute_shortcut_appid(exe, name));
        let expected_crc = crc32(format!("{exe}{name}").as_bytes());
        assert_eq!(app_id, expected_crc | SHORTCUT_APPID_HIGH_BIT);
        assert_eq!(
            compute_shortcut_game_id(app_id),
            (u64::from(app_id) << 32) | GAME_ID_NON_STEAM_TYPE
        );
    }

    #[test]
    fn game_mode_launch_options_quotes_safely_and_rejects_injection() {
        let opts = GameModeLaunchOptions::new()
            .with_env("OOT_GAMEMODE", "1")
            .with_env("SDL_AUDIODRIVER", "pulse audio")
            .with_arg("--continue")
            .with_arg("--save; rm -rf /")
            .with_arg("$(whoami)'quoted'");
        let formatted = opts.format().unwrap();
        assert_eq!(
            formatted,
            "OOT_GAMEMODE=1 SDL_AUDIODRIVER='pulse audio' %command% --continue '--save; rm -rf /' '$(whoami)'\\''quoted'\\'''"
        );

        let args_only = GameModeLaunchOptions::new()
            .with_arg("--fullscreen")
            .with_arg("--profile=deck oled");
        assert_eq!(
            args_only.format().unwrap(),
            "--fullscreen '--profile=deck oled'"
        );

        let bad_key = GameModeLaunchOptions::new().with_env("BAD;KEY", "1");
        assert!(matches!(
            bad_key.format(),
            Err(ShortcutError::InvalidInput(_))
        ));

        let bad_val = GameModeLaunchOptions::new().with_arg("bad\narg");
        assert!(matches!(
            bad_val.format(),
            Err(ShortcutError::InvalidInput(_))
        ));
    }

    #[test]
    fn parses_empty_shortcuts_vdf_and_roundtrips_verbatim() {
        let empty = b"\x00shortcuts\x00\x08\x08";
        let parsed = ShortcutsVdf::parse(empty).unwrap();
        assert!(parsed.entries.is_empty());
        assert_eq!(parsed.to_bytes().unwrap(), empty);
    }

    #[test]
    fn preserves_unrelated_entries_verbatim_and_is_idempotent() {
        let dir = TempDir::new();
        let vdf_path = dir.0.join("shortcuts.vdf");

        let unrelated_a = make_unrelated_entry("0", "Retro Game", "\"/opt/retro/run\"");
        let unrelated_b = make_unrelated_entry("2", "Another App", "\"/usr/bin/other\"");
        let initial = ShortcutsVdf {
            entries: vec![unrelated_a.clone(), unrelated_b.clone()],
        };
        initial.write_atomic(&vdf_path).unwrap();

        let mut spec = ShortcutSpec::for_executable("Ocarina of Time", "/opt/oot/bin/oot-launcher");
        spec.icon = Some(PathBuf::from("/opt/oot/share/icon.png"));
        spec.launch_options = GameModeLaunchOptions::new()
            .with_env("OOT_GAMEMODE", "1")
            .with_arg("--continue");
        spec.tags = vec![String::from("Handheld")];

        let first = upsert_shortcut(&vdf_path, &spec).unwrap();
        assert_eq!(first.action, UpsertAction::Inserted);
        assert_eq!(first.index, "3");
        assert_eq!(first.app_id, spec.app_id().unwrap());

        let after_first = ShortcutsVdf::read_file(&vdf_path).unwrap();
        assert_eq!(after_first.entries.len(), 3);
        assert_eq!(after_first.entries[0], unrelated_a);
        assert_eq!(after_first.entries[1], unrelated_b);
        assert_eq!(after_first.entries[2].index, "3");
        assert_eq!(
            after_first.entries[2].get_str("LaunchOptions"),
            Some("OOT_GAMEMODE=1 %command% --continue")
        );

        let bytes_after_first = std::fs::read(&vdf_path).unwrap();
        let second = upsert_shortcut(&vdf_path, &spec).unwrap();
        assert_eq!(second.action, UpsertAction::Unchanged);
        assert_eq!(second.index, "3");
        assert_eq!(second.app_id, first.app_id);
        assert_eq!(std::fs::read(&vdf_path).unwrap(), bytes_after_first);

        spec.launch_options = spec.launch_options.clone().with_arg("--profile=60fps");
        let third = upsert_shortcut(&vdf_path, &spec).unwrap();
        assert_eq!(third.action, UpsertAction::Updated);
        assert_eq!(third.index, "3");

        let after_third = ShortcutsVdf::read_file(&vdf_path).unwrap();
        assert_eq!(after_third.entries.len(), 3);
        assert_eq!(after_third.entries[0], unrelated_a);
        assert_eq!(after_third.entries[1], unrelated_b);
        assert_eq!(
            after_third.entries[2].get_str("LaunchOptions"),
            Some("OOT_GAMEMODE=1 %command% --continue '--profile=60fps'")
        );
    }

    #[test]
    fn rejects_malformed_truncated_and_oversized_vdf() {
        assert!(matches!(
            ShortcutsVdf::parse(b""),
            Err(ShortcutError::UnexpectedEof(_))
        ));
        assert!(matches!(
            ShortcutsVdf::parse(b"\x01shortcuts\x00\x08\x08"),
            Err(ShortcutError::Malformed(_))
        ));
        assert!(matches!(
            ShortcutsVdf::parse(b"\x00wrong\x00\x08\x08"),
            Err(ShortcutError::Malformed(_))
        ));
        // Missing final root 0x08
        assert!(matches!(
            ShortcutsVdf::parse(b"\x00shortcuts\x00\x08"),
            Err(ShortcutError::UnexpectedEof(_))
        ));
        // Trailing bytes after root end
        assert!(matches!(
            ShortcutsVdf::parse(b"\x00shortcuts\x00\x08\x08\x00"),
            Err(ShortcutError::Malformed(_))
        ));
        // Unknown type tag inside entry
        assert!(matches!(
            ShortcutsVdf::parse(b"\x00shortcuts\x00\x000\x00\x7Fbad\x00\x08\x08\x08"),
            Err(ShortcutError::Malformed(_))
        ));
        // Truncated int32
        assert!(matches!(
            ShortcutsVdf::parse(b"\x00shortcuts\x00\x000\x00\x02appid\x00\x01\x02"),
            Err(ShortcutError::UnexpectedEof(_))
        ));
        // Duplicate shortcut index key
        assert!(matches!(
            ShortcutsVdf::parse(b"\x00shortcuts\x00\x000\x00\x08\x000\x00\x08\x08\x08"),
            Err(ShortcutError::Malformed(_))
        ));
        // Oversized input
        let oversized = vec![0u8; MAX_VDF_BYTES + 1];
        assert!(matches!(
            ShortcutsVdf::parse(&oversized),
            Err(ShortcutError::TooLarge { .. })
        ));
        // Excessive nesting depth
        let mut deep = Vec::from(&b"\x00shortcuts\x00\x000\x00"[..]);
        for _ in 0..MAX_VDF_DEPTH {
            deep.extend_from_slice(b"\x00sub\x00");
        }
        deep.extend(std::iter::repeat_n(TAG_END_MAP, MAX_VDF_DEPTH + 3));
        assert!(matches!(
            ShortcutsVdf::parse(&deep),
            Err(ShortcutError::DepthExceeded { .. })
        ));
    }

    #[test]
    fn atomic_write_preserves_prior_file_on_destination_error() {
        let dir = TempDir::new();
        let bad_dest = dir.0.join("dir-target");
        std::fs::create_dir(&bad_dest).unwrap();
        let spec = ShortcutSpec::for_executable("Ocarina", "/opt/oot/oot");
        assert!(upsert_shortcut(&bad_dest, &spec).is_err());
        let leftovers: Vec<_> = std::fs::read_dir(&dir.0)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn rejects_invalid_spec_paths_and_names_before_mutating_disk() {
        let dir = TempDir::new();
        let vdf_path = dir.0.join("nested/shortcuts.vdf");

        let bad_specs = [
            ShortcutSpec::new("", "/opt/oot/oot", "/opt/oot"),
            ShortcutSpec::new("Bad\0Name", "/opt/oot/oot", "/opt/oot"),
            ShortcutSpec::new("OOT", "relative/oot", "/opt/oot"),
            ShortcutSpec::new("OOT", "/opt/oot/../evil", "/opt/oot"),
            ShortcutSpec::new("OOT", "/opt/\"oot\"/bin", "/opt/oot"),
            ShortcutSpec::new("OOT", "/opt/$HOME/oot", "/opt/oot"),
            ShortcutSpec::new("OOT", "/opt/oot/oot", "relative_dir"),
        ];
        for bad in &bad_specs {
            assert!(
                matches!(
                    upsert_shortcut(&vdf_path, bad),
                    Err(ShortcutError::InvalidInput(_))
                ),
                "{bad:?}"
            );
        }
        assert!(!dir.0.join("nested").exists());
    }

    #[test]
    fn preserves_all_vdf_value_types_and_steam_playtime_across_updates() {
        let dir = TempDir::new();
        let vdf_path = dir.0.join("shortcuts.vdf");

        let unrelated = ShortcutEntry {
            index: String::from("0"),
            fields: vec![
                VdfField::int32("appid", 0x8000_0001),
                VdfField::string("AppName", "All Types"),
                VdfField::string("Exe", "\"/opt/all/types\""),
                VdfField {
                    key: String::from("FloatField"),
                    value: VdfValue::Float32(1.5f32.to_le_bytes()),
                },
                VdfField {
                    key: String::from("PtrField"),
                    value: VdfValue::Pointer([1, 2, 3, 4]),
                },
                VdfField {
                    key: String::from("WideField"),
                    value: VdfValue::WideString(vec![b'o', 0, b'k', 0]),
                },
                VdfField {
                    key: String::from("ColorField"),
                    value: VdfValue::Color([1, 2, 3, 255]),
                },
                VdfField {
                    key: String::from("U64Field"),
                    value: VdfValue::Uint64([1, 2, 3, 4, 5, 6, 7, 8]),
                },
                VdfField {
                    key: String::from("I64Field"),
                    value: VdfValue::Int64([8, 7, 6, 5, 4, 3, 2, 1]),
                },
            ],
        };
        let raw_before = ShortcutsVdf {
            entries: vec![unrelated.clone()],
        }
        .to_bytes()
        .unwrap();
        assert_eq!(
            ShortcutsVdf::parse(&raw_before)
                .unwrap()
                .to_bytes()
                .unwrap(),
            raw_before
        );
        std::fs::write(&vdf_path, &raw_before).unwrap();

        let mut spec = ShortcutSpec::for_executable("OOT", "/opt/oot/launcher");
        let inserted = upsert_shortcut(&vdf_path, &spec).unwrap();
        assert_eq!(inserted.action, UpsertAction::Inserted);

        // Simulate Steam recording LastPlayTime on our entry.
        let mut vdf = ShortcutsVdf::read_file(&vdf_path).unwrap();
        let idx = vdf.entries[1].find_field_index("LastPlayTime").unwrap();
        vdf.entries[1].fields[idx].value = VdfValue::Int32(1_700_000_000);
        vdf.write_atomic(&vdf_path).unwrap();

        assert_eq!(
            upsert_shortcut(&vdf_path, &spec).unwrap().action,
            UpsertAction::Unchanged
        );

        spec.launch_options = GameModeLaunchOptions::new().with_arg("--continue");
        assert_eq!(
            upsert_shortcut(&vdf_path, &spec).unwrap().action,
            UpsertAction::Updated
        );

        let after = ShortcutsVdf::read_file(&vdf_path).unwrap();
        assert_eq!(after.entries[0], unrelated);
        assert_eq!(
            after.entries[1].get_u32("LastPlayTime"),
            Some(1_700_000_000)
        );
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_shortcuts_vdf() {
        use std::os::unix::fs::symlink;

        let dir = TempDir::new();
        let target = dir.0.join("real.vdf");
        std::fs::write(&target, b"\x00shortcuts\x00\x08\x08").unwrap();
        let link = dir.0.join("shortcuts.vdf");
        symlink(&target, &link).unwrap();

        let spec = ShortcutSpec::for_executable("OOT", "/opt/oot/launcher");
        assert!(matches!(
            upsert_shortcut(&link, &spec),
            Err(ShortcutError::Io(_))
        ));
    }

    fn seeded_vdf(dir: &TempDir) -> (PathBuf, ShortcutSpec) {
        let path = dir.0.join("shortcuts.vdf");
        let spec = ShortcutSpec::for_executable("OOT", "/opt/oot/launcher");
        let mut vdf = ShortcutsVdf::empty();
        vdf.entries
            .push(make_unrelated_entry("0", "Other A", "\"/opt/a/a\""));
        vdf.upsert(&spec).unwrap();
        vdf.entries
            .push(make_unrelated_entry("7", "Other B", "\"/opt/b/b\""));
        vdf.write_atomic(&path).unwrap();
        (path, spec)
    }

    #[test]
    fn remove_deletes_only_the_matching_entry_and_keeps_others_verbatim() {
        let dir = TempDir::new();
        let (path, spec) = seeded_vdf(&dir);
        let mut vdf = ShortcutsVdf::read_file(&path).unwrap();
        let before = vdf.entries.clone();
        let outcome = vdf.remove(&spec).unwrap();
        assert_eq!(outcome.removed, 1);
        assert_eq!(outcome.app_id, spec.app_id().unwrap());
        assert_eq!(vdf.entries.len(), 2);
        assert_eq!(vdf.entries[0], before[0]);
        assert_eq!(vdf.entries[1], before[2]);
        assert_eq!(vdf.entries[1].index, "7");
        let again = vdf.remove(&spec).unwrap();
        assert_eq!(again.removed, 0);
    }

    #[test]
    fn remove_shortcut_missing_file_is_a_noop_and_creates_nothing() {
        let dir = TempDir::new();
        let path = dir.0.join("shortcuts.vdf");
        let spec = ShortcutSpec::for_executable("OOT", "/opt/oot/launcher");
        let outcome = remove_shortcut(&path, &spec).unwrap();
        assert_eq!(outcome.removed, 0);
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
    }

    #[test]
    fn remove_shortcut_without_match_does_not_rewrite_or_back_up() {
        let dir = TempDir::new();
        let (path, _) = seeded_vdf(&dir);
        let original = std::fs::read(&path).unwrap();
        let other = ShortcutSpec::for_executable("Nope", "/opt/nope/nope");
        assert_eq!(remove_shortcut(&path, &other).unwrap().removed, 0);
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn remove_shortcut_backs_up_original_bytes_before_replacing() {
        let dir = TempDir::new();
        let (path, spec) = seeded_vdf(&dir);
        let original = std::fs::read(&path).unwrap();
        let outcome = remove_shortcut(&path, &spec).unwrap();
        assert_eq!(outcome.removed, 1);
        let backup = outcome.backup.expect("backup path");
        assert_eq!(std::fs::read(&backup).unwrap(), original);
        assert_ne!(std::fs::read(&path).unwrap(), original);
        assert_eq!(ShortcutsVdf::read_file(&path).unwrap().entries.len(), 2);
    }

    #[test]
    fn restore_puts_the_backup_bytes_back() {
        let dir = TempDir::new();
        let (path, spec) = seeded_vdf(&dir);
        let original = std::fs::read(&path).unwrap();
        let backup = remove_shortcut(&path, &spec).unwrap().backup.unwrap();
        restore_shortcuts_vdf(&path, &backup).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn restore_rejects_a_corrupt_backup_and_leaves_the_file_alone() {
        let dir = TempDir::new();
        let (path, _) = seeded_vdf(&dir);
        let original = std::fs::read(&path).unwrap();
        let bad = dir.0.join("shortcuts.vdf.oot-backup.99");
        std::fs::write(&bad, b"not a vdf").unwrap();
        assert!(restore_shortcuts_vdf(&path, &bad).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn successive_backups_never_overwrite_each_other() {
        let dir = TempDir::new();
        let (path, _) = seeded_vdf(&dir);
        let first = backup_shortcuts_vdf(&path).unwrap().unwrap();
        let second = backup_shortcuts_vdf(&path).unwrap().unwrap();
        assert_ne!(first, second);
        assert!(first.exists() && second.exists());
    }

    fn backup_files(dir: &TempDir) -> Vec<PathBuf> {
        let mut found: Vec<_> = std::fs::read_dir(&dir.0)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains("oot-backup"))
            .map(|e| e.path())
            .collect();
        found.sort();
        found
    }

    #[test]
    fn backups_are_pruned_to_the_newest_max_backups() {
        let dir = TempDir::new();
        let (path, _) = seeded_vdf(&dir);
        let mut last = None;
        for _ in 0..(MAX_BACKUPS + 10) {
            last = backup_shortcuts_vdf(&path).unwrap();
        }
        assert_eq!(backup_files(&dir).len(), MAX_BACKUPS);
        assert!(last.unwrap().exists());
        // Still able to register and unregister after many backups.
        let spec = ShortcutSpec::for_executable("New", "/opt/new/new");
        assert!(upsert_shortcut(&path, &spec).unwrap().backup.is_some());
        assert!(remove_shortcut(&path, &spec).unwrap().backup.is_some());
        assert_eq!(backup_files(&dir).len(), MAX_BACKUPS);
    }

    #[test]
    fn backup_numbering_never_wraps_or_reuses_a_slot() {
        let dir = TempDir::new();
        let (path, seeded) = seeded_vdf(&dir);
        let original = std::fs::read(&path).unwrap();
        let top = dir.0.join(format!("shortcuts.vdf.oot-backup.{}", u32::MAX));
        std::fs::write(&top, b"stray").unwrap();
        let before = backup_files(&dir);
        assert!(matches!(
            backup_shortcuts_vdf(&path),
            Err(ShortcutError::TooLarge { .. })
        ));
        // Fail closed: no slot reused, no write attempted, nothing pruned.
        let spec = ShortcutSpec::for_executable("New", "/opt/new/new");
        assert!(upsert_shortcut(&path, &spec).is_err());
        assert!(remove_shortcut(&path, &seeded).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        assert_eq!(std::fs::read(&top).unwrap(), b"stray");
        assert_eq!(backup_files(&dir), before);
    }

    #[test]
    fn rollback_paths_stay_valid_until_max_backups_newer_ones_exist() {
        let dir = TempDir::new();
        let (path, _) = seeded_vdf(&dir);
        let mut made = Vec::new();
        for _ in 0..(MAX_BACKUPS + 5) {
            made.push(backup_shortcuts_vdf(&path).unwrap().unwrap());
        }
        let unique: std::collections::HashSet<_> = made.iter().collect();
        assert_eq!(unique.len(), made.len(), "a slot was handed out twice");
        for newest in &made[made.len() - MAX_BACKUPS..] {
            assert!(newest.exists(), "{newest:?} pruned too early");
        }
    }

    fn failing_commit(
        _: &Path,
        _: &[u8],
        _: fn(&Path) -> io::Result<()>,
    ) -> io::Result<io::Result<()>> {
        Err(io::Error::other("no space left"))
    }

    #[test]
    fn a_failed_restore_keeps_the_backup_it_was_restoring_from() {
        let dir = TempDir::new();
        let (path, _) = seeded_vdf(&dir);
        let original = std::fs::read(&path).unwrap();
        let mut made = Vec::new();
        for _ in 0..MAX_BACKUPS {
            made.push(backup_shortcuts_vdf(&path).unwrap().unwrap());
        }
        let oldest = made[0].clone();
        let result = restore_shortcuts_vdf_with(&path, &oldest, sync_dir, failing_commit);
        assert!(result.is_err());
        assert_eq!(std::fs::read(&oldest).unwrap(), original);
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn write_atomic_backs_up_an_existing_file_first() {
        let dir = TempDir::new();
        let (path, spec) = seeded_vdf(&dir);
        let original = std::fs::read(&path).unwrap();
        let mut vdf = ShortcutsVdf::read_file(&path).unwrap();
        vdf.remove(&spec).unwrap();
        vdf.write_atomic(&path).unwrap();
        let backups = backup_files(&dir);
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read(&backups[0]).unwrap(), original);
        assert_ne!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn a_failing_write_atomic_neither_prunes_nor_adds_a_backup() {
        let dir = TempDir::new();
        let (path, _) = seeded_vdf(&dir);
        let original = std::fs::read(&path).unwrap();
        let mut held = Vec::new();
        for _ in 0..MAX_BACKUPS {
            held.push(backup_shortcuts_vdf(&path).unwrap().unwrap());
        }
        let mut vdf = ShortcutsVdf::read_file(&path).unwrap();
        let duplicate = vdf.entries[0].clone();
        vdf.entries.push(duplicate);
        assert!(vdf.write_atomic(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), original);
        held.sort();
        assert_eq!(backup_files(&dir), held, "backup set changed");
    }

    #[test]
    fn write_atomic_to_a_new_path_makes_no_backup() {
        let dir = TempDir::new();
        let path = dir.0.join("shortcuts.vdf");
        ShortcutsVdf::empty().write_atomic(&path).unwrap();
        assert!(path.exists());
        assert!(backup_files(&dir).is_empty());
    }

    #[test]
    fn a_backup_slot_taken_after_listing_is_never_overwritten() {
        let dir = TempDir::new();
        let (path, _) = seeded_vdf(&dir);
        let taken = dir.0.join("shortcuts.vdf.oot-backup.0");
        std::fs::write(&taken, b"someone else").unwrap();
        let backup = backup_shortcuts_vdf(&path).unwrap().unwrap();
        assert_ne!(backup, taken);
        assert_eq!(std::fs::read(&taken).unwrap(), b"someone else");
        assert!(write_new_backup(
            &taken,
            b"x",
            &std::fs::metadata(&path).unwrap().permissions()
        )
        .is_err());
        assert_eq!(std::fs::read(&taken).unwrap(), b"someone else");
    }

    #[test]
    fn upsert_returns_the_backup_path_for_rollback() {
        let dir = TempDir::new();
        let (path, _) = seeded_vdf(&dir);
        let original = std::fs::read(&path).unwrap();
        let spec = ShortcutSpec::for_executable("New", "/opt/new/new");
        let outcome = upsert_shortcut(&path, &spec).unwrap();
        let backup = outcome.backup.expect("backup path");
        assert_eq!(std::fs::read(&backup).unwrap(), original);
        restore_shortcuts_vdf(&path, &backup).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), original);
    }

    #[test]
    fn restore_backs_up_the_current_file_first() {
        let dir = TempDir::new();
        let (path, spec) = seeded_vdf(&dir);
        let backup = remove_shortcut(&path, &spec).unwrap().backup.unwrap();
        let current = std::fs::read(&path).unwrap();
        let saved = restore_shortcuts_vdf(&path, &backup)
            .unwrap()
            .previous
            .expect("current file backed up");
        assert_eq!(std::fs::read(&saved).unwrap(), current);
    }

    fn failing_sync(_: &Path) -> io::Result<()> {
        Err(io::Error::other("injected"))
    }

    #[test]
    fn a_failed_directory_sync_still_returns_the_outcome_and_backup() {
        let dir = TempDir::new();
        let (path, spec) = seeded_vdf(&dir);
        let outcome = remove_shortcut_with(&path, &spec, failing_sync).unwrap();
        assert_eq!(outcome.removed, 1);
        assert!(outcome.sync_failed);
        assert!(outcome.backup.expect("backup path").exists());
        assert_eq!(ShortcutsVdf::read_file(&path).unwrap().entries.len(), 2);

        let new = ShortcutSpec::for_executable("New", "/opt/new/new");
        let outcome = upsert_shortcut_with(&path, &new, failing_sync).unwrap();
        assert!(outcome.sync_failed);
        assert!(outcome.backup.is_some());
        assert_eq!(ShortcutsVdf::read_file(&path).unwrap().entries.len(), 3);
    }

    #[test]
    fn a_failed_directory_sync_on_restore_still_returns_the_previous_backup() {
        let dir = TempDir::new();
        let (path, spec) = seeded_vdf(&dir);
        let backup = remove_shortcut(&path, &spec).unwrap().backup.unwrap();
        let current = std::fs::read(&path).unwrap();
        let outcome =
            restore_shortcuts_vdf_with(&path, &backup, failing_sync, commit_bytes).unwrap();
        assert!(outcome.sync_failed);
        let previous = outcome.previous.expect("current file backed up");
        assert_eq!(std::fs::read(previous).unwrap(), current);
        assert_eq!(ShortcutsVdf::read_file(&path).unwrap().entries.len(), 3);
    }

    #[test]
    fn upsert_over_an_existing_file_leaves_a_backup() {
        let dir = TempDir::new();
        let (path, _) = seeded_vdf(&dir);
        let original = std::fs::read(&path).unwrap();
        let spec = ShortcutSpec::for_executable("New", "/opt/new/new");
        upsert_shortcut(&path, &spec).unwrap();
        let backups: Vec<_> = std::fs::read_dir(&dir.0)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains("oot-backup"))
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read(backups[0].path()).unwrap(), original);
    }

    #[cfg(unix)]
    #[test]
    fn write_preserves_the_original_file_mode() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new();
        let (path, spec) = seeded_vdf(&dir);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        remove_shortcut(&path, &spec).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o644);
    }
}
