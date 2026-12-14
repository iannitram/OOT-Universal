//! Authored save-relay manifest for the one launcher-owned save folder.
//!
//! The manifest follows the pinned save-relay format 2: `strict_scope` is on, the
//! folder comes from the launcher (`saves_from: "launcher"`, `saves: {}`), and the
//! scope is `include` minus `exclude`. There are no slots. The game id and display
//! name are provisional until the owner chooses the permanent id.

use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Longest accepted game id.
pub const MAX_ID_LEN: usize = 64;
/// Provisional game id. The owner picks the permanent id later.
pub const PROVISIONAL_GAME_ID: &str = "oot-universal";
/// Provisional display name.
pub const PROVISIONAL_NAME: &str = "OOT Universal";

const FORMAT: &str = "2";
const SAVES_FROM: &str = "launcher";
const MAX_MANIFEST_BYTES: usize = 64 * 1024;
const CREATE_ATTEMPTS: usize = 16;
static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Names the launcher never relays. Each becomes an exclude for the entry itself and
/// for everything beneath it. Must stay in step with the forbidden-name classifier in
/// `session.rs` for the exact lowercase spellings; a unit test enforces that.
///
/// The pinned relay matches patterns case-sensitively and has no character classes, so
/// a manifest cannot exclude `Cache` or `ROMS` while the classifier (which lowercases)
/// forbids them. The launcher's pre-sync scan (`SaveRelaySession::pre_launch`) is the
/// gate for those spellings and refuses the folder before any relay call.
const EXCLUDED_NAMES: [&str; 20] = [
    "cache",
    "caches",
    "shader_cache",
    "shadercache",
    "shader-cache",
    "mesa_shader_cache",
    "key",
    "keys",
    "prod.keys",
    "title.keys",
    "*.key",
    "*.keys",
    "game_library",
    "game_libraries",
    "games",
    "library",
    "libraries",
    "libs",
    "rom",
    "roms",
];

/// A valid format 2 launcher-folder manifest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Manifest {
    id: String,
    name: String,
    include: Vec<String>,
    exclude: Vec<String>,
}

#[derive(Debug)]
pub enum ManifestError {
    InvalidId(String),
    EmptyName,
    EmptyInclude,
    InvalidPattern(String),
    /// The JSON does not describe exactly the pinned format 2 launcher manifest.
    Shape(&'static str),
    TooLarge,
    Json(serde_json::Error),
    InvalidPath(&'static str),
    Io(io::Error),
}

impl fmt::Display for ManifestError {
    /// Formats a human-readable relay manifest validation or I/O error.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidId(id) => write!(f, "invalid game id {id:?}"),
            Self::EmptyName => f.write_str("manifest name is empty"),
            Self::EmptyInclude => f.write_str("manifest include list is empty"),
            Self::InvalidPattern(p) => write!(f, "invalid pattern {p:?}"),
            Self::Shape(why) => write!(f, "manifest shape: {why}"),
            Self::TooLarge => f.write_str("manifest is too large"),
            Self::Json(e) => write!(f, "manifest json: {e}"),
            Self::InvalidPath(why) => write!(f, "invalid manifest path: {why}"),
            Self::Io(e) => write!(f, "manifest io: {e}"),
        }
    }
}

impl std::error::Error for ManifestError {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    format: String,
    id: String,
    name: String,
    strict_scope: bool,
    saves_from: String,
    saves: serde_json::Map<String, serde_json::Value>,
    include: Vec<String>,
    exclude: Vec<String>,
}

impl Manifest {
    /// Validate and build a manifest.
    pub fn new(
        id: &str,
        name: &str,
        include: Vec<String>,
        exclude: Vec<String>,
    ) -> Result<Self, ManifestError> {
        validate_id(id)?;
        if name.trim().is_empty() {
            return Err(ManifestError::EmptyName);
        }
        if include.is_empty() {
            return Err(ManifestError::EmptyInclude);
        }
        for pattern in include.iter().chain(exclude.iter()) {
            validate_pattern(pattern)?;
        }
        Ok(Self {
            id: id.to_owned(),
            name: name.to_owned(),
            include,
            exclude,
        })
    }

    /// Returns the manifest game identifier.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns the human-readable display name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the allowed path glob patterns included in sync scope.
    pub fn include(&self) -> &[String] {
        &self.include
    }

    /// Returns the excluded path glob patterns omitted from sync scope.
    pub fn exclude(&self) -> &[String] {
        &self.exclude
    }

