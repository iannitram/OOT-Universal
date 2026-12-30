//! Materialises the pinned ProjectReLink base plus an ordered, hash-verified patch series
//! into a private staging directory.
//!
//! The base is never vendored: the pinned commit is read from a local git object database
//! (no network). The patch series is described by a manifest (`patches.manifest`). Each patch
//! names its file, its SHA-256, and the files it touches with the SHA-256 expected before and
//! after it is applied. Everything fails closed: any mismatch removes the staging directory.
//!
//! The provenance returned names the pin separately from the patched files, so patched build
//! evidence is never mistaken for the unmodified pin.

use crate::{encode_hex, valid_hex};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// First non-comment line of a patch manifest.
pub const MANIFEST_FORMAT: &str = "oot-relink-patches.v1";

/// Embedded manifest for the default ordered ProjectReLink patch series shipped with this repo.
pub const DEFAULT_RELINK_PATCH_MANIFEST_TEXT: &str = include_str!("../patches/patches.manifest");

/// Embedded patch file name and exact LF bytes for the default ProjectReLink patch series.
pub const DEFAULT_RELINK_PATCH_FILES: &[(&str, &[u8])] = &[(
    "0001-adaptive-controller-prompts.patch",
    include_bytes!("../patches/0001-adaptive-controller-prompts.patch"),
)];

/// Parses the embedded default ProjectReLink patch manifest.
///
/// # Panics
/// Panics only if the compile-time embedded `patches/patches.manifest` is malformed.
#[must_use]
pub fn default_relink_patch_manifest() -> PatchManifest {
    PatchManifest::parse(DEFAULT_RELINK_PATCH_MANIFEST_TEXT)
        .expect("embedded crates/build/patches/patches.manifest must be valid")
}

/// Materialises the embedded default ProjectReLink patch files into `patch_dir` and returns the
/// parsed [`PatchManifest`]. Each file's SHA-256 is verified against the manifest after writing.
pub fn write_default_relink_patches(patch_dir: &Path) -> Result<PatchManifest, SourceError> {
    let manifest = default_relink_patch_manifest();
    fs::create_dir_all(patch_dir).map_err(|e| io_err("creating default patch directory", e))?;
    for (name, bytes) in DEFAULT_RELINK_PATCH_FILES {
        let dest = patch_dir.join(name);
        fs::write(&dest, bytes).map_err(|e| io_err(&format!("writing default patch {name}"), e))?;
    }
    let manifest_path = patch_dir.join("patches.manifest");
    fs::write(
        &manifest_path,
        DEFAULT_RELINK_PATCH_MANIFEST_TEXT.as_bytes(),
    )
    .map_err(|e| io_err("writing default patches.manifest", e))?;
    for entry in &manifest.patches {
        let _ = read_patch(patch_dir, entry)?;
    }
    Ok(manifest)
}

/// Embedded manifest for the default ordered Linux/SteamOS ProjectReLink patch series.
pub const DEFAULT_LINUX_RELINK_PATCH_MANIFEST_TEXT: &str =
    include_str!("../patches/patches-linux.manifest");

/// Embedded patch file names and exact LF bytes for the default Linux/SteamOS patch series.
pub const DEFAULT_LINUX_RELINK_PATCH_FILES: &[(&str, &[u8])] = &[
    (
        "0000-relink-linux-portability.patch",
        include_bytes!("../patches/0000-relink-linux-portability.patch"),
    ),
    (
        "0001-adaptive-controller-prompts.patch",
        include_bytes!("../patches/0001-adaptive-controller-prompts.patch"),
    ),
    (
        "0002-radv-igpu-visual-and-taau-fixes.patch",
        include_bytes!("../patches/0002-radv-igpu-visual-and-taau-fixes.patch"),
    ),
];

/// Parses the embedded default Linux/SteamOS ProjectReLink patch manifest.
///
/// # Panics
/// Panics only if the compile-time embedded `patches/patches-linux.manifest` is malformed.
#[must_use]
pub fn default_linux_relink_patch_manifest() -> PatchManifest {
    PatchManifest::parse(DEFAULT_LINUX_RELINK_PATCH_MANIFEST_TEXT)
        .expect("embedded crates/build/patches/patches-linux.manifest must be valid")
}

