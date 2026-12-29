// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
//! Self-contained pinned build-tool download, SHA-256 verification, logged
//! command execution, deterministic tree hashing, and Windows MSVC `vcvars`
//! environment capture.
//!
//! Uses only `std` and `sha2` (already in `crates/build/Cargo.toml`), mirroring
//! `oot_platform_support::buildtools_pins` without adding new crate dependencies.
//!
//! Adapted from `iannitram/universal-libs` `v0.4.0` @
//! `b9766eba18fad132cf24f34225b66f62abd141dc` (commit
//! `cc2b9fe01c00ee4cc5161f312b50e64a27718adc`).

use crate::encode_hex;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::error::Error;
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Maximum number of trailing output lines included on command failure.
pub const TAIL_LINES: usize = 20;

/// Streaming buffer size for SHA-256 hashing (64 KiB).
const HASH_BUF_BYTES: usize = 64 * 1024;

/// Default Windows `ProgramFiles(x86)` path.
const DEFAULT_PROGRAM_FILES_X86: &str = r"C:\Program Files (x86)";

/// Parsed SHA-256 pin manifest mapping exact URLs to 64-char lowercase hex digests.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Pins {
    entries: BTreeMap<String, String>,
}

impl Pins {
    /// Parse a pin manifest where each active line is `<64-hex-sha256>  <url>`.
    pub fn parse(manifest: &str) -> Result<Self, String> {
        let mut entries = BTreeMap::new();
        for (idx, raw) in manifest.lines().enumerate() {
            let line = raw.strip_suffix('\r').unwrap_or(raw);
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some((hash, url)) = line.split_once("  ") else {
                return Err(format!("line {}: expected '<sha256>  <url>'", idx + 1));
            };
            if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Err(format!("line {}: invalid 64-char hex sha256", idx + 1));
            }
            if url.is_empty() || url.chars().any(char::is_whitespace) {
                return Err(format!("line {}: invalid url", idx + 1));
            }
            let lower = hash.to_ascii_lowercase();
            if let Some(prev) = entries.get(url) {
                if prev != &lower {
                    return Err(format!(
                        "line {}: conflicting sha256 for duplicate url",
                        idx + 1
                    ));
                }
            } else {
                entries.insert(url.to_string(), lower);
            }
        }
        Ok(Self { entries })
    }

    /// Look up the pinned lowercase SHA-256 hex digest for `url`.
    pub fn sha256(&self, url: &str) -> Option<&str> {
        self.entries.get(url).map(String::as_str)
    }

    /// Return the number of unique pinned URLs.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Return `true` if no URLs are pinned.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Parsed environment captured from `cmd /D /V:OFF /C "... && set"`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ParsedVcEnv {
    /// Case-insensitively matched `PATH` value, if present.
    pub path: Option<String>,
    /// Remaining environment variables in deterministic order (excluding `PLATFORM`).
    pub vars: Vec<(String, String)>,
}

/// Errors returned by pinned build-tool helpers (`M10`-redacted diagnostics).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinnedToolError {
    /// Requested URL is absent from the provided [`Pins`] manifest.
    UnpinnedUrl(String),
    /// Downloaded file digest did not match the pinned SHA-256 digest.
    DigestMismatch {
        /// URL whose download failed verification.
        url: String,
        /// Expected lowercase SHA-256 hex digest.
        expected: String,
        /// Computed lowercase SHA-256 hex digest.
        actual: String,
    },
    /// Logged command exited with a non-zero status code.
    CommandFailed {
        /// Program name invoked.
        program: String,
        /// Exit code, if available.
        code: Option<i32>,
        /// Redacted last [`TAIL_LINES`] lines of combined output.
        tail: String,
    },
    /// Visual Studio installation could not be located.
    VsNotFound,
    /// Redacted I/O error message.
    Io(String),
}