    /// Serialize as the pinned format 2 JSON object (pretty printed, trailing newline).
    pub fn to_json(&self) -> Result<Vec<u8>, ManifestError> {
        let wire = Wire {
            format: FORMAT.to_owned(),
            id: self.id.clone(),
            name: self.name.clone(),
            strict_scope: true,
            saves_from: SAVES_FROM.to_owned(),
            saves: serde_json::Map::new(),
            include: self.include.clone(),
            exclude: self.exclude.clone(),
        };
        let mut bytes = serde_json::to_vec_pretty(&wire).map_err(ManifestError::Json)?;
        bytes.push(b'\n');
        Ok(bytes)
    }

    /// Parse and validate manifest JSON. Anything other than the pinned format 2
    /// launcher-folder shape is refused.
    pub fn parse(bytes: &[u8]) -> Result<Self, ManifestError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(ManifestError::TooLarge);
        }
        let wire: Wire = serde_json::from_slice(bytes).map_err(ManifestError::Json)?;
        if wire.format != FORMAT {
            return Err(ManifestError::Shape("format must be \"2\""));
        }
        if !wire.strict_scope {
            return Err(ManifestError::Shape("strict_scope must be true"));
        }
        if wire.saves_from != SAVES_FROM {
            return Err(ManifestError::Shape("saves_from must be \"launcher\""));
        }
        if !wire.saves.is_empty() {
            return Err(ManifestError::Shape("saves must be empty"));
        }
        Self::new(&wire.id, &wire.name, wire.include, wire.exclude)
    }

    /// Atomically publish the manifest at `path` through an exclusive sibling
    /// temporary. The parent directory must already exist.
    pub fn write_atomic(&self, path: impl AsRef<Path>) -> Result<(), ManifestError> {
        let path = path.as_ref();
        let bytes = self.to_json()?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let name = path
            .file_name()
            .ok_or(ManifestError::InvalidPath("path has no file name"))?;
        if !fs::symlink_metadata(parent)
            .map_err(ManifestError::Io)?
            .is_dir()
        {
            return Err(ManifestError::InvalidPath("parent is not a directory"));
        }
        if let Ok(meta) = fs::symlink_metadata(path) {
            if !meta.is_file() {
                return Err(ManifestError::InvalidPath("target is not a regular file"));
            }
        }
        let (temporary_path, mut temporary) =
            create_temporary(parent, name).map_err(ManifestError::Io)?;
        let result = temporary
            .write_all(&bytes)
            .and_then(|()| temporary.sync_all());
        drop(temporary);
        if let Err(error) = result.and_then(|()| fs::rename(&temporary_path, path)) {
            let _ = fs::remove_file(&temporary_path);
            return Err(ManifestError::Io(error));
        }
        #[cfg(unix)]
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(ManifestError::Io)?;
        Ok(())
    }
}

/// The manifest for the single launcher-owned save folder, with the provisional id.
/// Includes the whole folder and excludes caches, keys and game libraries.
pub fn provisional() -> Manifest {
    let exclude = EXCLUDED_NAMES
        .iter()
        .flat_map(|name| [format!("**/{name}"), format!("**/{name}/**")])
        .chain([
            "**/.save-relay-*".to_owned(),
            "**/.save-relay-*/**".to_owned(),
        ])
        .collect();
    Manifest::new(
        PROVISIONAL_GAME_ID,
        PROVISIONAL_NAME,
        vec!["**".to_owned()],
        exclude,
    )
    .expect("provisional manifest is valid")
}

/// Validates a manifest game id (`[a-z0-9][a-z0-9-]*`, up to 64 bytes, no Windows reserved
/// device names).
fn validate_id(id: &str) -> Result<(), ManifestError> {
    let bad = || ManifestError::InvalidId(id.to_owned());
    if id.is_empty() || id.len() > MAX_ID_LEN {
        return Err(bad());
    }
    if !id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(bad());
    }
    if id.starts_with('-') {
        return Err(bad());
    }
    let device = |prefix: &str| {
        id.strip_prefix(prefix)
            .is_some_and(|rest| rest.len() == 1 && matches!(rest.as_bytes()[0], b'1'..=b'9'))
    };
    if matches!(id, "con" | "prn" | "aux" | "nul") || device("com") || device("lpt") {
        return Err(bad());
    }
    Ok(())
}