/// Materialises the embedded default Linux/SteamOS ProjectReLink patch files into `patch_dir`
/// and returns the parsed [`PatchManifest`]. Each file's SHA-256 is verified after writing.
pub fn write_default_linux_relink_patches(patch_dir: &Path) -> Result<PatchManifest, SourceError> {
    let manifest = default_linux_relink_patch_manifest();
    fs::create_dir_all(patch_dir)
        .map_err(|e| io_err("creating default linux patch directory", e))?;
    for (name, bytes) in DEFAULT_LINUX_RELINK_PATCH_FILES {
        let dest = patch_dir.join(name);
        fs::write(&dest, bytes)
            .map_err(|e| io_err(&format!("writing default linux patch {name}"), e))?;
    }
    let manifest_path = patch_dir.join("patches-linux.manifest");
    fs::write(
        &manifest_path,
        DEFAULT_LINUX_RELINK_PATCH_MANIFEST_TEXT.as_bytes(),
    )
    .map_err(|e| io_err("writing default patches-linux.manifest", e))?;
    for entry in &manifest.patches {
        let _ = read_patch(patch_dir, entry)?;
    }
    Ok(manifest)
}

/// Largest single file read from the pinned tree.
const MAX_BLOB_BYTES: u64 = 256 * 1024 * 1024;
/// Largest patch file accepted.
const MAX_PATCH_BYTES: u64 = 8 * 1024 * 1024;

/// A path inside the source tree, with the SHA-256 of its bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHash {
    pub path: String,
    pub sha256: String,
}

/// One patch of the series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchEntry {
    /// File name, resolved against the patch directory.
    pub name: String,
    /// SHA-256 of the patch file.
    pub sha256: String,
    /// Touched files and their hashes before this patch.
    pub before: Vec<FileHash>,
    /// The same files and their hashes after this patch.
    pub after: Vec<FileHash>,
}

/// The pin and the ordered patch series.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchManifest {
    /// Full 40-hex commit id of the pinned base.
    pub pin: String,
    pub patches: Vec<PatchEntry>,
}

/// What was staged. The pin names the unmodified base; `patched_files` are the hashes of the
/// files the series changed, in their final state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceProvenance {
    pub pin: String,
    /// SHA-256 over the canonical form of the manifest (pin, order, patch and file hashes).
    pub series_digest: String,
    /// Files exported from the pinned tree.
    pub file_count: usize,
    pub patch_count: usize,
    /// Sorted by path.
    pub patched_files: Vec<FileHash>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceError {
    Manifest(String),
    PinNotFound {
        pin: String,
    },
    StagingExists(PathBuf),
    /// The pinned tree holds something other than a regular file (a symlink or submodule),
    /// or a path that cannot be staged safely.
    UnsupportedEntry(String),
    PatchHashMismatch {
        name: String,
        expected: String,
        found: String,
    },
    DonorMismatch {
        path: String,
        expected: String,
        found: String,
    },
    PatchScope {
        name: String,
        detail: String,
    },
    PatchRejected {
        name: String,
        detail: String,
    },
    PatchedMismatch {
        path: String,
        expected: String,
        found: String,
    },
    Git(String),
    Io(String),
}

impl fmt::Display for SourceError {
    // Format a diagnostic describing manifest, git export, patch scope, or hash failures.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Manifest(m) => write!(f, "patch manifest: {m}"),
            Self::PinNotFound { pin } => {
                write!(f, "pinned commit {pin} is not a commit in the git objects")
            }
            Self::StagingExists(p) => write!(f, "staging directory {} already exists", p.display()),
            Self::UnsupportedEntry(p) => write!(f, "the pinned tree has an unsupported entry: {p}"),
            Self::PatchHashMismatch {
                name,
                expected,
                found,
            } => write!(f, "patch {name}: expected {expected}, found {found}"),
            Self::DonorMismatch {
                path,
                expected,
                found,
            } => write!(f, "{path} before patch: expected {expected}, found {found}"),
            Self::PatchScope { name, detail } => {
                write!(
                    f,
                    "patch {name} touches files it does not declare: {detail}"
                )
            }
            Self::PatchRejected { name, detail } => {
                write!(f, "patch {name} did not apply cleanly: {detail}")
            }
            Self::PatchedMismatch {
                path,
                expected,
                found,
            } => write!(f, "{path} after patch: expected {expected}, found {found}"),
            Self::Git(m) => write!(f, "git: {m}"),
            Self::Io(m) => write!(f, "i/o: {m}"),
        }
    }
}

