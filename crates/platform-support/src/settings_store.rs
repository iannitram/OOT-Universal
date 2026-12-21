// SPDX-License-Identifier: MIT
//! Pure-`std` INI settings store with section-safe rendering, atomic temp-file
//! writes, unread-file preservation, and environment-plan generation.
//!
//! Adapted from `iannitram/universal-libs` `v0.4.0`
//! (`b9766eba18fad132cf24f34225b66f62abd141dc`, MIT), commits
//! `e918628f1b1ef6f14f06e9b9027c853141fe83fa`,
//! `8493996abe474607d857ff86174721037d12252d`,
//! `380cfc96977234823869db94bfd485f58b08117f`, and
//! `b401725558ac4a5838c09a358ccab9a16c5b270b`
//! (`crates/universal-core/src/config.rs`,
//! `crates/universal-core/tests/settings_store.rs`).
//! Lineage: `iannitram/ACNH-Universal` `crates/runtime/src/config.rs`
//! (commit `b7cc8f74405e32454a227ebd36d80239091b688a`, MIT).
//! Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
//! Copyright (c) 2026 ACNHRecomp contributors
//! Copyright (c) 2026 iannitram and universal-libs contributors

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// Maximum settings file size accepted by [`read_file`] (`64 MiB`).
pub const MOST_BYTES: u64 = 64 << 20;

/// Outcome of attempting to read a settings file via [`read_file`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileRead {
    /// File was a regular file within [`MOST_BYTES`] and was decoded lossily.
    Ok(String),
    /// File does not exist (`io::ErrorKind::NotFound`).
    Missing,
    /// Path is not a regular file, exceeds [`MOST_BYTES`], or failed to open/read.
    Failed,
}

/// Pipe-safe, size-bounded settings file reader.
///
/// Checks `fs::metadata(path)` for `is_file()` before opening, re-checks the
/// opened handle's metadata, and reads at most `MOST_BYTES + 1` bytes.
pub fn read_file(path: &Path) -> FileRead {
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return FileRead::Missing,
        Err(_) => return FileRead::Failed,
    };
    if !meta.is_file() || meta.len() > MOST_BYTES {
        return FileRead::Failed;
    }
    let Ok(file) = File::open(path) else {
        return FileRead::Failed;
    };
    let Ok(open_meta) = file.metadata() else {
        return FileRead::Failed;
    };
    if !open_meta.is_file() || open_meta.len() > MOST_BYTES {
        return FileRead::Failed;
    }
    let mut buf = Vec::new();
    if file.take(MOST_BYTES + 1).read_to_end(&mut buf).is_err() {
        return FileRead::Failed;
    }
    if buf.len() as u64 > MOST_BYTES {
        return FileRead::Failed;
    }
    FileRead::Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn trim_ini(s: &str) -> &str {
    s.trim_matches([' ', '\t', '\r', '\n'])
}

fn full_key_under(section: &str, key: &str) -> String {
    if !section.is_empty() && !key.contains('.') {
        format!("{section}.{key}")
    } else {
        key.to_owned()
    }
}

fn section_of(key: &str) -> (&str, &str) {
    match key.split_once('.') {
        Some((sec, rest)) if !sec.is_empty() && !rest.is_empty() && !rest.contains('.') => {
            (sec, rest)
        }
        _ => ("", key),
    }
}

/// Parses INI `text` into `out`, overwriting duplicate keys in place.
///
/// Trims spaces, tabs, and repeated `\r`/`\n` (including doubled `\r\r\n`),
/// skips blank lines, `#`/`;` comments, and lines without `=`, tracks
/// `[section]` headers, and prefixes `section.` only when `!section.is_empty()`
/// and `!key.contains('.')`.
pub fn parse_into(text: &str, out: &mut Vec<(String, String)>) {
    let mut section = String::new();
    for raw in text.split('\n') {
        let line = trim_ini(raw);
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            if let Some(name) = rest.strip_suffix(']') {
                section = trim_ini(name).to_owned();
                continue;
            }
        }
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            continue;
        };
        let key = trim_ini(raw_key);
        if key.is_empty() {
            continue;
        }
        let value = trim_ini(raw_val).to_owned();
        let full = full_key_under(&section, key);
        if let Some(existing) = out.iter_mut().find(|(k, _)| k == &full) {
            existing.1 = value;
        } else {
            out.push((full, value));
        }
    }
}

/// Parses INI `text` into a fresh `Vec<(String, String)>`.
pub fn parse(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    parse_into(text, &mut out);
    out
}

/// Maps a settings key to an environment variable name and restart requirement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mapping {
    /// Settings key (bare or `section.key`).
    pub key: String,
    /// Target environment variable name.
    pub env: String,
    /// Whether changing this key requires a restart.
    pub restart: bool,
}