impl fmt::Display for PinnedToolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnpinnedUrl(url) => write!(f, "refusing to download unpinned url: {url}"),
            Self::DigestMismatch {
                url,
                expected,
                actual,
            } => write!(
                f,
                "sha256 mismatch for {url}: expected {expected}, got {actual}"
            ),
            Self::CommandFailed {
                program,
                code,
                tail,
            } => write!(f, "command '{program}' failed ({code:?}):\n{tail}"),
            Self::VsNotFound => write!(f, "Visual Studio C++ build tools not found"),
            Self::Io(msg) => write!(f, "pinned tool I/O error: {}", redact_paths(msg)),
        }
    }
}

impl Error for PinnedToolError {}

impl From<io::Error> for PinnedToolError {
    fn from(err: io::Error) -> Self {
        Self::Io(redact_paths(&err.to_string()))
    }
}

/// Redact `HOME`, `USERPROFILE`, `std::env::temp_dir()`, and generic user-home prefixes (`M10`).
fn redact_paths(text: &str) -> String {
    let mut out = text.to_string();
    for var in ["HOME", "USERPROFILE"] {
        if let Ok(val) = std::env::var(var) {
            let trimmed = val.trim_end_matches(['/', '\\']);
            if !trimmed.is_empty() && trimmed != "/" {
                out = out.replace(trimmed, "~");
                let slash = trimmed.replace('\\', "/");
                if slash != trimmed {
                    out = out.replace(&slash, "~");
                }
                let backslash = trimmed.replace('/', "\\");
                if backslash != trimmed {
                    out = out.replace(&backslash, "~");
                }
            }
        }
    }
    let tmp = std::env::temp_dir();
    let tmp_str = tmp.to_string_lossy();
    let trimmed = tmp_str.trim_end_matches(['/', '\\']);
    if !trimmed.is_empty() && trimmed != "/" {
        out = out.replace(trimmed, "<temp>");
        let slash = trimmed.replace('\\', "/");
        if slash != trimmed {
            out = out.replace(&slash, "<temp>");
        }
        let backslash = trimmed.replace('/', "\\");
        if backslash != trimmed {
            out = out.replace(&backslash, "<temp>");
        }
    }
    out = scrub_generic_home_prefix(&out, "/home/", '/');
    out = scrub_generic_home_prefix(&out, "/Users/", '/');
    scrub_generic_windows_users_prefix(&out)
}

fn scrub_generic_home_prefix(text: &str, prefix: &str, sep: char) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(idx) = rest.find(prefix) {
        out.push_str(&rest[..idx]);
        let after = &rest[idx + prefix.len()..];
        let user_end = after
            .find(|c: char| c == sep || c.is_whitespace() || matches!(c, '"' | '\'' | ':' | ','))
            .unwrap_or(after.len());
        if user_end > 0 {
            out.push('~');
            rest = &after[user_end..];
        } else {
            out.push_str(prefix);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn scrub_generic_windows_users_prefix(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut last = 0usize;
    while i + 9 <= bytes.len() {
        if bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
            && bytes[i + 3..i + 8].eq_ignore_ascii_case(b"users")
            && (bytes[i + 8] == b'\\' || bytes[i + 8] == b'/')
            && text.is_char_boundary(i)
        {
            out.push_str(&text[last..i]);
            let after = &text[i + 9..];
            let user_end = after
                .find(|c: char| {
                    c == '\\' || c == '/' || c.is_whitespace() || matches!(c, '"' | '\'' | ',')
                })
                .unwrap_or(after.len());
            if user_end > 0 {
                out.push('~');
                i = i + 9 + user_end;
                last = i;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&text[last..]);
    out
}

/// Stream `path` through SHA-256 in 64 KiB chunks and return lowercase hex.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_BUF_BYTES];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(encode_hex(&hasher.finalize()))
}

/// Download a pinned `url` to `dest` via `fetch`, verifying SHA-256 on
/// `<dest>.download` before atomic promotion.
///
/// Rejects unpinned URLs **before** calling `fetch`. Deletes `<dest>.download`
/// on any fetch error, I/O error, or digest mismatch.
pub fn download_file_with<F>(
    pins: &Pins,
    url: &str,
    dest: &Path,
    fetch: F,
) -> Result<String, PinnedToolError>
where
    F: FnOnce(&str, &Path) -> io::Result<()>,
{
    let expected = pins
        .sha256(url)
        .ok_or_else(|| PinnedToolError::UnpinnedUrl(url.to_string()))?;

    if let Some(parent) = dest.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let tmp_path = PathBuf::from(format!("{}.download", dest.to_string_lossy()));
    let _ = fs::remove_file(&tmp_path);

    if let Err(err) = fetch(url, &tmp_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }

    let actual = match sha256_file(&tmp_path) {
        Ok(digest) => digest,
        Err(err) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(err.into());
        }
    };

    if actual != expected {
        let _ = fs::remove_file(&tmp_path);
        return Err(PinnedToolError::DigestMismatch {
            url: url.to_string(),
            expected: expected.to_string(),
            actual,
        });
    }

    if let Err(err) = fs::rename(&tmp_path, dest) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err.into());
    }
    Ok(actual)
}