impl std::error::Error for SourceError {}

// Attach a short operation context to an `io::Error`.
fn io_err(context: &str, e: std::io::Error) -> SourceError {
    SourceError::Io(format!("{context}: {e}"))
}

// Compute the lowercase hex SHA-256 digest of `bytes`.
fn sha256_hex(bytes: &[u8]) -> String {
    encode_hex(&Sha256::digest(bytes))
}

/// A relative, forward-slash path of plain components.
fn is_safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':', '\0'])
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

// Restrict patch filenames to single non-hidden portable filenames (`[A-Za-z0-9._-]`).
fn is_safe_patch_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl PatchManifest {
    /// Parses the manifest text. Lines are `format`, `pin`, `patch <name> <sha256>`, and
    /// `before`/`after <path> <sha256>` for the last patch. `#` lines and blank lines are
    /// ignored. Every file a patch touches must be listed under both `before` and `after`.
    pub fn parse(text: &str) -> Result<Self, SourceError> {
        let bad = |m: String| SourceError::Manifest(m);
        let mut saw_format = false;
        let mut pin: Option<String> = None;
        let mut patches: Vec<PatchEntry> = Vec::new();
        for (index, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let at = index + 1;
            let words: Vec<&str> = line.split_whitespace().collect();
            if !saw_format {
                if words != ["format", MANIFEST_FORMAT] {
                    return Err(bad(format!(
                        "line {at}: expected `format {MANIFEST_FORMAT}`"
                    )));
                }
                saw_format = true;
                continue;
            }
            match words.as_slice() {
                ["pin", id] => {
                    if pin.is_some() || !patches.is_empty() {
                        return Err(bad(format!("line {at}: pin must come once, first")));
                    }
                    if !valid_hex(id, 40) {
                        return Err(bad(format!("line {at}: pin must be 40 lowercase hex")));
                    }
                    pin = Some((*id).to_string());
                }
                ["patch", name, digest] => {
                    if pin.is_none() {
                        return Err(bad(format!("line {at}: patch before pin")));
                    }
                    if !is_safe_patch_name(name) {
                        return Err(bad(format!("line {at}: unsafe patch name")));
                    }
                    if !valid_hex(digest, 64) {
                        return Err(bad(format!("line {at}: SHA-256 must be 64 lowercase hex")));
                    }
                    if patches.iter().any(|p| p.name == *name) {
                        return Err(bad(format!("line {at}: duplicate patch {name}")));
                    }
                    patches.push(PatchEntry {
                        name: (*name).to_string(),
                        sha256: (*digest).to_string(),
                        before: Vec::new(),
                        after: Vec::new(),
                    });
                }
                [kind @ ("before" | "after"), path, digest] => {
                    let Some(patch) = patches.last_mut() else {
                        return Err(bad(format!("line {at}: {kind} outside a patch")));
                    };
                    if !is_safe_relative_path(path) {
                        return Err(bad(format!("line {at}: unsafe path")));
                    }
                    if !valid_hex(digest, 64) {
                        return Err(bad(format!("line {at}: SHA-256 must be 64 lowercase hex")));
                    }
                    let list = if *kind == "before" {
                        &mut patch.before
                    } else {
                        &mut patch.after
                    };
                    if list.iter().any(|f| f.path == *path) {
                        return Err(bad(format!("line {at}: duplicate {kind} path")));
                    }
                    list.push(FileHash {
                        path: (*path).to_string(),
                        sha256: (*digest).to_string(),
                    });
                }
                _ => return Err(bad(format!("line {at}: not understood"))),
            }
        }
        if !saw_format {
            return Err(bad("missing format line".into()));
        }
        let Some(pin) = pin else {
            return Err(bad("missing pin".into()));
        };
        if patches.is_empty() {
            return Err(bad("no patches listed".into()));
        }
        // Ensure every patch declares a non-empty, matching set of `before` and `after` files.
        for patch in &patches {
            let before: BTreeSet<&str> = patch.before.iter().map(|f| f.path.as_str()).collect();
            let after: BTreeSet<&str> = patch.after.iter().map(|f| f.path.as_str()).collect();
            if before.is_empty() || before != after {
                return Err(bad(format!(
                    "patch {}: before and after must list the same, non-empty files",
                    patch.name
                )));
            }
        }
        Ok(Self { pin, patches })
    }

    /// SHA-256 over a canonical rendering: the pin, then each patch in order with its file
    /// hashes sorted by path. Comments and spacing in the manifest do not change it.
    pub fn series_digest(&self) -> String {
        let mut text = format!("{MANIFEST_FORMAT}\npin {}\n", self.pin);
        for patch in &self.patches {
            text.push_str(&format!("patch {} {}\n", patch.name, patch.sha256));
            for (kind, files) in [("before", &patch.before), ("after", &patch.after)] {
                let mut sorted: Vec<&FileHash> = files.iter().collect();
                sorted.sort_by(|a, b| a.path.cmp(&b.path));
                for file in sorted {
                    text.push_str(&format!("{kind} {} {}\n", file.path, file.sha256));
                }
            }
        }
        sha256_hex(text.as_bytes())
    }
}

