// SPDX-License-Identifier: GPL-3.0-only
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Build-stage stamp tracking and generated C FFI header symbol auditing for `oot-build-probe`.
//!
//! Because `oot-build-probe` does not depend on `oot-platform-support` (keeping `Cargo.toml`
//! and `Cargo.lock` unchanged), this module embeds the matching pure-Rust MIT-licensed helpers
//! adapted from `iannitram/universal-libs`:
//! - `crates/universal-core/src/stage.rs` @ `c777a1ca3b257136e95ff0bc5b7c5e2eaf918b2b`
//! - `crates/universal-core/src/ffi_header.rs` @ `c777a1ca3b257136e95ff0bc5b7c5e2eaf918b2b`
//!   + `cd94661cd5e274bf7afdfa5dbc17c45119c9acc7` + `5b47dd61e27f255d181e83ae1bf67313c82a7e4a`
//!
//! All diagnostics redact host filesystem paths (`M10`).

use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonic per-process counter preventing `.tmp` filename collisions on coarse clock ticks.
static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(0);

/// Required C FFI symbol prefix for generated `OOT-Universal` headers.
pub const OOT_FFI_SYMBOL_PREFIX: &str = "oot_";

/// First line of every stage stamp file.
const STAMP_MAGIC: &str = "universal-core stage stamp v1";

/// Maximum unit name length in bytes.
const MAX_UNIT_LEN: usize = 128;

/// Windows reserved device stems that cannot be used as stamp filenames.
const WINDOWS_DEVICE_NAMES: [&str; 22] = [
    "con", "prn", "aux", "nul", "com1", "com2", "com3", "com4", "com5", "com6", "com7", "com8",
    "com9", "lpt1", "lpt2", "lpt3", "lpt4", "lpt5", "lpt6", "lpt7", "lpt8", "lpt9",
];

/// Errors returned by [`BuildStagePlan`] stamp operations.
///
/// [`fmt::Display`] intentionally omits raw host directory paths (`M10`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageStampError {
    /// The unit name violates cross-OS filename or reserved-device rules.
    InvalidUnitName(String),
    /// The input hash contains `\n` or `\r`.
    InvalidInputHash {
        /// Unit whose input hash was rejected.
        unit: String,
    },
    /// The stamp directory or target stamp file is a symbolic link.
    SymlinkRejected {
        /// Unit associated with the rejected symbolic link.
        unit: String,
    },
    /// A filesystem operation failed while preparing, writing, or clearing a stamp.
    Io {
        /// Unit being processed.
        unit: String,
        /// Operation label (`"create-dir"`, `"write"`, or `"clear"`).
        operation: &'static str,
        /// OS-independent I/O error kind.
        kind: io::ErrorKind,
    },
}

impl fmt::Display for StageStampError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUnitName(unit) => write!(
                f,
                "stage unit name {unit:?} is not allowed (ASCII letters, digits, '-', '_', '.'; no path separators)"
            ),
            Self::InvalidInputHash { unit } => {
                write!(f, "stage unit {unit:?}: the input hash has a line break")
            }
            Self::SymlinkRejected { unit } => write!(
                f,
                "stage unit {unit:?}: symbolic link destination or stamp file rejected"
            ),
            Self::Io {
                unit,
                operation,
                kind,
            } => write!(f, "stage unit {unit:?}: {operation} failed ({kind:?})"),
        }
    }
}

impl std::error::Error for StageStampError {}

/// One unit inside a [`BuildStagePlan`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageUnit {
    /// Cross-OS safe unit name.
    pub unit: String,
    /// Full serialized recipe (flags, variant, profile, target, tool versions).
    pub recipe: String,
    /// Single-line hash of the unit's inputs.
    pub input_hash: String,
}