/// Return the last `max_lines` lines of `text`, redacted for `M10`.
fn redacted_tail(text: &str, max_lines: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    let joined = lines[start..].join("\n");
    redact_paths(&joined)
}

/// Run `cmd`, writing combined stdout and stderr to `log_path` (creating or
/// appending based on `append`), and return the redacted last [`TAIL_LINES`]
/// lines on non-zero exit.
pub fn run_logged_append(
    cmd: &mut Command,
    log_path: &Path,
    append: bool,
) -> Result<(), PinnedToolError> {
    if let Some(parent) = log_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let program = cmd.get_program().to_string_lossy().to_string();
    let output = cmd.output()?;

    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(append)
        .truncate(!append)
        .open(log_path)?;
    file.write_all(&output.stdout)?;
    file.write_all(&output.stderr)?;
    file.flush()?;

    if !output.status.success() {
        let mut combined = String::from_utf8_lossy(&output.stdout).into_owned();
        if !combined.is_empty() && !combined.ends_with('\n') && !output.stderr.is_empty() {
            combined.push('\n');
        }
        combined.push_str(&String::from_utf8_lossy(&output.stderr));
        return Err(PinnedToolError::CommandFailed {
            program,
            code: output.status.code(),
            tail: redacted_tail(&combined, TAIL_LINES),
        });
    }
    Ok(())
}

/// Run `cmd`, overwriting `log_path` with combined stdout and stderr.
pub fn run_logged(cmd: &mut Command, log_path: &Path) -> Result<(), PinnedToolError> {
    run_logged_append(cmd, log_path, false)
}

/// Collect regular files under `dir`, skipping entries matched by `skip` and ignoring symlinks.
fn collect_tree_files<F>(
    root: &Path,
    rel: &Path,
    skip: &F,
    out: &mut Vec<(String, PathBuf)>,
) -> io::Result<()>
where
    F: Fn(&OsStr) -> bool,
{
    let current = if rel.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    };
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let name = entry.file_name();
        if skip(&name) {
            continue;
        }
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            continue;
        }
        let child_rel = rel.join(&name);
        if ft.is_dir() {
            collect_tree_files(root, &child_rel, skip, out)?;
        } else if ft.is_file() {
            let slash = child_rel.to_string_lossy().replace('\\', "/");
            out.push((slash, entry.path()));
        }
    }
    Ok(())
}