// Construct a `git --git-dir` command isolated from system config and inherited
// object/alternate/namespace environment overrides.
fn git(git_dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .arg("--git-dir")
        .arg(git_dir)
        .args(["-c", "core.autocrlf=false", "-c", "core.safecrlf=false"])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_NAMESPACE");
    command
}

// Execute a git command with closed stdin and capture its output.
fn run_git(mut command: Command) -> Result<std::process::Output, SourceError> {
    command
        .stdin(Stdio::null())
        .output()
        .map_err(|e| io_err("running git", e))
}

// Confirm `pin` resolves to an exact commit object inside `git_dir` without network access.
fn verify_pin(git_dir: &Path, pin: &str) -> Result<(), SourceError> {
    let mut command = git(git_dir);
    command.args(["rev-parse", "--verify", "--quiet"]);
    command.arg(format!("{pin}^{{commit}}"));
    let output = run_git(command)?;
    let printed = String::from_utf8_lossy(&output.stdout);
    if output.status.success() && printed.trim() == pin {
        Ok(())
    } else {
        Err(SourceError::PinNotFound {
            pin: pin.to_string(),
        })
    }
}

struct TreeEntry {
    executable: bool,
    oid: String,
    path: String,
}

// List every entry in `pin`'s tree via `git ls-tree -r -z`, rejecting symlinks,
// submodules, non-blob entries, and unsafe relative paths.
fn list_tree(git_dir: &Path, pin: &str) -> Result<Vec<TreeEntry>, SourceError> {
    let mut command = git(git_dir);
    command.args(["ls-tree", "-r", "-z", "--full-tree", pin]);
    let output = run_git(command)?;
    if !output.status.success() {
        return Err(SourceError::Git("ls-tree failed".into()));
    }
    let mut entries = Vec::new();
    for record in output.stdout.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let text = std::str::from_utf8(record)
            .map_err(|_| SourceError::UnsupportedEntry("non-UTF-8 path".into()))?;
        let (meta, path) = text
            .split_once('\t')
            .ok_or_else(|| SourceError::Git("unreadable ls-tree record".into()))?;
        let mut parts = meta.split(' ');
        let (mode, kind, oid) = (parts.next(), parts.next(), parts.next());
        let (Some(mode), Some("blob"), Some(oid)) = (mode, kind, oid) else {
            return Err(SourceError::UnsupportedEntry(path.to_string()));
        };
        if !matches!(mode, "100644" | "100755")
            || !is_safe_relative_path(path)
            || !valid_hex(oid, 40)
        {
            return Err(SourceError::UnsupportedEntry(path.to_string()));
        }
        entries.push(TreeEntry {
            executable: mode == "100755",
            oid: oid.to_string(),
            path: path.to_string(),
        });
    }
    Ok(entries)
}