impl StageUnit {
    /// Creates a new [`StageUnit`] descriptor.
    pub fn new(
        unit: impl Into<String>,
        recipe: impl Into<String>,
        input_hash: impl Into<String>,
    ) -> Self {
        Self {
            unit: unit.into(),
            recipe: recipe.into(),
            input_hash: input_hash.into(),
        }
    }
}

/// Coordinates stage-level and per-unit stamp checks so a flipped recipe flag on any single
/// unit invalidates the entire stage and rebuilds only the stale units.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildStagePlan {
    /// Ordered units belonging to this build stage.
    units: Vec<StageUnit>,
}

impl BuildStagePlan {
    /// Builds a [`BuildStagePlan`] from a list of units.
    pub fn new(units: Vec<StageUnit>) -> Self {
        Self { units }
    }

    /// Returns the units in this stage plan.
    pub fn units(&self) -> &[StageUnit] {
        &self.units
    }

    /// Returns `true` when every unit's stamp matches its full recipe and input hash.
    pub fn is_done(&self, stamp_dir: &Path) -> bool {
        self.units
            .iter()
            .all(|u| up_to_date(stamp_dir, &u.unit, &u.recipe, &u.input_hash))
    }

    /// Returns the names of stale units in plan order.
    pub fn stale(&self, stamp_dir: &Path) -> Vec<String> {
        self.units
            .iter()
            .filter(|u| !up_to_date(stamp_dir, &u.unit, &u.recipe, &u.input_hash))
            .map(|u| u.unit.clone())
            .collect()
    }

    /// Writes the stamp for the named unit in `stamp_dir`.
    pub fn mark_done(&self, stamp_dir: &Path, unit: &str) -> Result<(), StageStampError> {
        let entry = self
            .units
            .iter()
            .find(|u| u.unit == unit)
            .ok_or_else(|| StageStampError::InvalidUnitName(unit.to_owned()))?;
        write_stamp(stamp_dir, &entry.unit, &entry.recipe, &entry.input_hash)
    }

    /// Clears the stamp for the named unit in `stamp_dir`.
    pub fn clear(&self, stamp_dir: &Path, unit: &str) -> Result<(), StageStampError> {
        clear_stamp(stamp_dir, unit)
    }
}

/// Checks whether `header` declares only functions prefixed with [`OOT_FFI_SYMBOL_PREFIX`].
///
/// Returns `Ok(())` when clean, or `Err(foreign_names)` listing unexpected top-level function
/// declarations in first-seen order.
pub fn verify_oot_ffi_header(header: &str) -> Result<(), Vec<String>> {
    let foreign = foreign_symbols(header, OOT_FFI_SYMBOL_PREFIX);
    if foreign.is_empty() {
        Ok(())
    } else {
        Err(foreign)
    }
}

/// Returns whether `unit` is a valid cross-OS stamp unit name.
pub fn valid_unit_name(unit: &str) -> bool {
    if unit.is_empty() || unit.len() > MAX_UNIT_LEN || unit.starts_with('.') || unit.ends_with('.')
    {
        return false;
    }
    if !unit
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return false;
    }
    let stem = unit.split('.').next().unwrap_or(unit).to_ascii_lowercase();
    !WINDOWS_DEVICE_NAMES.contains(&stem.as_str())
}

fn stamp_path(dir: &Path, unit: &str) -> Result<PathBuf, StageStampError> {
    if !valid_unit_name(unit) {
        return Err(StageStampError::InvalidUnitName(unit.to_owned()));
    }
    Ok(dir.join(format!("{unit}.stamp")))
}

fn is_symlink(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
}

fn render_stamp(recipe: &str, input_hash: &str) -> Option<String> {
    if input_hash.contains(['\n', '\r']) {
        return None;
    }
    Some(format!(
        "{STAMP_MAGIC}\ninput-hash {input_hash}\nrecipe-bytes {}\n{recipe}",
        recipe.len()
    ))
}