impl Mapping {
    /// Creates a new [`Mapping`].
    pub fn new(key: impl Into<String>, env: impl Into<String>, restart: bool) -> Self {
        Self {
            key: key.into(),
            env: env.into(),
            restart,
        }
    }
}

/// Single planned environment mutation (never calls `std::env::set_var`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnvStep {
    /// Set `name` to `value` only if `name` is not already set externally.
    SetDefault {
        /// Environment variable name.
        name: String,
        /// Value from settings.
        value: String,
    },
    /// Remove `name` if it was previously applied from config.
    Unset {
        /// Environment variable name.
        name: String,
    },
}

impl EnvStep {
    /// Returns the environment variable name referenced by this step.
    pub fn name(&self) -> &str {
        match self {
            EnvStep::SetDefault { name, .. } | EnvStep::Unset { name } => name,
        }
    }
}

/// Pure, side-effect-free builder for planned environment variable updates.
pub struct EnvPlan<F> {
    lookup: F,
    steps: Vec<EnvStep>,
}

impl<F: Fn(&str) -> Option<String>> EnvPlan<F> {
    /// Creates a new [`EnvPlan`] backed by the caller's environment `lookup`.
    pub fn new(lookup: F) -> Self {
        Self {
            lookup,
            steps: Vec::new(),
        }
    }

    /// Schedules setting `name` to `value` if `lookup(name)` is currently `None`.
    pub fn set_default(&mut self, name: impl Into<String>, value: impl Into<String>) -> bool {
        let name = name.into();
        if (self.lookup)(&name).is_some() {
            return false;
        }
        self.steps.push(EnvStep::SetDefault {
            name,
            value: value.into(),
        });
        true
    }

    /// Schedules unsetting `name`.
    pub fn unset(&mut self, name: impl Into<String>) {
        self.steps.push(EnvStep::Unset { name: name.into() });
    }

    /// Returns the planned steps slice.
    pub fn steps(&self) -> &[EnvStep] {
        &self.steps
    }

    /// Consumes the plan and returns all planned steps.
    pub fn into_steps(self) -> Vec<EnvStep> {
        self.steps
    }
}

/// Outcome of [`SettingsStore::load`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loaded {
    /// Existing file was read and parsed.
    File,
    /// File did not exist yet.
    Missing,
    /// File existed (or was unreadable) and could not be read; store tracks `unread`.
    Unreadable,
}

/// Outcome of [`SettingsStore::save`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveOutcome {
    /// Written directly without needing a late merge.
    Written,
    /// Previously unreadable file became readable and was merged under new changes.
    MergedFromFile,
}

/// Path-neutral save failure storing only `io::ErrorKind` (`M10`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveError {
    /// The existing file is still unreadable; refusing to overwrite it.
    StillUnreadable,
    /// Creating or opening the temporary file failed.
    Create(io::ErrorKind),
    /// Writing or syncing the temporary file failed.
    Write(io::ErrorKind),
    /// Renaming the temporary file into place failed.
    Rename(io::ErrorKind),
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SaveError::StillUnreadable => {
                write!(
                    f,
                    "settings file is still unreadable; refusing to overwrite"
                )
            }
            SaveError::Create(kind) => {
                write!(f, "could not create temporary settings file: {kind}")
            }
            SaveError::Write(kind) => write!(f, "could not write temporary settings file: {kind}"),
            SaveError::Rename(kind) => write!(f, "could not replace settings file: {kind}"),
        }
    }
}

impl std::error::Error for SaveError {}

/// Validation error returned by [`SettingsStore::try_set`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsKeyError {
    /// Key is empty or contains forbidden characters (`\r`, `\n`, `=`, `\0`).
    InvalidKey,
    /// Value contains forbidden characters (`\r`, `\n`, `\0`).
    InvalidValue,
    /// Key starts with `'['`, which would spoof an INI `[section]` header.
    WouldFormSectionHeader,
}

impl fmt::Display for SettingsKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SettingsKeyError::InvalidKey => write!(f, "invalid settings key"),
            SettingsKeyError::InvalidValue => write!(f, "invalid settings value"),
            SettingsKeyError::WouldFormSectionHeader => {
                write!(f, "settings key must not start with '['")
            }
        }
    }
}

impl std::error::Error for SettingsKeyError {}

/// Persistent INI settings store with atomic saves and env-plan support.
#[derive(Debug, Clone)]
pub struct SettingsStore {
    path: PathBuf,
    entries: Vec<(String, String)>,
    dirty_keys: BTreeSet<String>,
    removed_keys: BTreeSet<String>,
    mappings: Vec<Mapping>,
    restart_keys: BTreeSet<String>,
    env_from_config: BTreeSet<String>,
    generation: u64,
    unread: bool,
    loaded_snapshot: BTreeMap<String, String>,
}