// Stream every verified blob from `pin` via a single `git cat-file --batch`
// process into `staging`, enforcing `MAX_BLOB_BYTES` and executable mode bits.
fn export_tree(git_dir: &Path, pin: &str, staging: &Path) -> Result<usize, SourceError> {
    let entries = list_tree(git_dir, pin)?;
    let mut command = git(git_dir);
    command
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command.spawn().map_err(|e| io_err("starting git", e))?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
    let result = (|| -> Result<(), SourceError> {
        for entry in &entries {
            writeln!(stdin, "{}", entry.oid)
                .and_then(|()| stdin.flush())
                .map_err(|e| io_err("asking git for an object", e))?;
            let mut header = String::new();
            stdout
                .read_line(&mut header)
                .map_err(|e| io_err("reading git output", e))?;
            let mut words = header.split_whitespace();
            let size = match (words.next(), words.next(), words.next()) {
                (Some(oid), Some("blob"), Some(size)) if oid == entry.oid => size
                    .parse::<u64>()
                    .map_err(|_| SourceError::Git("unreadable object size".into()))?,
                _ => {
                    return Err(SourceError::Git(format!(
                        "object missing for {}",
                        entry.path
                    )))
                }
            };
            if size > MAX_BLOB_BYTES {
                return Err(SourceError::UnsupportedEntry(entry.path.clone()));
            }
            let mut content = vec![0u8; size as usize];
            stdout
                .read_exact(&mut content)
                .map_err(|e| io_err("reading an object", e))?;
            let mut newline = [0u8; 1];
            stdout
                .read_exact(&mut newline)
                .map_err(|e| io_err("reading an object", e))?;
            let destination = staging.join(&entry.path);
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent).map_err(|e| io_err("creating a directory", e))?;
            }
            fs::write(&destination, &content).map_err(|e| io_err("writing a file", e))?;
            #[cfg(unix)]
            if entry.executable {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&destination, fs::Permissions::from_mode(0o755))
                    .map_err(|e| io_err("setting a mode", e))?;
            }
            #[cfg(not(unix))]
            let _ = entry.executable;
        }
        Ok(())
    })();
    drop(stdin);
    if result.is_err() {
        // git may be blocked writing the rest of a blob into a pipe nobody reads any more.
        let _ = child.kill();
    }
    drop(stdout);
    let status = child.wait().map_err(|e| io_err("waiting for git", e))?;
    result?;
    if !status.success() {
        return Err(SourceError::Git("cat-file failed".into()));
    }
    Ok(entries.len())
}

// Read and SHA-256 hash a file in staging, returning `None` if absent/unreadable.
fn hash_file(path: &Path) -> Option<String> {
    fs::read(path).ok().map(|bytes| sha256_hex(&bytes))
}

// Verify every declared file in `files` inside `staging` matches its expected SHA-256.
fn check_files(
    staging: &Path,
    files: &[FileHash],
    mismatch: fn(String, String, String) -> SourceError,
) -> Result<(), SourceError> {
    for file in files {
        let found = hash_file(&staging.join(&file.path)).unwrap_or_else(|| "missing".into());
        if found != file.sha256 {
            return Err(mismatch(file.path.clone(), file.sha256.clone(), found));
        }
    }
    Ok(())
}

// Invoke `git apply` inside `staging` with `GIT_CEILING_DIRECTORIES` and clean git
// env vars so git never discovers or mutates an enclosing repository.
fn git_apply(staging: &Path, patch: &[u8], numstat: bool) -> std::io::Result<std::process::Output> {
    let mut command = Command::new("git");
    command
        .args(["-c", "core.autocrlf=false", "-c", "core.safecrlf=false"])
        .arg("apply")
        .arg("--whitespace=nowarn");
    if numstat {
        command.arg("--numstat");
    }
    let ceiling = std::path::absolute(staging)
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_default();
    let mut child = command
        .arg("-")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .env_remove("GIT_ALTERNATE_OBJECT_DIRECTORIES")
        .env_remove("GIT_NAMESPACE")
        // Never discover an enclosing repository: stop the search at the staging parent.
        .env("GIT_CEILING_DIRECTORIES", ceiling)
        .current_dir(staging)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let bytes = patch.to_vec();
    // A thread feeds stdin so a large patch cannot deadlock against git's output pipes.
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(&bytes);
    });
    let output = child.wait_with_output();
    let _ = writer.join();
    output
}

// Dry-run `git apply --numstat` to verify the patch touches only its declared
// files, then apply the patch to `staging`.
fn apply_patch(staging: &Path, patch: &PatchEntry, bytes: &[u8]) -> Result<(), SourceError> {
    let scope = |detail: String| SourceError::PatchScope {
        name: patch.name.clone(),
        detail,
    };
    let rejected = |detail: String| SourceError::PatchRejected {
        name: patch.name.clone(),
        detail,
    };
    let listing = git_apply(staging, bytes, true).map_err(|e| io_err("running git apply", e))?;
    if !listing.status.success() {
        return Err(rejected(
            String::from_utf8_lossy(&listing.stderr).trim().to_string(),
        ));
    }
    let mut touched = BTreeSet::new();
    for line in String::from_utf8_lossy(&listing.stdout).lines() {
        let path = line.splitn(3, '\t').nth(2).unwrap_or_default();
        touched.insert(path.to_string());
    }
    let declared: BTreeSet<String> = patch.before.iter().map(|f| f.path.clone()).collect();
    if touched != declared {
        return Err(scope(format!("touches {touched:?}, declares {declared:?}")));
    }
    let applied = git_apply(staging, bytes, false).map_err(|e| io_err("running git apply", e))?;
    if !applied.status.success() {
        let detail = format!(
            "{}{}",
            String::from_utf8_lossy(&applied.stdout),
            String::from_utf8_lossy(&applied.stderr)
        );
        return Err(rejected(detail.trim().to_string()));
    }
    Ok(())
}