fn write_stamp(
    dir: &Path,
    unit: &str,
    recipe: &str,
    input_hash: &str,
) -> Result<(), StageStampError> {
    let path = stamp_path(dir, unit)?;
    let text =
        render_stamp(recipe, input_hash).ok_or_else(|| StageStampError::InvalidInputHash {
            unit: unit.to_owned(),
        })?;
    if is_symlink(dir) || is_symlink(&path) {
        return Err(StageStampError::SymlinkRejected {
            unit: unit.to_owned(),
        });
    }
    fs::create_dir_all(dir).map_err(|e| StageStampError::Io {
        unit: unit.to_owned(),
        operation: "create-dir",
        kind: e.kind(),
    })?;
    if is_symlink(dir) || is_symlink(&path) {
        return Err(StageStampError::SymlinkRejected {
            unit: unit.to_owned(),
        });
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos())
        .unwrap_or(0);
    let seq = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(
        ".{unit}.stamp.tmp-{}-{nanos:09}-{seq}",
        std::process::id()
    ));
    let written = (|| -> io::Result<()> {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &path)
    })();
    if let Err(e) = written {
        let _ = fs::remove_file(&tmp);
        return Err(StageStampError::Io {
            unit: unit.to_owned(),
            operation: "write",
            kind: e.kind(),
        });
    }
    Ok(())
}

fn clear_stamp(dir: &Path, unit: &str) -> Result<(), StageStampError> {
    let path = stamp_path(dir, unit)?;
    if is_symlink(dir) || is_symlink(&path) {
        return Err(StageStampError::SymlinkRejected {
            unit: unit.to_owned(),
        });
    }
    match fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(StageStampError::Io {
            unit: unit.to_owned(),
            operation: "clear",
            kind: e.kind(),
        }),
    }
}

fn up_to_date(dir: &Path, unit: &str, recipe: &str, input_hash: &str) -> bool {
    let (Ok(path), Some(want)) = (stamp_path(dir, unit), render_stamp(recipe, input_hash)) else {
        return false;
    };
    if is_symlink(dir) || is_symlink(&path) {
        return false;
    }
    match fs::read(&path) {
        Ok(have) => have == want.as_bytes(),
        Err(_) => false,
    }
}

/// Returns the names of functions declared in `header` that do not start with `prefix`.
pub fn foreign_symbols(header: &str, prefix: &str) -> Vec<String> {
    declared_functions(header)
        .into_iter()
        .filter(|name| !name.starts_with(prefix))
        .collect()
}

/// Returns every top-level function declared or defined in `header`, deduplicated in order.
pub fn declared_functions(header: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for statement in top_level_statements(&strip_comments_and_preprocessor(header)) {
        if let Some(name) = function_name(&statement) {
            if !out.contains(&name) {
                out.push(name);
            }
        }
    }
    out
}