impl SettingsStore {
    /// Creates a new empty [`SettingsStore`] targeting `path`.
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            entries: Vec::new(),
            dirty_keys: BTreeSet::new(),
            removed_keys: BTreeSet::new(),
            mappings: Vec::new(),
            restart_keys: BTreeSet::new(),
            env_from_config: BTreeSet::new(),
            generation: 0,
            unread: false,
            loaded_snapshot: BTreeMap::new(),
        }
    }

    /// Configures key-to-environment-variable mappings.
    pub fn with_mappings(mut self, mappings: Vec<Mapping>) -> Self {
        for m in &mappings {
            if m.restart {
                self.restart_keys.insert(m.key.clone());
            }
        }
        self.mappings = mappings;
        self
    }

    /// Adds extra keys that mark [`SettingsStore::needs_restart`] when changed.
    pub fn with_restart_keys(mut self, keys: impl IntoIterator<Item = String>) -> Self {
        self.restart_keys.extend(keys);
        self
    }

    /// Returns the configured settings file path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Reads and parses the backing file into memory.
    pub fn load(&mut self) -> Loaded {
        self.entries.clear();
        self.dirty_keys.clear();
        self.removed_keys.clear();
        self.loaded_snapshot.clear();
        match read_file(&self.path) {
            FileRead::Ok(text) => {
                parse_into(&text, &mut self.entries);
                for (k, v) in &self.entries {
                    self.loaded_snapshot.insert(k.clone(), v.clone());
                }
                self.unread = false;
                self.generation = self.generation.wrapping_add(1);
                Loaded::File
            }
            FileRead::Missing => {
                self.unread = false;
                Loaded::Missing
            }
            FileRead::Failed => {
                self.unread = true;
                Loaded::Unreadable
            }
        }
    }

    /// Returns the stored value for `key`, if present.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Parses `key` as `i32`.
    pub fn get_int(&self, key: &str) -> Option<i32> {
        self.get(key)?.parse().ok()
    }

    /// Parses `key` as `i64`.
    pub fn get_int64(&self, key: &str) -> Option<i64> {
        self.get(key)?.parse().ok()
    }

    /// Parses `key` as `f64`.
    pub fn get_float(&self, key: &str) -> Option<f64> {
        self.get(key)?.parse().ok().filter(|v: &f64| v.is_finite())
    }

    /// Parses `key` as boolean (`1`/`true`/`yes`/`on` vs `0`/`false`/`no`/`off`).
    pub fn get_bool(&self, key: &str) -> Option<bool> {
        match self.get(key)?.to_ascii_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => Some(true),
            "0" | "false" | "no" | "off" => Some(false),
            _ => None,
        }
    }

    /// Returns all key/value entries in insertion order.
    pub fn all(&self) -> &[(String, String)] {
        &self.entries
    }

    /// Returns the monotonically incrementing store mutation generation counter.
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Validates `key` and `value` before inserting or updating in place.
    pub fn try_set(&mut self, key: &str, value: &str) -> Result<(), SettingsKeyError> {
        let key = trim_ini(key);
        if key.starts_with('[') {
            return Err(SettingsKeyError::WouldFormSectionHeader);
        }
        if key.is_empty() || key.contains(['=', '[', ']']) || key.chars().any(char::is_control) {
            return Err(SettingsKeyError::InvalidKey);
        }
        if value.chars().any(|c| c.is_control() && c != '\t') {
            return Err(SettingsKeyError::InvalidValue);
        }
        self.removed_keys.remove(key);
        self.dirty_keys.insert(key.to_owned());
        if let Some(existing) = self.entries.iter_mut().find(|(k, _)| k == key) {
            existing.1 = value.to_owned();
        } else {
            self.entries.push((key.to_owned(), value.to_owned()));
        }
        self.generation = self.generation.wrapping_add(1);
        Ok(())
    }

    /// Sets `key` to `value`, returning `false` if validation fails.
    pub fn set(&mut self, key: &str, value: &str) -> bool {
        self.try_set(key, value).is_ok()
    }

    /// Removes `key` if present, returning `true` when removed.
    pub fn remove(&mut self, key: &str) -> bool {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == key) {
            self.entries.remove(pos);
            self.dirty_keys.remove(key);
            self.removed_keys.insert(key.to_owned());
            self.generation = self.generation.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Returns `true` when any restart-sensitive key differs from its loaded value.
    pub fn needs_restart(&self) -> bool {
        for key in &self.restart_keys {
            let loaded = self.loaded_snapshot.get(key).map(String::as_str);
            let current = self.get(key);
            if loaded != current {
                return true;
            }
        }
        false
    }

    /// Builds a side-effect-free [`EnvPlan`] from the current mappings.
    pub fn env_plan<F: Fn(&str) -> Option<String>>(&self, lookup: F) -> EnvPlan<F> {
        let mut plan = EnvPlan::new(lookup);
        for mapping in &self.mappings {
            match self.get(&mapping.key) {
                Some(val) => {
                    plan.set_default(mapping.env.clone(), val.to_owned());
                }
                None if self.env_from_config.contains(&mapping.env) => {
                    plan.unset(mapping.env.clone());
                }
                None => {}
            }
        }
        plan
    }

    /// Records that `env_name` was applied from config (so future removal can unset it).
    pub fn mark_env_applied(&mut self, env_name: &str) {
        self.env_from_config.insert(env_name.to_owned());
    }

    /// Returns `true` if `env_name` was previously recorded via [`SettingsStore::mark_env_applied`].
    pub fn is_env_from_config(&self, env_name: &str) -> bool {
        self.env_from_config.contains(env_name)
    }

    fn render(entries: &[(String, String)]) -> String {
        let mut out = String::new();
        // Pass 1: bare keys (including leading-dot keys like ".dot").
        for (key, value) in entries {
            let (sec, _) = section_of(key);
            if sec.is_empty() {
                out.push_str(key);
                out.push_str(" = ");
                out.push_str(value);
                out.push('\n');
            }
        }
        // Pass 2: sectioned keys grouped by section name.
        let mut sections: Vec<(String, Vec<(&str, &str)>)> = Vec::new();
        for (key, value) in entries {
            let (sec, rest) = section_of(key);
            if sec.is_empty() {
                continue;
            }
            if let Some((_, items)) = sections.iter_mut().find(|(name, _)| name == sec) {
                items.push((rest, value.as_str()));
            } else {
                sections.push((sec.to_owned(), vec![(rest, value.as_str())]));
            }
        }
        for (sec, items) in sections {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push('[');
            out.push_str(&sec);
            out.push_str("]\n");
            for (rest, value) in items {
                out.push_str(rest);
                out.push_str(" = ");
                out.push_str(value);
                out.push('\n');
            }
        }
        out
    }

    /// Atomically saves settings to disk via `<path>.tmp`, `sync_all()`, and `rename`.
    ///
    /// If the previous [`SettingsStore::load`] returned [`Loaded::Unreadable`],
    /// refuses to overwrite while the file remains unreadable; if it has become
    /// readable, merges existing entries underneath newly changed keys and
    /// returns [`SaveOutcome::MergedFromFile`]. On write/sync/rename failure,
    /// cleans up `<path>.tmp` (if it is a file) and restores `self.unread = true`
    /// when a merge was attempted.
    pub fn save(&mut self) -> Result<SaveOutcome, SaveError> {
        let mut outcome = SaveOutcome::Written;
        let to_write = if self.unread {
            match read_file(&self.path) {
                FileRead::Failed => return Err(SaveError::StillUnreadable),
                FileRead::Missing => {
                    self.unread = false;
                    self.entries.clone()
                }
                FileRead::Ok(text) => {
                    let mut merged = parse(&text);
                    for (k, v) in &self.entries {
                        if self.dirty_keys.contains(k) {
                            if let Some(existing) = merged.iter_mut().find(|(mk, _)| mk == k) {
                                existing.1 = v.clone();
                            } else {
                                merged.push((k.clone(), v.clone()));
                            }
                        }
                    }
                    merged.retain(|(k, _)| !self.removed_keys.contains(k));
                    self.unread = false;
                    outcome = SaveOutcome::MergedFromFile;
                    merged
                }
            }
        } else {
            self.entries.clone()
        };

        let rendered = Self::render(&to_write);
        if let Some(parent) = self.path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|e| {
                if outcome == SaveOutcome::MergedFromFile {
                    self.unread = true;
                }
                SaveError::Create(e.kind())
            })?;
        }

        let mut tmp_os = self.path.as_os_str().to_os_string();
        tmp_os.push(".tmp");
        let tmp_path = PathBuf::from(tmp_os);

        let write_result = (|| -> Result<(), SaveError> {
            let mut file = File::create(&tmp_path).map_err(|e| SaveError::Create(e.kind()))?;
            if let Err(e) = file
                .write_all(rendered.as_bytes())
                .and_then(|()| file.sync_all())
            {
                drop(file);
                let _ = fs::remove_file(&tmp_path);
                return Err(SaveError::Write(e.kind()));
            }
            drop(file);
            if let Err(e) = fs::rename(&tmp_path, &self.path) {
                let _ = fs::remove_file(&tmp_path);
                return Err(SaveError::Rename(e.kind()));
            }
            Ok(())
        })();

        if let Err(err) = write_result {
            if outcome == SaveOutcome::MergedFromFile {
                self.unread = true;
            }
            return Err(err);
        }

        if outcome == SaveOutcome::MergedFromFile {
            self.entries = to_write;
        }
        self.dirty_keys.clear();
        self.removed_keys.clear();
        Ok(outcome)
    }
}