// Read a patch file under `MAX_PATCH_BYTES` and verify its SHA-256 matches `patch.sha256`.
fn read_patch(dir: &Path, patch: &PatchEntry) -> Result<Vec<u8>, SourceError> {
    let path = dir.join(&patch.name);
    let file = fs::File::open(&path).map_err(|e| io_err(&format!("opening {}", patch.name), e))?;
    let mut bytes = Vec::new();
    file.take(MAX_PATCH_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| io_err(&format!("reading {}", patch.name), e))?;
    if bytes.len() as u64 > MAX_PATCH_BYTES {
        return Err(SourceError::PatchHashMismatch {
            name: patch.name.clone(),
            expected: patch.sha256.clone(),
            found: "oversize".into(),
        });
    }
    let found = sha256_hex(&bytes);
    if found != patch.sha256 {
        return Err(SourceError::PatchHashMismatch {
            name: patch.name.clone(),
            expected: patch.sha256.clone(),
            found,
        });
    }
    Ok(bytes)
}

// Export the pinned base tree into `staging`, then verify and apply each patch in
// order while checking pre- and post-patch SHA-256 hashes of all touched files.
fn stage_inner(
    git_dir: &Path,
    manifest: &PatchManifest,
    patch_dir: &Path,
    staging: &Path,
) -> Result<SourceProvenance, SourceError> {
    let file_count = export_tree(git_dir, &manifest.pin, staging)?;
    let mut patched: BTreeMap<String, String> = BTreeMap::new();
    for patch in &manifest.patches {
        let bytes = read_patch(patch_dir, patch)?;
        check_files(staging, &patch.before, |path, expected, found| {
            SourceError::DonorMismatch {
                path,
                expected,
                found,
            }
        })?;
        apply_patch(staging, patch, &bytes)?;
        check_files(staging, &patch.after, |path, expected, found| {
            SourceError::PatchedMismatch {
                path,
                expected,
                found,
            }
        })?;
        for file in &patch.after {
            patched.insert(file.path.clone(), file.sha256.clone());
        }
    }
    Ok(SourceProvenance {
        pin: manifest.pin.clone(),
        series_digest: manifest.series_digest(),
        file_count,
        patch_count: manifest.patches.len(),
        patched_files: patched
            .into_iter()
            .map(|(path, sha256)| FileHash { path, sha256 })
            .collect(),
    })
}

/// Exports the pinned commit from `git_dir` into the new directory `staging`, then applies
/// the manifest's patches in order, checking every hash. `staging` must not exist. On any
/// error it is removed. Symlinks and submodules in the pinned tree are refused.
pub fn stage_relink_source(
    git_dir: &Path,
    manifest: &PatchManifest,
    patch_dir: &Path,
    staging: &Path,
) -> Result<SourceProvenance, SourceError> {
    // Validate pin syntax and presence in `git_dir`, create an exclusive `staging`
    // directory, and clean it up if export or any patch verification fails.
    if !valid_hex(&manifest.pin, 40) {
        return Err(SourceError::Manifest("pin must be 40 lowercase hex".into()));
    }
    verify_pin(git_dir, &manifest.pin)?;
    if staging.exists() {
        return Err(SourceError::StagingExists(staging.to_path_buf()));
    }
    if let Some(parent) = staging.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|e| io_err("creating the staging parent", e))?;
    }
    fs::create_dir(staging).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AlreadyExists {
            SourceError::StagingExists(staging.to_path_buf())
        } else {
            io_err("creating the staging directory", e)
        }
    })?;
    let result = stage_inner(git_dir, manifest, patch_dir, staging);
    if result.is_err() {
        let _ = fs::remove_dir_all(staging);
    }
    result
}