fn strip_comments_and_preprocessor(src: &str) -> String {
    let mut text = String::with_capacity(src.len());
    let mut chars = src.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '/' if chars.peek() == Some(&'/') => {
                for d in chars.by_ref() {
                    if d == '\n' {
                        text.push('\n');
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut prev = '\0';
                for d in chars.by_ref() {
                    if d == '\n' {
                        text.push('\n');
                    }
                    if prev == '*' && d == '/' {
                        break;
                    }
                    prev = d;
                }
                text.push(' ');
            }
            '"' | '\'' => {
                text.push(c);
                let mut escaped = false;
                for d in chars.by_ref() {
                    text.push(d);
                    if escaped {
                        escaped = false;
                    } else if d == '\\' {
                        escaped = true;
                    } else if d == c || d == '\n' {
                        break;
                    }
                }
            }
            _ => text.push(c),
        }
    }

    let mut out = String::with_capacity(text.len());
    let mut continuing = false;
    for line in text.lines() {
        let directive = continuing || line.trim_start().starts_with('#');
        continuing = directive && line.trim_end().ends_with('\\');
        if !directive {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

fn top_level_statements(src: &str) -> Vec<String> {
    let src = remove_extern_c_guards(src);
    let mut statements = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut chars = src.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' | '\'' => {
                let target = if depth == 0 { Some(&mut current) } else { None };
                let mut lit = String::from(c);
                let mut escaped = false;
                for d in chars.by_ref() {
                    lit.push(d);
                    if escaped {
                        escaped = false;
                    } else if d == '\\' {
                        escaped = true;
                    } else if d == c || d == '\n' {
                        break;
                    }
                }
                if let Some(t) = target {
                    t.push_str(&lit);
                }
            }
            '{' => {
                if depth == 0 {
                    current.push(' ');
                }
                depth += 1;
            }
            '}' => {
                if depth == 0 {
                    continue;
                }
                depth -= 1;
                if depth == 0 && current.trim_end().ends_with(')') {
                    statements.push(std::mem::take(&mut current));
                }
            }
            ';' if depth == 0 => statements.push(std::mem::take(&mut current)),
            _ if depth == 0 => current.push(c),
            _ => {}
        }
    }
    statements.push(current);
    statements
}

fn remove_extern_c_guards(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    while let Some(at) = rest.find("extern") {
        let (before, from) = rest.split_at(at);
        out.push_str(before);
        let starts_word = !before
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        let after = &from["extern".len()..];
        let after_c = after.trim_start().strip_prefix("\"C\"");
        if let (true, Some(tail)) = (starts_word, after_c) {
            if let Some(body) = tail.trim_start().strip_prefix('{') {
                out.push(' ');
                rest = body;
                continue;
            }
        }
        out.push_str("extern");
        rest = after;
    }
    out.push_str(rest);
    out
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn ident_before(s: &str, end: usize) -> &str {
    let head = s[..end].trim_end();
    let start = head
        .char_indices()
        .rev()
        .take_while(|&(_, c)| is_ident_char(c))
        .last()
        .map_or(head.len(), |(i, _)| i);
    &head[start..]
}

fn skip_parens(s: &str, open: usize) -> usize {
    let mut depth = 0usize;
    for (i, c) in s[open..].char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return open + i + 1;
                }
            }
            _ => {}
        }
    }
    s.len()
}

fn function_name(statement: &str) -> Option<String> {
    let s = statement.trim();
    let first_word: String = s.chars().take_while(|&c| is_ident_char(c)).collect();
    match first_word.as_str() {
        "typedef" | "using" | "namespace" | "template" => return None,
        "struct" | "union" | "enum" if !looks_like_struct_returning_function(s) => return None,
        _ => {}
    }
    let mut from = 0;
    while let Some(rel) = s[from..].find('(') {
        let open = from + rel;
        let name = ident_before(s, open);
        if is_attribute_keyword(name) {
            from = skip_parens(s, open);
            continue;
        }
        if name.is_empty() {
            return None;
        }
        let inside = s[open + 1..].trim_start();
        if inside.starts_with('*') || inside.starts_with('^') || inside.starts_with('&') {
            return None;
        }
        if s[..open].trim_end().len() == name.len() {
            return None;
        }
        if matches!(
            name,
            "sizeof" | "return" | "if" | "while" | "for" | "switch" | "decltype" | "static_assert"
        ) {
            return None;
        }
        return Some(name.to_string());
    }
    None
}

fn is_attribute_keyword(name: &str) -> bool {
    matches!(
        name,
        "__attribute__"
            | "__attribute"
            | "__declspec"
            | "__asm__"
            | "__asm"
            | "asm"
            | "__pragma"
            | "_Pragma"
            | "alignas"
            | "_Alignas"
    )
}

fn looks_like_struct_returning_function(s: &str) -> bool {
    match s.find('(') {
        Some(open) => {
            let head = &s[..open];
            head.split(|c: char| !is_ident_char(c))
                .filter(|w| !w.is_empty())
                .count()
                >= 3
        }
        None => false,
    }
}