/// Validates a relative POSIX glob pattern, rejecting empty segments, `..`, backslashes,
/// control characters, and `:` drive/stream prefixes.
fn validate_pattern(pattern: &str) -> Result<(), ManifestError> {
    let bad = || ManifestError::InvalidPattern(pattern.to_owned());
    if pattern.is_empty() || pattern.starts_with('/') || pattern.contains('\\') {
        return Err(bad());
    }
    if pattern.chars().any(char::is_control) {
        return Err(bad());
    }
    // A ':' would make a segment a Windows drive (`C:/x`, `C:x`) or stream name.
    if pattern.contains(':') {
        return Err(bad());
    }
    if pattern.split('/').any(|seg| seg.is_empty() || seg == "..") {
        return Err(bad());
    }
    Ok(())
}

/// Exclusively creates (`create_new`, `0o600` on Unix) a temporary manifest staging file in
/// `parent`.
fn create_temporary(
    parent: &Path,
    name: &std::ffi::OsStr,
) -> io::Result<(std::path::PathBuf, File)> {
    for _ in 0..CREATE_ATTEMPTS {
        let sequence = TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let temporary_name = format!(".oot-manifest.{}.{}.tmp", std::process::id(), sequence);
        if name.to_string_lossy().eq_ignore_ascii_case(&temporary_name) {
            continue;
        }
        let path = parent.join(temporary_name);
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        match options.open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique manifest staging file",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::classify_forbidden_name;

    /// Minimal glob: `**` segment matches zero or more segments, `*` matches any run
    /// of characters inside one segment.
    fn glob(pattern: &[&str], path: &[&str]) -> bool {
        match pattern.split_first() {
            None => path.is_empty(),
            Some((&"**", rest)) => (0..=path.len()).any(|skip| glob(rest, &path[skip..])),
            Some((seg, rest)) => path
                .split_first()
                .is_some_and(|(first, tail)| segment(seg, first) && glob(rest, tail)),
        }
    }

    fn segment(pattern: &str, text: &str) -> bool {
        match pattern.split_once('*') {
            None => pattern == text,
            Some((head, tail)) => {
                text.starts_with(head)
                    && (0..=text.len() - head.len()).any(|i| {
                        text.is_char_boundary(head.len() + i)
                            && segment(tail, &text[head.len() + i..])
                    })
            }
        }
    }

    fn in_scope(manifest: &Manifest, path: &str) -> bool {
        let parts: Vec<&str> = path.split('/').collect();
        let hit = |patterns: &[String]| {
            patterns
                .iter()
                .any(|p| glob(&p.split('/').collect::<Vec<_>>(), &parts))
        };
        hit(manifest.include()) && !hit(manifest.exclude())
    }

    #[test]
    fn scope_agrees_with_the_forbidden_name_classifier() {
        let manifest = provisional();
        let names = [
            "cache",
            "caches",
            "shader_cache",
            "shadercache",
            "shader-cache",
            "mesa_shader_cache",
            "key",
            "keys",
            "prod.keys",
            "title.keys",
            "my.key",
            "other.keys",
            "game_library",
            "game_libraries",
            "games",
            "library",
            "libraries",
            "libs",
            "rom",
            "roms",
            ".save-relay-meta.json",
            ".save-relay-lock",
            "save.dat",
            "slot1",
            "profile",
            "keychain",
            "cachefile",
            "romance",
            "monkey.txt",
            "settings.json",
        ];
        for name in names {
            let forbidden = classify_forbidden_name(name).is_some();
            assert_eq!(!in_scope(&manifest, name), forbidden, "top level {name}");
            let nested = format!("a/b/{name}");
            assert_eq!(!in_scope(&manifest, &nested), forbidden, "nested {nested}");
            let beneath = format!("{name}/file.bin");
            assert_eq!(
                !in_scope(&manifest, &beneath),
                forbidden,
                "beneath {beneath}"
            );
        }
    }

    #[test]
    fn mixed_case_spellings_are_left_to_the_launcher_scan() {
        // The relay matches case-sensitively, so the manifest cannot exclude these;
        // the classifier still forbids them, which the launcher scan enforces.
        let manifest = provisional();
        for name in [
            "Cache",
            "Shader_Cache",
            "Prod.Keys",
            "save.KEY",
            "ROMS",
            "Library",
        ] {
            assert!(classify_forbidden_name(name).is_some(), "{name}");
            assert!(in_scope(&manifest, name), "{name}");
        }
    }

    #[test]
    fn every_excluded_name_is_classified_forbidden() {
        for name in EXCLUDED_NAMES {
            let sample = name.replace('*', "x");
            assert!(classify_forbidden_name(&sample).is_some(), "{name}");
        }
    }
}