/// Compute a deterministic SHA-256 hash over regular files inside `dir`.
///
/// Sorts forward-slash relative paths lexicographically and hashes
/// `rel_slash + "\0" + file_bytes + "\0"` for each non-skipped regular file,
/// ignoring symlinks.
pub fn tree_hash<F>(dir: &Path, skip: F) -> io::Result<String>
where
    F: Fn(&OsStr) -> bool,
{
    let mut files = Vec::new();
    collect_tree_files(dir, Path::new(""), &skip, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; HASH_BUF_BYTES];
    for (rel_slash, full_path) in files {
        hasher.update(rel_slash.as_bytes());
        hasher.update([0u8]);
        let mut file = File::open(full_path)?;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        hasher.update([0u8]);
    }
    Ok(encode_hex(&hasher.finalize()))
}

/// Parse `cmd /D /V:OFF /C "... && set"` output, dropping empty/`=`-prefixed keys
/// and `PLATFORM`, and separating `PATH` case-insensitively.
fn parse_set_output(stdout: &str) -> ParsedVcEnv {
    let mut parsed = ParsedVcEnv::default();
    for raw in stdout.lines() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if key.is_empty() || key.starts_with('=') || key.eq_ignore_ascii_case("PLATFORM") {
            continue;
        }
        if key.eq_ignore_ascii_case("PATH") {
            parsed.path = Some(value.to_string());
        } else {
            parsed.vars.push((key.to_string(), value.to_string()));
        }
    }
    parsed
}

/// Resolve the Visual Studio `vcvars*.bat` script name for `arch`.
fn vcvars_script(arch: &str) -> &'static str {
    match arch.to_ascii_lowercase().as_str() {
        "arm64" | "aarch64" => "vcvarsarm64.bat",
        "x86" => "vcvars32.bat",
        _ => "vcvars64.bat",
    }
}

/// Resolve the Visual Studio C++ Tools component ID for `arch`.
fn vc_tools_component(arch: &str) -> &'static str {
    match arch.to_ascii_lowercase().as_str() {
        "arm64" | "aarch64" => "Microsoft.VisualStudio.Component.VC.Tools.ARM64",
        _ => "Microsoft.VisualStudio.Component.VC.Tools.x86.x64",
    }
}

/// Discover Visual Studio and capture its MSVC environment using `runner`.
pub fn msvc_env_with_runner<R>(
    arch: &str,
    prog_files_x86: Option<&OsStr>,
    runner: R,
) -> Result<ParsedVcEnv, PinnedToolError>
where
    R: Fn(&Path, &[String]) -> io::Result<String>,
{
    let pf86 = match prog_files_x86 {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => PathBuf::from(DEFAULT_PROGRAM_FILES_X86),
    };
    let vswhere = pf86
        .join("Microsoft Visual Studio")
        .join("Installer")
        .join("vswhere.exe");
    let vswhere_args = vec![
        "-latest".to_string(),
        "-products".to_string(),
        "*".to_string(),
        "-requires".to_string(),
        vc_tools_component(arch).to_string(),
        "-property".to_string(),
        "installationPath".to_string(),
    ];
    let install_stdout = runner(&vswhere, &vswhere_args)?;
    let install_dir = install_stdout.trim();
    if install_dir.is_empty() {
        return Err(PinnedToolError::VsNotFound);
    }
    let vcvars = Path::new(install_dir)
        .join("VC")
        .join("Auxiliary")
        .join("Build")
        .join(vcvars_script(arch));
    let cmd_args = vec![
        "/D".to_string(),
        "/V:OFF".to_string(),
        "/C".to_string(),
        format!("\"{}\" >nul && set", vcvars.display()),
    ];
    let set_stdout = runner(Path::new("cmd.exe"), &cmd_args)?;
    Ok(parse_set_output(&set_stdout))
}

/// Discover Visual Studio and capture its MSVC environment on the host.
pub fn msvc_env(arch: &str) -> Result<ParsedVcEnv, PinnedToolError> {
    let pf86 = std::env::var_os("ProgramFiles(x86)");
    msvc_env_with_runner(arch, pf86.as_deref(), |program, args| {
        let output = Command::new(program).args(args).output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "{} exited with status {:?}",
                program.display(),
                output.status.code()
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    })
}
